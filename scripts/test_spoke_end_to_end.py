#!/usr/bin/env python3
"""Exercise a joined spoke and one hub using disposable homes and loopback SOCKS."""

import argparse
import asyncio
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
from contextlib import asynccontextmanager, closing
from pathlib import Path

from parity import Bins, Run, check_binary, child_env, quiet_port
from test_federation_end_to_end import Hub, wait_for

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts" / "federation"))
from test_net_service import _Node, _Proxy, _copy, _host, _init  # noqa: E402

VECTOR = json.loads((ROOT / "testdata/vectors/federation/spoke-end-to-end.json").read_text())


class ControlledProxy(_Proxy):
    """Forward only configured loopback targets and allow an explicit connection cut."""

    def __init__(self):
        super().__init__()
        self.blocked = False
        self.connections = set()
        self.attempts = 0

    async def forward(self, reader, writer):
        """Proxy a SOCKS request while tracking stream handles, never payloads."""
        self.attempts += 1
        self.connections.add(writer)
        target = None
        try:
            if self.blocked:
                return
            assert await reader.readexactly(3) == bytes([5, 1, 0])
            writer.write(bytes([5, 0]))
            await writer.drain()
            assert await reader.readexactly(5) == bytes([5, 1, 0, 3, 62])
            host = (await reader.readexactly(62)).decode("ascii")
            assert int.from_bytes(await reader.readexactly(2), "big") == 4278
            self.seen.append(host)
            upstream, target = await asyncio.open_connection("127.0.0.1", self.targets[host])
            self.connections.add(target)
            if self.blocked:
                return
            writer.write(bytes([5, 0, 0, 1, 127, 0, 0, 1, 0, 0]))
            await writer.drain()
            await asyncio.gather(_copy(reader, target), _copy(upstream, writer))
        except (OSError, asyncio.IncompleteReadError):
            pass
        finally:
            self.connections.discard(writer)
            writer.close()
            if target:
                self.connections.discard(target)
                target.close()

    def cut(self):
        """Close current streams and reject subsequent dials until resumed."""
        self.blocked = True
        for stream in tuple(self.connections):
            stream.close()


async def command(binary, args, env, cwd, data=b""):
    """Run one isolated enrollment command without recording private output."""
    proc = await asyncio.create_subprocess_exec(binary, *map(str, args), cwd=cwd, env=env,
                                               stdin=asyncio.subprocess.PIPE,
                                               stdout=asyncio.subprocess.PIPE,
                                               stderr=asyncio.subprocess.PIPE)
    out, _ = await asyncio.wait_for(proc.communicate(data), 10)
    return proc.returncode, out


async def local_call(home, op, **fields):
    """Send a request through the service's private local socket."""
    try:
        reader, writer = await asyncio.open_unix_connection(str(home / "spoke.sock"))
        try:
            writer.write(json.dumps({"op": op, **fields}).encode() + b"\n")
            await writer.drain()
            return json.loads(await asyncio.wait_for(reader.readline(), 2))
        finally:
            writer.close()
            await writer.wait_closed()
    except (OSError, ValueError, TimeoutError):
        return {}


async def local_status(home):
    """Read the service status through its private local socket."""
    return await local_call(home, "status")


@asynccontextmanager
async def dm_only_hub(hub, binary, spoke_peer, *, wrong_peer=False):
    """Present a wrong Noise pin or the enrolled identity with only the DM protocol."""
    profile = hub.profile.with_name("other-hub" if wrong_peer else "dm-only-profile")
    if wrong_peer:
        code, out = await command(binary, ["init", profile],
                                  child_env(hub.world.home, hub.world.work), hub.world.work)
        assert code == 0
        expected = out.decode().strip()
        assert expected and expected != hub.peer
    else:
        shutil.copytree(hub.profile, profile)
        expected = hub.peer
    process = await asyncio.create_subprocess_exec(
        binary, "hub", profile, "127.0.0.1:0", hub.proxy,
        cwd=hub.world.work, env=child_env(hub.world.home, hub.world.work),
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.DEVNULL,
    )
    try:
        ready = json.loads(await asyncio.wait_for(process.stdout.readline(), 5))
        assert ready["op"] == "ready" and ready["peer"] == expected
        assert ready["listen"].startswith("127.0.0.1:")
        node = _Node(process, ready, hub.name)
        await node.command("routes", routes=[{
            "hub": "1" * 32, "peer": spoke_peer, "generation": 1,
            "onion": _host("b") + ":4278",
        }])
        yield node.port
    finally:
        process.stdin.close()
        try:
            await asyncio.wait_for(process.wait(), 5)
        except TimeoutError:
            process.kill()
            await process.wait()


def _delivery(hub, recipient, body):
    database = (hub.world.home / "mairc.db").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(database, uri=True)) as db:
        row, = db.execute(
            "SELECT m.id, d.delivered_ms FROM delivery d JOIN message m ON m.id = d.message_id "
            "WHERE d.recipient = ? AND m.body = ?", (recipient, body),
        ).fetchall()
    return row


def pending_delivery(hub, recipient, body):
    """Check the staged hub still owns the unacknowledged private delivery."""
    return _delivery(hub, recipient, body)[1] is None


async def _prefetched(hub, client, recipient, body):
    message, delivered = _delivery(hub, recipient, body)
    assert delivered is None

    def offered():
        database = (hub.world.home / "mairc.db").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(database, uri=True)) as db:
            return db.execute(
                "SELECT 1 FROM federation_agent_binding a JOIN federation_delivery_batch b USING(binding_id) "
                "JOIN federation_delivery_item i USING(position) WHERE a.agent_name=? AND i.delivery_id=? "
                "AND b.finished=0 AND i.acknowledged=0", (recipient, f"pm:{message}"),
            ).fetchall() == [(1,)]

    await wait_for(lambda: asyncio.to_thread(offered), bool, "durable prefetch offer")
    # The spoke holds the same seat gate through processing of the reply.
    # A subsequent foreground ping waits for the in-flight refresh to finish.
    assert "result" in await asyncio.to_thread(client.request, "ping")
    assert _delivery(hub, recipient, body) == (message, None)
    return message


def _broken_hook(spoke):
    read_end, write_end = os.pipe()
    os.close(read_end)
    with os.fdopen(write_end, "wb") as broken:
        result = subprocess.run(
            [spoke.world.bins.hook, "hook", "--client", "plain"],
            input=b"", stdout=broken, stderr=subprocess.PIPE, timeout=3, check=False,
            cwd=spoke.world.work, env={**spoke.env, "MAIRC_SEAT": "bob"},
        )
    assert result.returncode == 0 and not result.stderr


async def _interrupted_output(hub, spoke, alice, bob, dave, proxy):
    failed, offline = "closed hook pipe", "reported while disconnected"
    pending = {}
    for client, name, body in ((bob, "Bob", failed), (dave, "Dave", offline)):
        await asyncio.to_thread(alice.ok, "irc_send", {"to": name, "text": body})
        pending[name] = body, await _prefetched(hub, client, name, body)

    # A broken writer has a reservation but cannot report success. Close
    # while online so a bogus pending ACK would be flushed on the close path.
    await asyncio.to_thread(_broken_hook, spoke)
    assert (await spoke.hook("bob"))[0] == ""
    await asyncio.to_thread(bob.close)
    assert pending_delivery(hub, "Bob", failed)

    proxy.cut()
    await wait_for(lambda: local_status(spoke.world.home),
                   lambda s: s.get("service") == "ready" and s.get("hub") == "unavailable",
                   "offline before output")
    shown, _ = await spoke.hook("dave")
    assert shown.startswith(VECTOR["hook_header"]) and shown.count(offline) == 1 and failed not in shown
    assert (await spoke.hook("dave"))[0] == ""
    assert proxy.blocked and pending_delivery(hub, "Dave", offline)
    return pending


async def _replay(hub, client, name, pending):
    body, message = pending[name]
    assert _delivery(hub, name, body) == (message, None)
    lines = await asyncio.to_thread(client.ok, "irc_read")
    assert lines.count(body) == 1
    assert all(marker not in lines for agent, (marker, _) in pending.items() if agent != name)
    await wait_for(lambda: asyncio.to_thread(_delivery, hub, name, body),
                   lambda row: row[0] == message and row[1] is not None, "durable delivery acknowledgment")
    assert body not in await asyncio.to_thread(client.ok, "irc_read")


async def reserve_delivery(home, seat):
    """Capture the start of a local hook reservation without reporting its output."""
    started = time.monotonic()
    return started, await local_call(home, "hook", seat=seat, start=False)


async def rejected_admin(hub, op, **fields):
    """Check one rejected operator command without displaying its input or response."""
    reader, writer = await asyncio.open_unix_connection(str(hub.socket))
    try:
        writer.write(json.dumps({"credential": hub.secret, "op": op, **fields}).encode() + b"\n")
        await writer.drain()
        result = json.loads(await asyncio.wait_for(reader.readline(), 5))
        assert "error" in result
    finally:
        writer.close()
        await writer.wait_closed()


def drop_activation_wrapper(root, net):
    """Drop one activation response after commit on the private controller pipes."""
    wrapper = root / "activation-filter"
    marker = root / "activation-dropped"
    wrapper.write_text('''#!/usr/bin/python3
import json, pathlib, subprocess, sys, threading
child = subprocess.Popen([%r, *sys.argv[1:]], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
marker = pathlib.Path(%r)
lock = threading.Lock()
activation = set()
def from_child():
    for line in child.stdout:
        try:
            event = json.loads(line)
            if event.get("op") == "machine" and event.get("body", {}).get("op") == "activate" and not marker.exists():
                with lock:
                    activation.add(event.get("stream"))
            sys.stdout.buffer.write(line)
            sys.stdout.buffer.flush()
        except (ValueError, BrokenPipeError):
            break
threading.Thread(target=from_child, daemon=True).start()
try:
    for line in sys.stdin.buffer:
        command = json.loads(line)
        with lock:
            drop = command.get("op") == "machine_reply" and command.get("stream") in activation and not marker.exists()
        if drop:
            marker.touch(mode=0o600)
            continue
        child.stdin.write(line)
        child.stdin.flush()
except (ValueError, BrokenPipeError):
    pass
finally:
    child.stdin.close()
    child.wait()
''' % (net, str(marker)))
    wrapper.chmod(0o700)
    return str(wrapper), marker


class Spoke:
    """Manage a spoke network process and local seat shims in an isolated home."""

    def __init__(self, root, mairc, net, proxy):
        self.world = Run(Bins(mairc, mairc, mairc, mairc), "spoke", root / "logs")
        self.net = net
        self.proxy = proxy
        self.process = None
        self.clients = []
        self.env = child_env(self.world.home, self.world.work)
        self.profile = self.world.home / "spoke-profile"
        (self.world.home / "spoke").touch(mode=0o600)
        path = self.world.home / "spoke-socks"
        path.write_text(proxy + "\n")
        path.chmod(0o600)

    async def start(self, status="ready"):
        """Start the spoke and wait for the expected hub state."""
        self.process = await asyncio.create_subprocess_exec(
            self.net, "spoke", str(self.world.home), cwd=self.world.work, env=self.env,
            stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.DEVNULL,
            stderr=asyncio.subprocess.DEVNULL)
        await wait_for(lambda: local_status(self.world.home),
                       lambda x: x.get("hub") == status, f"spoke hub {status}")
        assert self.process.returncode is None

    async def stop(self):
        """Close local sessions and reap the service without affecting the hub."""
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

    async def agent(self, seat, name):
        """Open a seat and claim its name over the shared spoke service."""
        client = await asyncio.to_thread(self.world.stdio, seat)
        self.clients.append(client)
        await asyncio.to_thread(client.initialize)
        assert await asyncio.to_thread(client.join, {"name": name}) == f"you are {name}"
        return client

    async def hook(self, seat):
        """Run one local hook and return its output and elapsed milliseconds."""
        result = await asyncio.to_thread(self.world.proc, "hook", ["hook", "--client", "plain"],
                                         env_extra={"MAIRC_SEAT": seat}, timeout=3)
        return result["stdout"], result["ms"]


async def scenario(mairc, maircd, net, root):
    """Verify enrollment, seat isolation, offline delivery, restart and revocation."""
    proxy = ControlledProxy()
    server = await asyncio.start_server(proxy.forward, "127.0.0.1", 0)
    address = f"127.0.0.1:{server.sockets[0].getsockname()[1]}"
    hub = Hub(root, "a", mairc, maircd, net, address, quiet_port())
    spoke = Spoke(root, mairc, net, address)
    hub.net, dropped = drop_activation_wrapper(root, net)
    try:
        async with server:
            hub.peer = await _init(net, hub.profile)
            proxy.targets[_host("a")] = hub.listen
            await hub.start()
            await hub.admin("initialize", display="FrogHub")
            await hub.admin("configure_endpoint", onion=_host("a") + ":4278", pin=hub.peer)

            code, out = await command(net, ["join-request", spoke.profile, "desk"], spoke.env, spoke.world.work)
            assert code == 0
            request = json.loads(out)
            approval = (await hub.admin("approve_machine", request=request))["approval"]
            wire = json.dumps(approval, separators=(",", ":")).encode() + b"\n"
            other = spoke.world.home / "other-profile"
            code, _ = await command(net, ["join-request", other, "other"], spoke.env, spoke.world.work)
            assert code == 0
            code, _ = await command(net, ["join-approve", other], spoke.env, spoke.world.work, wire)
            assert code != 0, "approval must be bound to its requesting peer"
            for _ in range(2):
                code, _ = await command(net, ["join-approve", spoke.profile], spoke.env, spoke.world.work, wire)
                assert code == 0, "matching approval should be idempotent"

            pending = next(m for m in (await hub.admin("machines"))["machines"] if m["peer"] == request["peer"])
            assert pending["state"] == "pending"
            async with dm_only_hub(hub, net, request["peer"], wrong_peer=True) as wrong_port:
                proxy.targets[_host("a")] = wrong_port
                await spoke.start("revoked")
                assert not dropped.exists(), "wrong Noise peer reached activation"
                machines = (await hub.admin("machines"))["machines"]
                assert any(m["peer"] == request["peer"] and m["state"] == "pending"
                           and m["generation"] == pending["generation"] for m in machines)
                await spoke.stop()
            async with dm_only_hub(hub, net, request["peer"]) as incompatible_port:
                proxy.targets[_host("a")] = incompatible_port
                await spoke.start("incompatible")
                code, output = await command(mairc, ["status"], spoke.env, spoke.world.work)
                assert (code, output) == (1, b"spoke service ready, Tor ready, hub incompatible\n")
                assert not dropped.exists(), "version mismatch must not reach activation"
                machines = await hub.admin("machines")
                assert any(m["peer"] == request["peer"] and m["state"] == "pending"
                           and m["generation"] == pending["generation"] for m in machines["machines"])
                proxy.targets[_host("a")] = hub.listen
            await wait_for(lambda: asyncio.to_thread(dropped.exists), bool, "lost activation response")
            committed = next(m for m in (await hub.admin("machines"))["machines"] if m["peer"] == request["peer"])
            assert committed["state"] == "active" and committed["generation"] == pending["generation"]
            proxy.cut()
            proxy.blocked = False
            await wait_for(lambda: local_status(spoke.world.home),
                           lambda x: x.get("hub") == "ready", "spoke hub recovery")
            await wait_for(lambda: hub.admin("machines"),
                           lambda x: any(m["peer"] == request["peer"] and m["state"] == "active"
                                         for m in x["machines"]), "machine activation")
            machine = next(m for m in (await hub.admin("machines"))["machines"] if m["peer"] == request["peer"])
            assert machine["generation"] == committed["generation"]
            alice = await hub.agent("alice", "Alice")
            bob = await spoke.agent("bob", "Bob")
            carol = await spoke.agent("carol", "Carol")
            await asyncio.to_thread(alice.ok, "irc_send", {"to": "Bob", "text": VECTOR["bob_message"]})
            await asyncio.to_thread(alice.ok, "irc_send", {"to": "Carol", "text": VECTOR["carol_message"]})
            hook = await wait_for(lambda: spoke.hook("bob"), lambda x: VECTOR["bob_message"] in x[0], "Bob hook")
            assert hook[0].startswith(VECTOR["hook_header"]) and VECTOR["carol_message"] not in hook[0]
            line = await wait_for(lambda: asyncio.to_thread(carol.ok, "irc_read"),
                                  lambda x: VECTOR["carol_message"] in x, "Carol inbox")
            assert VECTOR["bob_message"] not in line
            assert VECTOR["bob_message"] not in await asyncio.to_thread(bob.ok, "irc_read")

            # Whichever consumer wins must deliver this item exactly once.
            race_text = "one racing delivery"
            await asyncio.to_thread(alice.ok, "irc_send", {"to": "Bob", "text": race_text})
            async def race():
                hook_result, read_result = await asyncio.gather(
                    spoke.hook("bob"), asyncio.to_thread(bob.ok, "irc_read"))
                return hook_result[0], read_result
            first, second = await wait_for(race, lambda pair: race_text in pair[0] or race_text in pair[1],
                                           "racing hook and read")
            assert first.count(race_text) + second.count(race_text) == 1
            assert race_text not in (await spoke.hook("bob"))[0]
            assert race_text not in await asyncio.to_thread(bob.ok, "irc_read")

            proxy.cut()
            await wait_for(lambda: local_status(spoke.world.home),
                           lambda x: x.get("service") == "ready" and x.get("hub") != "ready",
                           "disconnected service")
            disconnected = await asyncio.to_thread(bob.request, "ping")
            assert "error" in disconnected
            proxy.blocked = False
            await wait_for(lambda: local_status(spoke.world.home),
                           lambda x: x.get("hub") == "ready", "reconnection")
            await asyncio.to_thread(alice.ok, "irc_send", {"to": "Bob", "text": "after connection cut"})
            await wait_for(lambda: asyncio.to_thread(bob.ok, "irc_read"),
                           lambda x: "after connection cut" in x, "delivery after reconnect")

            # Operator verification transfers a known local identity and its queued inbox.
            old = await hub.agent("old-dave", "Dave")
            await asyncio.to_thread(old.close)
            await asyncio.to_thread(alice.ok, "irc_send", {"to": "Dave", "text": "before verified recovery"})
            with sqlite3.connect(f"file:{hub.world.home / 'mairc.db'}?mode=ro", uri=True) as db:
                old_seat = db.execute("SELECT seat FROM agent WHERE name = ?", ("Dave",)).fetchone()[0]
            dave = await asyncio.to_thread(spoke.world.stdio, "dave")
            spoke.clients.append(dave)
            await asyncio.to_thread(dave.initialize)
            recovery = {"peer": request["peer"], "generation": machine["generation"],
                        "seat": "env:dave", "name": "Dave"}
            await rejected_admin(hub, "recover_machine", **recovery, oldSeat="wrong-seat")
            await hub.admin("recover_machine", **recovery, oldSeat=old_seat)
            assert await asyncio.to_thread(dave.join, {"name": "Dave"}) == "you are Dave"
            await wait_for(lambda: asyncio.to_thread(dave.ok, "irc_read"),
                           lambda x: "before verified recovery" in x, "recovered inbox")

            pending = await _interrupted_output(hub, spoke, alice, bob, dave, proxy)
            await spoke.stop()
            attempts = proxy.attempts
            output, elapsed = await spoke.hook("bob")
            assert output == "" and elapsed < 3000
            assert proxy.attempts == attempts, "a quiet hook must not initiate a SOCKS connection"
            unavailable = await asyncio.to_thread(spoke.world.stdio, "bob")
            spoke.clients.append(unavailable)
            reply = await asyncio.to_thread(unavailable.request, "ping")
            assert reply.get("error", {}).get("message") == VECTOR["unavailable"]
            assert not (spoke.world.home / "mairc.db").exists(), "spoke must never start a local hub"
            body = VECTOR["offline_message"]
            await asyncio.to_thread(alice.ok, "irc_send", {"to": "Carol", "text": body})
            pending["Carol"] = body, _delivery(hub, "Carol", body)[0]
            await hub.stop()
            await hub.start()
            alice = await hub.agent("alice", "Alice")
            proxy.blocked = False
            await spoke.start()
            # Reuse the very shim that observed the absent service.
            await asyncio.to_thread(unavailable.initialize)
            assert await asyncio.to_thread(unavailable.join, {"name": "Bob"}) == "you are Bob"
            for client, name in ((unavailable, "Bob"), (await spoke.agent("dave", "Dave"), "Dave"),
                                 (await spoke.agent("carol", "Carol"), "Carol")):
                await _replay(hub, client, name, pending)

            queued = VECTOR["revoked_message"]
            await asyncio.to_thread(alice.ok, "irc_send", {"to": "Bob", "text": queued})
            # Reserve a real buffered delivery without reporting it as written.
            reserved_at, delivery = await wait_for(
                lambda: reserve_delivery(spoke.world.home, "env:bob"),
                lambda r: isinstance(r[1].get("report"), str)
                and any(queued in line for line in r[1].get("lines", [])),
                "locally buffered private delivery",
            )
            assert pending_delivery(hub, "Bob", queued)
            await hub.admin("revoke_machine", peer=request["peer"])
            await wait_for(lambda: local_status(spoke.world.home),
                           lambda x: x.get("hub") == "revoked", "live revocation")
            assert spoke.process.returncode is None
            stale = await local_call(spoke.world.home, "report", report=delivery["report"])
            assert stale.get("error") == VECTOR["unavailable"]
            assert time.monotonic() - reserved_at < 5, "report must precede reservation expiry"
            assert (await spoke.hook("bob"))[0] == ""
            assert pending_delivery(hub, "Bob", queued)
            machines = await hub.admin("machines")
            assert any(m["peer"] == request["peer"] and m["state"] == "revoked" for m in machines["machines"])
            await spoke.stop()
            await spoke.start("revoked")
            assert (await spoke.hook("bob"))[0] == ""
            assert pending_delivery(hub, "Bob", queued)
            assert not (spoke.world.home / "mairc.db").exists()
    finally:
        proxy.cut()
        await spoke.stop()
        await hub.stop()
        shutil.rmtree(spoke.world.dir, ignore_errors=True)
        shutil.rmtree(hub.world.dir, ignore_errors=True)


def main():
    """Run against explicit candidate binaries, never a user or production profile."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mairc", required=True)
    parser.add_argument("--maircd", required=True)
    parser.add_argument("--mairc-net", required=True)
    args = parser.parse_args()
    if os.name != "posix" or not __debug__:
        raise SystemExit("Unix local sockets and enabled assertions are required")
    binaries = [check_binary(value, label) for value, label in
                ((args.mairc, "mairc"), (args.maircd, "maircd"), (args.mairc_net, "mairc-net"))]
    # Darwin's default temporary directory can be a /var symlink and its long
    # per-user path can exceed the Unix socket limit. Keep all Run homes under
    # this short, physical, private fixture root.
    previous = tempfile.tempdir
    try:
        with tempfile.TemporaryDirectory(prefix="mairc-spoke-e2e-",
                                         dir="/private/tmp" if sys.platform == "darwin" else None) as tmp:
            root = Path(tmp).resolve(strict=True)
            tempfile.tempdir = str(root)
            asyncio.run(asyncio.wait_for(scenario(*binaries, root), 120))
    finally:
        tempfile.tempdir = previous
    print("spoke end-to-end passed")


if __name__ == "__main__":
    main()
