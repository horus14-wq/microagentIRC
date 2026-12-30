"""Rehearse a two-seat spoke cutover using disposable processes and loopback only.

Run with one explicit staged package. This fixture has no input for a real group,
profile or credential. It cannot qualify a cohort or authorize a transition.
"""

import argparse
import asyncio
from contextlib import AsyncExitStack, asynccontextmanager, closing
import json
import os
from pathlib import Path
import platform
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time
import traceback

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import rehearse
import supervisor
from parity import Bins, Run, child_env, quiet_port
from test_federation_end_to_end import Hub
from test_net_service import _copy, _host
from test_spoke_end_to_end import ControlledProxy, Spoke, local_status, rejected_admin

_SEATS = {"fern": "Fern", "pine": "Pine"}
_ORIGIN = "127.0.0.1"
_WITNESS = "Maple"
_PENDING = {"fern": "before-fern", "pine": "before-pine"}
_NEW = {"fern": "return-fern", "pine": "return-pine"}
_WRITE = "during-cutover"
_CONSUMED = "already-consumed"
_MESSAGES = (*_PENDING.values(), *_NEW.values(), _WRITE, _CONSUMED, "after-restart")
_ANCHOR = {"operator_approval": False, "live_transition": False, "eligible": False,
           "runner": "fixture_stdio", "network": "loopback_only", "os": platform.system()}


def _check(value):
    if not value:
        raise ValueError("fixture check failed")


def _elapsed(start):
    return round((time.monotonic() - start) * 1000, 3)


def _package(binary, root):
    _check(binary.name == "mairc" and binary.is_absolute())
    directory = root / "package"
    directory.mkdir(mode=0o700)
    package = {}
    for name in ("mairc", "maircd", "mairc-net"):
        source = binary.with_name(name)
        info = source.lstat()
        _check(stat.S_ISREG(info.st_mode) and os.access(source, os.X_OK)
               and not info.st_mode & (stat.S_ISUID | stat.S_ISGID))
        path = directory / name
        shutil.copyfile(source, path)
        path.chmod(0o700)
        package[name] = str(path)
    return package


class _Forward:
    """A restartable, fixed-target TCP relay owned only by this fixture."""

    def __init__(self, target, port=0):
        self.target = target
        self.port = port
        self.server = None
        self.pending = set()
        self.accepted = 0

    async def _relay(self, reader, writer):
        other = None
        try:
            upstream, other = await asyncio.open_connection(_ORIGIN, self.target)
            self.accepted += 1
            await asyncio.gather(_copy(reader, other), _copy(upstream, writer))
        except OSError:
            pass
        finally:
            writer.close()
            if other is not None:
                other.close()

    def _accept(self, reader, writer):
        task = asyncio.create_task(self._relay(reader, writer))
        self.pending.add(task)
        task.add_done_callback(self.pending.discard)

    async def start(self):
        """Listen on an owned loopback port, retaining it for later failback."""
        _check(self.server is None)
        self.server = await asyncio.start_server(self._accept, _ORIGIN, self.port)
        self.port = self.server.sockets[0].getsockname()[1]

    async def stop(self):
        """Stop accepting and reap even persistent connections before proceeding."""
        if self.server is None:
            return
        self.server.close()
        pending = tuple(self.pending)
        for task in pending:
            task.cancel()
        await asyncio.gather(*pending, return_exceptions=True)
        await self.server.wait_closed()
        self.server = None


async def _wait(call, valid, seconds=15):
    async with asyncio.timeout(seconds):
        while True:
            value = await call()
            if valid(value):
                return value
            # Poll an observable condition without pacing the test by elapsed time.
            await asyncio.to_thread(lambda: None)


def _db(hub, sql, params=()):
    uri = (hub.world.home / "mairc.db").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True, timeout=2)) as db:
        return db.execute(sql, params).fetchall()


def _state(hub, name):
    row, = _db(hub, "SELECT seat FROM agent WHERE name = ?", (name,))
    return row[0]


def _room(hub, name):
    return _db(hub, "SELECT room,cursor FROM agent_room WHERE name=? ORDER BY room", (name,))


def _delivery(hub, name, text):
    return _db(hub, """SELECT m.id,d.delivered_ms FROM message m
        JOIN delivery d ON d.message_id=m.id WHERE d.recipient=? AND m.body=?""", (name, text))


async def _consumed(hub, name, text):
    def committed(rows):
        _check(len(rows) == 1)
        return rows[0][1] is not None

    rows = await _wait(lambda: asyncio.to_thread(_delivery, hub, name, text), committed)
    return rows[0]


def _verify_line(line, expected=None):
    for text in _MESSAGES:
        _check(line.count(text) == int(text == expected))


async def _tool(client, tool, args=None):
    return await asyncio.to_thread(client.ok, tool, args)


async def _send(client, recipient, text):
    await _tool(client, "irc_send", {"to": recipient, "text": text})


async def _agent(world, seat, name, *, seed=False):
    client = await asyncio.to_thread(world.stdio, seat, {"CLAUDE_CODE_SESSION_ID": "fixture-" + seat})
    await asyncio.to_thread(client.initialize)
    args = {"name": name}
    if seed:
        args["rooms"] = "#all,#canary"
    await asyncio.to_thread(client.join, args)
    _check(client.agent_name() == name)
    return client


async def _spoke_agent(spoke, seat, name):
    client = await _agent(spoke.world, seat, name)
    spoke.clients.append(client)
    return client


async def _close(world):
    for client in world.stdio_clients:
        await asyncio.to_thread(client.close)
    world.stdio_clients.clear()


async def _hook(world, seat):
    result = await asyncio.to_thread(world.proc, "hook", ["hook", "--client", "plain"],
                                     env_extra={"MAIRC_SEAT": seat,
                                                "CLAUDE_CODE_SESSION_ID": "fixture-" + seat},
                                     timeout=4)
    _check(not result["stderr"])
    return result["stdout"]


async def _single(binary, world, *args, data=b""):
    result = await asyncio.to_thread(
        subprocess.run, [binary, *args], input=data, cwd=world.work,
        env=child_env(world.home, world.work), timeout=12, capture_output=True, check=False)
    _check(result.returncode == 0 and not result.stderr)
    return result.stdout


async def _enroll(hub, spoke, label):
    binary = spoke.world.bins.cli
    request = json.loads(await _single(binary, spoke.world, "join", "--label", label))
    approval = (await hub.admin("approve_machine", request=request))["approval"]
    _check(approval["peer"] == request["peer"] and approval["auth"] == request["auth"]
           and approval["pin"] == hub.peer and approval["onion"] == _host("a") + ":4278")
    for _ in range(2):
        _check(await _single(binary, spoke.world, "join", "--approve", "--no-service",
                             data=json.dumps(approval).encode() + b"\n") == b"")
    await spoke.start()
    machine, = [row for row in (await hub.admin("machines"))["machines"]
                if row["peer"] == request["peer"]]
    _check(machine["state"] == "active")
    return {"peer": machine["peer"], "generation": machine["generation"]}


async def _seed(hub, legacy):
    # Both fixtures use this machine's own shim. Only the new test daemon's
    # private, throwaway local credential is used on this same-host relay.
    settings = hub.world.home / "config.json"
    settings.write_text(json.dumps(json.loads(settings.read_text()) | {"check_room_every": 1}))
    await asyncio.to_thread(hub.world.start_daemon)
    _check(await asyncio.to_thread(legacy.healthy))
    supervisor._private_file(legacy.home / "token", hub.world.token())
    writer = await hub.agent("sender", "Cedar")
    await _agent(legacy, "witness", _WITNESS)
    for seat, name in _SEATS.items():
        await _agent(legacy, seat, name, seed=True)
    await _send(writer, "#canary", "room-before")
    await _send(writer, "Fern", _CONSUMED)
    for seat, name in _SEATS.items():
        line = await _hook(legacy, seat)
        _check("room-before" in line)
        _verify_line(line, _CONSUMED if seat == "fern" else None)
        _check(_db(hub, "SELECT name FROM hook_session WHERE session=?", ("fixture-" + seat,)) == [(name,)])
        await _send(writer, name, _PENDING[seat])
    await _close(legacy)
    await hub.stop()
    await rehearse.stop_legacy(hub.world)
    first = await _consumed(hub, "Fern", _CONSUMED)
    old = {seat: _state(hub, name) for seat, name in _SEATS.items()}
    rooms = {seat: _room(hub, name) for seat, name in _SEATS.items()}
    _check(all(any(room == "canary" and cursor > 0 for room, cursor in rows)
               for rows in rooms.values()))
    for seat, name in _SEATS.items():
        row, = _delivery(hub, name, _PENDING[seat])
        _check(row[1] is None)
    return old, rooms, first


def _backup(root, hub, snapshot):
    home = hub.world.home
    rehearse.migrate(root, "backup", home, snapshot, hub.net)
    restored = rehearse.verify_snapshot(root, snapshot)
    _check(rehearse.tree_digest(restored) == rehearse.tree_digest(home))
    for op in ("migrate", "migrate", "verify"):
        rehearse.migrate(root, op, home, snapshot, hub.net)
    hub.profile = home / "federation-net"


async def _recover(hub, grant, old, rooms, records):
    for seat, name in _SEATS.items():
        args = {**grant, "name": name, "seat": "env:" + seat}
        await rejected_admin(hub, "recover_machine", **args, oldSeat="invalid")
        _check(_state(hub, name) == old[seat])
        args["oldSeat"] = old[seat]
        result = await hub.admin("recover_machine", **args)
        _check(result["name"] == name and result["auditId"])
        # Keep the receipt before any later check can abort the migration.
        records[seat] = {**args, "auditId": result["auditId"]}
        _check(await hub.admin("recover_machine", **args) == result)
        _check(_state(hub, name) != old[seat] and _room(hub, name) == rooms[seat])


async def _restore(hub, records):
    for record in records.values():
        for invalid in ({"oldSeat": "invalid"}, {"auditId": "0" * 32}):
            await rejected_admin(hub, "restore_legacy_seat", **(record | invalid))
        result = await hub.admin("restore_legacy_seat", **record)
        _check(result == {"name": record["name"], "auditId": record["auditId"], "replayed": False})
        retry = await hub.admin("restore_legacy_seat", **record)
        _check(retry == (result | {"replayed": True}))
        _check(_state(hub, record["name"]) == record["oldSeat"])


async def _buffered(hub, spoke, pine):
    # A committed issue is necessary but does not on its own prove local
    # buffering. Require the read diagnostic and the actual private message.
    issued = """SELECT 1 FROM federation_agent_binding a
        JOIN federation_delivery_batch b USING(binding_id)
        JOIN federation_delivery_item i USING(position)
        WHERE a.agent_name='Pine' AND b.finished=0 AND i.acknowledged=0"""
    await _wait(lambda: asyncio.to_thread(_db, hub, issued), bool)
    request = {"op": "diagnostic", "seat": "env:pine"}
    before = await asyncio.to_thread(supervisor.ipc, spoke.world.home, request)
    _verify_line(await _tool(pine, "irc_read"), _PENDING["pine"])
    after = await asyncio.to_thread(supervisor.ipc, spoke.world.home, request)
    _check(before["ok"] is True and after["ok"] is True and after["sequence"] == before["sequence"] + 1
           and after["buffered_delivery"] is True and after["hub_fetch"] is False)


async def _guard(other, guard, relay, server, process):
    _check(other.process is process and process.returncode is None)
    _check(relay.server is server and server.is_serving())
    _check((await local_status(other.world.home)).get("hub") == "ready")
    accepted = relay.accepted
    reader, writer = await asyncio.open_connection(_ORIGIN, relay.port)
    try:
        writer.write(b"GET /healthz HTTP/1.0\r\nHost: localhost\r\n\r\n")
        await writer.drain()
        response = await asyncio.wait_for(reader.read(), 3)
        _check(b" 200 " in response.splitlines()[0] and response.endswith(b"ok"))
    finally:
        writer.close()
        await writer.wait_closed()
    _check(relay.accepted == accepted + 1)
    _check("result" in await asyncio.to_thread(guard.request, "ping"))


async def _socks(stack):
    proxy = ControlledProxy()
    listener = await asyncio.start_server(proxy.forward, _ORIGIN, 0)
    await stack.enter_async_context(listener)
    stack.callback(proxy.cut)
    return proxy, f"{_ORIGIN}:{listener.sockets[0].getsockname()[1]}"


@asynccontextmanager
async def _handover(hub, spoke, forward, restore_seats):
    """Return the fixture to its original route even if only one seat moved."""
    records = {}
    try:
        yield records
    finally:
        # The original hub stays authoritative. Keep failures visible, including
        # any refused return while a live delivery offer remains outstanding.
        try:
            await spoke.stop()
        finally:
            if forward.server is None:
                await forward.start()
        if restore_seats and records:
            await _restore(hub, records)


async def _cutover(hub, spoke, legacy, proxy, forward, guard, grant, old, rooms,
                   restore_seats, metrics):
    ledger = {}
    async with _handover(hub, spoke, forward, restore_seats) as records:
        await _recover(hub, grant, old, rooms, records)
        # Drop only this forward and keep it closed through the entire spoke run.
        accepted = forward.accepted
        await forward.stop()
        _check(not forward.pending and forward.server is None)
        await guard()
        started = time.monotonic()
        fern = await _spoke_agent(spoke, "fern", "Fern")
        pine = await _spoke_agent(spoke, "pine", "Pine")
        who = await _tool(fern, "irc_who")
        _check("Pine" in who and "Fern" in who)
        metrics["cold_two_shims_who"] = _elapsed(started)
        started = time.monotonic()
        await _tool(pine, "irc_who")
        metrics["warm_who"] = _elapsed(started)
        line = await _wait(lambda: _hook(spoke.world, "fern"), bool)
        _verify_line(line, _PENDING["fern"])
        await _buffered(hub, spoke, pine)
        for seat, name in _SEATS.items():
            ledger[name, _PENDING[seat]] = await _consumed(hub, name, _PENDING[seat])
        started = time.monotonic()
        _check(await _hook(spoke.world, "fern") == "")
        metrics["empty_hook"] = _elapsed(started)
        _verify_line(await _tool(fern, "irc_read"))
        _verify_line(await _tool(pine, "irc_read"))
        await _send(fern, _WITNESS, _WRITE)
        await guard()

        proxy.cut()
        await _wait(lambda: local_status(spoke.world.home), lambda status: status.get("hub") == "unavailable")
        await guard()
        started = time.monotonic()
        proxy.blocked = False
        await _wait(lambda: local_status(spoke.world.home), lambda status: status.get("hub") == "ready")
        _check("result" in await asyncio.to_thread(fern.request, "ping"))
        metrics["reconnect_ping"] = _elapsed(started)

        await spoke.stop()
        _check(await _hook(spoke.world, "pine") == "")
        sender = await _agent(hub.world, "sender", "Cedar")
        hub.clients.append(sender)
        await _send(sender, "Fern", "after-restart")
        started = time.monotonic()
        await spoke.start()
        fern = await _spoke_agent(spoke, "fern", "Fern")
        pine = await _spoke_agent(spoke, "pine", "Pine")
        _verify_line(await _tool(fern, "irc_read"), "after-restart")
        metrics["restart_delivery"] = _elapsed(started)
        _verify_line(await _tool(pine, "irc_read"))
        ledger["Fern", "after-restart"] = await _consumed(hub, "Fern", "after-restart")
        # Avoid outstanding offers when transferring bindings. These DMs are
        # accepted after the old service is down and must follow the recipient.
        await spoke.stop()
        unavailable = await asyncio.to_thread(spoke.world.stdio, "fern")
        spoke.clients.append(unavailable)
        reply = await asyncio.to_thread(unavailable.request, "ping")
        _check(reply.get("error", {}).get("message") == "spoke service unavailable")
        await spoke.stop()
        for seat, name in _SEATS.items():
            await _send(sender, name, _NEW[seat])
        _check(forward.accepted == accepted and forward.server is None)
        await guard()
    _check(await asyncio.to_thread(legacy.healthy) and forward.accepted > accepted)
    _check(not (spoke.world.home / "mairc.db").exists())
    witness = await _agent(legacy, "witness", _WITNESS)
    _verify_line(await _tool(witness, "irc_read"), _WRITE)
    _verify_line(await _tool(witness, "irc_read"))
    ledger[_WITNESS, _WRITE] = await _consumed(hub, _WITNESS, _WRITE)

    if not restore_seats:
        # Without a reverse operator action only the witness can resume on
        # legacy. Reopen the actual migrated seats on their bound spoke.
        await spoke.start()
    for seat, name in _SEATS.items():
        if restore_seats:
            client = await _agent(legacy, seat, name)
            _verify_line(await _hook(legacy, seat), _NEW[seat])
        else:
            client = await _spoke_agent(spoke, seat, name)
            _verify_line(await _tool(client, "irc_read"), _NEW[seat])
        _verify_line(await _tool(client, "irc_read"))
        ledger[name, _NEW[seat]] = await _consumed(hub, name, _NEW[seat])
    for key, receipt in ledger.items():
        _check(_delivery(hub, *key) == [receipt])
    await guard()
    return ledger, records


async def _scenario(root, package, restore_seats):
    binary, net = package["mairc"], package["mairc-net"]
    metrics = {}
    async with AsyncExitStack() as stack:
        proxy, address = await _socks(stack)
        side, side_address = await _socks(stack)
        hub = Hub(root, "a", binary, package["maircd"], net, address, quiet_port())
        stack.push_async_callback(rehearse.stop_legacy, hub.world)
        stack.push_async_callback(hub.stop)
        stack.push_async_callback(_close, hub.world)
        spoke = Spoke(root, binary, net, address)
        other = Spoke(root, binary, net, side_address)
        for service in (spoke, other):
            stack.push_async_callback(service.stop)
            stack.push_async_callback(_close, service.world)
        spoke.env["MAIRC_STAGE_READ_METRICS"] = "1"
        legacy = Run(Bins(*(binary,) * 4), "legacy", root / "logs")
        _check(len({hub.world.port, hub.listen, legacy.port}) == 3)
        forward = _Forward(hub.world.port, legacy.port)
        unrelated = _Forward(hub.world.port)
        for relay in (forward, unrelated):
            await relay.start()
            stack.push_async_callback(relay.stop)
        stack.push_async_callback(_close, legacy)
        old, rooms, first = await _seed(hub, legacy)
        snapshot = root / "snapshot"
        credentials = (legacy.home / "token", legacy.home / "config.json", hub.world.home / "token")
        before = [rehearse.digest(path) for path in credentials]
        await asyncio.to_thread(_backup, root, hub, snapshot)
        hub.peer = (await _single(net, hub.world, "peer", hub.profile)).decode().strip()
        for relay in (proxy, side):
            relay.targets[_host("a")] = hub.listen
        await hub.start()
        await hub.admin("configure_endpoint", onion=_host("a") + ":4278", pin=hub.peer)
        independent = await _enroll(hub, other, "unrelated")
        guard = await other.agent("guard", "Hazel")
        process, server, dials = other.process, unrelated.server, side.attempts

        async def verify_other():
            await _guard(other, guard, unrelated, server, process)
            _check(side.attempts == dials)

        await verify_other()
        grant = await _enroll(hub, spoke, "selected")
        _check(grant["peer"] != independent["peer"])
        ledger, records = await _cutover(hub, spoke, legacy, proxy, forward, verify_other,
                                         grant, old, rooms, restore_seats, metrics)
        ledger["Fern", _CONSUMED] = first
        _check(before == [rehearse.digest(path) for path in credentials])
        for world in (spoke.world, other.world, legacy):
            _check(not any((world.home / file).exists() for file in ("daemon.pid", "mairc.db")))
        for seat, name in _SEATS.items():
            _check(_room(hub, name) == rooms[seat])
        await _close(legacy)
        await spoke.stop()
        await other.stop()
        await hub.stop()
        await asyncio.to_thread(rehearse.inspect_db, hub.world.home)
        await asyncio.to_thread(rehearse.reject_unsafe_restore, root, hub.world.home, snapshot)
        await asyncio.to_thread(rehearse.migrate, root, "verify", hub.world.home, snapshot, net)
        for key, receipt in ledger.items():
            _check(_delivery(hub, *key) == [receipt])
    return {**_ANCHOR, "result": "process_fixture_pass", "recovered_seats": len(records),
            "retained_receipts": len(ledger), "backup_verified": True, "stale_restore_refused": True,
            "old_forward_restored": True, "legacy_witness_read": True,
            "legacy_seats_restored": restore_seats, "buffered_read": True,
            "spoke_outage_checked": True, "disposable_credentials_retained": True,
            "binary_sha256": {name: rehearse.digest(Path(path)) for name, path in package.items()},
            "unrelated_forward_preserved": True, "other_spoke_preserved": True,
            "single_observation_ms": metrics, "targets_assessed": False}


def exercise(binary, restore_seats=False):
    """Run one bounded fixture in fresh private homes, deleting them on exit."""
    _check(__debug__ and sys.platform == "linux" and type(restore_seats) is bool)
    with tempfile.TemporaryDirectory(prefix="mairc-pc-") as work:
        root = Path(work).resolve(strict=True)
        package = _package(binary, root)
        # Run and Spoke allocate their own temporary homes. Keep all of them
        # within this process's private root, including failure paths.
        previous, tempfile.tempdir = tempfile.tempdir, str(root)
        try:
            return asyncio.run(asyncio.wait_for(_scenario(root, package, restore_seats), 150))
        finally:
            tempfile.tempdir = previous


def main():
    """Report aggregate results only and never output a child process diagnostic."""
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--mairc", required=True, type=Path)
    parser.add_argument("--restore-seats", action="store_true",
                        help="require the approved reverse binding API and legacy hook checks")
    args = parser.parse_args()
    try:
        report = exercise(args.mairc, args.restore_seats)
    except (Exception, SystemExit) as error:
        site = "fixture"
        for frame, line in traceback.walk_tb(error.__traceback__):
            if frame.f_code.co_filename == __file__ and frame.f_code.co_name != "_check":
                site = f"{frame.f_code.co_name}:{line}"
        report = {**_ANCHOR, "result": "process_fixture_failed", "site": site}
        print(json.dumps(report, sort_keys=True))
        return 1
    print(json.dumps(report, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
