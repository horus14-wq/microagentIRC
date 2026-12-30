#!/usr/bin/env python3
"""Exercise staged federation recovery, fairness and expiry without Tor or real profiles.

The incompatibility case injects one helper IPC result; it does not prove
mixed-binary version negotiation. Every process and socket is disposable.
"""

import argparse
import asyncio
import json
import os
from pathlib import Path
import re
import shutil
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))
sys.path.insert(0, str(SCRIPTS / "federation"))
from parity import check_binary, quiet_port  # noqa: E402
from test_federation_end_to_end import Hub, wait_for  # noqa: E402
from test_net_service import _Proxy, _copy, _host, _init  # noqa: E402


class GateProxy(_Proxy):
    """Forward only named fixture destinations and optionally refuse connections."""

    def __init__(self):
        """Start closed until the scenario explicitly permits loopback forwarding."""
        super().__init__()
        self.blocked = True

    async def forward(self, reader, writer):
        """Implement the fixture's SOCKS domain form and never resolve external hosts."""
        try:
            assert await reader.readexactly(3) == bytes([5, 1, 0])
            writer.write(bytes([5, 0]))
            await writer.drain()
            assert await reader.readexactly(5) == bytes([5, 1, 0, 3, 62])
            host = (await reader.readexactly(62)).decode("ascii")
            assert int.from_bytes(await reader.readexactly(2), "big") == 4278
            assert host in self.targets
            self.seen.append(host)
            if self.blocked:
                writer.write(bytes([5, 4, 0, 1, 127, 0, 0, 1, 0, 0]))
                await writer.drain()
                return
            upstream, target = await asyncio.open_connection("127.0.0.1", self.targets[host])
            writer.write(bytes([5, 0, 0, 1, 127, 0, 0, 1, 0, 0]))
            await writer.drain()
            await asyncio.gather(_copy(reader, target), _copy(upstream, writer))
        except (asyncio.IncompleteReadError, ConnectionError):
            pass
        finally:
            writer.close()


def incompatible_wrapper(root, executable):
    """Inject incompatibility for opens until an explicit fixture marker is created."""
    wrapper = root / "net-incompatible"
    repair = root / "repair"
    wrapper.write_text(
        '''#!/usr/bin/python3
import json, pathlib, signal, subprocess, sys, threading
net, repair = %r, pathlib.Path(%r)
child = subprocess.Popen([net, *sys.argv[1:]], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
def terminate(_sig, _frame):
    if child.poll() is None:
        child.terminate()
    raise SystemExit(0)
signal.signal(signal.SIGTERM, terminate)
lock = threading.Lock()
routes = {}
def emit(line):
    with lock:
        sys.stdout.buffer.write(line)
        sys.stdout.buffer.flush()
def relay():
    try:
        for line in child.stdout:
            emit(line)
    except (BrokenPipeError, OSError):
        pass
threading.Thread(target=relay, daemon=True).start()
try:
    for line in sys.stdin.buffer:
        frame = json.loads(line)
        if frame.get('op') == 'routes':
            routes = {item['hub']: item for item in frame['routes']}
        if frame.get('op') == 'open' and not repair.exists():
            route = routes[frame['hub']]
            event = dict(op='result', id=frame['id'], hub=route['hub'], peer=route['peer'], generation=route['generation'], result='incompatible')
            emit(json.dumps(event, separators=(',', ':')).encode() + b'\\n')
        else:
            child.stdin.write(line)
            child.stdin.flush()
except (BrokenPipeError, OSError):
    pass
finally:
    child.stdin.close()
    try:
        child.wait(timeout=5)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait()
''' % (str(executable), str(repair))
    )
    wrapper.chmod(0o700)
    return str(wrapper), repair


def settings(hub, **values):
    """Set documented config only while the disposable daemon is stopped."""
    assert hub.process is None
    path = hub.world.home / "config.json"
    document = json.loads(path.read_text())
    document.update(values)
    path.write_text(json.dumps(document) + "\n")
    path.chmod(0o600)


def queue_id(text):
    """Parse a durable public queue ID without printing any message contents."""
    assert re.fullmatch(r"queued [0-9a-f]{32}", text)
    return text.removeprefix("queued ")


def collect_lines(accumulated, text, expected, forbidden=()):
    """Reject duplicate attributed fixture lines, preserving partial reads."""
    assert all(line not in text for line in forbidden)
    for line in expected:
        count = text.count(line)
        assert count <= 1 and not (count and line in accumulated)
        if count:
            accumulated.add(line)
    return accumulated == expected


async def pair(a, b):
    """Approve only the two freshly generated disposable hub identities."""
    a.hub = await a.admin("initialize", display="FrogHub")
    b.hub = await b.admin("initialize", display="CatHub")
    for local, remote, alias in ((a, b, "cat"), (b, a, "frog")):
        await local.admin(
            "approve", hub_id=remote.hub["hub_id"], alias=alias,
            handle=remote.hub["handle"], peer_id=remote.peer,
            onion=_host(remote.name) + ":4278", auth_public_key="A" * 52,
            recipients=["Alice", "Bob", "Carol", "Dave"],
        )


async def state(hub):
    """Return only the single fixture pairing's public state."""
    pairs = (await hub.admin("status"))["pairs"]
    assert len(pairs) == 1
    return pairs[0]["state"]


async def accepted(agent, ident):
    """Poll the original immutable ID until its remote acceptance is durable."""
    await wait_for(
        lambda: asyncio.to_thread(agent.ok, "irc_dm_status", {"id": ident}),
        lambda value: value == "accepted", "acceptance",
    )


async def receive_exact(agent, expected, *, forbidden=()):
    """Consume all expected attributed lines exactly once across public reads."""
    observed = set()
    await wait_for(
        lambda: asyncio.to_thread(agent.ok, "irc_read"),
        lambda text: collect_lines(observed, text, expected, forbidden), "fixture inbox",
    )
    extra = await asyncio.to_thread(agent.ok, "irc_read")
    assert all(line not in extra for line in (*expected, *forbidden))


async def create_pair(root, mairc, maircd, net, *, wrapped=False):
    """Construct two isolated hubs and a closed loopback SOCKS fixture."""
    proxy = GateProxy()
    server = await asyncio.start_server(proxy.forward, "127.0.0.1", 0)
    address = f"127.0.0.1:{server.sockets[0].getsockname()[1]}"
    ports = [quiet_port(), quiet_port()]
    while ports[0] == ports[1]:
        ports[1] = quiet_port()
    chosen, repair = incompatible_wrapper(root, net) if wrapped else (net, None)
    a = Hub(root, "a", mairc, maircd, chosen, address, ports[0])
    b = Hub(root, "b", mairc, maircd, net, address, ports[1])
    proxy.targets.update({_host("a"): a.listen, _host("b"): b.listen})
    return a, b, proxy, server, repair


async def start_pair(a, b, net):
    """Create independent Noise identities and start both prepared daemons."""
    a.peer, b.peer = await asyncio.gather(_init(net, a.profile), _init(net, b.profile))
    await asyncio.gather(a.start(), b.start())
    await pair(a, b)


async def cleanup(a, b, server):
    """Close all disposable children and profiles even after a failed assertion."""
    server.close()
    await server.wait_closed()
    try:
        await asyncio.gather(a.stop(), b.stop())
    finally:
        shutil.rmtree(a.world.dir, ignore_errors=True)
        shutil.rmtree(b.world.dir, ignore_errors=True)


async def mismatch_and_fairness(root, mairc, maircd, net):
    """Exercise an injected mismatch, operator retry and independent agent quotas."""
    a, b, proxy, server, repair = await create_pair(root, mairc, maircd, net, wrapped=True)
    try:
        settings(
            a, federation_queue_agent=2, federation_queue_peer=4,
            federation_queue_hub=5, federation_ttl_s=120,
            federation_retry_initial_ms=250, federation_retry_max_ms=250,
        )
        await start_pair(a, b, net)
        alice = await a.agent("alice", "Alice")
        carol = await a.agent("carol", "Carol")
        dave = await a.agent("dave", "Dave")
        bob = await b.agent("bob", "Bob")
        messages = [(alice, "Alice", "limit-alice-one")]
        first = queue_id(await asyncio.to_thread(
            alice.ok, "irc_send", {"to": "Bob@cat", "text": messages[0][2]}
        ))
        await wait_for(lambda: state(a), lambda value: value == "incompatible", "incompatibility")
        assert await asyncio.to_thread(alice.ok, "irc_dm_status", {"id": first}) == "queued"
        pair_before = (await a.admin("status"))["pairs"][0]
        assert pair_before["hub_id"] == b.hub["hub_id"]
        ids = [first]
        body = "limit-alice-two"
        ids.append(queue_id(await asyncio.to_thread(
            alice.ok, "irc_send", {"to": "Bob@cat", "text": body}
        )))
        messages.append((alice, "Alice", body))
        # Only two of four peer slots are occupied here: Alice's next refusal
        # must be her own quota, not the shared peer limit.
        text, failed = await asyncio.to_thread(
            alice.call, "irc_send", {"to": "Bob@cat", "text": "over agent limit"}
        )
        assert failed and text == "outbound queue full"
        for body in ("limit-carol-one", "limit-carol-two"):
            ids.append(queue_id(await asyncio.to_thread(
                carol.ok, "irc_send", {"to": "Bob@cat", "text": body}
            )))
            messages.append((carol, "Carol", body))
        assert len(set(ids)) == 4
        # Dave has no own queued work; his rejection proves the peer cap.
        text, failed = await asyncio.to_thread(
            dave.call, "irc_send", {"to": "Bob@cat", "text": "over peer limit"}
        )
        assert failed and text == "outbound queue full"
        for (client, _, _), ident in zip(messages, ids, strict=True):
            assert await asyncio.to_thread(client.ok, "irc_dm_status", {"id": ident}) == "queued"
        proxy.blocked = False
        repair.touch(mode=0o600)
        response = await a.admin("retry", hub_id=b.hub["hub_id"])
        assert response["hub_id"] == b.hub["hub_id"]
        assert response["generation"] == pair_before["generation"]
        await wait_for(lambda: state(a), lambda value: value == "active", "operator retry")
        assert (await a.admin("status"))["hub"] == a.hub
        for (client, _, _), ident in zip(messages, ids, strict=True):
            await accepted(client, ident)
        expected = {
            f"pm {sender} [hub {a.hub['handle']}]: {body}"
            for _, sender, body in messages
        }
        await receive_exact(bob, expected)
        assert proxy.seen, "repair did not use the loopback SOCKS fixture"
        # Re-query the same IDs; no new send or ID is created by retry.
        for (client, _, _), ident in zip(messages, ids, strict=True):
            assert await asyncio.to_thread(client.ok, "irc_dm_status", {"id": ident}) == "accepted"
    finally:
        await cleanup(a, b, server)


async def expiry(root, mairc, maircd, net):
    """Hold transport closed until the documented short TTL produces expiry."""
    a, b, proxy, server, _ = await create_pair(root, mairc, maircd, net)
    try:
        settings(
            a, federation_ttl_s=1, federation_retry_initial_ms=250,
            federation_retry_max_ms=250,
        )
        await start_pair(a, b, net)
        alice = await a.agent("alice", "Alice")
        bob = await b.agent("bob", "Bob")
        ident = queue_id(await asyncio.to_thread(
            alice.ok, "irc_send", {"to": "Bob@cat", "text": "expired-fixture"}
        ))
        await wait_for(
            lambda: asyncio.to_thread(alice.ok, "irc_dm_status", {"id": ident}),
            lambda value: value == "expired", "expiry",
        )
        # Restart with a longer configured TTL for the distinct sentinel; the
        # original ID must stay expired after transport is restored.
        await a.stop()
        settings(a, federation_ttl_s=30)
        proxy.blocked = False
        await a.start()
        assert (await a.admin("status"))["hub"] == a.hub
        alice = await a.agent("alice", "Alice")
        assert await asyncio.to_thread(alice.ok, "irc_dm_status", {"id": ident}) == "expired"
        sentinel = queue_id(await asyncio.to_thread(
            alice.ok, "irc_send", {"to": "Bob@cat", "text": "expiry-sentinel"}
        ))
        assert sentinel != ident
        await accepted(alice, sentinel)
        expected = {f"pm Alice [hub {a.hub['handle']}]: expiry-sentinel"}
        await receive_exact(bob, expected, forbidden=("expired-fixture",))
        assert await asyncio.to_thread(alice.ok, "irc_dm_status", {"id": ident}) == "expired"
    finally:
        await cleanup(a, b, server)


class FixtureHelpers(unittest.TestCase):
    """Pure synthetic checks that do not invoke binaries or open network sockets."""

    def test_stable_id_parsing(self):
        """Only a complete canonical queue reply becomes a message ID."""
        self.assertEqual(queue_id("queued " + "a" * 32), "a" * 32)
        for text in ("queued ", "queued " + "A" * 32, "queued " + "a" * 32 + "x"):
            with self.assertRaises(AssertionError):
                queue_id(text)

    def test_fault_wrapper_is_syntactically_valid(self):
        """The staged IPC fault proxy is valid Python without starting it."""
        with tempfile.TemporaryDirectory(prefix="mairc-wrapper-test-") as temp:
            wrapper, repair = incompatible_wrapper(Path(temp), "/fixture/mairc-net")
            source = Path(wrapper).read_text()
            compile(source, wrapper, "exec")
            self.assertFalse(repair.exists())
            self.assertIn("result='incompatible'", source)

    def test_partial_receipts_and_duplicate_detection(self):
        """Multiple reads accumulate distinct lines and reject any replay."""
        observed = set()
        self.assertFalse(collect_lines(observed, "first\n", {"first", "second"}))
        self.assertTrue(collect_lines(observed, "second\n", {"first", "second"}))
        with self.assertRaises(AssertionError):
            collect_lines(observed, "first\n", {"first", "second"})
        with self.assertRaises(AssertionError):
            collect_lines(set(), "sentinel expired-fixture", {"sentinel"}, ("expired-fixture",))


def main():
    """Require three staged binaries and use only newly-created temporary homes."""
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--mairc", required=True)
    parser.add_argument("--maircd", required=True)
    parser.add_argument("--mairc-net", required=True)
    args = parser.parse_args()
    if os.name != "posix":
        raise SystemExit("operator endpoint requires Unix")
    mairc = check_binary(args.mairc, "--mairc")
    maircd = check_binary(args.maircd, "--maircd")
    net = check_binary(args.mairc_net, "--mairc-net")
    with tempfile.TemporaryDirectory(prefix="mairc-fed-limits-") as temp:
        root = Path(temp).resolve()
        first, second = root / "mismatch", root / "expiry"
        first.mkdir(mode=0o700)
        second.mkdir(mode=0o700)
        asyncio.run(asyncio.wait_for(mismatch_and_fairness(first, mairc, maircd, net), 150))
        asyncio.run(asyncio.wait_for(expiry(second, mairc, maircd, net), 150))
    print("federation limits process scenarios passed")


if __name__ == "__main__":
    main()
