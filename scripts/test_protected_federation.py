#!/usr/bin/env python3
"""Test staged protected DM clients and isolated loopback federation profiles."""

import argparse
import asyncio
import json
import os
import secrets
import shutil
import socket
import sqlite3
import tempfile
from contextlib import closing
from pathlib import Path

from federation import migrate
from parity import Bins, Run, check_binary, child_env, quiet_port
from test_federation_end_to_end import (
    Hub,
    _host,
    _Proxy,
    drop_first_reply_wrapper,
    wait_for,
)
from test_federation_paths import _listening, _operator, _paths
from test_spoke_end_to_end import Spoke, command

MODERN = {"io.modelcontextprotocol/protocolVersion": "2026-07-28",
          "io.modelcontextprotocol/clientCapabilities": {}}
MARKER = "protected-federation-fixture-" + "🟩" * 220 + '"' * 220


def _rows(hub, statement, values=()):
    path = (hub.world.home / "mairc.db").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(path, uri=True)) as database:
        return database.execute(statement, values).fetchall()


def _names(hub, name):
    (row,) = _rows(hub, """
        SELECT c.agent FROM conversation_v1 c JOIN agent a ON a.seat=c.seat WHERE a.name=?
    """, (name,))
    return row[0]


def _private_file(path, body):
    path.touch(mode=0o600, exist_ok=False)
    path.write_bytes(body)


def _vault(directory):
    directory.mkdir(mode=0o700)
    _private_file(directory / "mairc-vault", secrets.token_bytes(32))
    return str(directory)


def _env(world, credential_dir, **extra):
    return child_env(world.home, world.work, {
        "CREDENTIALS_DIRECTORY": credential_dir,
        "XDG_CONFIG_HOME": str(world.work),
        "XDG_DATA_HOME": str(world.work),
        "XDG_STATE_HOME": str(world.work),
        "XDG_RUNTIME_DIR": str(world.work),
        **extra,
    })


async def _client(world, name, credential_dir, pin=None, *, profile=None):
    options = {
        "MAIRC_MANAGED_CLI": "bot",
        "MAIRC_CONVERSATION_ID": profile or ("fixture-" + name.lower()),
        "MAIRC_PRIVATE": "required",
    }
    if pin:
        options["MAIRC_PROTECTED_PAIRS"] = pin
    client = await asyncio.to_thread(world.stdio, name.lower(),
                                     _env(world, credential_dir, **options))
    await asyncio.to_thread(client.initialize)
    assert await asyncio.to_thread(client.join, {"name": name}) == f"you are {name}"
    return client


async def _keys(binary, world, credential_dir, *args, document=None):
    payload = b"" if document is None else json.dumps(document).encode()
    code, result = await command(binary, ["keys", *args],
                                 _env(world, credential_dir), world.work, payload)
    assert code == 0, f"keys {args[0]} failed"
    return json.loads(result)


async def _trust(binary, origin, target):
    origin_world, origin_credentials, origin_id, _ = origin
    target_world, target_credentials, target_id, target_name = target
    card = await _keys(binary, target_world, target_credentials, "public", target_id, target_name)
    await _keys(binary, origin_world, origin_credentials, "trust", origin_id, card["fingerprint"],
                document=card)


async def _pin(binary, hub):
    code, out = await command(binary, ["init", hub.profile], child_env(hub.world.home, hub.world.work),
                              hub.world.work)
    assert code == 0
    return out.decode().strip()


async def _pair(local, peer, alias, legacy_target):
    route = await local.admin("approve", hub_id=peer.hub["hub_id"], alias=alias,
                              handle=peer.hub["handle"], peer_id=peer.peer,
                              onion=_host(peer.name) + ":4278",
                              auth_public_key="A" * 52, recipients=[legacy_target])
    return {**route, "peer_id": peer.peer}


async def _path(mode, net, a, b, ab, ba):
    if mode == "direct":
        port = quiet_port()
        address = f"127.0.0.1:{port}"
        offer = json.loads(await _operator(net, b, "direct-offer",
                                          {"hub_id": b.hub["hub_id"], "recipient_peer": a.peer,
                                           "address": address, "lifetime_secs": 600}))
        await _paths(net, a, direct={"peers": [{"pair": ab, "accept": False, "offer": offer}]})
        await _paths(net, b, direct={"listen": address, "peers": [{"pair": ba, "accept": True}]})
        return port
    if mode == "iroh-direct":
        with socket.socket(type=socket.SOCK_DGRAM) as x, socket.socket(type=socket.SOCK_DGRAM) as y:
            for listener in (x, y):
                listener.bind(("127.0.0.1", 0))
            addresses = [f"127.0.0.1:{sock.getsockname()[1]}" for sock in (x, y)]
        identities = await asyncio.gather(*(_operator(net, hub, "iroh-init") for hub in (a, b)))
        for i, (hub, pair) in enumerate(((a, ab), (b, ba))):
            await _paths(net, hub, iroh={
                "endpoint_id": identities[i], "allow_direct": True, "bind": addresses[i],
                "peers": [{"pair": pair, "endpoint_id": identities[1-i], "direct": addresses[1-i]}],
            })
    return None


async def _relay(net, root, a, b, ab, ba, upgrade):
    profile = root / "relay"
    code, out = await command(net, ["init", profile], child_env(a.world.home, a.world.work),
                              a.world.work)
    assert code == 0
    process = await asyncio.create_subprocess_exec(
        net, "relay", str(profile), env=child_env(a.world.home, a.world.work), cwd=a.world.work,
        stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.DEVNULL,
    )
    try:
        config = {"listen": "127.0.0.1:0", "peers": [a.peer, b.peer]}
        process.stdin.write(json.dumps(config).encode() + b"\n")
        await process.stdin.drain()
        line = await asyncio.wait_for(process.stdout.readline(), 5)
        assert line.startswith(b"ready 127.0.0.1:")
        address = line.decode().split()[1]
        ports = [quiet_port(), quiet_port()]
        while ports[0] == ports[1]:
            ports[1] = quiet_port()
        for i, (hub, pair) in enumerate(((a, ab), (b, ba))):
            route = {"pair": pair}
            if upgrade:
                route["dcutr"] = {"listen": f"127.0.0.1:{ports[i]}",
                                  "advertise": f"127.0.0.1:{ports[i]}",
                                  "remote": f"127.0.0.1:{ports[1-i]}"}
            await _paths(net, hub, relay={"relay_id": out.decode().strip(), "address": address,
                                         "peers": [route]})
        return process
    except BaseException:
        process.kill()
        await process.wait()
        raise


async def _enroll(net, hub, spoke):
    await hub.admin("configure_endpoint", onion=_host(hub.name) + ":4278", pin=hub.peer)
    code, out = await command(net, ["join-request", spoke.profile, "fixture"],
                              spoke.env, spoke.world.work)
    assert code == 0
    enrolled = json.loads(out)
    approval = (await hub.admin("approve_machine", request=enrolled))["approval"]
    code, _ = await command(net, ["join-approve", spoke.profile], spoke.env, spoke.world.work,
                            json.dumps(approval).encode() + b"\n")
    assert code == 0
    await spoke.start()
    return enrolled["peer"]


async def _send(client, recipient, marker):
    reply = await asyncio.to_thread(client.request, "tools/call", {
        "name": "irc_send", "arguments": {"to": recipient, "text": marker}, "_meta": MODERN,
    })
    return reply.get("result", {}).get("structuredContent", {})


def _snapshot_queue(root, hub, message_id, saved, *, outbound):
    """Verify an offline copy independently before resuming the real queue."""
    role = "outbox" if outbound else "inbox"
    snapshot = root / f"{role}-snapshot"
    restored = root / f"{role}-restored"
    migrate.backup(hub.world.home, snapshot)
    migrate.restore(snapshot, restored)
    uri = (restored / "mairc.db").as_uri() + "?mode=ro"
    with closing(sqlite3.connect(uri, uri=True)) as db:
        query = ("SELECT envelope FROM fed_protected_outbox_v2 WHERE id=? AND state='queued'"
                 if outbound else
                 "SELECT envelope FROM protected_mail_v1 WHERE id=? AND state='pending'")
        assert db.execute(query, (message_id,)).fetchall() == [(saved,)]
        assert not db.execute("PRAGMA foreign_key_check").fetchall()
    for item in restored.rglob("*"):
        if item.is_file():
            assert MARKER[:60].encode() not in item.read_bytes()


async def _no_plaintext(*hubs):
    first = MARKER[:60].encode()
    for hub in hubs:
        for name in ("mairc.db", "mairc.db-wal", "mairc.db-shm", "daemon.log"):
            path = hub.world.home / name
            if path.is_file():
                assert first not in path.read_bytes(), "payload reached a hub file"


async def _ordinary_pair(a, b, legacy_a, legacy_b):
    # Ordinary traffic shares the pair without ever using the protected mailbox.
    first_client = await a.agent("legacy-left", legacy_a)
    second_client = await b.agent("legacy-right", legacy_b)
    result = await asyncio.to_thread(first_client.ok, "irc_send",
                                     {"to": f"{legacy_b}@east", "text": "v1 synthetic coexistence"})
    assert result.startswith("queued ")
    legacy_id = result.removeprefix("queued ")
    receipt = await wait_for(
        lambda: asyncio.to_thread(first_client.ok, "irc_dm_status", {"id": legacy_id}),
        lambda state: state != "queued", "ordinary DM/1 receipt",
    )
    assert receipt == "accepted", "ordinary DM/1 was not accepted"
    await wait_for(lambda: asyncio.to_thread(second_client.ok, "irc_read"),
                   lambda lines: "v1 synthetic coexistence" in lines, "ordinary DM/1")


async def _dm1_peer(a, b, spoke, alice, proxy, dm1_net):
    """Swap only the peer transport and prove version refusal stays scoped to DM/2."""
    await spoke.stop()
    await b.stop()
    b.net = dm1_net
    await b.start()
    proxy.seen.clear()
    response = await _send(alice, "Bob@east", MARKER)
    assert response["outcome"] == "queued"
    message_id = response["federationMessageId"]
    state = await wait_for(
        lambda: asyncio.to_thread(alice.ok, "irc_dm_status", {"id": message_id}),
        lambda value: value != "queued", "version rejection from DM/1-only peer",
    )
    assert state == "rejected", "DM/1-only peer did not refuse DM/2"
    assert _host("b") in proxy.seen, "the attempt never reached the old network process"
    assert _rows(a, "SELECT state,envelope FROM fed_protected_outbox_v2 WHERE id=?",
                 (message_id,)) == [("rejected", None)]
    assert not _rows(a, "SELECT 1 FROM federation_outbox")
    assert not _rows(b, "SELECT 1 FROM federation_inbox_receipt")
    # A rejected first message may leave the lazy protected mailbox uncreated.
    if _rows(b, "SELECT 1 FROM sqlite_schema WHERE type='table' AND name='protected_mail_v1'"):
        assert not _rows(b, "SELECT 1 FROM protected_mail_v1")
    await _no_plaintext(a, b)


async def _convert_waiting(root, mairc, hub):
    """Change database providers with an unacknowledged paired message still on disk."""
    credentials = root / ("database-" + hub.name)
    credentials.mkdir(mode=0o700)
    for name in ("mairc-database", "mairc-database-recovery"):
        _private_file(credentials / name, secrets.token_bytes(32))
    env = _env(hub.world, str(credentials))
    for version, action in enumerate(("enable", "rotate", "restore"), 1):
        if action == "restore":
            (credentials / "mairc-database").write_bytes(secrets.token_bytes(32))
        code, out = await command(mairc, ["database", action], env, hub.world.work)
        assert code == 0 and f"key version {version}".encode() in out, f"{hub.name} {action}"
    code, out = await command(mairc, ["database", "status"], env, hub.world.work)
    assert code == 0 and b"SQLCipher" in out
    # Keep the recovery credential offline while the daemon is running.
    (credentials / "mairc-database-recovery").rename(root / ("offline-" + hub.name))
    return credentials


def _check_cipher(hub, saved):
    """Check live and backup files for exposed envelope, protected and ordinary text."""
    home = hub.world.home
    snapshots = list(home.glob("database-backup-*/mairc.db"))
    assert len(snapshots) == 3
    for path in [home / "mairc.db", *snapshots]:
        data = path.read_bytes()
        assert data and not data.startswith(b"SQLite format 3")
    for path in home.rglob("mairc.db*"):
        if path.is_file():
            data = path.read_bytes()
            assert saved[:128] not in data and MARKER[:60].encode() not in data
            assert b"v1 synthetic coexistence" not in data


async def scenario(root, mairc, maircd, net, mode, dm1_net=None, *, convert=False):
    """Test paired retries and same-hub spoke delivery using fresh keys and Noise pins."""
    proxy = _Proxy()
    proxy_server = await asyncio.start_server(proxy.forward, "127.0.0.1", 0)
    address = f"127.0.0.1:{proxy_server.sockets[0].getsockname()[1]}"
    first, second = quiet_port(), quiet_port()
    while second == first:
        second = quiet_port()
    a = Hub(root, "a", mairc, maircd, net, address, first)
    b = Hub(root, "b", mairc, maircd, net, address, second)
    spoke = Spoke(root, mairc, net, address)
    http = Run(Bins(mairc, mairc, mairc, mairc), "client", root / "logs",
               settings={"listen": f"127.0.0.1:{a.world.port}"})
    a_credentials = _vault(root / "a-keys")
    b_credentials = _vault(root / "b-keys")
    c_credentials = _vault(root / "c-keys")
    if dm1_net is None:
        a.net, lost, release = drop_first_reply_wrapper(root, net)
    relay = None
    service_a = service_b = None
    try:
        # Stop accepting first. Waiting for the proxy before stopping the spoke
        # would keep its live connection open on an early assertion failure.
        with closing(proxy_server):
            a.peer, b.peer = await asyncio.gather(_pin(net, a), _pin(net, b))
            proxy.targets.update({_host("a"): a.listen, _host("b"): b.listen})
            await asyncio.gather(a.start(), b.start())
            a.hub = await a.admin("initialize", display="Origin")
            b.hub = await b.admin("initialize", display="Destination")
            # Each approval grants delivery to a local name on that hub.
            legacy_a, legacy_b = "LegacyOne", "LegacyTwo"
            ab = await _pair(a, b, "east", legacy_a)
            ba = await _pair(b, a, "west", legacy_b)
            port = await _path(mode, net, a, b, ab, ba)
            if mode.startswith("circuit"):
                relay = await _relay(net, root, a, b, ab, ba, mode == "circuit-dcutr")
            if mode != "tor":
                await asyncio.gather(a.stop(), b.stop())
                await asyncio.gather(a.start(), b.start())
            if port:
                await wait_for(lambda: _listening(port), bool, "protected direct listener")
            # HTTP and Tor clients use profiles that have no hub key or database.
            _private_file(http.home / "token", (a.world.home / "token").read_bytes())
            peer = await _enroll(net, b, spoke)
            bob = await _client(spoke.world, "Bob", b_credentials)
            spoke.clients.append(bob)
            # Pin two different agents called Alice, one on each hub. A remote
            # sender must never render as a bare name that routes to local Alice.
            neighbor = await _client(b.world, "Alice", c_credentials)
            b.clients.append(neighbor)
            local = (await a.admin("protected_conversation"))["conversation"]
            assert local is None  # Initialization alone must not select a client identity.
            remote = (await b.admin("protected_conversation"))["conversation"]
            pin = f"east={ab['hub_id']}:{remote}"
            alice = await _client(http, "Alice", a_credentials, pin)
            local = (await a.admin("protected_conversation"))["conversation"]
            alice_info = (http, a_credentials, _names(a, "Alice"), "Alice")
            bob_info = (spoke.world, b_credentials, _names(b, "Bob"), "Bob")
            neighbor_info = (b.world, c_credentials, _names(b, "Alice"), "Alice")
            for origin, target in ((alice_info, bob_info), (bob_info, alice_info),
                                   (neighbor_info, bob_info), (bob_info, neighbor_info)):
                await _trust(mairc, origin, target)

            assert not await _send(alice, "Bob@east", MARKER), "disabled pair accepted"
            await a.admin("protected_pair", alias="east", conversation=remote, recipients=[])
            await b.admin("protected_pair", alias="west", conversation=local,
                          recipients=[bob_info[2]])
            if dm1_net is not None:
                await _dm1_peer(a, b, spoke, alice, proxy, dm1_net)
                await _ordinary_pair(a, b, legacy_a, legacy_b)
                await _no_plaintext(a, b)
                return
            proxy.seen.clear()
            response = await _send(alice, "Bob@east", MARKER)
            assert response["outcome"] == "queued"
            message_id = response["federationMessageId"]
            status = lambda client: asyncio.to_thread(client.ok, "irc_dm_status", {"id": message_id})
            await wait_for(lambda: asyncio.to_thread(lost.exists), bool, "lost protected receipt")
            assert await status(alice) == "queued"
            if mode != "tor":
                assert _host("b") not in proxy.seen, "optional route was unavailable before the fixture cut"
            [(saved, digest)] = _rows(a, "SELECT envelope,digest FROM fed_protected_outbox_v2 WHERE id=?",
                                      (message_id,))
            [(inbox_bytes,)] = _rows(b, "SELECT envelope FROM protected_mail_v1 WHERE id=?", (message_id,))
            assert inbox_bytes == saved and MARKER[:60].encode() not in saved
            await _no_plaintext(a, b)

            assert await asyncio.to_thread(bob.join, {"name": "Quartz"}) == "you are Quartz"
            impostor = await b.agent("unmanaged-bob", "Bob")
            assert MARKER not in await asyncio.to_thread(impostor.ok, "irc_read")
            await asyncio.to_thread(alice.close)
            await a.stop()
            if mode in ("tor", "direct") and not convert:
                await asyncio.to_thread(_snapshot_queue, root, a, message_id, saved, outbound=True)
            if mode != "tor":
                await spoke.stop()
                await b.stop()
                if mode == "direct" and not convert:
                    await _keys(mairc, b.world, c_credentials, "stop")
                    await asyncio.to_thread(_snapshot_queue, root, b, message_id, saved, outbound=False)
                if convert:
                    service_a = await _convert_waiting(root, mairc, a)
                    service_b = await _convert_waiting(root, mairc, b)
                b.paths = None
                await b.start(database_credentials=service_b)
                await spoke.start()
                bob = await _client(spoke.world, "Quartz", b_credentials, profile="fixture-bob")
                spoke.clients.append(bob)
            release.touch(mode=0o600)
            proxy.seen.clear()
            await a.start(database_credentials=service_a)
            alice = await _client(http, "Alice", a_credentials, pin)
            await wait_for(lambda: status(alice), lambda current: current == "accepted", "bound receipt")
            assert _host("b") in proxy.seen
            # Only the ordinary scenario can inspect DB rows with stock SQLite.
            # Both scenarios must settle the original ID and drain exactly one PM.
            if not convert:
                [(after, attempts, envelope)] = _rows(a, """
                    SELECT digest,attempts,envelope FROM fed_protected_outbox_v2 WHERE id=?
                """, (message_id,))
                assert after == digest and attempts >= 2 and envelope is None
                assert _rows(b, "SELECT count(*) FROM protected_mail_v1 WHERE id=?", (message_id,)) == [(1,)]
            lines = await asyncio.to_thread(bob.ok, "irc_read")
            assert lines == f"pm Alice [remote {local}]: {MARKER}", "remote attribution missing"
            assert MARKER not in await asyncio.to_thread(bob.ok, "irc_read")
            if not convert:
                assert _rows(b, "SELECT state,envelope FROM protected_mail_v1 WHERE id=?", (message_id,)) == [
                    ("delivered", None)
                ]
            await _no_plaintext(a, b)

            # Send a same-hub envelope to the renamed recipient over the enrolled spoke.
            if mode != "tor":
                neighbor = await _client(b.world, "Alice", c_credentials)
                b.clients.append(neighbor)
            bob_info = (spoke.world, b_credentials, bob_info[2], "Quartz")
            await _trust(mairc, neighbor_info, bob_info)
            local_send = await _send(neighbor, "Quartz", MARKER)
            assert local_send["outcome"] == "sent"
            lines = await asyncio.to_thread(bob.ok, "irc_read")
            assert lines == f"pm Alice: {MARKER}", "unexpected local attribution"
            assert MARKER not in await asyncio.to_thread(bob.ok, "irc_read")
            await _no_plaintext(a, b)
            await b.admin("revoke_machine", peer=peer)
            assert not await _send(bob, "Alice", "revoked-machine refusal")

            await _ordinary_pair(a, b, legacy_a, legacy_b)
            if convert:
                for hub in a, b:
                    _check_cipher(hub, saved)
    finally:
        for client in http.stdio_clients:
            await asyncio.to_thread(client.close)
        await asyncio.gather(a.stop(), b.stop(), spoke.stop())
        if relay is not None and relay.returncode is None:
            relay.stdin.close()
            await asyncio.wait_for(relay.wait(), 5)
        for world, credentials in ((http, a_credentials), (spoke.world, b_credentials),
                                   (b.world, c_credentials)):
            await command(mairc, ["keys", "stop"], _env(world, credentials), world.work)
        for world in (a.world, b.world, spoke.world, http):
            shutil.rmtree(world.dir, ignore_errors=True)
        await asyncio.wait_for(proxy_server.wait_closed(), 5)


def main():
    """Run one staged Linux scenario with separate client and daemon homes."""
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("mairc", "maircd", "mairc-net"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--transport", choices=("tor", "direct", "circuit", "circuit-dcutr", "iroh-direct"), default="tor")
    parser.add_argument("--dm1-peer-net", help="substitute an rc12 DM/1-only network child after pairing")
    parser.add_argument("--convert-pending", action="store_true",
                        help="enable and recover SQLCipher on both hubs during the direct-path cut")
    args = parser.parse_args()
    if args.convert_pending and args.transport != "direct":
        parser.error("--convert-pending requires --transport direct")
    if args.dm1_peer_net and args.transport != "tor":
        parser.error("--dm1-peer-net uses the loopback Tor stand-in")
    if os.name != "posix":
        raise SystemExit("fixture requires Unix operator sockets")
    with tempfile.TemporaryDirectory(prefix="mairc-pdm-") as temp:
        asyncio.run(asyncio.wait_for(
            scenario(Path(temp).resolve(), check_binary(args.mairc, "--mairc"),
                     check_binary(args.maircd, "--maircd"), check_binary(args.mairc_net, "--mairc-net"),
                     args.transport, check_binary(args.dm1_peer_net, "--dm1-peer-net")
                     if args.dm1_peer_net else None, convert=args.convert_pending),
            160,
        ))
    if args.convert_pending:
        print("paired DM recovered after both hubs converted, rotated and restored pending database state")
    elif args.dm1_peer_net:
        print("DM/1-only peer rejected DM/2, then accepted ordinary mail")
    else:
        print(f"protected federation passed over {args.transport} with an enrolled spoke client")


if __name__ == "__main__":
    main()
