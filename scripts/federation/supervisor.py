#!/usr/bin/env python3
"""Rehearse a staged Linux spoke under a disposable fixture supervisor."""

import argparse
from collections import deque
from configparser import ConfigParser, Error as ConfigError
from dataclasses import dataclass, field
import hashlib
import json
import os
from pathlib import Path
import plistlib
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import time
from xml.parsers.expat import ExpatError

UNAVAILABLE = "spoke service unavailable, Tor unknown, hub unknown"
DISCONNECTED = "spoke service ready, Tor unavailable, hub unavailable"
ONION = "b" * 54 + "ad.onion:4278"


class CheckError(Exception):
    """A failed fixture check that exposes no paths, profiles or credentials."""


def _require(condition, message):
    if not condition:
        raise CheckError(message)


def _slug(home):
    return hashlib.sha256(str(home).encode()).hexdigest()[:16]


def _systemd_quote(path):
    value = str(path).replace("\\", "\\\\").replace('"', '\\"').replace("%", "%%")
    return '"' + value + '"'


@dataclass(frozen=True)
class Unit:
    """The candidate's verified command and restart policy."""

    argv: tuple
    restart_s: int
    interval_s: int
    burst: int


def systemd_definition(body, binary, home):
    """Validate the complete candidate unit and its quoted fixture-only invocation."""
    _require(not any(char in str(binary) for char in ('"', "'", "\\")),
             "unsupported systemd executable path")
    argument = _systemd_quote(home).replace("$", "$$")
    unit = ConfigParser(interpolation=None, strict=True)
    unit.optionxform = str
    try:
        unit.read_string(body)
    except ConfigError as error:
        raise CheckError("malformed candidate systemd unit") from error
    expected = {
        "Unit": {"Description": "mairc spoke network service",
                 "StartLimitIntervalSec": "60", "StartLimitBurst": "5"},
        "Service": {"ExecStart": f"{_systemd_quote(binary)} spoke {argument}",
                    "Restart": "on-failure", "RestartSec": "5s"},
        "Install": {"WantedBy": "default.target"},
    }
    _require(not unit.defaults() and {section: dict(unit[section]) for section in unit.sections()}
             == expected, "candidate systemd unit differs from the scoped restart contract")
    return Unit((str(binary), "spoke", str(home)), 5, 60, 5)


def launchd_definition(body, binary, home):
    """Validate the exact launch agent structure without registering it."""
    try:
        value = plistlib.loads(body.encode())
    except (plistlib.InvalidFileException, ValueError, ExpatError) as error:
        raise CheckError("malformed candidate launchd property list") from error
    _require(value == {
        "Label": f"local.mairc.spoke.{_slug(home)}",
        "ProgramArguments": [str(binary), "spoke", str(home)],
        "RunAtLoad": True,
        "KeepAlive": {"SuccessfulExit": False},
        "ThrottleInterval": 5,
    } and type(value.get("ThrottleInterval")) is int
        and type(value.get("RunAtLoad")) is bool
        and type(value.get("KeepAlive", {}).get("SuccessfulExit")) is bool,
        "candidate launchd definition differs from the scoped restart contract")


@dataclass
class RestartPolicy:
    """Track bounded fixture starts and the delay following an abnormal exit."""

    unit: Unit
    attempts: deque = field(default_factory=deque)
    not_before: float = 0.0

    def start(self, now):
        """Reserve one start only if the restart window and delay permit it."""
        while self.attempts and now - self.attempts[0] >= self.unit.interval_s:
            self.attempts.popleft()
        if now < self.not_before or len(self.attempts) >= self.unit.burst:
            return False
        self.attempts.append(now)
        return True

    def failure(self, now):
        """Apply the candidate unit's delay before another launch."""
        self.not_before = now + self.unit.restart_s


class FixtureSupervisor:
    """Control only the candidate child started by this fixture."""

    def __init__(self, unit, home, env, *, clock=time.monotonic, popen=subprocess.Popen):
        """Inject a clock and process factory for deterministic policy tests."""
        self.policy = RestartPolicy(unit)
        self.home = home
        self.env = env
        self.clock = clock
        self.popen = popen
        self.child = None

    def start(self):
        """Start after initial login or permitted restart."""
        _require(self.child is None, "fixture supervisor already has a child")
        _require(self.policy.start(self.clock()), "fixture supervisor start limit reached")
        self.child = self.popen(
            self.policy.unit.argv, cwd=self.home, env=self.env,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL, start_new_session=True,
        )

    def fail(self):
        """Inject an abnormal exit and return the failure timestamp."""
        _require(self.child is not None and self.child.poll() is None,
                 "candidate service was already stopped")
        self.child.kill()
        _require(self.child.wait(timeout=4) != 0, "fixture exit was not abnormal")
        self.child = None
        now = self.clock()
        self.policy.failure(now)
        return now

    def close(self):
        """Stop and reap the fixture-owned child on success or failure."""
        if self.child is None:
            return
        if self.child.poll() is None:
            self.child.terminate()
            try:
                self.child.wait(timeout=4)
            except subprocess.TimeoutExpired:
                self.child.kill()
        self.child.wait(timeout=4)
        self.child = None


def isolated_environment(root, home):
    """Use disposable home and supervisor paths with no inherited routing options."""
    return {
        "PATH": os.defpath, "HOME": str(root), "USERPROFILE": str(root),
        "MAIRC_HOME": str(home), "TMPDIR": str(root), "XDG_CONFIG_HOME": str(root / "config"),
        "XDG_DATA_HOME": str(root / "data"), "XDG_STATE_HOME": str(root / "state"),
        "XDG_RUNTIME_DIR": str(root / "runtime"),
        "DBUS_SESSION_BUS_ADDRESS": f"unix:path={root / 'runtime' / 'no-session-bus'}",
        "DBUS_SYSTEM_BUS_ADDRESS": f"unix:path={root / 'runtime' / 'no-system-bus'}",
        "SYSTEMD_PAGER": "cat", "LC_ALL": "C",
    }


def _call(binary, args, home, env, *, data="", timeout=5):
    return subprocess.run((binary, *args), cwd=home, env=env, input=data, text=True,
                          capture_output=True, timeout=timeout, check=False)


def _ok(result, message):
    _require(result.returncode == 0 and not result.stderr, message)
    return result.stdout


def _private_file(path, text):
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(descriptor, "w", encoding="utf-8") as stream:
        stream.write(text)


def _identity(home):
    marker = home / "spoke"
    mode = marker.lstat()
    _require(stat.S_ISREG(mode.st_mode) and mode.st_uid == os.geteuid()
             and stat.S_IMODE(mode.st_mode) == 0o600,
             "candidate did not retain a private spoke role")


def _no_daemon(binary, daemon, home, env, remote_error):
    for program, args in ((binary, ("daemon",)), (daemon, ())):
        result = _call(program, args, home, env)
        _require(result.returncode != 0 and result.stderr == "spoke cannot start a local daemon\n",
                 "configured spoke failed the local daemon refusal check")
    initialize = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
    output = _ok(_call(binary, ("stdio",), home, env, data=initialize + "\n"),
                 "spoke stdio did not report fixed unavailability")
    reply = json.loads(output)
    _require(reply.get("error", {}).get("message") == remote_error,
             "spoke stdio did not preserve the requested failure class")
    hook = _call(binary, ("hook", "--client", "plain"), home, env)
    _require(hook.returncode == 0 and not hook.stdout and not hook.stderr,
             "disconnected spoke hook produced unexpected output")
    _require(not any((home / name).exists() for name in ("daemon.pid", "mairc.db", "token")),
             "configured spoke created local daemon state")


def ipc(home, request):
    """Read a bounded status or probe from the candidate's same-user Unix socket."""
    path = home / "spoke.sock"
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None
    _require(stat.S_ISSOCK(info.st_mode) and info.st_uid == os.geteuid()
             and stat.S_IMODE(info.st_mode) == 0o600, "candidate IPC is not a private same-user socket")
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
            connection.settimeout(0.25)
            connection.connect(str(path))
            connection.sendall(json.dumps(request).encode() + b"\n")
            with connection.makefile("rb") as reader:
                raw = reader.readline(4097)
    except (ConnectionError, TimeoutError, FileNotFoundError):
        return None
    _require(raw.endswith(b"\n") and len(raw) <= 4096, "candidate returned an invalid IPC frame")
    value = json.loads(raw)
    _require(isinstance(value, dict), "candidate returned an invalid IPC value")
    return value


def _await(poll, failure, timeout=8):
    deadline = time.monotonic() + timeout
    while True:
        state = poll()
        if state:
            return state
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise CheckError(failure)
        time.sleep(min(remaining, 0.025))


def _ready(home):
    def connected():
        try:
            return ipc(home, {"op": "status"}) == {
                "ok": True, "service": "ready", "tor": "unavailable", "hub": "unavailable",
            }
        except CheckError:
            # AF_UNIX bind creates the path before the service sets its final mode.
            return False

    def disconnected_tor():
        rpc = {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}
        return ipc(home, {"op": "mcp", "seat": "fixture-seat", "session": "", "body": rpc}) == {
            "error": "Tor unavailable",
        }

    _await(connected, "candidate spoke IPC did not become ready")
    _await(disconnected_tor, "candidate spoke did not report disconnected Tor")


def _status(binary, home, env, expected):
    result = _call(binary, ("status",), home, env)
    _require(result.returncode == 1 and result.stdout == expected + "\n" and not result.stderr,
             "candidate did not report the exact local service, Tor and hub status")


def _approve(binary, network, root, home, env):
    request = json.loads(_ok(_call(binary, ("join", "--label", "supervisor-fixture"), home, env),
                             "candidate did not create a disposable join request"))
    _identity(home)
    _status(binary, home, env, UNAVAILABLE)
    _no_daemon(binary, binary.with_name("maircd"), home, env, "spoke service unavailable")
    pin = _ok(_call(network, ("init", root / "synthetic-hub"), home, env),
              "candidate did not create a synthetic approval pin").strip()
    data = json.dumps({
        "v": 1, "peer": request["peer"], "auth": request["auth"], "hub": "1" * 32,
        "onion": ONION, "pin": pin, "expiresMs": int(time.time() * 1000) + 60_000,
    }) + "\n"
    _ok(_call(binary, ("join", "--approve", "--no-service"), home, env, data=data),
        "candidate did not import the isolated approval")
    _identity(home)


def _exercise(binary, network, root, analyzer):
    home = root / 'spoke %$ &"'
    home.mkdir(mode=0o700)
    (root / "runtime").mkdir(mode=0o700)
    _require(len(os.fsencode(home / "spoke.sock")) < 104, "temporary IPC path is too long")
    env = isolated_environment(root, home)
    # An owned, bound socket that does not listen keeps the fixture SOCKS port disconnected.
    with socket.socket() as disconnected, socket.socket() as daemon_port:
        disconnected.bind(("127.0.0.1", 0))
        daemon_port.bind(("127.0.0.1", 0))
        _private_file(home / "spoke-socks", f"127.0.0.1:{disconnected.getsockname()[1]}\n")
        _private_file(home / "config.json", json.dumps({"listen": f"127.0.0.1:{daemon_port.getsockname()[1]}"}))
        _approve(binary, network, root, home, env)

        # The disposable Tor root is absent. Current Linux installation stops before
        # reaching the manager. The env also names only non-existent fixture buses.
        failed = _call(binary, ("spoke-service", "install"), home, env)
        _require(failed.returncode != 0 and failed.stderr == "Tor authorization unavailable\n",
                 "failed service prerequisite did not report the expected result")
        _require(not (root / "config/systemd/user").exists(),
                 "failed service prerequisite unexpectedly created a user unit")
        _identity(home)
        _status(binary, home, env, UNAVAILABLE)

        body = _ok(_call(binary, ("spoke-service", "print"), home, env),
                   "candidate did not render a systemd unit")
        unit = systemd_definition(body, network, home)
        second = _ok(_call(binary, ("spoke-service", "print"), home, env),
                     "candidate failed on repeat rendering")
        _require(body == second, "repeat candidate rendering changed the unit")
        launchd = _ok(_call(binary, ("spoke-service", "print-launchd"), home, env),
                      "candidate did not render a launchd definition")
        launchd_definition(launchd, network, home)
        if analyzer is not None:
            unit_file = root / f"mairc-spoke-{_slug(home)}.service"
            _private_file(unit_file, body)
            checked = _call(analyzer, ("--user", "verify", unit_file), root, env, timeout=15)
            _require(checked.returncode == 0, "systemd-analyze rejected the staged user unit")

        manager = FixtureSupervisor(unit, home, env)
        try:
            manager.start()
            _ready(home)
            _status(binary, home, env, DISCONNECTED)
            daemon = binary.with_name("maircd")
            _no_daemon(binary, daemon, home, env, "Tor unavailable")
            failed_at = manager.fail()
            _status(binary, home, env, UNAVAILABLE)
            _require(ipc(home, {"op": "status"}) is None, "fixture service remained live after failure")
            _await(lambda: time.monotonic() >= failed_at + unit.restart_s,
                   "fixture restart delay did not elapse", timeout=unit.restart_s + 2)
            manager.start()
            _ready(home)
            _status(binary, home, env, DISCONNECTED)
            _identity(home)
        finally:
            manager.close()
        _require(ipc(home, {"op": "status"}) is None, "fixture service remained live after teardown")
    return {
        "linux_candidate_ipc": "passed",
        "linux_fixture_login_and_restart": "passed",
        "linux_real_login_and_registration": "unverified",
        "linux_repeat_render": "passed",
        "linux_failed_install_preserved_role": "passed",
        "linux_systemd_analyze": "passed" if analyzer is not None else "unavailable",
        "launchd_definition": "passed",
        "launchd_login_and_restart": "unverified",
        "windows_supervisor": "unsupported",
        "live_tor": "unverified",
    }


def _stage(path, root):
    _require(path.is_absolute() and path.name == "mairc", "explicit absolute staged mairc path required")
    binary_dir = root / "candidate % &"
    binary_dir.mkdir(mode=0o700)
    for name in ("mairc", "maircd", "mairc-net"):
        source = path.with_name(name)
        _require(source.is_file() and not source.is_symlink() and os.access(source, os.X_OK),
                 "all three staged executables must be regular executable files")
        shutil.copy2(source, binary_dir / name)
    return binary_dir / "mairc", binary_dir / "mairc-net"


def main():
    """Run one explicit archived candidate inside new disposable paths."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mairc", type=Path, required=True)
    parser.add_argument("--systemd-analyze", type=Path, default=Path("/usr/bin/systemd-analyze"))
    args = parser.parse_args()
    if sys.platform != "linux":
        parser.exit(1, "Linux candidate rehearsal required\n")
    try:
        _require(args.systemd_analyze.is_absolute(), "explicit absolute systemd-analyze path required")
        analyzer = args.systemd_analyze if args.systemd_analyze.is_file() else None
        with tempfile.TemporaryDirectory(prefix="mairc-sv-") as work:
            root = Path(work).resolve()
            binary, network = _stage(args.mairc, root)
            print(json.dumps(_exercise(binary, network, root, analyzer), sort_keys=True))
    except CheckError as error:
        parser.exit(1, f"{error}\n")
    except (OSError, ValueError, TypeError, KeyError, subprocess.SubprocessError):
        parser.exit(1, "disposable supervisor rehearsal failed\n")


if __name__ == "__main__":
    main()
