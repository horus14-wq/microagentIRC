"""Exercise a private Circuit Relay v2 and two pinned hubs on loopback."""

import argparse
import asyncio
import json
import socket
import sys
import tempfile
from contextlib import AsyncExitStack, asynccontextmanager
from hashlib import sha256
from pathlib import Path
from subprocess import PIPE

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_net_service import _host, _init, _Node


@asynccontextmanager
async def _start(binary, *args):
    proc = await asyncio.create_subprocess_exec(
        binary, *args, stdin=PIPE, stdout=PIPE, stderr=PIPE
    )
    try:
        yield proc
        proc.stdin.close()
        assert await asyncio.wait_for(proc.wait(), 5) == 0
        assert not await proc.stdout.read()
        assert not await proc.stderr.read()
    finally:
        if proc.returncode is None:
            proc.kill()
            await proc.wait()


async def _configure(binary, profile, config):
    async with _start(binary, "paths", profile) as child:
        child.stdin.write(json.dumps(config).encode() + b"\n")
        await child.stdin.drain()
    return profile / "paths.json"


async def _hub(stack, binary, home, proxy, name, remote, pins, addr, direct=None):
    profile = home / name
    pair = dict(hub_id=remote * 32, peer_id=pins[remote], generation=1)
    endpoint = dict(relay_id=pins["r"], address=addr, peers=[dict(pair=pair)])
    config = dict(version=1, relay=endpoint)
    if direct:
        third = dict(hub_id="c" * 32, peer_id=pins["c"], generation=1)
        config["direct"] = dict(listen=direct, peers=[dict(pair=third, accept=True)])
    path = await _configure(binary, profile, config)
    child = await stack.enter_async_context(
        _start(binary, "hub", profile, "127.0.0.1:0", proxy, "--paths", path)
    )
    ready = json.loads(await child.stdout.readline())
    assert ready["op"] == "ready" and ready["peer"] == pins[name]
    assert ready["listen"].startswith("127.0.0.1:")
    return _Node(child, ready, name)


async def _open_after_reservation(a, b):
    # The route input is asynchronous. An unavailable result is a complete
    # exchange and allows another attempt while the far hub is reserving.
    for index in range(1, 6):
        message = str(index) * 32
        await a.command("open", hub=b.hub, generation=1, id=message)
        event = json.loads(await a.proc.stdout.readline())
        assert event["id"] == message and event["peer"] == b.peer
        if event["op"] == "opened":
            assert event["version"] == "/mairc/federation/dm/1"
            return message
        assert event["op"] == "result" and event["result"] == "unavailable"
    raise AssertionError("no circuit after route approval")


async def _exchange(a, b, message, third=None):
    payload = b"private body".hex() * 512
    ack = b"reply".hex()
    await a.command("send", id=message, wire=payload)
    await b.expect("incoming", peer=a.peer, hub=a.hub, generation=1, wire=payload)
    if third:
        # Activate an unrelated direct listener while the receipt is pending.
        # These two controller frames must be processed in order.
        await b.command(
            "routes",
            routes=[
                dict(hub=a.hub, peer=a.peer, generation=1, onion=a.host + ":4278"),
                dict(
                    hub="c" * 32, peer=third, generation=1, onion=_host("c") + ":4278"
                ),
            ],
        )
    await b.command("reply", stream=b.stream, wire=ack)
    await a.expect(
        "result", id=message, peer=b.peer, generation=1, result="reply", wire=ack
    )


async def _check(binary, home, allowed):
    attempts = []

    def deny_proxy(_reader, writer):
        attempts.append(True)
        writer.close()

    server = await asyncio.start_server(deny_proxy, "127.0.0.1", 0)
    proxy = f"127.0.0.1:{server.sockets[0].getsockname()[1]}"
    async with server, AsyncExitStack() as stack:
        pins = {name: await _init(binary, home / name) for name in "abcr"}
        service = home / "r"
        before = {p.name: sha256(p.read_bytes()).digest() for p in service.iterdir()}
        relay = await stack.enter_async_context(_start(binary, "relay", service))
        peers = [pins["a"], pins["b" if allowed else "c"]]
        setup = dict(listen="127.0.0.1:0", peers=peers)
        relay.stdin.write(json.dumps(setup).encode() + b"\n")
        await relay.stdin.drain()
        status = await relay.stdout.readline()
        assert status.startswith(b"ready 127.0.0.1:")
        addr = status.decode().strip().split()[1]
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            direct = probe.getsockname()
            listen = f"{direct[0]}:{direct[1]}"
            b = await _hub(stack, binary, home, proxy, "b", "a", pins, addr, listen)
            a = await _hub(stack, binary, home, proxy, "a", "b", pins, addr)
        await b.pair(a, 1)
        await a.pair(b, 1)
        if allowed:
            message = await _open_after_reservation(a, b)
            count = len(attempts)
            await _exchange(a, b, message, pins["c"])
            _, listener = await asyncio.open_connection(*direct)
            listener.close()
            await listener.wait_closed()
            reverse = "6" * 32
            await b.begin(a, 1, reverse)
            await _exchange(b, a, reverse)
            assert len(attempts) == count
            # A new route generation invalidates the private opt-in.
            generation = 2
            await a.pair(b, generation)
        else:
            # Both hubs approve each other. The relay admits only a and c.
            generation = 1
            count = 0
        denied = "7" * 32
        await a.command("open", hub=b.hub, generation=generation, id=denied)
        await a.expect("result", id=denied, generation=generation, result="unavailable")
        assert len(attempts) > count
    assert before == {
        p.name: sha256(p.read_bytes()).digest() for p in service.iterdir()
    }


async def _run(binary):
    for allowed in (True, False):
        with tempfile.TemporaryDirectory() as temp:
            await _check(binary, Path(temp).resolve(), allowed)


def main():
    """Run only against the explicitly staged mairc-net binary."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    asyncio.run(asyncio.wait_for(_run(args.binary.resolve(strict=True)), 60))
    print("mairc-net relay passed")


if __name__ == "__main__":
    main()
