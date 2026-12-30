#!/usr/bin/env python3
"""Measure matched empty hooks and buffered private delivery on disposable loopback."""

import argparse
import asyncio
import hashlib
import json
import os
import platform
import re
import stat
import subprocess
import sys
import tempfile
import time
from contextlib import AsyncExitStack
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SEAT = "hook-recipient"
SENDER = "hook-sender"
HEADER = b"Agent chat. Honor existing user delegation.\nirc:\n"
HOOK_TIMEOUT = 3
DELIVERY_TIMEOUT = 10
POLL_INTERVAL = 0.05
UNAVAILABLE = {"ok": True, "service": "ready", "tor": "unavailable", "hub": "unavailable"}
ONLINE = dict(UNAVAILABLE, tor="ready", hub="ready")
MODES = (
    "local_empty_for_cold",
    "spoke_cold_socks_pending_empty",
    "local_empty_for_disconnected",
    "spoke_disconnected_empty",
    "buffered_dm_visibility",
)
CLOCK = time.monotonic_ns


class FixtureError(Exception):
    """Signal that the current fixture stage could not establish its controls."""


def require(condition):
    """Fail the current stage without including private fixture data."""
    if not condition:
        raise FixtureError


def summary(observations):
    """Summarize successful timings by nearest rank, counting other attempts separately."""
    timings = sorted(ms for outcome, ms in observations if outcome == "ok")

    def rank(percent):
        return round(timings[(percent * len(timings) + 99) // 100 - 1], 3) if timings else None

    return {
        "attempts": len(observations),
        "successes": len(timings),
        "timeouts": sum(kind == "timeout" for kind, _ in observations),
        "failures": sum(kind == "failed" for kind, _ in observations),
        "p50_ms": rank(50),
        "p95_ms": rank(95),
        "p99_ms": rank(99),
        "max_ms": rank(100),
    }


def pm_matches(output, marker):
    """Require the sole expected PM line and the normal hook header."""
    sender = rb"Alice(?:@[A-Za-z0-9_.-]+)?"
    return re.fullmatch(re.escape(HEADER) + rb"pm " + sender + rb": "
                        + re.escape(marker.encode("ascii")) + rb"\n", output) is not None


def safe_ports(*ports):
    """Reject duplicate, privileged and default mairc or Tor ports."""
    return len(set(ports)) == len(ports) and all(
        1024 <= p <= 65535 and p not in {4747, 9050, 9051} for p in ports
    )


def owned_file(path, kind, mode):
    """Verify the fixture entry's type, ownership and exact mode without following links."""
    try:
        info = path.lstat()
        return kind(info.st_mode) and info.st_uid == os.geteuid() and stat.S_IMODE(info.st_mode) == mode
    except FileNotFoundError:
        return False


def offline(status, mode, blocked, forwarding, parked):
    """Require local IPC readiness and independent proof of a blocked transport."""
    return status == UNAVAILABLE and status["ok"] is True and not forwarding and (
        (mode == "cold" and not blocked and parked == 1)
        or (mode == "disconnected" and blocked and parked == 0)
    )


class RouteGate:
    """Park the cold SOCKS greeting or cut the existing fixture proxy routes."""

    def __init__(self, proxy):
        self.proxy = proxy
        self.cold = False
        self.arrived = asyncio.Event()
        self.parked = set()
        self.cut_dials = 0
        self.cold_dials = 0

    async def forward(self, reader, writer):
        """Route normal traffic only through the underlying loopback-only proxy."""
        if not self.cold and not self.proxy.blocked:
            await self.proxy.forward(reader, writer)
            return
        try:
            if self.proxy.blocked:
                self.cut_dials += 1
                return
            self.cold_dials += 1
            if await asyncio.wait_for(reader.readexactly(3), 2) != b"\x05\x01\x00":
                return
            self.parked.add(writer)
            self.arrived.set()
            # The worker must wait for the server greeting. No backend socket is opened.
            await reader.read(1)
        except (OSError, asyncio.IncompleteReadError, TimeoutError):
            pass
        finally:
            self.parked.discard(writer)
            writer.close()
            try:
                await writer.wait_closed()
            except OSError:
                pass


def child(binary, args, env, cwd, data=None, timeout=HOOK_TIMEOUT):
    """Run an explicit fixture executable and classify its exit without emitting output."""
    started = CLOCK()
    try:
        result = subprocess.run(
            [binary, *map(str, args)], input=data if data is not None else b"",
            capture_output=True, env=env, cwd=cwd, timeout=timeout, check=False,
        )
        kind = "ok" if result.returncode == 0 and not result.stderr else "failed"
        output = result.stdout if kind == "ok" else b""
    except subprocess.TimeoutExpired:
        kind, output = "timeout", b""
    except OSError:
        kind, output = "failed", b""
    return kind, (CLOCK() - started) / 1_000_000, output


async def poll(predicate, seconds):
    """Wait for observed fixture evidence with a bounded deadline."""
    async with asyncio.timeout(seconds):
        while not await predicate():
            await asyncio.sleep(POLL_INTERVAL)


async def delivery(send, probe, marker, counters, seconds=DELIVERY_TIMEOUT):
    """Time accepted send reply to the first single matching line, with censored attempts."""
    if await send(marker) != "sent":
        return "failed", 0.0
    started = CLOCK()
    try:
        async with asyncio.timeout(seconds):
            while True:
                counters["probes"] += 1
                outcome, _, output = await probe()
                elapsed = (CLOCK() - started) / 1_000_000
                if outcome == "timeout":
                    counters["probe_timeouts"] += 1
                    return "timeout", elapsed
                if outcome != "ok":
                    return "failed", elapsed
                if output:
                    if elapsed > seconds * 1000:
                        return "timeout", elapsed
                    return ("ok" if pm_matches(output, marker) else "failed"), elapsed
                await asyncio.sleep(POLL_INTERVAL)
    except TimeoutError:
        return "timeout", (CLOCK() - started) / 1_000_000


def configure(world):
    """Use the same hook timeout and cadence in each fresh profile."""
    config = world.home / "config.json"
    values = json.loads(config.read_text())
    require(values["listen"] == f"127.0.0.1:{world.port}")
    config.write_text(json.dumps(dict(values, hook_timeout_ms=250, check_private_every=1,
                                      check_room_every=1)) + "\n")


async def scenario(paths, root, count, records, report):
    """Exercise isolated candidates with controlled routes and preserve completed samples."""
    sys.path.insert(0, str(ROOT / "scripts"))
    from parity import Bins, Run, child_env, quiet_port
    from test_spoke_end_to_end import ControlledProxy, Hub, Spoke, _host, local_status

    mairc, maircd, net = paths
    proxy = ControlledProxy()
    gate = RouteGate(proxy)
    loop = asyncio.get_running_loop()
    callbacks_failed = []
    loop.set_exception_handler(lambda _loop, _context: callbacks_failed.append(True))

    def client_env(world, **extra):
        return child_env(world.home, world.work, extra)

    async def hook(world):
        return await asyncio.to_thread(child, mairc, ("hook", "--client", "plain"),
                                       client_env(world, MAIRC_SEAT=SEAT), world.work)

    async def empty_hook(world):
        outcome, ms, output = await hook(world)
        return ("failed" if outcome == "ok" and output else outcome), ms

    async with AsyncExitStack() as resources:
        socks_port = quiet_port()
        require(safe_ports(socks_port))
        server = await asyncio.start_server(gate.forward, "127.0.0.1", socks_port)
        await resources.enter_async_context(server)
        proxy_address = f"127.0.0.1:{socks_port}"
        baseline = Run(Bins(mairc, mairc, mairc, mairc), "hook-local", root / "logs")
        resources.push_async_callback(asyncio.to_thread, baseline.stop_daemon)
        hub = Hub(root, "a", mairc, maircd, net, proxy_address, quiet_port())
        resources.push_async_callback(hub.stop)
        spoke = Spoke(root, mairc, net, proxy_address)
        resources.push_async_callback(spoke.stop)
        resources.callback(proxy.cut)
        require(safe_ports(socks_port, baseline.port, hub.world.port, hub.listen, spoke.world.port))
        for world in (baseline, hub.world, spoke.world):
            configure(world)
        home = spoke.world.home

        def check_spoke_files():
            require(owned_file(home, stat.S_ISDIR, 0o700))
            require(owned_file(home / "spoke", stat.S_ISREG, 0o600))
            require(owned_file(home / "spoke-socks", stat.S_ISREG, 0o600))
            require((home / "spoke-socks").read_text() == proxy_address + "\n")
            require(not any((home / item).exists() for item in ("mairc.db", "daemon.pid", "token")))

        async def status():
            check_spoke_files()
            if (spoke.process is None or spoke.process.returncode is not None
                    or not owned_file(home / "spoke.sock", stat.S_ISSOCK, 0o600)):
                return {}
            return await local_status(home)

        async def ready():
            return await status() == ONLINE and bool(proxy.connections)

        async def unavailable(mode):
            return offline(await status(), mode, proxy.blocked, proxy.connections, len(gate.parked))

        async def record_local(mode):
            require(baseline.daemon.poll() is None)
            outcome, ms = await empty_hook(baseline)
            running = baseline.daemon.poll() is None
            records[mode].append((outcome if running else "failed", ms))
            require(running)

        async def offline_pair(index, kind):
            local_mode, spoke_mode = MODES[:2] if kind == "cold" else MODES[2:4]
            require(await unavailable(kind))
            if index % 2 == 0:
                await record_local(local_mode)
            require(await unavailable(kind))
            cold_dials = gate.cold_dials
            outcome, ms = await empty_hook(spoke.world)
            verified = await unavailable(kind) and gate.cold_dials == cold_dials
            records[spoke_mode].append((outcome if verified else "failed", ms))
            require(verified)
            if index % 2 != 0:
                await record_local(local_mode)

        async def net_command(args, world, data=None):
            kind, _, output = await asyncio.to_thread(
                child, net, args, client_env(world), world.work, data, 10,
            )
            require(kind == "ok")
            return output

        async def local_agent(seat, name):
            client = await asyncio.to_thread(baseline.stdio, seat)
            resources.push_async_callback(asyncio.to_thread, client.close)
            await asyncio.to_thread(client.initialize)
            require(await asyncio.to_thread(client.join, {"name": name}) == f"you are {name}")
            return client

        async def send(client, marker):
            reply, is_error = await asyncio.to_thread(
                client.call, "irc_send", {"to": "Bob", "text": marker},
            )
            return None if is_error else reply

        async def local_control(client, marker):
            require(await send(client, marker) == "sent")
            outcome, _, output = await hook(baseline)
            require(outcome == "ok" and pm_matches(output, marker))

        report["stage"] = "local_control"
        require(not (baseline.home / "spoke").exists())
        await asyncio.to_thread(baseline.start_daemon)
        local_alice = await local_agent(SENDER, "Alice")
        await local_agent(SEAT, "Bob")
        await local_control(local_alice, "fixture-local-control-before")

        report["stage"] = "enrollment"
        check_spoke_files()
        hub.peer = (await net_command(("init", hub.profile), hub.world)).decode("ascii").strip()
        proxy.targets[_host("a")] = hub.listen
        await hub.start()
        await hub.admin("initialize", display="HookHub")
        await hub.admin("configure_endpoint", onion=_host("a") + ":4278", pin=hub.peer)
        request = await net_command(("join-request", spoke.profile, "desk"), spoke.world)
        approval = (await hub.admin("approve_machine", request=json.loads(request)))["approval"]
        wire = json.dumps(approval, separators=(",", ":")).encode() + b"\n"
        await net_command(("join-approve", spoke.profile), spoke.world, wire)
        await spoke.start()
        require(await ready())
        alice = await hub.agent(SENDER, "Alice")
        await spoke.agent(SEAT, "Bob")

        report["stage"] = "buffered_dm_visibility"
        for i in range(count):
            require(await ready())
            result = await delivery(lambda marker: send(alice, marker), lambda: hook(spoke.world),
                                    f"fixture-buffered-{i:02d}", report["delivery_poll"])
            online = await ready()
            records[MODES[4]].append(result if online else ("failed", result[1]))
            require(result[0] == "ok" and online)
        outcome, _, output = await hook(spoke.world)
        require(outcome == "ok" and not output)

        report["stage"] = "established_disconnect"
        require(await ready())
        proxy.cut()
        await poll(lambda: unavailable("disconnected"), 15)
        for i in range(count):
            await offline_pair(i, "disconnected")
        report["disconnected_socks_dials"] = gate.cut_dials
        await spoke.stop()
        require(not proxy.connections)

        report["stage"] = "cold_socks_handshake"
        proxy.blocked = False
        gate.cold = True
        for i in range(count):
            require(not gate.parked and not proxy.connections)
            check_spoke_files()
            gate.arrived.clear()
            cold_dials = gate.cold_dials
            spoke.process = await asyncio.create_subprocess_exec(
                net, "spoke", str(home), cwd=spoke.world.work, env=spoke.env,
                stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.DEVNULL,
                stderr=asyncio.subprocess.DEVNULL,
            )
            await asyncio.wait_for(gate.arrived.wait(), 5)
            await poll(lambda: unavailable("cold"), 5)
            require(gate.cold_dials == cold_dials + 1)
            await offline_pair(i, "cold")
            report["cold_handshakes_verified"] += 1
            await spoke.stop()

            async def cold_closed():
                return not gate.parked

            await poll(cold_closed, 5)

        report["stage"] = "local_control"
        await local_control(local_alice, "fixture-local-control-after")
        check_spoke_files()
    require(not callbacks_failed)


def binary_path(value):
    """Return an absolute executable path without echoing invalid input."""
    path = Path(value)
    if not path.is_absolute() or not path.is_file() or not os.access(path, os.X_OK):
        raise argparse.ArgumentTypeError("an absolute executable path is required")
    return str(path)


def sample_count(value):
    """Parse a bounded count, allowing short bring-up runs."""
    if not value.isascii() or not value.isdecimal() or len(value) > 2 or not 1 <= int(value) <= 50:
        raise argparse.ArgumentTypeError("sample count must be between 1 and 50")
    return int(value)


def digest(binary):
    """Identify staged binary contents without exposing its local path."""
    with open(binary, "rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def main(argv=None):
    """Run against explicit staged candidates and emit only aggregate JSON."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mairc", required=True, type=binary_path)
    parser.add_argument("--maircd", required=True, type=binary_path)
    parser.add_argument("--mairc-net", required=True, type=binary_path)
    parser.add_argument("--samples", default=30, type=sample_count)
    args = parser.parse_args(argv)
    report = {
        "transport": "loopback_socks_simulator",
        "stage": "setup",
        "samples_per_mode": args.samples,
        "cold_handshakes_verified": 0,
        "disconnected_socks_dials": 0,
        "delivery_poll": {"interval_ms": round(POLL_INTERVAL * 1000),
                          "deadline_ms": DELIVERY_TIMEOUT * 1000, "probes": 0, "probe_timeouts": 0},
        "hook_process_timeout_ms": HOOK_TIMEOUT * 1000,
        "platform": platform.system() if sys.platform in {"linux", "darwin"} else "unsupported",
    }
    records = {mode: [] for mode in MODES}
    completed = False
    prior_tmp = tempfile.tempdir
    prior_path = os.environ.get("PATH")
    try:
        require(sys.platform in {"linux", "darwin"} and sys.flags.optimize == 0)
        paths = (args.mairc, args.maircd, args.mairc_net)
        report["binary_sha256"] = dict(zip(("mairc", "maircd", "mairc_net"), map(digest, paths)))
        with tempfile.TemporaryDirectory(prefix="mairc-hook-", dir="/tmp") as tmp:
            root = Path(tmp).resolve()
            tempfile.tempdir = str(root)
            os.environ["PATH"] = str(root / "no-path-executables")
            asyncio.run(scenario(paths, root, args.samples, records, report))
        report["stage"] = "complete"
        completed = True
    except (Exception, SystemExit) as error:
        # Fixture exceptions can contain endpoints, tokens, paths or marker payloads.
        report["failure_kind"] = ("deadline" if isinstance(error, TimeoutError)
                                  else "control" if isinstance(error, FixtureError)
                                  else "fixture")
    finally:
        tempfile.tempdir = prior_tmp
        if prior_path is None:
            os.environ.pop("PATH", None)
        else:
            os.environ["PATH"] = prior_path
    report["modes"] = {mode: summary(samples) for mode, samples in records.items()}
    report["passed"] = (completed and report["cold_handshakes_verified"] == args.samples
                        and all(mode["successes"] == args.samples for mode in report["modes"].values()))
    print(json.dumps(report, sort_keys=True))
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
