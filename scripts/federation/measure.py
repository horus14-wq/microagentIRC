"""Resource-bounded Linux loopback measurements with numeric-only samples."""

import argparse
import asyncio
import hashlib
import json
import math
import os
import platform
import signal
import sqlite3
import sys
import tempfile
import time
import traceback
from collections import Counter
from contextlib import closing
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
STAGES = ("setup", "quiet", "writer", "room", "contention", "contention_settle", "paired", "offline", "recovery",
          "loss", "spokes", "reconnect", "shutdown")
METRICS = ("local_hook", "room_write", "room_hook", "enqueue", "cold_queued_accepted",
           "repeat_queued_accepted", "healthy_beside_slow", "drain_accepted", "retry_accepted",
           "spoke_cold_ready", "spoke_warm_read", "buffered_hook", "empty_hook",
           "reconnect_first_delivery", "contention_write", "status_probe", "sampler", "timer")
STATES = ("ok", "refusal", "timeout", "missing", "failed")
LIMITS = ("elapsed", "load", "memory", "processes", "shutdown", "fixture", "interrupted")


def percentiles(samples):
    """Use nearest rank over completed successes, exposing censored counts separately."""
    values = sorted(t for status, t in samples if status == "ok")
    counts = Counter(status for status, _ in samples)
    return {"attempts": len(samples), **{s: counts[s] for s in STATES},
            **{f"p{p}_ms": values[math.ceil(p * len(values) / 100) - 1] if values else None
               for p in (50, 95, 99)}}


def elapsed(start):
    """Convert a monotonic nanosecond interval to milliseconds."""
    return (time.monotonic_ns() - start) / 1_000_000


def isolated_env(root):
    """Construct a clean worker environment with disposable user and state roots."""
    return {"PATH": os.defpath, "LANG": "C.UTF-8", "PYTHONDONTWRITEBYTECODE": "1",
            **{k: str(root) for k in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA",
                                     "TMPDIR", "TEMP", "TMP", "XDG_CONFIG_HOME",
                                     "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME",
                                     "XDG_RUNTIME_DIR", "MAIRC_HOME")}}


def snapshot(home):
    """Read aggregate counters via a transient read-only connection."""
    db = home / "mairc.db"
    with closing(sqlite3.connect(db.as_uri() + "?mode=ro", uri=True, timeout=0.05)) as conn:
        row = conn.execute("""
          SELECT (SELECT count(*) FROM agent),
                 (SELECT count(*) FROM message),
                 (SELECT count(*) FROM federation_outbox WHERE state='queued'),
                 (SELECT coalesce(sum(size_bytes),0) FROM federation_outbox WHERE state='queued'),
                 (SELECT count(*) FROM federation_inbox_receipt),
                 (SELECT coalesce(sum(attempts),0) FROM federation_outbox)
        """).fetchone()
    wal = home / "mairc.db-wal"
    return dict(zip(("agents", "messages", "queued", "queued_bytes", "receipts", "attempts"),
                    row), db_bytes=db.stat().st_size, wal_bytes=wal.stat().st_size if wal.exists() else 0)


class Recorder:
    """Collect fixed-label numeric observations and checkpoint completed phases."""

    def __init__(self, root):
        """Create an empty record for every metric, including untested ones."""
        self.root = root
        self.phase = None
        self.started = time.monotonic_ns()
        self.samples = {k: [] for k in METRICS}
        self.phases = {}
        self.connections = 0
        self.homes = []
        self.proxy = None

    def add(self, metric, duration, status="ok"):
        """Admit only closed metric names, status labels and finite timings."""
        if metric not in METRICS or status not in STATES:
            raise ValueError("invalid sample")
        if duration is None:
            if status != "missing":
                raise ValueError("missing duration")
        elif type(duration) not in (int, float) or not math.isfinite(duration) or duration < 0:
            raise ValueError("invalid duration")
        self.samples[metric].append((status, duration))

    def observe(self):
        """Sample SQLite and physical WAL sizes without retaining row values."""
        if not self.phase or not self.homes:
            return
        start = time.monotonic_ns()
        stage = self.phases[self.phase]
        try:
            rows = [snapshot(home) for home in self.homes]
        except (sqlite3.Error, OSError):
            stage["missed_snapshots"] += 1
            return
        combined = {k: sum(row[k] for row in rows) for k in rows[0]}
        stage.setdefault("initial", combined)
        stage["latest"] = combined
        for key, value in combined.items():
            stage["peak"][key] = max(stage["peak"].get(key, 0), value)
        self.add("sampler", elapsed(start))

    def change(self, phase):
        """Finish the last phase and publish a checkpoint for the outer watchdog."""
        if phase is not None and phase not in STAGES:
            raise ValueError("invalid phase")
        if self.phase:
            self.observe()
            record = self.phases[self.phase]
            record["duration_ms"] = elapsed(self.started)
            if "latest" in record:
                record["wal_delta_bytes"] = record["latest"]["wal_bytes"] - record["initial"]["wal_bytes"]
                record["db_delta_bytes"] = record["latest"]["db_bytes"] - record["initial"]["db_bytes"]
            if self.proxy:
                record["socks_attempts"] = self.proxy.attempts - self.connections
                self.connections = self.proxy.attempts
        self.phase = phase
        if phase:
            self.phases[phase] = {"peak": {}, "missed_snapshots": 0}
        self.started = time.monotonic_ns()
        self.observe()
        path = self.root / "next"
        path.write_text(json.dumps({"phase": phase, "phases": self.phases, "raw": self.samples}))
        path.replace(self.root / "report")


def _tree(pid):
    pending = [pid]
    seen = set()
    while pending:
        current = pending.pop()
        if current in seen:
            continue
        seen.add(current)
        base = Path("/proc") / str(current)
        try:
            for children in (base / "task").glob("*/children"):
                try:
                    pending.extend(map(int, children.read_text().split()))
                except FileNotFoundError:
                    continue
            status = (base / "status").read_text()
            rss = next((int(row.split()[1]) for row in status.splitlines()
                        if row.startswith("VmRSS:")), 0)
            yield base, rss
        except (FileNotFoundError, ProcessLookupError):
            continue


def _roles(pid, binaries):
    values = Counter()
    count = 0
    for base, rss in _tree(pid):
        count += 1
        try:
            role = binaries.get(os.readlink(base / "exe"), "fixture")
            if role == "net":
                op = (base / "cmdline").read_bytes().split(b"\0")[1:2]
                role = "spoke" if op == [b"spoke"] else "net"
        except (FileNotFoundError, ProcessLookupError):
            role = "fixture"
        values[role] += rss
    return count, dict(values)


def safety(args, seconds, load, memory_kib, count):
    """Return a fixed-label watchdog stop reason or None."""
    if seconds >= args.seconds:
        return "elapsed"
    if memory_kib > args.memory_mib * 1024:
        return "memory"
    if count > 48:
        return "processes"
    if load > args.load_per_cpu:
        return "load"
    return None


def rss_summary(series):
    """Summarize sampled aggregate RSS; a tail median is not a steady-state proof."""
    tail = sorted(series[-5:])
    return {"peak": max(series), "tail_median": tail[len(tail) // 2], "samples": len(series)}


def _worker(args, root):
    os.setsid()
    os.umask(0o077)
    with open(os.devnull, "wb") as sink:
        os.dup2(sink.fileno(), 1)
        os.dup2(sink.fileno(), 2)
    os.environ.clear()
    os.environ.update(isolated_env(root))
    # The network profile initializer inherits cwd and the worker environment.
    # Run() creates each disposable home with mkdtemp under this root.
    os.chdir(root)
    tempfile.tempdir = str(root)
    sys.dont_write_bytecode = True
    sys.path.insert(0, str(ROOT / "scripts"))
    from federation.workloads import run

    recorder = Recorder(root)
    for _ in range(100):
        start = time.monotonic_ns()
        recorder.add("timer", elapsed(start))
    recorder.change("setup")
    try:
        asyncio.run(run(args, recorder))
    except Exception as exc:
        # Fixture exceptions may contain tool answers, keys or process paths.
        # Only retain the line of the last call from our fixed workload module.
        lines = [frame.lineno for frame in traceback.extract_tb(exc.__traceback__)
                 if Path(frame.filename).name == "workloads.py"]
        if lines:
            recorder.phases[recorder.phase]["failure_line"] = lines[-1]
        raise
    finally:
        recorder.change(None)


def _group_exists(pid):
    try:
        os.killpg(pid, 0)
    except ProcessLookupError:
        return False
    return True


def _cleanup(pid, reaped):
    # Only the worker creates a new session, so its PID is also the dedicated PGID.
    for sig, grace in ((signal.SIGTERM, 2), (signal.SIGKILL, 2)):
        if _group_exists(pid):
            try:
                os.killpg(pid, sig)
            except ProcessLookupError:
                pass
        elif not reaped:
            try:
                os.kill(pid, sig)
            except ProcessLookupError:
                pass
        end = time.monotonic() + grace
        while time.monotonic() < end:
            if not reaped:
                reaped = bool(os.waitpid(pid, os.WNOHANG)[0])
            if reaped and not _group_exists(pid):
                return True
            time.sleep(0.025)
    return False


def _load():
    return os.getloadavg()[0] / (os.cpu_count() or 1)


def evidence_failure(args, report):
    """Identify incomplete phases or unsuccessful observations after a clean exit."""
    phases = report.get("phases", {})
    required = ["setup", "quiet", "writer", "room", "paired", "shutdown"]
    if args.faults:
        required.extend(("offline", "recovery", "loss"))
    if args.spokes:
        required.extend(("spokes", "reconnect"))
    if getattr(args, "contention", False):
        required.extend(("contention", "contention_settle"))
    if report.get("phase", "missing") is not None or any(
            "duration_ms" not in phases.get(k, {}) or
            (k not in ("setup", "shutdown") and "latest" not in phases[k])
            for k in required):
        return "checkpoint"
    if any(phases[k].get("missed_snapshots", 0) for k in required):
        return "snapshot"
    readers = min(args.readers, args.agents - args.spokes - 1 - int(args.faults)
                  - 4 * int(getattr(args, "contention", False)))
    if phases["room"].get("delivered") != readers:
        return "room_delivery"
    if args.faults and not phases["offline"].get("quota_ok"):
        return "admission"
    if getattr(args, "contention", False):
        burst = phases["contention"]
        if (burst.get("writers") != 4 or burst.get("attempts") != 4 * args.samples
                or burst.get("successful_responses") != 4 * args.samples
                or burst.get("committed_messages") != 4 * args.samples):
            return "contention"
        if phases["contention_settle"].get("observations") != 4 or phases["contention_settle"].get("settled") is not True:
            return "contention_settle"
    if phases["loss" if args.faults else "paired"]["latest"].get("queued") != 0:
        return "backlog"
    expected = {
        "local_hook": args.samples, "room_write": args.samples * 4, "room_hook": readers,
        "cold_queued_accepted": 1, "repeat_queued_accepted": args.samples,
        "enqueue": args.samples + 1 + (10 if args.faults else 0),
        "spoke_cold_ready": args.spokes, "spoke_warm_read": args.samples * args.spokes,
        "buffered_hook": args.spokes * 2, "reconnect_first_delivery": args.spokes,
        "contention_write": 4 * args.samples if getattr(args, "contention", False) else 0,
    }
    if args.faults:
        expected.update(healthy_beside_slow=1, drain_accepted=8, retry_accepted=1)
    if set(report["metrics"]) != set(METRICS):
        return "metrics_missing"
    if args.spokes and report["metrics"]["empty_hook"]["ok"] == 0:
        return "empty_hook"
    for metric, sample in report["metrics"].items():
        refusals = int(metric == "enqueue" and args.faults)
        if (sample["refusal"] != refusals or sample["ok"] + refusals != sample["attempts"]
                or sample["ok"] != expected.get(metric, sample["ok"])):
            return metric
    return None


def measure(args):
    """Run one isolated size and stop all owned processes at a safety threshold."""
    binaries = {str(getattr(args, key)): key for key in ("mairc", "maircd", "net")}
    builds = {}
    for path, role in binaries.items():
        with open(path, "rb") as source:
            builds[role] = hashlib.file_digest(source, "sha256").hexdigest()
    report = {"model": False, "network": "loopback SOCKS stand-in; real Noise",
              "binary_sha256": builds,
              "workload": {key: getattr(args, key) for key in (
                  "agents", "samples", "seed", "faults", "spokes", "readers",
                  "seconds", "load_per_cpu", "memory_mib", "contention")},
              "host": {"cpu_count": os.cpu_count(), "arch": platform.machine(),
                       "affinity_count": len(os.sched_getaffinity(0)),
                       "ram_mib": os.sysconf("SC_PHYS_PAGES") * os.sysconf("SC_PAGE_SIZE") // 2**20,
                       "load_per_cpu": _load(), "python": platform.python_version()}}
    report["peak_load_per_cpu"] = report["host"]["load_per_cpu"]
    reason = safety(args, 0, report["peak_load_per_cpu"], 0, 0)
    memory = {}
    total_memory = {}
    maximum = 0
    cleanup = True
    data = {}
    with tempfile.TemporaryDirectory(prefix="mairc-measure-") as tmp:
        root = Path(tmp).resolve()
        start = time.monotonic()
        if not reason:
            pid = os.fork()
            if pid == 0:
                try:
                    _worker(args, root)
                except BaseException:
                    os._exit(1)
                os._exit(0)
            reaped = False
            try:
                version = None
                while not reason:
                    report_file = root / "report"
                    if report_file.exists() and version != report_file.stat().st_mtime_ns:
                        version = report_file.stat().st_mtime_ns
                        data = json.loads(report_file.read_text())
                    done, code = os.waitpid(pid, os.WNOHANG)
                    if done:
                        reaped = True
                        if code:
                            reason = "fixture"
                        break
                    count, roles = _roles(pid, binaries)
                    maximum = max(maximum, count)
                    current = memory.setdefault(data.get("phase") or "setup", {})
                    for role, size in roles.items():
                        current.setdefault(role, []).append(size)
                    total_memory.setdefault(data.get("phase") or "setup", []).append(sum(roles.values()))
                    load = _load()
                    report["peak_load_per_cpu"] = max(report["peak_load_per_cpu"], load)
                    reason = safety(args, time.monotonic() - start, load, sum(roles.values()), count)
                    if not reason:
                        time.sleep(0.1)
            except KeyboardInterrupt:
                reason = "interrupted"
            finally:
                cleanup = _cleanup(pid, reaped)
            if (root / "report").exists():
                data = json.loads((root / "report").read_text())
        report["elapsed_s"] = round(time.monotonic() - start, 3)
    report.update(data)
    failure = "fixture" if reason == "fixture" else None
    if failure:
        reason = None
    report.update(cleanup_ok=cleanup, stop=reason if cleanup else "shutdown", peak_processes=maximum)
    report["metrics"] = {k: percentiles(data.get("raw", {}).get(k, [])) for k in METRICS}
    report["rss_kib"] = {
        phase: {role: rss_summary(series) for role, series in roles.items()}
        for phase, roles in memory.items()
    }
    report["rss_total_kib"] = {
        phase: rss_summary(series) for phase, series in total_memory.items()
    }
    if not failure and not report["stop"]:
        failure = evidence_failure(args, report)
    report["failure"] = failure
    report["complete"] = not (failure or report["stop"])
    return report


def arguments():
    """Accept staged executable paths and bounded numeric workload controls only."""
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("mairc", "maircd", "mairc-net"):
        parser.add_argument("--" + flag, dest="net" if flag == "mairc-net" else flag,
                            required=True, type=Path)
    parser.add_argument("--agents", type=int, choices=(100, 1000, 10000), default=100)
    parser.add_argument("--samples", type=int, choices=range(1, 31), default=3)
    parser.add_argument("--spokes", type=int, choices=range(0, 9), default=0)
    parser.add_argument("--readers", type=int, default=32)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--seconds", type=int, default=120)
    parser.add_argument("--memory-mib", type=int, default=512)
    parser.add_argument("--load-per-cpu", type=float, default=1.5)
    parser.add_argument("--faults", action="store_true")
    parser.add_argument("--contention", action="store_true", help="run a bounded four-writer burst and quiet tail")
    args = parser.parse_args()
    if not (1 <= args.readers <= 10000 and 5 <= args.seconds <= 600 and
            64 <= args.memory_mib <= 2048 and 0 < args.load_per_cpu <= 4):
        parser.error("unsafe workload bounds")
    for key in ("mairc", "maircd", "net"):
        path = getattr(args, key)
        if not path.is_absolute() or not path.is_file() or not os.access(path, os.X_OK):
            parser.error("expected absolute staged executable paths")
        setattr(args, key, str(path.resolve()))
    return args


def main():
    """Print one sanitized JSON record including failures and cleanup status."""
    if sys.platform != "linux" or not __debug__:
        raise SystemExit("requires Linux and enabled Python assertions")
    result = measure(arguments())
    print(json.dumps(result, separators=(",", ":"), allow_nan=False))
    return int(not result["complete"])


if __name__ == "__main__":
    raise SystemExit(main())
