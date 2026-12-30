#!/usr/bin/env python3
"""Smoke-test a staged Windows bundle with private operator pipes and two local hubs."""

import argparse
import asyncio
from contextlib import AsyncExitStack, ExitStack, asynccontextmanager
import http.client
import json
from pathlib import Path
import re
import signal
import socket
import subprocess
import sys
import tempfile

if __package__:
    from .federation.test_net_service import _Proxy, _host
    from .test_windows_spoke import PEER, _Spoke, _check, _frame
else:
    from federation.test_net_service import _Proxy, _host
    from test_windows_spoke import PEER, _Spoke, _check, _frame


def _reserve(stack):
    endpoint = stack.enter_context(socket.socket())
    endpoint.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
    endpoint.bind(("127.0.0.1", 0))
    return endpoint


class _Hub:
    """Own one daemon with separate chat, networking and operator profiles."""

    def __init__(self, binary, root, label):
        self.label = label
        self.alias = "hub-" + label
        net = binary.with_name("mairc-net.exe")
        self.daemon = binary.with_name("maircd.exe")
        self.local = _Spoke(root / label, binary, net)
        self.operator = _Spoke(root / f"op-{label}", binary, net)
        self.local.root.mkdir()
        self.operator.root.mkdir()
        self.socket = self.operator.home / "admin.sock"
        self.credential = self.operator.home / "credential"
        self.profile = self.local.home / "network"
        self.port = None
        self.process = None
        self.peer = None
        self.identity = None

    async def prepare(self, port):
        """Create protected files through the bundle's private store without registering a service."""
        self.port = port
        peer, _ = await self.local.command(self.local.net, "init", self.profile)
        self.peer = peer.decode("ascii").strip()
        _check(PEER.fullmatch(self.peer), "network profile did not yield a peer ID")

        # A newly created Windows directory does not confer its own protected
        # DACL on every child. Move protected synthetic files on the same NTFS
        # volume, then truncate in place, retaining their original descriptors.
        await self.operator.mairc("join", "--label", "operator-fixture")
        for path, contents in [
            (self.credential, b"disposable-fixture-" + self.label.encode("ascii") * 32),
            (self.local.home / "config.json", _frame({"listen": f"127.0.0.1:{port}"})),
        ]:
            await self.operator.mairc("config", "set", "spoke_buffer_ms", "1000")
            (self.operator.home / "config.json").rename(path)
            path.write_bytes(contents)

    @asynccontextmanager
    async def running(self, http, transport, proxy):
        """Run and reap the owned daemon, which supervises its own private network child."""
        listen = f"127.0.0.1:{transport.getsockname()[1]}"
        http.close()
        transport.close()
        self.process = process = await asyncio.create_subprocess_exec(
            self.daemon, "--admin-socket", str(self.socket), "--admin-credential-file", str(self.credential),
            "--net-executable", str(self.local.net), "--net-profile", str(self.profile),
            "--net-listen", listen, "--net-socks", proxy,
            cwd=self.local.root, env=self.local.env, creationflags=subprocess.CREATE_NEW_PROCESS_GROUP,
            stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.DEVNULL, stderr=asyncio.subprocess.DEVNULL,
        )
        try:
            async with asyncio.timeout(20):
                pid = self.local.home / "daemon.pid"
                while True:
                    _check(process.returncode is None, "Windows federation daemon exited at startup")
                    try:
                        raw = await asyncio.to_thread(pid.read_text, encoding="ascii")
                    except FileNotFoundError:
                        continue
                    if raw.strip() == str(process.pid):
                        break
                status = await self.admin("status")
                _check(status.get("state") == "disabled", "new Windows hub was already initialized")
            yield
        finally:
            if process.returncode is None:
                try:
                    process.send_signal(signal.CTRL_BREAK_EVENT)
                    await asyncio.wait_for(process.wait(), 5)
                except (OSError, TimeoutError):
                    if process.returncode is None:
                        process.kill()
                    await asyncio.wait_for(process.wait(), 5)

    async def admin(self, op, **fields):
        """Submit a single operation over the verified per-user operator pipe."""
        result, err = await self.local.mairc(
            "federation", "--socket", self.socket, "--credential-file", self.credential,
            data=_frame({"op": op, **fields}),
        )
        _check(not err and b"disposable-fixture-" not in result, "unexpected operator output")
        value = json.loads(result)
        _check(isinstance(value, dict) and "error" not in value, "operator refused a fixture request")
        return value

    async def initialize(self, other):
        """Reject the other fixture's private credential and establish a stable local identity."""
        out, err = await self.local.mairc(
            "federation", "--socket", self.socket, "--credential-file", other.credential,
            data=_frame({"op": "status"}), code=1,
        )
        _check(not out and b"disposable-fixture-" not in err, "incorrect operator credential accepted")
        self.identity = await self.admin("initialize", display="Fixture" + self.label)
        repeated = await self.admin("initialize", display="Fixture" + self.label)
        _check(self.identity == repeated and (await self.admin("status")).get("hub") == repeated,
               "operator identity did not survive a retry")

    async def pair(self, other):
        """Authorize only the other fixture's pinned peer and two synthetic recipients."""
        result = await self.admin(
            "approve", hub_id=other.identity["hub_id"], alias=other.alias, handle=other.identity["handle"],
            peer_id=other.peer, onion=_host(other.label) + ":4278", auth_public_key="A" * 52,
            recipients=["Alice", "Bob"],
        )
        _check(result.get("hub_id") == other.identity["hub_id"], "wrong peer was approved")
        pairs = (await self.admin("status"))["pairs"]
        _check(len(pairs) == 1 and pairs[0]["state"] == "active", "pair was not activated")

    def _call(self, name, args):
        _check(self.process.returncode is None, "fixture daemon stopped")
        token = (self.local.home / "token").read_text(encoding="ascii").strip()
        version = "2026-07-28"
        meta = {"io.modelcontextprotocol/protocolVersion": version,
                "io.modelcontextprotocol/clientCapabilities": {}}
        body = _frame({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                       "params": {"name": name, "arguments": args, "_meta": meta}})
        headers = {"Authorization": "Bearer " + token, "Content-Type": "application/json",
                   "Mcp-Method": "tools/call", "Mcp-Name": name, "Mcp-Protocol-Version": version,
                   "X-Mairc-Seat": "@fixture/desk-" + self.label}
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
        try:
            conn.request("POST", "/mcp", body, headers)
            response = conn.getresponse()
            _check(response.status == 200, "fixture MCP transport failed")
            result = json.load(response)["result"]
            _check(not result.get("isError"), "fixture MCP request failed")
            return result["content"][0]["text"]
        finally:
            conn.close()

    async def tool(self, tool_name, **args):
        """Call a stateless tool on the owned loopback listener."""
        return await asyncio.to_thread(self._call, tool_name, args)


async def _send(source, sender, target, receiver):
    queued = await source.tool("irc_send", to=f"{receiver}@{target.alias}", text="fixture delivery")
    _check(re.fullmatch(r"queued [0-9a-f]{32}", queued), "paired send produced no queue ID")
    async with asyncio.timeout(35):
        while True:
            outcome = await source.tool("irc_dm_status", id=queued[7:])
            if outcome == "accepted":
                break
            _check(outcome == "queued", "fixture delivery ended without acceptance")
    expected = f"pm {sender} [hub {source.identity['handle']}]: fixture delivery"
    _check(await target.tool("irc_read") == expected, "remote PM lost its origin or was duplicated")
    _check(await target.tool("irc_read") == "nothing new", "remote PM was delivered twice")


async def _exercise(binary, root):
    proxy = _Proxy()
    server = await asyncio.start_server(proxy.forward, "127.0.0.1", 0)
    async with server, AsyncExitStack() as owned:
        address = f"127.0.0.1:{server.sockets[0].getsockname()[1]}"
        a, b = (_Hub(binary, root, label) for label in ("a", "b"))
        with ExitStack() as ports:
            for node in (a, b):
                http, transport = _reserve(ports), _reserve(ports)
                proxy.targets[_host(node.label)] = transport.getsockname()[1]
                await node.prepare(http.getsockname()[1])
                await owned.enter_async_context(node.running(http, transport, address))
        await a.initialize(b)
        await b.initialize(a)
        _check(a.peer != b.peer and a.identity["hub_id"] != b.identity["hub_id"], "hub identities collided")
        await a.pair(b)
        await b.pair(a)
        for hub, name in [(a, "Alice"), (b, "Bob")]:
            _check(await hub.tool("irc_name", name=name) == f"you are {name}", "seat claim failed")
        await _send(a, "Alice", b, "Bob")
        await _send(b, "Bob", a, "Alice")
        _check(set(proxy.seen) == set(proxy.targets), "both pinned loopback routes must be used")
        await a.admin("revoke", hub_id=b.identity["hub_id"])
        _check((await a.admin("status"))["pairs"][0]["state"] == "revoked", "pair revocation failed")


def verify(binary):
    """Run only the supplied Windows archive siblings in isolated local profiles."""
    _check(sys.platform == "win32", "native Windows is required")
    binary = Path(binary).resolve(strict=True)
    _check(binary.name.lower() == "mairc.exe", "expected the staged mairc.exe")
    for sibling in ("maircd.exe", "mairc-net.exe"):
        path = binary.with_name(sibling)
        _check(path.is_file() and path.resolve().parent == binary.parent, "missing sibling executable")
    with tempfile.TemporaryDirectory(prefix="mf-") as directory:
        asyncio.run(_exercise(binary, Path(directory).resolve()))


def main():
    """Exercise the native operator and paired-hub path in a staged bundle."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    verify(parser.parse_args().binary)
    print("Windows operator and paired hub smoke checks passed")


if __name__ == "__main__":
    main()
