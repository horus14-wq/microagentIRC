"""Exercise bounded private replication with disposable mairc-net processes."""

import argparse
import asyncio
import hashlib
import json
import os
import socket
import tempfile
from contextlib import AsyncExitStack, ExitStack, asynccontextmanager
from pathlib import Path
from subprocess import PIPE


_BASE58 = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
_TIMEOUT = 15
_GROUP = "0123456789abcdef" * 2
_ROSTER_LIMIT = 1024 * 1024


def _environment(root):
    env = {name: os.environ[name] for name in ("PATH", "SystemRoot") if name in os.environ}
    for name in (
        "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "MAIRC_HOME",
        "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME",
        "TMPDIR", "TMP", "TEMP",
    ):
        env[name] = str(root)
    return env


def _compact(value):
    return json.dumps(value, separators=(",", ":")).encode("ascii")


def _peer_bytes(peer_id):
    value = 0
    for digit in peer_id:
        value = 58 * value + _BASE58.index(digit)
    leading = len(peer_id) - len(peer_id.lstrip("1"))
    return bytes(leading) + value.to_bytes((value.bit_length() + 7) // 8, "big")


def scope_for(config):
    """Compute the canonical scope for an approved numeric loopback roster."""
    roster = {
        member["hub_id"]: {"peer_id": member["peer_id"], "address": member["address"]}
        for member in sorted(config["members"], key=lambda member: member["hub_id"])
    }
    return hashlib.sha256(_compact([
        config["version"], config["group"], config["replicas"], config["confirmations"], roster,
    ])).hexdigest()


def replica_targets(config, hub_id):
    """Compute the ordered remote replica set independently of the binary."""
    record_key = b"mairc/directory/key/v2\0" + scope_for(config).encode() + hub_id.encode()
    subject = int.from_bytes(hashlib.sha256(record_key).digest(), "big")
    ranked = []
    for member in config["members"]:
        if member["hub_id"] != hub_id:
            digest = hashlib.sha256(_peer_bytes(member["peer_id"])).digest()
            ranked.append((int.from_bytes(digest, "big") ^ subject, member["hub_id"]))
    return [hub for _, hub in sorted(ranked)[:config["replicas"]]]


def verify_vector():
    """Verify the independent v2 scope, placement and wire-value digest."""
    fixture = Path(__file__).resolve().parents[2] / "testdata/vectors/federation/directory-v2.json"
    value = json.loads(fixture.read_text(encoding="ascii"))
    for row in value["placements"]:
        config = config_for(
            value["members"], group=value["group"],
            replicas=row["replicas"], confirmations=row["confirmations"],
        )
        if scope_for(config) != row["scope"]:
            raise AssertionError("v2 scope vector changed")
        if replica_targets(config, value["subject"]) != row["targets"]:
            raise AssertionError("v2 replica vector changed")
        config["members"].reverse()
        if replica_targets(config, value["subject"]) != row["targets"]:
            raise AssertionError("roster order changed v2 placement")
    if hashlib.sha256(_compact(value["value"])).hexdigest() != value["value_sha256"]:
        raise AssertionError("v2 signed wire digest changed")


def config_for(members, *, group, replicas, confirmations):
    """Build one explicitly opted-in directory v2 configuration."""
    return {
        "version": 2,
        "group": group,
        "replicas": replicas,
        "confirmations": confirmations,
        "members": [dict(member) for member in members],
    }


async def make_roster(binary, root, size):
    """Initialize isolated profiles and reserve distinct loopback addresses."""
    members = []
    with ExitStack() as ports:
        for number in range(1, size + 1):
            hub_id = f"{number:032x}"
            process = await asyncio.create_subprocess_exec(
                binary, "init", root / hub_id, stdout=PIPE, stderr=PIPE,
                cwd=root, env=_environment(root),
            )
            try:
                out, err = await asyncio.wait_for(process.communicate(), _TIMEOUT)
                if process.returncode or err:
                    raise AssertionError("directory profile initialization failed")
            finally:
                if process.returncode is None:
                    process.kill()
                    await process.wait()
            port = ports.enter_context(socket.socket())
            port.bind(("127.0.0.1", 0))
            members.append({
                "hub_id": hub_id,
                "peer_id": out.decode("ascii").strip(),
                "address": f"127.0.0.1:{port.getsockname()[1]}",
            })
    return members


class Node:
    """Drive one disposable node's correlated line protocol."""

    def __init__(self, process, scope):
        """Retain the child and the independently expected directory scope."""
        self._process = process
        self.scope = scope

    async def send(self, request):
        """Submit an operator command without awaiting its receipt."""
        self._process.stdin.write(_compact(request) + b"\n")
        await asyncio.wait_for(self._process.stdin.drain(), _TIMEOUT)

    async def receive(self):
        """Read the next receipt, which may precede earlier request IDs."""
        data = await asyncio.wait_for(self._process.stdout.readline(), _TIMEOUT)
        if not data or len(data) > 8192:
            raise AssertionError("missing or oversized directory receipt")
        return json.loads(data)

    async def request(self, request):
        """Send one command and verify its correlation ID on an idle pipe."""
        await self.send(request)
        result = await self.receive()
        if result.get("id") != request["id"]:
            raise AssertionError("unexpected directory receipt ID")
        return result


@asynccontextmanager
async def start_node(binary, root, hub_id, config):
    """Start an explicitly staged v2 node and reap it when the caller exits."""
    process = await asyncio.create_subprocess_exec(
        binary, "directory-v2", root / hub_id, stdin=PIPE, stdout=PIPE, stderr=PIPE,
        cwd=root, env=_environment(root),
    )
    try:
        node = Node(process, scope_for(config))
        if len(_compact(config)) + 1 > _ROSTER_LIMIT:
            raise AssertionError("directory roster exceeds its own framing budget")
        await node.send(config)
        if await node.receive() != {"status": "ready", "scope": node.scope}:
            raise AssertionError("unexpected v2 directory scope")
        yield node
        process.stdin.close()
        if await asyncio.wait_for(process.wait(), _TIMEOUT):
            raise AssertionError("unclean v2 directory shutdown")
        if await process.stderr.read() or await process.stdout.read():
            raise AssertionError("unexpected output at v2 shutdown")
    finally:
        if process.returncode is None:
            process.kill()
            await process.wait()


def _member(members, hub_id):
    return next(member for member in members if member["hub_id"] == hub_id)


def _lookup(member, command_id):
    return {
        "op": "lookup", "id": command_id, "hub_id": member["hub_id"],
        "peer_id": member["peer_id"],
    }


def _publish(command_id, lifetime=300):
    return {
        "op": "publish", "id": command_id, "onion": "a" * 56 + ".onion:9451",
        "lifetime_secs": lifetime,
    }


def _readback(member, publication, command_id):
    return {
        **_lookup(member, command_id), "op": "readback",
        "revision": publication["revision"], "digest": publication["digest"],
    }


def _repair(publication, command_id):
    return {
        "op": "repair", "id": command_id,
        "revision": publication["revision"], "digest": publication["digest"],
    }


def _expect(result, status, targets=None):
    if result["status"] != status:
        raise AssertionError(f"expected {status}, received {result['status']}")
    if targets is not None and result["targets"] != targets:
        raise AssertionError("directory escaped the fixed target set")


async def _wait_for_copies(node, member, publication, targets):
    command_id = 100
    async with asyncio.timeout(_TIMEOUT):
        while True:
            receipt = await node.request(_readback(member, publication, command_id))
            _expect(receipt, "readback", targets)
            if receipt["copy_hubs"] == targets:
                return
            command_id += 1


@asynccontextmanager
async def _stall(member):
    """Hold TCP connections without participating in the authenticated protocol."""
    address, port = member["address"].rsplit(":", 1)
    accepted = asyncio.Queue()
    clients = []
    closing = False

    def accept(reader, writer):
        if closing:
            writer.close()
            return
        clients.append(writer)
        accepted.put_nowait((reader, writer))

    listener = await asyncio.start_server(accept, address, int(port))
    try:
        yield accepted
    finally:
        closing = True
        listener.close()
        # Newer asyncio servers wait for accepted transports as well as the listener.
        for writer in clients:
            writer.close()
        await asyncio.gather(*(writer.wait_closed() for writer in clients), return_exceptions=True)
        await listener.wait_closed()


async def _replication(binary, root, members, config, targets, outside):
    subject = members[0]
    online = targets[:3]
    async with AsyncExitStack() as replicas:
        for target in online:
            await replicas.enter_async_context(start_node(binary, root, target, config))
        async with (
            _stall(_member(members, outside)) as off_set,
            start_node(binary, root, subject["hub_id"], config) as origin,
        ):
            publish = await origin.request(_publish(1))
            _expect(publish, "published", targets)
            if publish["acked"] != 3 or publish["acked_hubs"] != online:
                raise AssertionError("wrong partial publication confirmation")
            exact = await origin.request(_readback(subject, publish, 2))
            _expect(exact, "readback", targets)
            if exact["copies"] != 3 or exact["coverage"] != "partial":
                raise AssertionError("missing validated readback")
            wrong = await origin.request(dict(_readback(subject, publish, 3), digest="0" * 64))
            if wrong["copies"] != 0:
                raise AssertionError("readback counted different signed bytes")
            await replicas.enter_async_context(start_node(binary, root, targets[3], config))
            async with start_node(binary, root, targets[4], config):
                await _wait_for_copies(origin, subject, publish, targets)
                settled = await origin.request(_repair(publish, 4))
                if settled["acked"] != 5:
                    raise AssertionError("replicas failed exact retries before restart")
            await replicas.enter_async_context(start_node(binary, root, targets[4], config))
            dropped = await origin.request(_readback(subject, publish, 5))
            if dropped["copies"] != 4 or dropped["coverage"] != "complete":
                raise AssertionError("readback missed a restarted replica's lost copy")
            repaired = await origin.request(_repair(publish, 6))
            _expect(repaired, "published", targets)
            if repaired["digest"] != publish["digest"] or repaired["acked"] != 5:
                raise AssertionError("explicit repair changed the accepted publication")
            await _wait_for_copies(origin, subject, publish, targets)
        if not off_set.empty():
            raise AssertionError("publication or repair dialed the non-replica reader")

        async with (
            _stall(subject) as publisher_dials,
            start_node(binary, root, outside, config) as reader,
        ):
            fresh = await reader.request(_lookup(subject, 1))
            _expect(fresh, "found", targets)
            if fresh["digest"] != publish["digest"] or fresh["coverage"] != "complete":
                raise AssertionError("publisher-offline lookup failed")
            await replicas.aclose()
            cached = await reader.request(_lookup(subject, 2))
            _expect(cached, "cached_only", targets)
            if cached["contact"] != fresh["contact"] or cached["coverage"] != "partial":
                raise AssertionError("offline result lost its cache provenance")
        if not publisher_dials.empty():
            raise AssertionError("lookup fell back to the publisher's endpoint")

    async with start_node(binary, root, targets[0], config) as replica:
        empty = await replica.request(_lookup(subject, 1))
        _expect(empty, "insufficient", targets)
        if empty["responses"] != 1:
            raise AssertionError("replica restart did not account for its own miss")
    async with start_node(binary, root, subject["hub_id"], config) as origin:
        restarted = await origin.request(_publish(1))
        _expect(restarted, "unconfirmed", targets)
        if restarted["revision"] != publish["revision"] + 1 or restarted["acked"] != 0:
            raise AssertionError("publisher restart did not preserve revision ordering")


async def _concurrency(binary, root, members, config, targets, outside):
    subject = members[0]
    slow = _member(members, targets[0])
    async with _stall(slow) as accepted:
        async with start_node(binary, root, outside, config) as reader:
            await reader.send(_lookup(subject, 10))
            await asyncio.wait_for(accepted.get(), _TIMEOUT)
            await reader.send(_lookup(subject, 11))
            await reader.send({"op": "cancel", "id": 12, "target": 10})
            if await reader.receive() != {"id": 10, "status": "cancelled"}:
                raise AssertionError("coalesced cancellation lost the waiter ID")
            acknowledged = await reader.receive()
            if acknowledged != {"id": 12, "status": "cancelled", "target": 10}:
                raise AssertionError("cancel targeted the wrong waiter")
            read = await reader.receive()
            _expect(read, "insufficient", targets)
            if read["id"] != 11 or not accepted.empty():
                raise AssertionError("duplicate lookup used another connection")

            await reader.send(_lookup(subject, 13))
            socket_reader, _ = await asyncio.wait_for(accepted.get(), _TIMEOUT)
            await reader.send({"op": "cancel", "id": 14, "target": 13})
            if await reader.receive() != {"id": 13, "status": "cancelled"}:
                raise AssertionError("last waiter did not receive its cancellation")
            if await reader.receive() != {"id": 14, "status": "cancelled", "target": 13}:
                raise AssertionError("last waiter cancellation was not acknowledged")
            # The stalled peer never writes. EOF means the cancelled batch dropped its socket.
            await asyncio.wait_for(socket_reader.read(), _TIMEOUT)

            await reader.send(_lookup(subject, 15))
            _, socket_writer = await asyncio.wait_for(accepted.get(), _TIMEOUT)
            socket_writer.close()
            await socket_writer.wait_closed()
            retried = await reader.receive()
            _expect(retried, "insufficient", targets)
            if retried["id"] != 15 or retried["responses"] != 0 or "contact" in retried:
                raise AssertionError("retry after cancellation turned a partial miss into a copy")
            if not accepted.empty():
                raise AssertionError("retry made more than one connection to a designated replica")

        async with start_node(binary, root, subject["hub_id"], config) as origin:
            await origin.send(_publish(20, lifetime=1))
            immediate = await origin.request(_publish(21))
            _expect(immediate, "busy")
            await asyncio.wait_for(accepted.get(), _TIMEOUT)
            ended = await origin.receive()
            _expect(ended, "unconfirmed", targets)
            if ended["id"] != 20 or ended["acked"] != 0:
                raise AssertionError("timed out publication reported an acknowledgment")
            expired = await origin.request(_lookup(subject, 22))
            _expect(expired, "insufficient", targets)
            if "contact" in expired:
                raise AssertionError("expired contact returned to the publisher")


async def _rotation(binary, root, members, previous, outside):
    subject = members[0]
    reduced = [member for member in members if member["hub_id"] != outside]
    config = config_for(reduced, group="b" * 32, replicas=5, confirmations=3)
    targets = replica_targets(config, subject["hub_id"])
    async with AsyncExitStack() as group:
        for target in targets[:3]:
            await group.enter_async_context(start_node(binary, root, target, config))
        origin = await group.enter_async_context(start_node(binary, root, subject["hub_id"], config))
        stale = await group.enter_async_context(start_node(binary, root, outside, previous))
        publish = await origin.request(_publish(1))
        _expect(publish, "published", targets)
        if publish["revision"] != 1:
            raise AssertionError("new epoch inherited old revisions")
        result = await stale.request(_lookup(subject, 1))
        _expect(result, "insufficient", replica_targets(previous, subject["hub_id"]))
        if result["responses"] != 0:
            raise AssertionError("revoked member crossed into the replacement group")
        removed = await origin.request(_lookup(_member(members, outside), 2))
        _expect(removed, "refused")


async def _exercise(binary, root):
    members = await make_roster(binary, root, 17)
    config = config_for(members, group=_GROUP, replicas=5, confirmations=3)
    subject = members[0]["hub_id"]
    targets = replica_targets(config, subject)
    outside = next(
        member["hub_id"] for member in members[1:] if member["hub_id"] not in targets
    )
    active = {*targets, outside}
    async with AsyncExitStack() as sentinels:
        unexpected = {
            member["hub_id"]: await sentinels.enter_async_context(_stall(member))
            for member in members[1:] if member["hub_id"] not in active
        }
        await _replication(binary, root, members, config, targets, outside)
        await _concurrency(binary, root, members, config, targets, outside)
        dialed = [hub_id for hub_id, connections in unexpected.items() if not connections.empty()]
        if dialed:
            raise AssertionError(f"private directory dialed outside its replica set: {dialed}")
    await _rotation(binary, root, members, config, outside)


def main():
    """Verify the v2 vector and exercise the staged binary with isolated homes."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    binary = parser.parse_args().binary.resolve(strict=True)
    verify_vector()
    with tempfile.TemporaryDirectory() as directory:
        asyncio.run(asyncio.wait_for(_exercise(binary, Path(directory).resolve()), 100))
    print("mairc-net bounded private directory passed")


if __name__ == "__main__":
    main()
