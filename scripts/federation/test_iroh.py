"""Check a staged mairc-net pair over loopback QUIC and a SOCKS stand-in."""

import argparse
import asyncio
import json
import socket
import sys
import tempfile
import time
from contextlib import AsyncExitStack, asynccontextmanager
from pathlib import Path
from subprocess import PIPE

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_net_service import _init, _Node, _Proxy


async def _operator(binary, command, profile, data=None):
    child = await asyncio.create_subprocess_exec(
        binary, command, profile, stdin=PIPE, stdout=PIPE, stderr=PIPE
    )
    try:
        stdout, stderr = await child.communicate(data)
        assert child.returncode == 0 and not stderr, command
        return stdout.decode().strip()
    finally:
        if child.returncode is None:
            child.kill()
            await child.wait()


def _ports():
    with (
        socket.socket(type=socket.SOCK_DGRAM) as left,
        socket.socket(type=socket.SOCK_DGRAM) as right,
    ):
        for sock in (left, right):
            sock.bind(("127.0.0.1", 0))
        return [f"127.0.0.1:{sock.getsockname()[1]}" for sock in (left, right)]


@asynccontextmanager
async def _hub(binary, profile, proxy, pin, config):
    await _operator(
        binary,
        "paths",
        profile,
        json.dumps({"version": 1, "iroh": config}).encode() + b"\n",
    )
    child = await asyncio.create_subprocess_exec(
        binary,
        "hub",
        profile,
        "127.0.0.1:0",
        proxy,
        "--paths",
        profile / "paths.json",
        stdin=PIPE,
        stdout=PIPE,
        stderr=PIPE,
    )
    try:
        ready = json.loads(await child.stdout.readline())
        assert ready["op"] == "ready" and ready["peer"] == pin
        assert ready["listen"].startswith("127.0.0.1:")
        yield _Node(child, ready, profile.name)
        child.stdin.close()
        assert await asyncio.wait_for(child.wait(), 5) == 0
        assert not await child.stderr.read()
    finally:
        if child.returncode is None:
            child.kill()
            await child.wait()


async def _exchange(sender, receiver, generation, number):
    message = f"{number:032x}"
    request, reply = "a5" * 8192, "5a" * 8192
    start = time.monotonic()
    await sender.begin(receiver, generation, message)
    await sender.command("send", id=message, wire=request)
    await receiver.expect(
        "incoming", hub=sender.hub, peer=sender.peer, generation=1, wire=request
    )
    await receiver.command("reply", stream=receiver.stream, wire=reply)
    await sender.expect(
        "result",
        id=message,
        hub=receiver.hub,
        peer=receiver.peer,
        generation=generation,
        result="reply",
        wire=reply,
    )
    return round((time.monotonic() - start) * 1000)


async def _run(binary, home):
    pins, ids = {}, {}
    for name in "abc":
        profile = home / name
        pins[name] = await _init(binary, profile)
        ids[name] = await _operator(binary, "iroh-init", profile)
        assert len(ids[name]) == 64
        assert ids[name] == await _operator(binary, "iroh-init", profile)
    assert len(set(ids.values())) == 3
    ports = dict(zip("ab", _ports(), strict=True))

    def config(local, remote, expected):
        pair = {"hub_id": remote * 32, "peer_id": pins[remote], "generation": 1}
        return {
            "endpoint_id": ids[local],
            "allow_direct": True,
            "bind": ports[local],
            "relay": None,
            "peers": [
                {"pair": pair, "endpoint_id": ids[expected], "direct": ports[remote]}
            ],
        }

    proxy = _Proxy()
    server = await asyncio.start_server(proxy.forward, "127.0.0.1", 0)
    address = f"127.0.0.1:{server.sockets[0].getsockname()[1]}"
    async with server:
        for expected in ("b", "c"):
            async with AsyncExitStack() as stack:
                a = await stack.enter_async_context(
                    _hub(
                        binary,
                        home / "a",
                        address,
                        pins["a"],
                        config("a", "b", expected),
                    )
                )
                b = await stack.enter_async_context(
                    _hub(binary, home / "b", address, pins["b"], config("b", "a", "a"))
                )
                proxy.targets.update({a.host: a.port, b.host: b.port})
                proxy.seen.clear()
                await b.pair(a, 1)
                await a.pair(b, 1)
                if expected == "b":
                    forward = await _exchange(a, b, 1, 1)
                    reverse = await _exchange(b, a, 1, 2)
                    # Withdraw and immediately re-approve this exact route.
                    # A stale QUIC driver must not strand its UDP listener.
                    await a.command("routes", routes=[])
                    await a.pair(b, 1)
                    await _exchange(a, b, 1, 5)
                    assert not proxy.seen
                    await a.pair(b, 2)
                    await _exchange(a, b, 2, 3)
                else:
                    # Correct address and inner pin but a different outer key.
                    await _exchange(a, b, 1, 4)
                assert proxy.seen == [b.host]
    return forward, reverse


def main():
    """Run synthetic transfers with a staged binary and disposable profiles."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="mairc-iroh-") as tmp:
        forward, reverse = asyncio.run(
            asyncio.wait_for(
                _run(args.binary.resolve(strict=True), Path(tmp).resolve()), 60
            )
        )
    print(f"iroh loopback passed forward_ms={forward} reverse_ms={reverse} fallbacks=2")


if __name__ == "__main__":
    main()
