"""Exercise two isolated mairc-net processes over a loopback-only SOCKS stand-in."""

import argparse
import asyncio
import json
import tempfile
from contextlib import AsyncExitStack, asynccontextmanager
from pathlib import Path
from subprocess import PIPE


def _host(letter):
    return letter * 54 + "ad.onion"


async def _copy(reader, writer):
    try:
        while block := await reader.read(16384):
            writer.write(block)
            await writer.drain()
    except ConnectionError:
        pass
    finally:
        writer.close()


class _Proxy:
    def __init__(self):
        self.targets = {}
        self.seen = []

    async def _connect(self, host):
        return await asyncio.open_connection("127.0.0.1", self.targets[host])

    async def forward(self, reader, writer):
        """Decode only a hostname CONNECT and map it to an explicit loopback port."""
        try:
            assert await reader.readexactly(3) == bytes([5, 1, 0])
            writer.write(bytes([5, 0]))
            await writer.drain()
            assert await reader.readexactly(5) == bytes([5, 1, 0, 3, 62])
            host = (await reader.readexactly(62)).decode("ascii")
            assert int.from_bytes(await reader.readexactly(2), "big") == 4278
            self.seen.append(host)
            try:
                upstream, target = await self._connect(host)
            except ConnectionRefusedError:
                # The supervised receiver can still be restarting during CONNECT.
                writer.write(bytes([5, 5, 0, 1, 127, 0, 0, 1, 0, 0]))
                await writer.drain()
                return
            writer.write(bytes([5, 0, 0, 1, 127, 0, 0, 1, 0, 0]))
            await writer.drain()
            await asyncio.gather(_copy(reader, target), _copy(upstream, writer))
        finally:
            writer.close()


class _Node:
    def __init__(self, proc, ready, name):
        self.proc = proc
        self.peer = ready["peer"]
        self.hub = name * 32
        self.host = _host(name)
        self.port = int(ready["listen"].split(":")[1])
        self.stream = 0

    async def command(self, op, **fields):
        """Submit one role-bound controller frame."""
        self.proc.stdin.write(json.dumps(dict(op=op, **fields)).encode() + b"\n")
        await self.proc.stdin.drain()

    async def expect(self, op, **fields):
        """Check correlation without printing application data or credentials."""
        event = json.loads(await self.proc.stdout.readline())
        assert event["op"] == op
        assert all(event[k] == v for k, v in fields.items())
        if op in {"opened", "incoming"}:
            assert event["version"] == "/mairc/federation/dm/1"
        if op == "incoming":
            assert type(event["started_ms"]) is int and event["started_ms"] >= 0
            assert "age_ms" not in event
            assert event["stream"] > self.stream
            self.stream = event["stream"]

    async def pair(self, other, generation, host=None, peer=None):
        """Replace the single approved route."""
        route = dict(
            hub=other.hub,
            peer=peer or other.peer,
            generation=generation,
            onion=(host or other.host) + ":4278",
        )
        await self.command("routes", routes=[route])

    async def begin(self, other, generation, message):
        """Wait until Noise, pin checking and protocol agreement have succeeded."""
        await self.command("open", hub=other.hub, generation=generation, id=message)
        await self.expect(
            "opened", id=message, peer=other.peer, hub=other.hub, generation=generation
        )


async def _init(binary, profile):
    child = await asyncio.create_subprocess_exec(
        binary, "init", profile, stdout=PIPE, stderr=PIPE
    )
    out, err = await child.communicate()
    assert child.returncode == 0 and not err
    return out.decode().strip()


@asynccontextmanager
async def _node(binary, home, proxy, name):
    profile = home / name
    pin = await _init(binary, profile)
    child = await asyncio.create_subprocess_exec(
        binary,
        "hub",
        profile,
        "127.0.0.1:0",
        proxy,
        stdin=PIPE,
        stdout=PIPE,
        stderr=PIPE,
    )
    try:
        ready = json.loads(await child.stdout.readline())
        assert ready["op"] == "ready" and ready["peer"] == pin
        assert ready["listen"].startswith("127.0.0.1:")
        yield _Node(child, ready, name)
        child.stdin.close()
        assert await asyncio.wait_for(child.wait(), 5) == 0
        assert not await child.stderr.read()
    finally:
        if child.returncode is None:
            child.kill()
            await child.wait()


async def _reject(binary, profile, proxy, frame):
    child = await asyncio.create_subprocess_exec(
        binary,
        "hub",
        profile,
        "127.0.0.1:0",
        proxy,
        stdin=PIPE,
        stdout=PIPE,
        stderr=PIPE,
    )
    try:
        assert json.loads(await child.stdout.readline())["op"] == "ready"
        out, err = await child.communicate(frame)
        assert child.returncode != 0 and not out
        assert err.strip() == b"mairc-net: invalid controller frame"
    finally:
        if child.returncode is None:
            child.kill()
            await child.wait()


async def _run(binary, home):
    proxy = _Proxy()
    server = await asyncio.start_server(proxy.forward, "127.0.0.1", 0)
    address = f"127.0.0.1:{server.sockets[0].getsockname()[1]}"
    async with server, AsyncExitStack() as stack:
        a = await stack.enter_async_context(_node(binary, home, address, "a"))
        b = await stack.enter_async_context(_node(binary, home, address, "b"))
        proxy.targets.update({a.host: a.port, b.host: b.port})
        await a.pair(b, 1)
        await b.pair(a, 1)
        one, two = "1" * 32, "2" * 32
        await asyncio.gather(a.begin(b, 1, one), b.begin(a, 1, two))
        left, right, ack = b"x".hex() * 8192, b"other".hex(), b"ok".hex()
        await a.command("send", id=one, wire=left)
        await b.command("send", id=two, wire=right)
        await a.expect("incoming", peer=b.peer, hub=b.hub, generation=1, wire=right)
        await b.expect("incoming", peer=a.peer, hub=a.hub, generation=1, wire=left)
        for node in (a, b):
            await node.command("reply", stream=node.stream, wire=ack)
        for node, remote, message in ((a, b, one), (b, a, two)):
            await node.expect(
                "result",
                id=message,
                peer=remote.peer,
                generation=1,
                hub=remote.hub,
                result="reply",
                wire=ack,
            )
        assert sorted(proxy.seen) == [a.host, b.host]

        third = await _init(binary, home / "third")
        for frame in (
            b'{"op":"incoming","peer":"spoof"}\n',
            b'{"op":"routes","routes":[],"peer":"spoof"}\n',
            b'{"op":"routes"',
            b" " * 24576,
        ):
            await _reject(binary, home / "third", address, frame)

        await a.pair(b, 2, peer=third)
        await a.command("open", id=one, hub=b.hub, generation=2)
        await a.expect("result", id=one, peer=third, result="unavailable")

        moved = _host("c")
        proxy.targets[moved] = b.port
        await a.pair(b, 3, host=moved)
        await a.begin(b, 3, one)
        assert proxy.seen[-1] == moved
        await a.command("send", id=one, wire=right)
        await b.expect("incoming", wire=right, peer=a.peer)
        await b.command("routes", routes=[])
        await b.command("reply", stream=b.stream, wire=ack)
        await a.expect("result", id=one, generation=3, result="unavailable")

        await b.pair(a, 2)
        await a.begin(b, 3, one)
        await a.command("send", id=one, wire=right)
        await b.expect("incoming", wire=right, generation=2)
        await b.command("reply", stream=b.stream, wire=ack)
        await a.expect("result", id=one, generation=3, result="reply", wire=ack)

        # Occupy every per-pair slot before attempting a fifth opening.
        held = [str(n) * 32 for n in range(3, 7)]
        for message in held:
            await a.begin(b, 3, message)
        before = len(proxy.seen)
        await a.command("open", hub=b.hub, generation=3, id=two)
        await a.expect("result", id=two, result="unavailable")
        assert len(proxy.seen) == before
        for message in held:
            await a.command("cancel", id=message)


def main():
    """Run the offline two-process service test with an explicit staged binary."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        asyncio.run(
            asyncio.wait_for(
                _run(args.binary.resolve(strict=True), Path(tmp).resolve()), 45
            )
        )
    print("mairc-net service passed")


if __name__ == "__main__":
    main()
