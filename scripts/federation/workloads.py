"""Controlled workloads for the disposable measurement worker only."""

import asyncio
import http.client
import json
import random
import re
import sqlite3
import time
from contextlib import closing
from pathlib import Path

CLOCK = time.monotonic_ns
BODY = "x" * 64
WRITER_NAMES = ("WriterA", "WriterB", "WriterC", "WriterD")


def _ms(start):
    return (CLOCK() - start) / 1_000_000


def roster(home, count, readers, seed, reserved=(), excluded_rooms=()):
    """Populate dormant room members offline and choose a repeatable reader subset."""
    db = home / "mairc.db"
    if db.exists():
        raise ValueError("expected empty profile")
    config = home / "config.json"
    config.write_text(json.dumps(dict(json.loads(config.read_text()),
                                      check_room_every=1, check_private_every=1,
                                      private_enabled=True, public_enabled=True,
                                      private_cooldown_s=0, public_cooldown_s=0)))
    schema = Path(__file__).resolve().parents[2] / "assets/sql/schema.sql"
    names = [f"Member{i:05}" for i in range(count - len(reserved))]
    now = time.time_ns() // 1_000_000
    with closing(sqlite3.connect(db)) as conn, conn:
        conn.executescript(schema.read_text())
        conn.executemany("INSERT INTO agent(name,last_seen_ms) VALUES(?,?)",
                         ((name, now) for name in reserved))
        conn.executemany("INSERT INTO agent(name,seat,last_seen_ms) VALUES(?,?,?)",
                         ((name, f"bench{i}", now) for i, name in enumerate(names)))
        conn.execute("INSERT INTO agent_room(name,room) SELECT name,'all' FROM agent")
        conn.executemany("DELETE FROM agent_room WHERE name=? AND room='all'",
                         ((name,) for name in excluded_rooms))
    return random.Random(seed).sample(names, min(readers, len(names)))


class Gate:
    """Route only explicitly mapped synthetic targets to the fixture on loopback."""

    def __init__(self, copy):
        """Create an empty route table and per-target outage controls."""
        self.copy = copy
        self.targets = {}
        self.paused = {}
        self.writers = {}
        self.attempts = 0

    def pause(self, host):
        """Cut established streams and hold new connections until released."""
        self.paused[host] = asyncio.Event()
        for writer in list(self.writers.get(host, ())):
            writer.close()

    def release(self, host):
        """Resume only this destination."""
        self.paused.pop(host).set()

    async def forward(self, reader, writer):
        """Accept only the fixture's exact SOCKS domain CONNECT shape."""
        self.attempts += 1
        upstream = None
        host = None
        try:
            async with asyncio.timeout(30):
                if await reader.readexactly(3) != bytes([5, 1, 0]):
                    return
                writer.write(bytes([5, 0]))
                await writer.drain()
                if await reader.readexactly(5) != bytes([5, 1, 0, 3, 62]):
                    return
                host = (await reader.readexactly(62)).decode("ascii")
                if host not in self.targets or await reader.readexactly(2) != (4278).to_bytes(2):
                    return
                if host in self.paused:
                    await self.paused[host].wait()
                remote, upstream = await asyncio.open_connection("127.0.0.1", self.targets[host])
                if host in self.paused:
                    return
                self.writers.setdefault(host, set()).update((writer, upstream))
                writer.write(bytes([5, 0, 0, 1, 127, 0, 0, 1, 0, 0]))
                await writer.drain()
            await asyncio.gather(self.copy(reader, upstream), self.copy(remote, writer))
        except (OSError, UnicodeError, asyncio.IncompleteReadError):
            pass
        finally:
            for stream in (writer, upstream):
                if stream:
                    self.writers.get(host, set()).discard(stream)
                    stream.close()


def _read_room(port, token, name):
    with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=3)) as conn:
        conn.request("POST", "/v1/hook", json.dumps({"name": name}),
                     {"Authorization": "Bearer " + token, "Content-Type": "application/json"})
        response = conn.getresponse()
        data = response.read(65536)
        return response.status == 200 and b"fanout-marker" in data


async def _rooms(args, rec, a, alice, readers):
    rec.change("quiet")
    for _ in range(args.samples):
        start = CLOCK()
        await a.hook("alice")
        rec.add("local_hook", _ms(start))
    rec.change("writer")
    start = CLOCK()
    for i in range(4 * args.samples):
        then = CLOCK()
        await asyncio.to_thread(alice.ok, "irc_send", {"to": "#all", "text": f"{i} {BODY}"})
        rec.add("room_write", _ms(then))
    seconds = _ms(start) / 1000
    rec.observe()
    record = rec.phases["writer"]
    delta = record["latest"]["messages"] - record["initial"]["messages"]
    record["committed_messages_per_s"] = delta / seconds
    assert delta == args.samples * 4
    rec.change("room")
    await asyncio.to_thread(alice.ok, "irc_send", {"to": "#all", "text": "fanout-marker"})
    token = a.world.token()
    pending = iter(readers)

    async def consumer():
        delivered = 0
        for name in pending:
            then = CLOCK()
            try:
                ok = await asyncio.to_thread(_read_room, a.world.port, token, name)
                delivered += int(ok)
                status = "ok" if ok else "failed"
            except TimeoutError:
                status = "timeout"
            except (OSError, http.client.HTTPException):
                status = "failed"
            rec.add("room_hook", _ms(then), status)
        return delivered

    start = CLOCK()
    successes = sum(await asyncio.gather(*(consumer() for _ in range(4))))
    rec.phases["room"].update(readers=len(readers), delivered=successes,
                              deliveries_per_s=successes * 1000 / _ms(start))


async def _contention(args, rec, a):
    """Time one bounded simultaneous application-write burst and its quiet tail."""
    clients = [await a.agent(f"writer{i}", name) for i, name in enumerate(WRITER_NAMES)]
    rec.change("contention")
    release = asyncio.Event()

    async def writer(client):
        await release.wait()
        for i in range(args.samples):
            start = CLOCK()
            try:
                _, error = await asyncio.to_thread(client.call, "irc_send", {"to":"#stress", "text":f"{i} {BODY}"})
                status = "failed" if error else "ok"
            except TimeoutError:
                status = "timeout"
            except Exception:
                # Fixture exceptions can contain private payloads; retain only a status.
                status = "failed"
            rec.add("contention_write", _ms(start), status)

    tasks = [asyncio.create_task(writer(client)) for client in clients]
    start = CLOCK()
    release.set()
    await asyncio.gather(*tasks)
    duration = _ms(start)
    rec.observe()
    record = rec.phases["contention"]
    delta = record["latest"]["messages"] - record["initial"]["messages"]
    responses = rec.samples["contention_write"]
    record.update(writers=len(clients), attempts=len(responses),
                  successful_responses=sum(status == "ok" for status, _ in responses),
                  committed_messages=delta, burst_ms=duration,
                  committed_messages_per_s=delta * 1000 / duration if duration else 0)
    rec.change("contention_settle")
    start = CLOCK()
    observed = []
    for index in range(4):
        if index:
            await asyncio.sleep(0.25)
        rec.observe()
        snap = rec.phases["contention_settle"].get("latest")
        if snap is not None:
            observed.append((snap["messages"], snap["queued"], snap["queued_bytes"]))
    rec.phases["contention_settle"].update(
        observations=len(observed), observation_window_ms=_ms(start),
        settled=len(observed) == 4 and len(set(observed)) == 1 and observed[-1][1:] == (0, 0))


async def _enqueue(rec, client, to, index):
    start = CLOCK()
    text, error = await asyncio.to_thread(client.call, "irc_send", {"to": to, "text": f"{index} {BODY}"})
    queued = CLOCK()
    status = "failed"
    if error and text == "outbound queue full":
        status = "refusal"
    elif not error and re.fullmatch("queued [0-9a-f]{32}", text):
        status = "ok"
    rec.add("enqueue", (queued - start) / 1_000_000, status)
    return (text[7:], queued) if status == "ok" else None


async def _accepted(rec, client, item, metric, *, pending_reply_ms=0):
    if not item:
        rec.add(metric, None, "missing")
        return False
    key, queued = item
    deadline = CLOCK() + (20_000 + pending_reply_ms) * 1_000_000
    while CLOCK() < deadline:
        start = CLOCK()
        text, error = await asyncio.to_thread(client.call, "irc_dm_status", {"id": key})
        rec.add("status_probe", _ms(start), "failed" if error else "ok")
        if text == "accepted":
            rec.add(metric, _ms(queued))
            return True
        if error or text in ("rejected", "expired", "unconfirmed"):
            rec.add(metric, _ms(queued), "refusal" if text == "rejected" else "failed")
            return False
        await asyncio.sleep(0.05)
    rec.add(metric, _ms(queued), "timeout")
    return False


async def _paired(args, rec, alice):
    # The default pair refills one token every 2 s. Wait after each observed
    # acceptance, outside both measured spans. Leave a full bucket for faults.
    rec.change("paired")
    stage = rec.phases["paired"]
    stage["pacing_ms"] = 0
    for i in range(args.samples + 1):
        metric = "cold_queued_accepted" if i == 0 else "repeat_queued_accepted"
        if not await _accepted(rec, alice, await _enqueue(rec, alice, "Bob@cat", i), metric):
            raise RuntimeError("paired delivery failed")
        if i < args.samples or args.faults:
            then = CLOCK()
            await asyncio.sleep(2.01)
            stage["pacing_ms"] += _ms(then)


async def _faults(args, rec, fixture, a, alice):
    rec.change("offline")
    target = fixture._host("b")
    rec.proxy.pause(target)
    backlog = [await _enqueue(rec, alice, "Bob@cat", i) for i in range(9)]
    rec.observe()
    outcomes = [status for status, _ in rec.samples["enqueue"][-9:]]
    rec.phases["offline"]["refusals"] = outcomes.count("refusal")
    rec.phases["offline"]["quota_ok"] = outcomes == ["ok"] * 8 + ["refusal"]
    carol = await a.agent("carol", "Carol")
    healthy = await _enqueue(rec, carol, "Alice@owl", 0)
    if not await _accepted(rec, carol, healthy, "healthy_beside_slow"):
        raise RuntimeError("healthy delivery failed")
    rec.change("recovery")
    rec.proxy.release(target)
    for item in filter(None, backlog):
        if not await _accepted(rec, alice, item, "drain_accepted"):
            raise RuntimeError("incomplete drain")
    rec.observe()
    if rec.phases["recovery"]["latest"]["queued"]:
        raise RuntimeError("pending after drain")
    rec.change("loss")
    before = rec.phases["loss"]["initial"]["receipts"]
    await a.stop()
    a.net, marker, allow = fixture.drop_first_reply_wrapper(rec.root, args.net)
    await a.start()
    alice = await a.agent("alice", "Alice")
    lost = await _enqueue(rec, alice, "Bob@cat", 42)
    assert lost
    async with asyncio.timeout(20):
        while not marker.exists():
            await asyncio.sleep(0.025)
    await a.stop()
    a.net = args.net
    allow.touch(mode=0o600)
    await a.start()
    alice = await a.agent("alice", "Alice")
    # The first owner committed a 30 s reply deadline before handing out
    # the payload. The restarted owner must honor it before attempting replay.
    # Keep the entire wait in the reported queued-to-acceptance duration.
    assert await _accepted(rec, alice, lost, "retry_accepted", pending_reply_ms=30_000)
    rec.observe()
    assert rec.phases["loss"]["latest"]["receipts"] == before + 1
    return alice


async def _spokes(args, rec, fixture, a, alice, spokes):
    import test_spoke_end_to_end as s

    rec.change("spokes")
    host = fixture._host("a")
    await a.admin("configure_endpoint", onion=host + ":4278", pin=a.peer)
    for i in range(args.spokes):
        spoke = s.Spoke(rec.root, args.mairc, args.net, a.proxy)
        assert spoke.world.home.resolve().is_relative_to(rec.root)
        spokes.append(spoke)
        code, request = await s.command(args.net, ["join-request", spoke.profile, f"desk{i}"],
                                        spoke.env, spoke.world.work)
        assert code == 0
        approval = (await a.admin("approve_machine", request=json.loads(request)))["approval"]
        code, _ = await s.command(args.net, ["join-approve", spoke.profile], spoke.env,
                                  spoke.world.work, json.dumps(approval).encode() + b"\n")
        assert code == 0

    async def start_one(i, spoke):
        start = CLOCK()
        await spoke.start()
        rec.add("spoke_cold_ready", _ms(start))
        client = await spoke.agent(f"desk{i}", f"Remote{i}")
        for _ in range(args.samples):
            start = CLOCK()
            await asyncio.to_thread(client.ok, "irc_read")
            rec.add("spoke_warm_read", _ms(start))

    async def deliver(i, spoke, marker, origin=None):
        start = origin or CLOCK()
        while _ms(start) < 20000:
            then = CLOCK()
            text, _ = await spoke.hook(f"desk{i}")
            if marker in text:
                rec.add("buffered_hook", _ms(then))
                if origin:
                    rec.add("reconnect_first_delivery", _ms(origin))
                return
            if not text:
                rec.add("empty_hook", _ms(then))
            await asyncio.sleep(0.1)
        rec.add("reconnect_first_delivery" if origin else "buffered_hook", _ms(start), "timeout")

    async def send_all(marker):
        for i in range(len(spokes)):
            await asyncio.to_thread(alice.ok, "irc_send", {"to": f"Remote{i}", "text": marker})

    await asyncio.gather(*(start_one(i, spoke) for i, spoke in enumerate(spokes)))
    await send_all("buffer-marker")
    await asyncio.gather(*(deliver(i, spoke, "buffer-marker") for i, spoke in enumerate(spokes)))
    rec.change("reconnect")
    rec.proxy.pause(host)
    await send_all("reconnect-marker")
    origin = CLOCK()
    rec.proxy.release(host)
    await asyncio.gather(*(deliver(i, spoke, "reconnect-marker", origin)
                           for i, spoke in enumerate(spokes)))


async def run(args, rec):
    """Drive staged public interfaces while the parent enforces resource limits."""
    import test_federation_end_to_end as fixture
    from test_net_service import _copy

    rec.proxy = Gate(_copy)
    server = await asyncio.start_server(rec.proxy.forward, "127.0.0.1", 0)
    address = f"127.0.0.1:{server.sockets[0].getsockname()[1]}"
    hubs = []
    spokes = []

    async def monitor():
        while True:
            await asyncio.sleep(0.25)
            rec.observe()

    sampler = asyncio.create_task(monitor())
    aliases = ("frog", "cat", "owl") if args.faults else ("frog", "cat")
    reserved = [["Alice"] + (["Carol"] if args.faults else []) +
                (list(WRITER_NAMES) if args.contention else []), ["Bob"], ["Alice"]]
    async with server:
        try:
            for i, alias in enumerate(aliases):
                letter = "abc"[i]
                hub = fixture.Hub(rec.root, letter, args.mairc, args.maircd, args.net,
                                  address, fixture.quiet_port())
                hubs.append(hub)
                assert hub.world.home.resolve().is_relative_to(rec.root)
                count = args.agents - (args.spokes if i == 0 else 0)
                chosen = roster(hub.world.home, count, args.readers, args.seed, reserved[i],
                                WRITER_NAMES if i == 0 and args.contention else ())
                if i == 0:
                    readers = chosen
                hub.peer = await fixture._init(args.net, hub.profile)
                while hub.listen == hub.world.port:
                    hub.listen = fixture.quiet_port()
                rec.proxy.targets[fixture._host(letter)] = hub.listen
                await hub.start()
                hub.hub = await hub.admin("initialize", display=alias.title() + "Hub")
                rec.homes.append(hub.world.home)

            a = hubs[0]
            for i, remote in enumerate(hubs[1:], 1):
                for local, other, alias in ((a, remote, aliases[i]), (remote, a, aliases[0])):
                    await local.admin("approve", hub_id=other.hub["hub_id"], alias=alias,
                                      handle=other.hub["handle"], peer_id=other.peer,
                                      onion=fixture._host(other.name) + ":4278",
                                      auth_public_key="A" * 52, recipients=["Alice", "Bob", "Carol"])
            alice = await a.agent("alice", "Alice")
            await hubs[1].agent("bob", "Bob")
            if args.faults:
                await hubs[2].agent("alice", "Alice")
            if args.spokes:
                await _spokes(args, rec, fixture, a, alice, spokes)
                await asyncio.gather(*(spoke.stop() for spoke in spokes))
                spokes.clear()
            await _rooms(args, rec, a, alice, readers)
            if args.contention:
                await _contention(args, rec, a)
            await _paired(args, rec, alice)
            if args.faults:
                alice = await _faults(args, rec, fixture, a, alice)
            rec.observe()
            assert rec.phases[rec.phase]["latest"]["agents"] == args.agents * len(hubs)
        finally:
            sampler.cancel()
            await asyncio.gather(sampler, return_exceptions=True)
            rec.change("shutdown")
            rec.homes.clear()
            await asyncio.gather(*(spoke.stop() for spoke in spokes))
            await asyncio.gather(*(hub.stop() for hub in hubs))
