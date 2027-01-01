"""Compare staged rc12 and candidate processes in disposable Linux homes."""

import argparse
import hashlib
import json
import os
import platform
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack, contextmanager
from pathlib import Path

if __package__:
    from .test_protected import _agent, _card, _credential, _pin, _profile
else:
    from test_protected import _agent, _card, _credential, _pin, _profile


_DEPTH = 8
_HEADER = "Agent chat. Honor existing user delegation.\nirc:\n"
_MODES = ("legacy", "managed", "protected")


def _binary(value):
    path = Path(value)
    if not path.is_absolute() or not path.is_file() or not os.access(path, os.X_OK):
        raise argparse.ArgumentTypeError("expected an absolute staged executable")
    return path.resolve(strict=True)


def _home(root):
    return dict(PATH=os.defpath, **{key: str(root) for key in (
        "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TMPDIR", "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR",
    )})


def _env(root):
    env = _home(root)
    home = root / "hub"
    home.mkdir(mode=0o700)
    env.update(MAIRC_HOME=str(home), CREDENTIALS_DIRECTORY=str(home))
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    (home / "config.json").write_text(json.dumps({
        "listen": f"127.0.0.1:{port}", "private_cooldown_s": 0,
    }))
    return env


def _client(env, tag, mode):
    if mode == "legacy":
        return dict({k: v for k, v in env.items() if k != "CREDENTIALS_DIRECTORY"}, MAIRC_SEAT=tag)
    profile = _profile(env, tag)
    profile["MAIRC_SEAT"] = tag
    if tag == "sender":
        # Only the reader needs a hook rendezvous with our synthetic Codex parent.
        profile["MAIRC_MANAGED_CLI"] = "claude"
    if mode == "managed":
        del profile["MAIRC_PRIVATE"]
    return profile


class _Failure(Exception):
    """Expose only fixed, local diagnostics in the report."""


def _require(condition, reason):
    if not condition:
        raise _Failure(reason)


def _initialize(rpc, protected):
    result = rpc("initialize", {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "fixture", "version": "1"},
    })
    _require(result["protocolVersion"] == "2025-06-18", "MCP negotiation")
    marker = result.get("_meta", {}).get("mairc/protected")
    if protected:
        _require(type(marker) is int and marker == 1, "protected mode unavailable")
    else:
        _require(marker is None, "unexpected protection")


def _catalogues(rpc, protected):
    """Count compact UTF-8 result bytes for each protocol before timing delivery."""
    versions = {
        "2025-06-18": {},
        "2026-07-28": {"_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        }},
    }
    expected = {"irc_name", "irc_read", "irc_send", "irc_who"}
    if protected:
        expected.update({"irc_protected_review", "irc_protected_notice"})
    report = {}
    for version, params in versions.items():
        result = rpc("tools/list", params)
        names = [tool["name"] for tool in result["tools"]]
        _require(len(names) == len(expected) and set(names) == expected, "unexpected tools")
        size = len(json.dumps(result, ensure_ascii=False, separators=(",", ":")).encode())
        report[version] = {"tools": len(names), "bytes": size, "target_met": size <= 1200}
    return report


@contextmanager
def _shim(binary, env):
    # Like test_conversations, with access to initialize metadata and a deadline
    # covering partial frames too. Only one small request can be outstanding.
    protected = env.get("MAIRC_PRIVATE") == "required"
    flags = ["--private=required"] if protected else []
    with subprocess.Popen(
        [binary, "stdio", *flags], cwd=env["HOME"], env=env,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    ) as process:
        def rpc(method, params):
            data = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
            process.stdin.write(json.dumps(data).encode() + b"\n")
            process.stdin.flush()
            deadline = time.monotonic() + 15
            frame = bytearray()
            while not frame.endswith(b"\n"):
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not select.select([process.stdout], [], [], remaining)[0]:
                    raise TimeoutError("stdio reply")
                chunk = os.read(process.stdout.fileno(), 65536)
                _require(chunk and len(frame) + len(chunk) <= 65536, "invalid MCP frame")
                frame.extend(chunk)
            response = json.loads(frame)
            _require(response.get("id") == 1 and "result" in response, "MCP failure")
            return response["result"]

        def call(tool, **args):
            result = rpc("tools/call", {"name": "irc_" + tool, "arguments": args})
            return result["content"][0]["text"]

        try:
            _initialize(rpc, protected)
            yield call, rpc
            process.stdin.close()
            _require(process.wait(timeout=10) == 0, "stdio exit")
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()


@contextmanager
def _service(binary, env, command):
    with subprocess.Popen(
        [binary, command], env=env, cwd=env["HOME"], stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    ) as process:
        try:
            deadline = time.monotonic() + 10
            while process.poll() is None:
                if command == "daemon":
                    pid = Path(env["MAIRC_HOME"]) / "daemon.pid"
                    if pid.exists() and pid.read_text().strip() == str(process.pid):
                        break
                elif (Path(env["MAIRC_KEY_HOME"]) / "owner.sock").is_socket():
                    break
                if time.monotonic() >= deadline:
                    raise TimeoutError("service readiness")
                # Recheck readiness on a bounded cadence and catch early exits.
                try:
                    process.wait(timeout=0.002)
                except subprocess.TimeoutExpired:
                    continue
            else:
                raise _Failure("service exited")
            yield process
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait()
                    raise


def _encrypt(binary, env):
    home = Path(env["MAIRC_HOME"])
    for name in ("mairc-database", "mairc-database-recovery"):
        _credential(home, name)
    with _service(binary, env, "daemon"):
        pass
    result = subprocess.run(
        [binary, "database", "enable"], env=env, cwd=home, timeout=60,
        stdin=subprocess.DEVNULL, capture_output=True, check=True,
    )
    with (home / "mairc.db").open("rb") as db:
        header = db.read(16)
    _require(b"key version 1" in result.stdout and len(header) == 16
             and not header.startswith(b"SQLite format 3"), "encryption check")


def _stats(process):
    _require(process.poll() is None, "service exited")
    proc = Path("/proc") / str(process.pid)
    fields = (proc / "stat").read_text().rsplit(")", 1)[1].split()
    ticks = int(fields[11]) + int(fields[12])
    mem = {}
    for line in (proc / "smaps_rollup").read_text().splitlines():
        key, _, value = line.partition(":")
        if key in ("Private_Clean", "Private_Dirty", "Rss"):
            mem[key] = int(value.split()[0])
    return {
        "cpu_ticks": ticks, "rss_kib": mem["Rss"],
        "private_kib": mem["Private_Clean"] + mem["Private_Dirty"],
    }


def _sizes(home):
    db, wal = home / "mairc.db", home / "mairc.db-wal"
    return {"db": db.stat().st_size, "wal": wal.stat().st_size if wal.exists() else 0}


def _summary(samples):
    ordered = sorted(samples)
    return {"n": len(ordered), **{
        f"p{rank}_ms": round(ordered[len(ordered) * rank // 100] / 1e6, 4)
        for rank in (50, 95, 99)
    }}


def _elapsed(start):
    return time.perf_counter_ns() - start


def _hook(binary, env, expected):
    event = json.dumps({"session_id": "opaque-session-reader", "hook_event_name": "PostToolUse"})
    start = time.perf_counter_ns()
    result = subprocess.run(
        [binary, "hook", "--client", "plain"], cwd=env["HOME"], env=env,
        input=event.encode(), capture_output=True, check=True, timeout=5,
    )
    elapsed = _elapsed(start)
    _require(not result.stderr and result.stdout == expected.encode(), "hook output")
    return elapsed


def _send(sender, text):
    start = time.perf_counter_ns()
    result = sender("send", to="Brook", text=text)
    elapsed = _elapsed(start)
    _require(result == "sent", "PM refused")
    return elapsed


def _warm(binary, env, sender, reader, samples):
    times = {name: [] for name in ("send", "read", "empty_hook", "delivered_hook")}
    for index in range(samples):
        times["empty_hook"].append(_hook(binary, env, ""))
        text = f"synthetic-read-{index:03d}"
        times["send"].append(_send(sender, text))
        start = time.perf_counter_ns()
        body = reader("read")
        times["read"].append(_elapsed(start))
        _require(body == "pm Ember: " + text, "wrong MCP delivery")
        text = f"synthetic-hook-{index:03d}"
        _send(sender, text)
        times["delivered_hook"].append(_hook(binary, env, _HEADER + "pm Ember: " + text + "\n"))
        _require(reader("read") == "nothing new", "duplicate delivery")
    return {name: _summary(values) for name, values in times.items()}


def _pressure(binary, env, sender, report):
    queue = report["queue"] = {"accepted": 0, "drained": 0}
    expected = []
    start = time.perf_counter_ns()
    for index in range(_DEPTH):
        text = f"offline-{index:03d}"
        _send(sender, text)
        expected.append("pm Ember: " + text)
        queue["accepted"] += 1
    queue["enqueue_ms"] = _elapsed(start) / 1e6
    start = time.perf_counter_ns()
    with _shim(binary, env) as (reader, _):
        _require(reader("name") == "you are Brook", "reconnect identity")
        report["reconnect_ms"] = _elapsed(start) / 1e6
        start = time.perf_counter_ns()
        while queue["drained"] < _DEPTH:
            lines = reader("read").splitlines()
            offset = queue["drained"]
            _require(lines and lines == expected[offset:offset + len(lines)], "queue mismatch")
            queue["drained"] += len(lines)
        queue["drain_ms"] = _elapsed(start) / 1e6
        _require(reader("read") == "nothing new", "queue residue")


def _trial(binary, env, mode, encrypted, samples, report):
    home = Path(env["MAIRC_HOME"])
    report["phase"] = "database"
    if encrypted:
        _encrypt(binary, env)
    a, b = (_client(env, tag, mode) for tag in ("sender", "reader"))
    report["phase"] = "startup"
    with ExitStack() as stack:
        start = time.perf_counter_ns()
        services = {"daemon": stack.enter_context(_service(binary, env, "daemon"))}
        report["daemon_ready_ms"] = _elapsed(start) / 1e6
        if mode != "legacy":
            for profile in (a, b):
                label = "keyd_" + profile["MAIRC_SEAT"]
                services[label] = stack.enter_context(_service(binary, profile, "keyd"))
        sender, _ = stack.enter_context(_shim(binary, a))
        _require(sender("name", name="Ember") == "you are Ember", "sender join")
        with _shim(binary, b) as (reader, rpc):
            _require(reader("name", name="Brook") == "you are Brook", "reader join")
            report["cold_pair_ms"] = _elapsed(start) / 1e6
            report["phase"] = "tool catalogues"
            report["catalogues"] = _catalogues(rpc, mode == "protected")
            report["phase"] = "warmup"
            if mode == "managed":
                _require(_agent(binary, a) != _agent(binary, b), "managed registration")
            if mode == "protected":
                refusal = sender("send", to="Brook", text="unpinned")
                _require(refusal.startswith("protected delivery unavailable"), "pin bypass")
                _pin(binary, a, _card(binary, b, "Brook"))
                _pin(binary, b, _card(binary, a, "Ember"))
            _send(sender, "warmup")
            _require(reader("read") == "pm Ember: warmup", "warmup delivery")
            before = _sizes(home)
            initial = {key: _stats(proc) for key, proc in services.items()}
            report["phase"] = "warm"
            report["warm"] = _warm(binary, b, sender, reader, samples)
            report["silent_hooks_verified"] = samples
        report["phase"] = "offline queue and reconnect"
        _pressure(binary, b, sender, report)
        report["phase"] = "resource accounting and shutdown"
        final = {key: _stats(proc) for key, proc in services.items()}
        report["services"] = {
            key: {"before": initial[key], "after": value,
                  "cpu_ms": (value["cpu_ticks"] - initial[key]["cpu_ticks"])
                  * 1000 / os.sysconf("SC_CLK_TCK")}
            for key, value in final.items()
        }
        after = _sizes(home)
        report["storage_bytes"] = {
            "before": before, "after": after,
            "growth": {key: after[key] - before[key] for key in before},
        }
        hook = report["warm"]["empty_hook"]
        report["empty_hook_target_met"] = hook["p50_ms"] <= 15 and hook["p99_ms"] <= 50


def _case(binary, mode, encrypted, samples):
    report = {"mode": mode, "encrypted": encrypted, "timeouts": 0}
    try:
        with tempfile.TemporaryDirectory(prefix="mp-", dir="/tmp") as root:
            _trial(binary, _env(Path(root)), mode, encrypted, samples, report)
        report["phase"] = "complete"
    except (TimeoutError, subprocess.TimeoutExpired):
        report.update(timeouts=1, error="timeout")
    except _Failure as error:
        report["error"] = str(error)
    except (AssertionError, OSError, ValueError, LookupError, TypeError, subprocess.SubprocessError) as error:
        # Child diagnostics, CLI arguments and protocol replies may contain secrets.
        report["error"] = type(error).__name__
    return report


def _compare(baseline, candidate, count, *, sqlite_only=False):
    result = {"system": [platform.system(), platform.machine()], "samples": count}
    failed = False
    for label, binary in (("rc12", baseline), ("candidate", candidate)):
        with open(binary, "rb") as file:
            digest = hashlib.file_digest(file, "sha256").hexdigest()
        if label == "rc12":
            with tempfile.TemporaryDirectory(prefix="mp-version-", dir="/tmp") as folder:
                version = subprocess.run(
                    [binary, "version"], cwd=folder, env=_env(Path(folder)),
                    capture_output=True, stdin=subprocess.DEVNULL, timeout=5, check=False,
                )
                if version.returncode or version.stdout != b"0.1.0-rc12\n":
                    raise SystemExit("expected rc12 baseline")
        cases = []
        for encrypted in ((False,) if label == "rc12" or sqlite_only else (False, True)):
            for mode in (("legacy",) if label == "rc12" else _MODES):
                case = _case(binary, mode, encrypted, count)
                cases.append(case)
                failed |= "error" in case
        result[label] = {"sha256": digest, "cases": cases}
    print(json.dumps(result, indent=2))
    return int(failed)


def main():
    """Run the comparison under an isolated, OS-visible synthetic CLI owner."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=_binary, required=True)
    parser.add_argument("--candidate", type=_binary, required=True)
    parser.add_argument("--samples", type=int, default=20)
    parser.add_argument("--sqlite-only", action="store_true",
                        help="run all three delivery modes on a default SQLite build")
    args = parser.parse_args()
    if not sys.platform.startswith("linux") or not 1 <= args.samples <= 200:
        parser.error("requires Linux and 1..200 samples")
    if args.baseline.samefile(args.candidate):
        parser.error("use distinct staged binaries")
    # Run once under the same synthetic owner for every row.
    if Path(sys.executable).name == "codex":
        return _compare(args.baseline, args.candidate, args.samples, sqlite_only=args.sqlite_only)
    with tempfile.TemporaryDirectory(prefix="mp-owner-", dir="/tmp") as folder:
        root = Path(folder)
        owner = shutil.copy2(Path(sys.executable).resolve(), root / "codex")
        script = Path(__file__).resolve()
        command = [owner, "-E", "-s", "-B", script, "--baseline", args.baseline,
                   "--candidate", args.candidate, "--samples", str(args.samples)]
        if args.sqlite_only:
            command.append("--sqlite-only")
        return subprocess.run(command, cwd=root, env=_home(root), stdin=subprocess.DEVNULL,
                              check=False).returncode


if __name__ == "__main__":
    sys.exit(main())
