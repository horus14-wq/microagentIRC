"""Exercise three private, disposable mairc-net directory processes on loopback."""

import argparse
import asyncio
import json
import os
import secrets
import socket
import tempfile
from contextlib import ExitStack, asynccontextmanager
from pathlib import Path
from subprocess import PIPE


def _environment(root):
    env = {k: os.environ[k] for k in ("PATH", "SystemRoot") if k in os.environ}
    for name in (
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "MAIRC_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "TMPDIR",
        "TMP",
        "TEMP",
    ):
        env[name] = str(root)
    return env


async def _members(binary, root):
    members = []
    with ExitStack() as ports:
        for name in "abc":
            profile = root / name
            child = await asyncio.create_subprocess_exec(
                binary,
                "init",
                profile,
                stdout=PIPE,
                stderr=PIPE,
                cwd=root,
                env=_environment(root),
            )
            try:
                out, err = await asyncio.wait_for(child.communicate(), 10)
                if child.returncode or err:
                    raise AssertionError("profile initialization failed")
            finally:
                if child.returncode is None:
                    child.kill()
                    await child.wait()
            sock = ports.enter_context(socket.socket())
            sock.bind(("127.0.0.1", 0))
            members.append(
                {
                    "hub_id": name * 32,
                    "peer_id": out.decode("ascii").strip(),
                    "address": f"127.0.0.1:{sock.getsockname()[1]}",
                }
            )
    return members


async def _expect(child, request, status):
    child.stdin.write(json.dumps(request).encode("ascii") + b"\n")
    await child.stdin.drain()
    data = await asyncio.wait_for(child.stdout.readline(), 15)
    if not data or len(data) > 8192:
        raise AssertionError("missing or oversized operator response")
    result = json.loads(data)
    if result.pop("status") != status:
        raise AssertionError(f"expected directory status {status}")
    if status != "found" and result:
        raise AssertionError("unexpected directory metadata")
    return result


@asynccontextmanager
async def _node(binary, root, name, config):
    child = await asyncio.create_subprocess_exec(
        binary,
        "directory",
        root / name,
        stdin=PIPE,
        stdout=PIPE,
        stderr=PIPE,
        cwd=root,
        env=_environment(root),
    )
    try:
        await _expect(child, config, "ready")
        yield child
        child.stdin.close()
        code = await asyncio.wait_for(child.wait(), 10)
        if code or await child.stderr.read() or await child.stdout.read():
            raise AssertionError("unclean directory shutdown")
    finally:
        if child.returncode is None:
            child.kill()
            await child.wait()


async def _exercise(binary, root):
    members = await _members(binary, root)
    full = {"group": secrets.token_hex(16), "members": members}
    reduced = {"group": secrets.token_hex(16), "members": members[:2]}
    lookup = {
        "op": "lookup",
        "hub_id": members[0]["hub_id"],
        "peer_id": members[0]["peer_id"],
    }
    publish = {"op": "publish", "onion": "a" * 56 + ".onion:9451", "lifetime_secs": 300}

    def node(name, config=full):
        return _node(binary, root, name, config)

    async with node("b") as replica:
        async with node("a") as origin, node("c") as reader:
            await _expect(reader, lookup, "missing")
            await _expect(
                reader, dict(lookup, peer_id=members[1]["peer_id"]), "refused"
            )
            await _expect(origin, dict(publish, lifetime_secs=0), "refused")
            await _expect(origin, dict(publish, hub_id=members[1]["hub_id"]), "refused")
            await _expect(origin, publish, "published")
        # A PUT acknowledgment alone does not prove B accepted the record.
        # With A and C offline, only B's own store can answer.
        result = await _expect(replica, lookup, "found")
        contact = result["contact"]
        issued = contact["issued_ms"]
        if contact != {
            "hub_id": lookup["hub_id"],
            "peer_id": lookup["peer_id"],
            "onion": publish["onion"],
            "issued_ms": issued,
            "expires_ms": issued + 300_000,
        }:
            raise AssertionError("incorrect replica contact")
        # Each new reader binds the same port with an empty store. Its
        # first GET must reach B immediately, without sleeps or retries.
        for _ in range(3):
            async with node("c") as reader:
                if await _expect(reader, lookup, "found") != result:
                    raise AssertionError("replica mismatch after reader restart")

    # Restart with a new scope. A stale C still knows both endpoints and pins.
    async with (
        node("a", reduced) as origin,
        node("b", reduced) as replica,
        node("c") as stale,
    ):
        await _expect(replica, lookup, "missing")
        await _expect(
            origin, dict(publish, onion="b" * 56 + ".onion:9452"), "published"
        )
        await _expect(replica, lookup, "found")
        await _expect(stale, lookup, "missing")
        await _expect(stale, publish, "unconfirmed")
        await _expect(
            replica,
            {
                "op": "lookup",
                "hub_id": members[2]["hub_id"],
                "peer_id": members[2]["peer_id"],
            },
            "refused",
        )


def main():
    """Run the loopback test with an explicitly staged mairc-net executable."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    binary = parser.parse_args().binary.resolve(strict=True)
    with tempfile.TemporaryDirectory() as directory:
        asyncio.run(asyncio.wait_for(_exercise(binary, Path(directory).resolve()), 90))
    print("mairc-net private directory passed")


if __name__ == "__main__":
    main()
