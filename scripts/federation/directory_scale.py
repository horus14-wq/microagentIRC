"""Exercise large v2 rosters with only the selected replicas and test clients online."""

import argparse
import asyncio
import hashlib
import json
import platform
import tempfile
import time
from contextlib import AsyncExitStack
from pathlib import Path

import test_directory_v2 as v2
from directory_trial_nodes import check_loopback_roster


def _private_kib(pid):
    try:
        lines = Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines()
    except OSError:
        return None
    return sum(int(line.split()[1]) for line in lines
               if line.startswith(("Private_Clean:", "Private_Dirty:")))


async def exercise(binary, root, size, rounds):
    """Test exact placement, refresh, restart and publisher loss on a real roster."""
    members = await v2.make_roster(binary, root, size)
    check_loopback_roster(members, size)
    config = v2.config_for(members, group="ed" * 16, replicas=5, confirmations=3)
    subject = members[0]
    publisher = subject["hub_id"]
    targets = v2.replica_targets(config, publisher)
    reader = next(row["hub_id"] for row in members[1:] if row["hub_id"] not in targets)
    starts = []
    private = []

    async def start(stack, peer):
        began = time.monotonic()
        node = await stack.enter_async_context(v2.start_node(binary, root, peer, config))
        starts.append(round((time.monotonic() - began) * 1000, 2))
        private.append(_private_kib(node._process.pid))
        return node

    async with AsyncExitStack() as servers:
        for target in targets:
            await start(servers, target)
        async with AsyncExitStack() as clients:
            origin = await start(clients, publisher)
            probe = await start(clients, reader)
            began = time.monotonic()
            for index in range(rounds):
                revision = await origin.request(v2._publish(index * 2 + 1))
                v2._expect(revision, "published", targets)
                if revision["revision"] != index + 1 or revision["acked_hubs"] != targets:
                    raise AssertionError("mismatched publication")
                copies = await origin.request(v2._readback(subject, revision, index * 2 + 2))
                v2._expect(copies, "readback", targets)
                if copies["copy_hubs"] != targets:
                    raise AssertionError("incomplete replica readback")
                received = await probe.request(v2._lookup(subject, index + 1))
                v2._expect(received, "found", targets)
                if received["digest"] != revision["digest"]:
                    raise AssertionError("stale read")
            elapsed = time.monotonic() - began
        async with AsyncExitStack() as reconnect:
            probe = await start(reconnect, reader)
            fresh = await probe.request(v2._lookup(subject, 1))
            v2._expect(fresh, "found", targets)
            if fresh["digest"] != revision["digest"]:
                raise AssertionError("offline read after restart failed")
            origin = await start(reconnect, publisher)
            resumed = await origin.request(v2._publish(1))
            v2._expect(resumed, "published", targets)
            if resumed["revision"] != rounds + 1:
                raise AssertionError("revision did not advance after restart")
    return {
        "members": size, "simultaneous_processes": len(targets) + 2,
        "roster_bytes": len(v2._compact(config)) + 1, "replicas": len(targets),
        "start_to_ready_ms": starts, "private_kib_at_ready": private,
        "verified_rounds": rounds,
        "sequential_rounds_seconds": round(elapsed, 4),
        "publisher_offline": "fresh", "resumed_revision": resumed["revision"],
    }


def main():
    """Report finite loopback observations without exposing any contact identities."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--members", type=int, default=4096)
    parser.add_argument("--rounds", type=int, default=32)
    args = parser.parse_args()
    if not 7 <= args.members <= 4096 or not 1 <= args.rounds <= 256:
        parser.error("expected 7–4096 members and 1–256 rounds")
    binary = args.binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="mairc-directory-scale-") as directory:
        result = asyncio.run(exercise(str(binary), Path(directory).resolve(), args.members, args.rounds))
    result.update(binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
                  platform=platform.platform())
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
