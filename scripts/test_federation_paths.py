#!/usr/bin/env python3
"""Exercise optional routes with staged daemons, MCP seats and loopback SOCKS."""

import argparse
import asyncio
import json
import os
import re
import socket
import sqlite3
import sys
import tempfile
import time
from contextlib import closing
from pathlib import Path
from subprocess import PIPE

from parity import check_binary, child_env, quiet_port
from test_federation_end_to_end import VECTOR, Hub, _host, _init, _Proxy, wait_for


async def _operator(net, hub, command, value=None, *, invalid=False):
    child = await asyncio.create_subprocess_exec(
        net,
        command,
        hub.profile,
        env=child_env(hub.world.home, hub.world.work),
        stdin=PIPE,
        stdout=PIPE,
        stderr=PIPE,
    )
    try:
        data = None if value is None else json.dumps(value).encode() + b"\n"
        out, error = await asyncio.wait_for(child.communicate(data), 10)
        if invalid:
            assert child.returncode != 0 and not out
            assert error == b"mairc-net: invalid direct offer\n"
        else:
            assert child.returncode == 0 and not error, command
        return out.decode().strip()
    finally:
        if child.returncode is None:
            child.kill()
            await child.wait()


async def _paths(net, hub, **paths):
    config = {"version": 1, **paths}
    assert not await _operator(net, hub, "paths", config)
    hub.paths = hub.profile / "paths.json"
    assert hub.paths.stat().st_mode & 0o777 == 0o600
    assert json.loads(hub.paths.read_bytes()) == config


def _drop_receipt(root, net):
    # Break the receiving stream *after* commit. The supervised receiver will
    # restart. Its second connection must replay the same durable receipt.
    wrapper = root / "lose-first-receipt"
    marker = root / "committed"
    wrapper.write_text(
        """#!/usr/bin/python3
import json, pathlib, subprocess, sys
marker = pathlib.Path(%r)
child = subprocess.Popen([%r, *sys.argv[1:]], stdin=subprocess.PIPE)
try:
    for line in sys.stdin.buffer:
        if json.loads(line).get("op") == "reply" and not marker.exists():
            marker.touch(mode=0o600)
            break
        child.stdin.write(line)
        child.stdin.flush()
finally:
    child.stdin.close()
    child.wait()
"""
        % (str(marker), str(net))
    )
    wrapper.chmod(0o700)
    return str(wrapper), marker


async def _listening(port):
    try:
        _, writer = await asyncio.open_connection("127.0.0.1", port)
    except ConnectionRefusedError:
        return False
    writer.close()
    await writer.wait_closed()
    return True


def _check_receipt(origin, receiver, identifier, attempts):
    # Check the durable state at both ends using the original MCP ID. An
    # accepted status alone would not prove the retried DM kept its identity.
    source = (origin.world.home / "mairc.db").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(source, uri=True)) as db:
        rows = db.execute(
            "SELECT destination, attempts, state FROM federation_outbox WHERE id = ?",
            (identifier,),
        ).fetchall()
        assert rows == [(receiver.hub["hub_id"], attempts, "accepted")]
    destination = (receiver.world.home / "mairc.db").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(destination, uri=True)) as db:
        rows = db.execute(
            "SELECT outcome, message_id IS NOT NULL FROM federation_inbox_receipt "
            "WHERE origin_hub_id = ? AND wire_id = ?",
            (origin.hub["hub_id"], identifier),
        ).fetchall()
        assert rows == [("accepted", 1)]


async def _delivery(sender, receiver, origin, body, target="Bob@cat", *, attempts=1):
    start = time.monotonic()
    send = await asyncio.to_thread(sender.ok, "irc_send", {"to": target, "text": body})
    assert re.fullmatch(r"queued [0-9a-f]{32}", send), send
    identifier = send.removeprefix(VECTOR["queue_prefix"])
    expected = VECTOR["accepted"] if receiver else "rejected"
    await wait_for(
        lambda: asyncio.to_thread(sender.ok, "irc_dm_status", {"id": identifier}),
        lambda outcome: outcome == expected,
        expected,
    )
    elapsed = round((time.monotonic() - start) * 1000, 1)
    if receiver:
        _check_receipt(origin, receiver, identifier, attempts)
        line = VECTOR["remote_line"].format(
            sender="Alice", hub=origin.hub["handle"], body=body
        )
        assert (await receiver.hook("bob")).count(line) == 1
        assert not await receiver.hook("bob")
    print(f"{body} {expected} in {elapsed} ms")


async def _approve(local, remote, alias, recipient):
    approved = await local.admin(
        "approve",
        hub_id=remote.hub["hub_id"],
        alias=alias,
        handle=remote.hub["handle"],
        peer_id=remote.peer,
        onion=_host(remote.name) + ":4278",
        auth_public_key="A" * 52,
        recipients=[recipient],
    )
    return {**approved, "peer_id": remote.peer}


async def _wrong_pin(net, root, port, sender, receiver, alice):
    # An unrelated private test profile occupies the offered address. The
    # dialer must drop it before Yamux, then reach the real receiver via SOCKS.
    profile = root / "different-peer"
    assert await _init(net, profile) not in {sender.peer, receiver.peer}
    address = f"127.0.0.1:{port}"
    child = await asyncio.create_subprocess_exec(
        net,
        "listen",
        profile,
        sender.peer,
        address,
        stdin=asyncio.subprocess.DEVNULL,
        stdout=PIPE,
        stderr=PIPE,
        env=child_env(sender.world.home, sender.world.work),
    )
    try:
        ready = await asyncio.wait_for(child.stdout.readline(), 5)
        assert ready == f"ready {address}\n".encode()
        await _delivery(alice, receiver, sender, "wrong direct Noise pin")
        out, err = await asyncio.wait_for(child.communicate(), 5)
        assert child.returncode == 1 and not out
        assert err == b"mairc-net: yamux negotiation failed\n"
    finally:
        if child.returncode is None:
            child.kill()
            await child.wait()


class _RestartProxy(_Proxy):
    """Account for refused connections separately from successful fallbacks."""

    def __init__(self):
        super().__init__()
        self.marker = None
        self.outcomes = []

    async def _connect(self, host):
        if self.marker is None:
            return await super()._connect(host)
        after_commit = self.marker.is_file()
        try:
            # Always exercise the race seen on macOS. More refusals can happen
            # naturally while the real receiver is starting its replacement.
            if not self.outcomes:
                raise ConnectionRefusedError
            connection = await super()._connect(host)
        except ConnectionRefusedError:
            self.outcomes.append((host, after_commit, False))
            raise
        self.outcomes.append((host, after_commit, True))
        return connection


async def _lost_receipt(alice, b, a, body, proxy, marker, host):
    assert not proxy.seen and not marker.exists()
    proxy.marker = marker
    proxy.outcomes.clear()
    await _delivery(alice, b, a, body, attempts=2)
    proxy.marker = None
    # A failed CONNECT never opens a DM stream or spends a send attempt.
    refused = len(proxy.seen) - 1
    assert marker.is_file() and refused >= 1
    assert proxy.seen == [host] * (refused + 1)
    assert proxy.outcomes == [(host, True, False)] * refused + [(host, True, True)]
    proxy.seen.clear()


async def _direct(root, net, a, b, ab, ba, proxy, port):
    offer = json.loads(
        await _operator(
            net,
            b,
            "direct-offer",
            dict(
                hub_id=b.hub["hub_id"],
                recipient_peer=a.peer,
                address=f"127.0.0.1:{port}",
                lifetime_secs=600,
            ),
        )
    )
    await _paths(net, a, direct={"peers": [dict(pair=ab, accept=False, offer=offer)]})
    before = a.paths.read_bytes()
    changed = {**offer, "consent": {**offer["consent"], "address": "127.0.0.1:1"}}
    await _operator(
        net,
        a,
        "paths",
        dict(version=1, direct={"peers": [dict(pair=ab, accept=False, offer=changed)]}),
        invalid=True,
    )
    assert a.paths.read_bytes() == before
    await _paths(
        net,
        b,
        direct={"listen": f"127.0.0.1:{port}", "peers": [dict(pair=ba, accept=True)]},
    )

    # A private file on disk alone must never start a listener.
    b.paths = None
    await asyncio.gather(a.start(), b.start())
    alice = await a.agent("alice", "Alice")
    await b.agent("bob", "Bob")
    await _delivery(alice, b, a, "no listener opt-in")
    assert proxy.seen == [_host("b")] and not await _listening(port)
    proxy.seen.clear()
    await _wrong_pin(net, root, port, a, b, alice)
    assert proxy.seen == [_host("b")]
    proxy.seen.clear()
    await b.stop()
    b.paths = b.profile / "paths.json"
    await b.start()
    await wait_for(lambda: _listening(port), bool, "direct listener")
    await b.agent("bob", "Bob")
    await _delivery(alice, b, a, "first direct")
    await _delivery(alice, None, a, "recipient denied", "Carol@cat")
    assert not proxy.seen

    await b.stop()
    b.net, marker = _drop_receipt(root, net)
    await b.start()
    await wait_for(lambda: _listening(port), bool, "restarted direct listener")
    await b.agent("bob", "Bob")
    await _lost_receipt(alice, b, a, "lost direct receipt", proxy, marker, _host("b"))
    b.net = net

    # Keep the listener, discard any sender cooldown, then change just the
    # local pairing generation. A stale file must not authorize a new pair.
    await a.stop()
    await a.start()
    alice = await a.agent("alice", "Alice")
    await wait_for(lambda: _listening(port), bool, "recovered direct listener")
    await _delivery(alice, b, a, "recovered direct")
    assert not proxy.seen
    proxy.targets[_host("c")] = b.listen
    moved = await a.admin("move", hub_id=b.hub["hub_id"], onion=_host("c") + ":4278")
    assert moved["generation"] > ab["generation"]
    ab["generation"] = moved["generation"]
    await _delivery(alice, b, a, "stale direct approval")
    assert proxy.seen == [_host("c")]
    proxy.seen.clear()
    await asyncio.gather(a.stop(), b.stop())


async def _quic(net, a, b, ab, ba, proxy):
    ids = await asyncio.gather(*(_operator(net, h, "iroh-init") for h in (a, b)))
    with (
        socket.socket(type=socket.SOCK_DGRAM) as left,
        socket.socket(type=socket.SOCK_DGRAM) as right,
    ):
        for udp in (left, right):
            udp.bind(("127.0.0.1", 0))
        addrs = [f"127.0.0.1:{udp.getsockname()[1]}" for udp in (left, right)]
    for i, (hub, pair) in enumerate(((a, ab), (b, ba))):
        await _paths(
            net,
            hub,
            iroh=dict(
                endpoint_id=ids[i],
                allow_direct=True,
                bind=addrs[i],
                peers=[dict(pair=pair, endpoint_id=ids[1 - i], direct=addrs[1 - i])],
            ),
        )
    b.net, marker = _drop_receipt(b.operator, net)
    # Forward the first reply normally, then interrupt the next on the same
    # live endpoint. The listener and pin are already known to work.
    marker.touch(mode=0o600)
    await b.start()
    await b.agent("bob", "Bob")
    await a.start()
    alice = await a.agent("alice", "Alice")
    await _delivery(alice, b, a, "pinned QUIC")
    assert not proxy.seen
    marker.unlink()
    await _lost_receipt(alice, b, a, "lost QUIC receipt", proxy, marker, _host("c"))
    b.net = net
    await a.stop()
    await _paths(net, a)
    await a.start()
    alice = await a.agent("alice", "Alice")
    await _delivery(alice, b, a, "withdrawn QUIC")
    assert proxy.seen == [_host("c")]
    await a.admin("revoke", hub_id=b.hub["hub_id"])
    text, failed = await asyncio.to_thread(
        alice.call, "irc_send", {"to": "Bob@cat", "text": "revoked"}
    )
    assert failed and text == "unknown hub"


async def scenario(root, mairc, maircd, net):
    """Check the active pair intersection and a lost receipt across route changes."""
    proxy = _RestartProxy()
    server = await asyncio.start_server(proxy.forward, "127.0.0.1", 0)
    address = f"127.0.0.1:{server.sockets[0].getsockname()[1]}"
    ports = set()
    while len(ports) < 3:
        ports.add(quiet_port())
    hubs = [Hub(root, name, mairc, maircd, net, address, ports.pop()) for name in "ab"]
    a, b = hubs
    try:
        async with server:
            for h, display in zip(hubs, ("FrogHub", "CatHub"), strict=True):
                h.peer = await _init(net, h.profile)
                proxy.targets[_host(h.name)] = h.listen
                await h.start()
                h.hub = await h.admin("initialize", display=display)
            ab = await _approve(a, b, "cat", "Alice")
            ba = await _approve(b, a, "frog", "Bob")
            await asyncio.gather(a.stop(), b.stop())
            await _direct(root, net, a, b, ab, ba, proxy, ports.pop())
            await _quic(net, a, b, ab, ba, proxy)
    finally:
        await asyncio.gather(a.stop(), b.stop())


def main():
    """Require staged binaries and contain every profile inside one temporary root."""
    parser = argparse.ArgumentParser(description=__doc__)
    for option in ("mairc", "maircd", "mairc-net"):
        parser.add_argument("--" + option, required=True)
    args = parser.parse_args()
    if os.name != "posix":
        raise SystemExit("requires a Unix administrative socket")
    binaries = [
        check_binary(value, "--" + name.replace("_", "-"))
        for name, value in vars(args).items()
    ]
    base = "/private/tmp" if sys.platform == "darwin" else None
    with tempfile.TemporaryDirectory(prefix="mairc-paths-", dir=base) as temp:
        root = Path(temp).resolve()
        previous = tempfile.tempdir
        tempfile.tempdir = str(root)
        try:
            asyncio.run(asyncio.wait_for(scenario(root, *binaries), 150))
        finally:
            tempfile.tempdir = previous
    print("optional path process checks passed")


if __name__ == "__main__":
    main()
