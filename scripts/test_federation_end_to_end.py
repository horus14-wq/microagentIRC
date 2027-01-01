#!/usr/bin/env python3
"""Run staged paired hubs through loopback SOCKS and Noise in disposable homes."""

import argparse
import asyncio
from contextlib import closing
import json
import os
import re
import shutil
import sqlite3
import sys
import tempfile
import time
from pathlib import Path

from parity import Bins, Run, check_binary, child_env, quiet_port

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts" / "federation"))
from test_net_service import _Proxy, _host, _init  # noqa: E402

VECTOR = json.loads((ROOT / "testdata/vectors/federation/end-to-end.json").read_text())


class Hub:
    """One daemon, network profile and local operator in a temporary profile."""

    def __init__(self, root, name, mairc, maircd, net, proxy, listen):
        """Prepare an independent local chat home and a separate operator directory."""
        self.world = Run(Bins(mairc, mairc, mairc, mairc), name, root / "logs")
        self.maircd = maircd
        self.net = net
        self.name = name
        self.operator = root / f"operator-{name}"
        self.operator.mkdir(mode=0o700)
        self.socket = self.operator / "a.sock"
        self.secret = "disposable-operator-credential-" + name * 32
        self.credential = self.operator / "credential"
        self.credential.write_text(self.secret)
        self.credential.chmod(0o600)
        self.profile = root / f"net-{name}"
        self.proxy = proxy
        self.listen = listen
        self.paths = None
        self.process = None
        self.clients = []
        self.hub = None
        self.peer = None

    async def start(self, *, database_credentials=None):
        """Start the opt-in daemon, then wait for its private administrative socket."""
        env = child_env(self.world.home, self.world.work)
        if database_credentials is not None:
            env["CREDENTIALS_DIRECTORY"] = str(database_credentials)
        self.process = await asyncio.create_subprocess_exec(
            self.maircd,
            "--admin-socket",
            str(self.socket),
            "--admin-credential-file",
            str(self.credential),
            "--net-executable",
            self.net,
            "--net-profile",
            str(self.profile),
            "--net-listen",
            f"127.0.0.1:{self.listen}",
            "--net-socks",
            self.proxy,
            *(["--net-paths", str(self.paths)] if self.paths else []),
            cwd=self.world.work,
            env=env,
            stdin=asyncio.subprocess.DEVNULL,
            stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.PIPE,
        )
        deadline = time.monotonic() + 15
        while not self.socket.exists() or not await asyncio.to_thread(
            self.world.healthy
        ):
            if self.process.returncode is not None or time.monotonic() > deadline:
                raise AssertionError(f"{self.name} daemon failed to start")
            await asyncio.to_thread(lambda: None)

    async def stop(self):
        """Close client shims and terminate the daemon and supervised network child."""
        for client in self.clients:
            await asyncio.to_thread(client.close)
        self.clients.clear()
        if self.process and self.process.returncode is None:
            self.process.terminate()
            try:
                await asyncio.wait_for(self.process.wait(), 5)
            except TimeoutError:
                self.process.kill()
                await self.process.wait()
        self.process = None

    async def admin(self, op, **fields):
        """Submit one operator command over the restricted Unix socket."""
        reader, writer = await asyncio.open_unix_connection(str(self.socket))
        try:
            writer.write(
                json.dumps({"credential": self.secret, "op": op, **fields}).encode()
                + b"\n"
            )
            await writer.drain()
            result = json.loads(await asyncio.wait_for(reader.readline(), 5))
            assert "error" not in result, f"{op} refused"
            return result
        finally:
            writer.close()
            await writer.wait_closed()

    async def agent(self, seat, name, rooms=""):
        """Create and name a legacy MCP session with a durable seat."""
        client = await asyncio.to_thread(self.world.stdio, seat)
        self.clients.append(client)
        await asyncio.to_thread(client.initialize)
        actual = await asyncio.to_thread(client.join, {"name": name})
        expected = f"you are {name}" + (f" in {rooms}" if rooms else "")
        assert actual == expected, (actual, expected)
        return client

    async def hook(self, seat):
        """Read one hook using the recipient's existing seat."""
        result = await asyncio.to_thread(
            self.world.proc,
            "hook",
            ["hook", "--client", "plain"],
            env_extra={"MAIRC_SEAT": seat},
        )
        return result["stdout"]


async def wait_for(call, predicate, what):
    """Poll bounded public operations while other process and proxy tasks run."""
    deadline = time.monotonic() + 50
    while time.monotonic() < deadline:
        value = await call()
        if predicate(value):
            return value
        await asyncio.to_thread(lambda: None)
    raise AssertionError(f"timed out waiting for {what}")


def drop_first_reply_wrapper(root, executable):
    """Create a pipe proxy that discards one committed reply without storing its contents."""
    marker = root / "dropped-reply"
    release = root / "allow-replies"
    wrapper = root / "drop-first-reply"
    wrapper.write_text(
        """#!/usr/bin/python3
import json, pathlib, subprocess, sys, threading
net = %r
marker = pathlib.Path(%r)
release = pathlib.Path(%r)
child = subprocess.Popen([net, *sys.argv[1:]], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
def forward():
    for line in child.stdout:
        try:
            event = json.loads(line)
        except ValueError:
            event = {}
        if event.get('op') == 'result' and event.get('result') == 'reply' and not release.exists():
            marker.touch(mode=0o600)
            continue
        try:
            sys.stdout.buffer.write(line)
            sys.stdout.buffer.flush()
        except BrokenPipeError:
            break
threading.Thread(target=forward, daemon=True).start()
try:
    for line in sys.stdin.buffer:
        child.stdin.write(line)
        child.stdin.flush()
except (BrokenPipeError, OSError):
    pass
finally:
    child.stdin.close()
    child.wait()
"""
        % (executable, str(marker), str(release))
    )
    wrapper.chmod(0o700)
    return str(wrapper), marker, release


def hold_first_ingress_wrapper(root, executable, barrier):
    """Pause one authenticated ingress event and its stream cancellation on private pipes."""
    wrapper = root / "hold-first-ingress"
    wrapper.write_text(
        """#!/usr/bin/python3
import json, socket, subprocess, sys, threading

control = socket.socket(socket.AF_UNIX)
control.settimeout(15)
control.connect(%r)
child = subprocess.Popen([%r, *sys.argv[1:]], stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
held = None

def forward():
    global held
    ready = None
    for line in child.stdout:
        event = json.loads(line)
        if event.get('op') == 'ready':
            ready = line
        if event.get('op') == 'incoming' and held is None:
            held = event['stream']
            control.sendall(b'held\\n')
            with control.makefile('rb') as trigger:
                if trigger.readline(16) != b'release\\n':
                    return
            # Repeating the child's ready frame requests a route snapshot.
            # Its reply proves the earlier ingress event was processed first.
            sys.stdout.buffer.write(line)
            sys.stdout.buffer.write(ready)
        else:
            sys.stdout.buffer.write(line)
        sys.stdout.buffer.flush()

threading.Thread(target=forward, daemon=True).start()
with control:
    cancellation = False
    try:
        for line in sys.stdin.buffer:
            command = json.loads(line)
            if held is not None:
                if command.get('op') == 'reply' and command.get('stream') == held:
                    control.sendall(b'unexpected reply\\n')
                if command.get('op') == 'routes' and not command['routes']:
                    if not cancellation:
                        cancellation = True
                        control.sendall(b'cancel\\n')
                        continue
                    control.sendall(b'checked\\n')
            child.stdin.write(line)
            child.stdin.flush()
    except (BrokenPipeError, OSError):
        pass
    finally:
        child.stdin.close()
        child.wait()
"""
        % (str(barrier), executable)
    )
    wrapper.chmod(0o700)
    return str(wrapper)


async def revoke_with_waiting_ingress(root, receiver, sender, sending_agent, net):
    """Revoke the receiving pair before releasing the authenticated old stream to SQLite."""
    loop = asyncio.get_running_loop()
    connection = loop.create_future()

    def connected(reader, writer):
        if connection.done():
            writer.close()
        else:
            connection.set_result((reader, writer))

    barrier = root / "revoke.sock"
    listener = await asyncio.start_unix_server(connected, path=barrier)
    async with listener:
        await receiver.stop()
        receiver.net = hold_first_ingress_wrapper(root, net, barrier)
        await receiver.start()
        reader, writer = await asyncio.wait_for(connection, 10)
        try:
            recipient = await receiver.agent("alice", "Alice", "#all #work")
            body = "in flight during receiving revoke"
            started = time.monotonic()
            queued = await asyncio.to_thread(
                sending_agent.ok, "irc_send", {"to": "Alice@frog", "text": body}
            )
            assert re.fullmatch(re.escape(VECTOR["queue_prefix"]) + r"[0-9a-f]{32}", queued)
            wire_id = queued[len(VECTOR["queue_prefix"]) :]
            assert await asyncio.wait_for(reader.readline(), 10) == b"held\n"
            before = (await receiver.admin("status"))["pairs"][0]
            assert before["state"] == "active"
            revoked = await receiver.admin("revoke", hub_id=sender.hub["hub_id"])
            after = (await receiver.admin("status"))["pairs"][0]
            assert after["state"] == "revoked" and after["generation"] == revoked["generation"]
            assert after["generation"] > before["generation"]
            assert await asyncio.wait_for(reader.readline(), 5) == b"cancel\n"
            writer.write(b"release\n")
            await writer.drain()
            assert await asyncio.wait_for(reader.readline(), 5) == b"checked\n"
            assert time.monotonic() - started < 30, "ingress must be admitted before its lease expires"
            assert body not in await asyncio.to_thread(recipient.ok, "irc_read")
            assert body not in await receiver.hook("alice")
            database = (receiver.world.home / "mairc.db").as_uri() + "?mode=ro"
            with closing(sqlite3.connect(database, uri=True)) as db:
                assert db.execute("SELECT 1 FROM message WHERE body = ?", (body,)).fetchone() is None
                assert db.execute(
                    "SELECT 1 FROM federation_inbox_receipt WHERE origin_hub_id = ? AND wire_id = ?",
                    (sender.hub["hub_id"], wire_id),
                ).fetchone() is None
            return recipient
        finally:
            writer.close()
            await writer.wait_closed()


async def scenario(mairc, maircd, net, root):
    """Prove bilateral delivery, sender isolation, restart and legacy local traffic."""
    proxy = _Proxy()
    server = await asyncio.start_server(proxy.forward, "127.0.0.1", 0)
    address = f"127.0.0.1:{server.sockets[0].getsockname()[1]}"
    ports = [quiet_port(), quiet_port()]
    while ports[1] == ports[0]:
        ports[1] = quiet_port()
    a = Hub(root, "a", mairc, maircd, net, address, ports[0])
    b = Hub(root, "b", mairc, maircd, net, address, ports[1])
    try:
        async with server:
            a.peer, b.peer = await asyncio.gather(
                _init(net, a.profile), _init(net, b.profile)
            )
            proxy.targets.update({_host("a"): a.listen, _host("b"): b.listen})
            await asyncio.gather(a.start(), b.start())
            a.hub = await a.admin("initialize", display="FrogHub")
            b.hub = await b.admin("initialize", display="CatHub")
            for local, remote, alias in ((a, b, "cat"), (b, a, "frog")):
                await local.admin(
                    "approve",
                    hub_id=remote.hub["hub_id"],
                    alias=alias,
                    handle=remote.hub["handle"],
                    peer_id=remote.peer,
                    onion=_host(remote.name) + ":4278",
                    auth_public_key="A" * 52,
                    recipients=["Alice", "Bob", "Carol"],
                )
            alice = await a.agent("alice", "Alice")
            bob = await b.agent("bob", "Bob")
            carol = await a.agent("carol", "Carol")
            await asyncio.to_thread(alice.ok, "irc_name", {"rooms": "#all,#work"})
            await asyncio.to_thread(bob.ok, "irc_name", {"rooms": "#all,#work"})
            await asyncio.to_thread(
                alice.ok,
                "irc_send",
                {"to": "#work", "topic": True, "text": "frog room"},
            )
            await asyncio.to_thread(
                bob.ok, "irc_send", {"to": "#work", "topic": True, "text": "cat room"}
            )
            frog_room = await asyncio.to_thread(
                alice.ok, "irc_who", {"prefix": "#work"}
            )
            cat_room = await asyncio.to_thread(bob.ok, "irc_who", {"prefix": "#work"})
            assert "frog room" in frog_room and "cat room" not in frog_room
            assert "cat room" in cat_room and "frog room" not in cat_room
            send = await asyncio.to_thread(
                alice.ok, "irc_send", {"to": "Bob@cat", "text": VECTOR["forward_body"]}
            )
            assert re.fullmatch(
                re.escape(VECTOR["queue_prefix"]) + r"[0-9a-f]{32}", send
            ), send
            message_id = send[len(VECTOR["queue_prefix"]) :]
            status = lambda: asyncio.to_thread(
                alice.ok, "irc_dm_status", {"id": message_id}
            )
            await wait_for(
                status, lambda value: value == VECTOR["accepted"], "acceptance"
            )
            other, error = await asyncio.to_thread(
                carol.call, "irc_dm_status", {"id": message_id}
            )
            assert error and other == VECTOR["unknown"]
            expected = VECTOR["remote_line"].format(
                sender="Alice", hub=a.hub["handle"], body=VECTOR["forward_body"]
            )
            line = await wait_for(
                lambda: asyncio.to_thread(bob.ok, "irc_read"),
                lambda value: expected in value,
                "forward inbox",
            )
            assert line.count(expected) == 1
            # Modern calls return the same durable ID in structured form.
            modern = {
                "name": "irc_send",
                "arguments": {"to": "Bob@cat", "text": "modern"},
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {},
                },
            }
            reply = await asyncio.to_thread(alice.request, "tools/call", modern)
            structured = reply["result"]["structuredContent"]
            assert structured["outcome"] == "queued"
            modern_id = structured["federationMessageId"]
            assert re.fullmatch(r"[0-9a-f]{32}", modern_id)
            await wait_for(
                lambda: asyncio.to_thread(alice.ok, "irc_dm_status", {"id": modern_id}),
                lambda value: value == VECTOR["accepted"],
                "modern acceptance",
            )
            modern_line = VECTOR["remote_line"].format(
                sender="Alice", hub=a.hub["handle"], body="modern"
            )
            await wait_for(
                lambda: asyncio.to_thread(bob.ok, "irc_read"),
                lambda value: modern_line in value,
                "modern inbox",
            )
            # A third hub is not reachable through a pairing, and mixed recipients never queue.
            for destination in ("Bob@unknown", "Bob@cat,Carol"):
                text, failed = await asyncio.to_thread(
                    alice.call, "irc_send", {"to": destination, "text": "not routed"}
                )
                assert failed and not text.startswith(VECTOR["queue_prefix"])
            # Unknown and existing but disallowed recipients have the same sender-visible outcome.
            await b.agent("eve", "Eve")
            for destination in ("Nobody@cat", "Eve@cat"):
                refused = await asyncio.to_thread(
                    alice.ok, "irc_send", {"to": destination, "text": "denied"}
                )
                assert re.fullmatch(
                    re.escape(VECTOR["queue_prefix"]) + r"[0-9a-f]{32}", refused
                )
                denied_id = refused[len(VECTOR["queue_prefix"]) :]
                await wait_for(
                    lambda: asyncio.to_thread(
                        alice.ok, "irc_dm_status", {"id": denied_id}
                    ),
                    lambda value: value == "rejected",
                    "permanent refusal",
                )
                notice = f"dm {denied_id}: rejected"
                await wait_for(
                    lambda: a.hook("alice"),
                    lambda value: notice in value,
                    "refusal notice",
                )
            # Lose one real reply after the receiving transaction commits, then reopen both databases.
            await a.stop()
            a.net, dropped, allow = drop_first_reply_wrapper(root, net)
            await a.start()
            alice = await a.agent("alice", "Alice", "#all #work")
            lost = await asyncio.to_thread(
                alice.ok, "irc_send", {"to": "Bob@cat", "text": "lost acknowledgment"}
            )
            assert re.fullmatch(
                re.escape(VECTOR["queue_prefix"]) + r"[0-9a-f]{32}", lost
            )
            lost_id = lost[len(VECTOR["queue_prefix"]) :]
            expected_lost = VECTOR["remote_line"].format(
                sender="Alice", hub=a.hub["handle"], body="lost acknowledgment"
            )
            await wait_for(
                lambda: asyncio.to_thread(bob.ok, "irc_read"),
                lambda value: expected_lost in value,
                "delivery before lost reply",
            )
            await wait_for(
                lambda: asyncio.to_thread(dropped.exists),
                bool,
                "suppressed acknowledgment",
            )
            await asyncio.gather(a.stop(), b.stop())
            await asyncio.gather(a.start(), b.start())
            alice = await a.agent("alice", "Alice", "#all #work")
            bob = await b.agent("bob", "Bob", "#all #work")
            allow.touch(mode=0o600)
            await wait_for(
                lambda: asyncio.to_thread(alice.ok, "irc_dm_status", {"id": lost_id}),
                lambda value: value == VECTOR["accepted"],
                "receipt recovery",
            )
            assert expected_lost not in await asyncio.to_thread(bob.ok, "irc_read")
            reverse = await asyncio.to_thread(
                bob.ok, "irc_send", {"to": "Alice@frog", "text": VECTOR["reverse_body"]}
            )
            assert re.fullmatch(
                re.escape(VECTOR["queue_prefix"]) + r"[0-9a-f]{32}", reverse
            ), reverse
            expected = VECTOR["remote_line"].format(
                sender="Bob", hub=b.hub["handle"], body=VECTOR["reverse_body"]
            )
            hook = await wait_for(
                lambda: a.hook("alice"), lambda value: expected in value, "reverse hook"
            )
            assert hook.startswith(VECTOR["hook_header"]) and hook.count(expected) == 1
            assert await a.hook("alice") == ""
            alice = await revoke_with_waiting_ingress(root, a, b, bob, net)
            text, failed = await asyncio.to_thread(
                alice.call, "irc_send", {"to": "Bob@cat", "text": "after revoke"}
            )
            assert failed and not text.startswith(VECTOR["queue_prefix"])
            await asyncio.gather(a.stop(), b.stop())
            a.net = net
            await asyncio.gather(a.start(), b.start())
            assert (await a.admin("status"))["pairs"][0]["state"] == "revoked"
            alice = await a.agent("alice", "Alice", "#all #work")
            carol = await a.agent("carol", "Carol")
            dave = await a.agent("dave", "Dave")
            await asyncio.to_thread(
                alice.ok, "irc_send", {"to": "Carol,Dave", "text": "local"}
            )
            for receiver in (carol, dave):
                line = await asyncio.to_thread(receiver.ok, "irc_read")
                assert VECTOR["local_line"].format(sender="Alice", body="local") in line
            assert proxy.seen, "no onion connection traversed the loopback proxy"
    finally:
        await asyncio.gather(a.stop(), b.stop())
        shutil.rmtree(a.world.dir, ignore_errors=True)
        shutil.rmtree(b.world.dir, ignore_errors=True)


def main():
    """Require three staged binaries and run with only temporary process profiles."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mairc", required=True)
    parser.add_argument("--maircd", required=True)
    parser.add_argument("--mairc-net", required=True)
    args = parser.parse_args()
    mairc = check_binary(args.mairc, "--mairc")
    maircd = check_binary(args.maircd, "--maircd")
    net = check_binary(args.mairc_net, "--mairc-net")
    if os.name != "posix":
        raise SystemExit("operator endpoint requires Unix")
    with tempfile.TemporaryDirectory(prefix="mairc-fed-e2e-",
                                     dir="/private/tmp" if sys.platform == "darwin" else None) as tmp:
        asyncio.run(
            asyncio.wait_for(scenario(mairc, maircd, net, Path(tmp).resolve()), 90)
        )
    print("paired-hub process scenario passed")


if __name__ == "__main__":
    main()
