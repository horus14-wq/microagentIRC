#!/usr/bin/env python3
"""Exercise two named hub profiles over one disposable Unix spoke service."""

import argparse
import asyncio
import json
import os
import re
import sqlite3
import sys
import tempfile
from contextlib import closing
from pathlib import Path

from parity import check_binary, quiet_port
from test_federation_end_to_end import Hub, wait_for
from test_spoke_end_to_end import (
    ControlledProxy, Spoke, VECTOR, _host, _init, command, local_call, pending_delivery,
)


async def _join(spoke, alias, flag, data=None, *, reject=False):
    args = ["join", "--hub", alias, flag, "--no-service" if data else "desk"]
    wire = json.dumps(data, separators=(",", ":")).encode() + b"\n" if data else b""
    code, output = await command(spoke.world.bins.shim, args, spoke.env, spoke.world.work, wire)
    if reject:
        assert code != 0 and not output
    elif data:
        assert code == 0 and not output
    else:
        assert code == 0 and output.count(b"\n") == 1
        return json.loads(output)
    return None


async def _status(spoke, alias):
    env = {**spoke.env, "MAIRC_SPOKE_HUB": alias}
    code, output = await command(spoke.world.bins.shim, ["status"], env, spoke.world.work)
    return code, output.strip()


async def _ready(spoke, alias):
    await wait_for(lambda: _status(spoke, alias),
                   lambda result: result == (0, b"spoke service ready, Tor ready, hub ready"),
                   "selected route readiness")


async def _agent(spoke, alias, seat, name):
    client = await asyncio.to_thread(spoke.world.stdio, seat, {"MAIRC_SPOKE_HUB": alias})
    spoke.clients.append(client)
    await asyncio.to_thread(client.initialize)
    assert await asyncio.to_thread(client.join, {"name": name}) == f"you are {name}"
    return client


async def _ok(client, tool, **args):
    return await asyncio.to_thread(client.ok, tool, args)


async def _denied(client, target):
    reply = await asyncio.to_thread(client.request, "tools/call", {
        "name": "irc_send", "arguments": {"to": target, "text": "blocked-marker"}})
    assert "error" in reply or reply.get("result", {}).get("isError") is True


async def _grant_state(hub, peer, state):
    rows = (await hub.admin("machines"))["machines"]
    return len(rows) == 1 and rows[0]["peer"] == peer and rows[0]["state"] == state


async def _start_routes(spoke):
    # The single-hub fixture waits for the default alias. This home has no default.
    spoke.process = await asyncio.create_subprocess_exec(
        spoke.net, "spoke", str(spoke.world.home), cwd=spoke.world.work, env=spoke.env,
        stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.DEVNULL,
        stderr=asyncio.subprocess.DEVNULL)


async def _launch(spoke):
    await _start_routes(spoke)
    await asyncio.gather(_ready(spoke, "east"), _ready(spoke, "west"))
    assert spoke.process.returncode is None


async def _rooms(spoke, east, west):
    source = await _agent(spoke, "east", "desk", "Bob")
    await _denied(source, "#all@west")
    other = await _agent(spoke, "west", "desk", "Bob")
    await _denied(source, "#all@unknown")
    await _denied(source, "#all@east,#all@west")
    # Matching seat alone does not authorize another agent's room call.
    different = await _agent(spoke, "east", "second", "Carol")
    await _agent(spoke, "west", "second", "David")
    await _denied(different, "#all@west")

    await _ok(east, "irc_send", to="#all", text="east-topic", topic=True)
    await _ok(west, "irc_send", to="#all", text="west-topic", topic=True)
    remote = await _ok(source, "irc_who", prefix="#all@west")
    assert "west-topic" in remote and "east-topic" not in remote
    await _ok(source, "irc_send", to="#all@west", text="cross-room")
    local = await _ok(source, "irc_who", prefix="#all")
    assert "east-topic" in local and "west-topic" not in local
    await _ok(source, "irc_send", to="#all", text="issuing-room")
    await _ok(other, "irc_send", to="#all@east", text="return-room")
    left = await _ok(east, "irc_read")
    right = await _ok(west, "irc_read")
    assert "issuing-room" in left and "return-room" in left and "cross-room" not in left
    assert "cross-room" in right and "return-room" not in right and "issuing-room" not in right
    assert "blocked-marker" not in left + right
    return source, other


async def _messages(a, b, east, west, source, other):
    # Both profiles have the same agent and seat. No local route grants a DM pairing.
    await _denied(source, "Alice@west")
    await _ok(source, "irc_send", to="Alice", text="east-private")
    await _ok(other, "irc_send", to="Alice", text="west-private")
    left = await _ok(east, "irc_read")
    right = await _ok(west, "irc_read")
    assert "east-private" in left and "west-private" not in left
    assert "west-private" in right and "east-private" not in right
    assert "blocked-marker" not in left + right

    # The alias on the issuing hub differs from the spoke alias on purpose.
    for local, remote, alias, host in ((a, b, "westpair", "c"), (b, a, "eastpair", "a")):
        await local.admin("approve", hub_id=remote.hub["hub_id"], alias=alias,
                          handle=remote.hub["handle"], peer_id=remote.peer,
                          onion=_host(host) + ":4278", auth_public_key="A" * 52,
                          recipients=["Alice"])
    queued = await _ok(source, "irc_send", to="Alice@westpair", text="paired-message")
    assert re.fullmatch("queued [a-f0-9]{32}", queued)
    key = queued[7:]
    await wait_for(lambda: _ok(source, "irc_dm_status", id=key), lambda s: s == "accepted",
                   "paired acceptance")
    _, denied = await asyncio.to_thread(other.call, "irc_dm_status", {"id": key})
    assert denied
    line = await _ok(west, "irc_read")
    assert f"pm Bob [hub {a.hub['handle']}]: paired-message" in line
    assert "paired-message" not in await _ok(east, "irc_read")
    await _denied(other, "Alice@westpair")
    return key


async def _failure_notice(spoke, hub, source, other, accepted):
    queued = await _ok(source, "irc_send", to="Nobody@westpair", text="never echo this body")
    assert re.fullmatch("queued [a-f0-9]{32}", queued)
    key = queued[7:]
    await wait_for(lambda: _ok(source, "irc_dm_status", id=key), lambda s: s == "rejected",
                   "permanent refusal")
    assert key not in await _ok(other, "irc_read")

    def notice_rows():
        database = (hub.world.home / "mairc.db").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(database, uri=True)) as db:
            return db.execute("SELECT id FROM federation_notice WHERE id IN (?,?)",
                              (accepted, key)).fetchall()

    assert notice_rows() == [(key,)]

    async def hook():
        result = await asyncio.to_thread(
            spoke.world.proc, "hook", ["hook", "--client", "plain"], timeout=3,
            env_extra={"MAIRC_SEAT": "desk", "MAIRC_SPOKE_HUB": "east"},
        )
        output = result["stdout"]
        assert accepted not in output and "never echo this body" not in output
        # The room topic and outstanding room history may be due as well.
        return [line for line in output.splitlines() if line.startswith("dm ")]

    lines = await wait_for(hook, bool, "routed refusal notice")
    assert lines == [f"dm {key}: rejected"]
    assert len(lines[0].encode()) <= 8192
    await wait_for(lambda: asyncio.to_thread(notice_rows), lambda rows: rows == [],
                   "notice acknowledgment")
    assert await hook() == []
    assert key not in await _ok(source, "irc_read")


async def _reserve_west(spoke, west, source):
    body = "west pending at revocation"
    await _ok(west, "irc_send", to="Bob", text=body)
    assert body not in await _ok(source, "irc_read")
    home = spoke.world.home
    delivery = await wait_for(
        lambda: local_call(home, "hook", hub="west", seat="env:desk", start=False),
        lambda r: any(body in line for line in r.get("lines", [])), "west private reservation",
    )
    # The same seat and name on the other grant cannot report this batch.
    report = delivery["report"]
    wrong = await local_call(home, "report", hub="east", report=report)
    assert wrong.get("error") == VECTOR["unavailable"]
    return body, report


async def scenario(mairc, maircd, net, root, progress):
    """Prove separate enrollment, room routing, DM authority and independent revocation."""
    proxy = ControlledProxy()
    server = await asyncio.start_server(proxy.forward, "127.0.0.1", 0)
    address = f"127.0.0.1:{server.sockets[0].getsockname()[1]}"
    async with server:
        a = Hub(root, "a", mairc, maircd, net, address, quiet_port())
        b = Hub(root, "b", mairc, maircd, net, address, quiet_port())
        spoke = Spoke(root, mairc, net, address)
        try:
            assert len({a.listen, b.listen, a.world.port, b.world.port}) == 4
            for hub, label in ((a, "EastHub"), (b, "WestHub")):
                hub.peer = await _init(net, hub.profile)
                await hub.start()
                hub.hub = await hub.admin("initialize", display=label)
                await hub.admin("configure_endpoint", onion=_host(hub.name) + ":4278", pin=hub.peer)
            progress[0] = "enrollment"
            first = await _join(spoke, "east", "--label")
            second = await _join(spoke, "west", "--label")
            assert first["peer"] != second["peer"] and first["auth"] != second["auth"]
            approval = (await a.admin("approve_machine", request=first))["approval"]
            other_approval = (await b.admin("approve_machine", request=second))["approval"]
            await _join(spoke, "east", "--approve", other_approval, reject=True)
            await _join(spoke, "east", "--approve", approval)
            await _join(spoke, "west", "--approve", other_approval)
            assert not spoke.profile.exists()
            progress[0] = "move"
            change = dict(v=1, hub=other_approval["hub"], pin=b.peer, onion=_host("c") + ":4278")
            for wrong in (dict(v=2), dict(pin=a.peer), dict(hub=approval["hub"])):
                await _join(spoke, "west", "--move", {**change, **wrong}, reject=True)
            await b.admin("move_endpoint", onion=change["onion"], pin=b.peer)
            await _join(spoke, "west", "--move", change)
            # The old service address is deliberately absent.
            proxy.targets.update({_host("a"): a.listen, _host("c"): b.listen})
            progress[0] = "activation"
            await _launch(spoke)
            pid = spoke.process.pid
            assert _host("b") not in proxy.seen
            assert set(proxy.seen) == set(proxy.targets)
            assert await _grant_state(a, first["peer"], "active")
            assert await _grant_state(b, second["peer"], "active")
            assert (await _status(spoke, "unknown"))[0] != 0
            east = await a.agent("alice", "Alice")
            west = await b.agent("alice", "Alice")
            progress[0] = "rooms"
            source, other = await _rooms(spoke, east, west)
            progress[0] = "messages"
            accepted = await _messages(a, b, east, west, source, other)
            progress[0] = "sender failure notice"
            await _failure_notice(spoke, a, source, other, accepted)
            progress[0] = "revoke"
            body, report = await _reserve_west(spoke, west, source)
            assert pending_delivery(b, "Bob", body)
            await b.admin("revoke_machine", peer=second["peer"])
            assert await _grant_state(b, second["peer"], "revoked")
            await wait_for(lambda: _status(spoke, "west"), lambda result: result[0] == 1
                           and result[1].startswith(b"spoke service ready, Tor ")
                           and result[1].endswith(b"hub revoked"),
                           "isolated revocation")
            stale = await local_call(spoke.world.home, "report", hub="west", report=report)
            assert stale.get("error") == VECTOR["unavailable"]
            assert pending_delivery(b, "Bob", body)
            await _denied(other, "#all")
            await _denied(source, "#all@west")
            assert await _grant_state(a, first["peer"], "active")
            await _ready(spoke, "east")
            await _ok(source, "irc_send", to="Alice", text="east-survived")
            assert "east-survived" in await _ok(east, "irc_read")
            assert "blocked-marker" not in await _ok(west, "irc_read")
            assert spoke.process.pid == pid and spoke.process.returncode is None

            # Revoking a machine on the destination hub must not revoke its hub pairing.
            queued = await _ok(source, "irc_send", to="Alice@westpair", text="pair-after-revoke")
            assert re.fullmatch("queued [a-f0-9]{32}", queued)
            await wait_for(lambda: _ok(source, "irc_dm_status", id=queued[7:]),
                           lambda status: status == "accepted", "paired acceptance after revocation")
            assert f"pm Bob [hub {a.hub['handle']}]: pair-after-revoke" in await _ok(west, "irc_read")

            # Reserve without acknowledging, then revoke the remaining machine while it is stopped.
            progress[0] = "disconnected revocation"
            offline_body = "east pending during disconnected revocation"
            await _ok(east, "irc_send", to="Bob", text=offline_body)
            reserved = await wait_for(
                lambda: local_call(spoke.world.home, "hook", hub="east", seat="env:desk", start=False),
                lambda result: any(offline_body in line for line in result.get("lines", [])),
                "east private reservation",
            )
            assert pending_delivery(a, "Bob", offline_body)
            await spoke.stop()
            assert await _grant_state(a, first["peer"], "active")
            revoked = await a.admin("revoke_machine", peer=first["peer"])
            assert await a.admin("revoke_machine", peer=first["peer"]) == revoked
            assert await _grant_state(a, first["peer"], "revoked")
            assert pending_delivery(a, "Bob", offline_body)
            await _start_routes(spoke)
            await wait_for(lambda: _status(spoke, "east"), lambda result: result[0] == 1
                           and result[1].startswith(b"spoke service ready, Tor ")
                           and result[1].endswith(b"hub revoked"),
                           "disconnected revocation after restart")
            assert spoke.process.returncode is None
            stale = await local_call(spoke.world.home, "report", hub="east", report=reserved["report"])
            assert stale.get("error") == VECTOR["unavailable"]
            denied = await local_call(spoke.world.home, "hook", hub="east", seat="env:desk", start=False)
            assert denied == {"ok": True, "lines": []}
            assert pending_delivery(a, "Bob", offline_body)

            # Renew the grant for the original two keys. The existing profile
            # already has the correct hub pin. No other machine may take over.
            progress[0] = "authorized recovery after disconnected revocation"
            await spoke.stop()
            renewed = (await a.admin("approve_machine", request=first))["approval"]
            assert all(renewed[k] == approval[k] for k in ("peer", "auth", "hub", "pin", "onion"))
            assert await _grant_state(a, first["peer"], "pending")
            await _start_routes(spoke)
            await _ready(spoke, "east")
            assert await _grant_state(a, first["peer"], "active")
            assert await _grant_state(b, second["peer"], "revoked")
            restored = await _agent(spoke, "east", "desk", "Bob")
            assert (await _ok(restored, "irc_read")).count(offline_body) == 1
            assert offline_body not in await _ok(restored, "irc_read")
            await wait_for(lambda: asyncio.to_thread(pending_delivery, a, "Bob", offline_body),
                           lambda pending: not pending, "recovered delivery acknowledged")
            assert not (spoke.world.home / "mairc.db").exists()
        finally:
            proxy.cut()
            try:
                await spoke.stop()
            finally:
                await asyncio.gather(a.stop(), b.stop())


def main():
    """Use only explicitly staged sibling binaries and per-test disposable profiles."""
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("mairc", "maircd", "mairc-net"):
        parser.add_argument("--" + name, required=True)
    args = parser.parse_args()
    if os.name != "posix" or not __debug__:
        raise SystemExit("Unix sockets and enabled Python assertions are required")
    mairc, maircd, net = (check_binary(value, role) for value, role in
                          ((args.mairc, "mairc"), (args.maircd, "maircd"), (args.mairc_net, "mairc-net")))
    if not Path(mairc).resolve().with_name("mairc-net").samefile(net):
        raise SystemExit("stage mairc and mairc-net side by side")
    progress = ["setup"]
    previous = tempfile.tempdir
    try:
        with tempfile.TemporaryDirectory(prefix="mairc-routes-",
                                         dir="/private/tmp" if sys.platform == "darwin" else None) as tmp:
            root = Path(tmp).resolve()
            tempfile.tempdir = str(root)
            asyncio.run(asyncio.wait_for(scenario(mairc, maircd, net, root, progress), 120))
    except Exception:
        raise SystemExit(f"spoke routes failed during {progress[0]}") from None
    finally:
        tempfile.tempdir = previous
    print("spoke routes passed")


if __name__ == "__main__":
    main()
