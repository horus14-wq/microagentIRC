"""Smoke-test an unpacked MAIRC release in a disposable user home."""

import argparse
import http.client
import json
import os
import re
import signal
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path


def _discovered_version(port, hub):
    """Read the advertised version from this archive's temporary daemon."""
    protocol = "2026-07-28"
    meta = {"io.modelcontextprotocol/protocolVersion": protocol,
            "io.modelcontextprotocol/clientCapabilities": {}}
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "server/discover",
                       "params": {"_meta": meta}})
    token = (hub / "token").read_text(encoding="ascii").strip()
    headers = {"Content-Type": "application/json", "Mcp-Method": "server/discover",
               "MCP-Protocol-Version": protocol, "Authorization": "Bearer " + token}
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        conn.request("POST", "/mcp", body, headers)
        response = conn.getresponse()
        if response.status != 200:
            raise RuntimeError(f"discovery failed with HTTP {response.status}")
        result = json.load(response)["result"]
        return result["_meta"]["io.modelcontextprotocol/serverInfo"]["version"]
    finally:
        conn.close()


def _exercise_network(binary, home, env):
    """Check the native networking process using only local pipes and loopback."""
    profile = home / "network"
    args = [binary, "init", profile]
    created = subprocess.run(args, cwd=home, env=env, stdin=subprocess.DEVNULL,
                             capture_output=True, encoding="utf-8", timeout=20, check=False)
    created.check_returncode()
    peer = created.stdout.strip()
    if not re.fullmatch(r"[1-9A-HJ-NP-Za-km-z]{1,128}", peer):
        raise ValueError("invalid networking identity")
    if os.name == "nt":
        loaded = subprocess.run(
            [binary, "peer", profile], cwd=home, env=env, stdin=subprocess.DEVNULL,
            capture_output=True, encoding="utf-8", timeout=20, check=True,
        )
        if loaded.stdout.strip() != peer or loaded.stderr:
            raise ValueError("networking identity changed on reload")
    result = subprocess.run(
        [binary, "hub", profile, "127.0.0.1:0", "127.0.0.1:1"],
        cwd=home, env=env, input="", capture_output=True, encoding="utf-8", timeout=20, check=True,
    )
    ready = json.loads(result.stdout)
    listen = ready.get("listen", "")
    if (ready.get("op") != "ready" or ready.get("peer") != peer
            or not re.fullmatch(r"127\.0\.0\.1:[1-9][0-9]{0,4}", listen)):
        raise ValueError("networking subprocess did not start and stop on private pipes")


def _terminate_daemon(daemon):
    """Terminate and reap the owned process with bounded waits."""
    daemon.terminate()
    try:
        return daemon.wait(timeout=8)
    except subprocess.TimeoutExpired:
        daemon.kill()
        daemon.wait(timeout=5)
        raise


def _stop_daemon(daemon, pid):
    """Check the running daemon's exit status and removal of its PID file."""
    if daemon.poll() is not None:
        raise RuntimeError("verification daemon exited before shutdown")
    if os.name == "nt":
        try:
            daemon.send_signal(signal.CTRL_BREAK_EVENT)
        except OSError:
            # A runner without a console cannot signal the child process group.
            if daemon.poll() is not None:
                raise RuntimeError("verification daemon exited before shutdown") from None
            _terminate_daemon(daemon)
            print("Windows daemon shutdown unverified because console break was unavailable. Forced cleanup completed.",
                  file=sys.stderr)
            return
        result = daemon.wait(timeout=3)
    else:
        result = _terminate_daemon(daemon)
    if result != 0 or pid.exists():
        raise RuntimeError("verification daemon did not shut down cleanly")


@contextmanager
def _verify_shutdown(daemon, pid):
    """Verify shutdown after the smoke succeeds and reap the child after any failure."""
    try:
        yield
        _stop_daemon(daemon, pid)
    except BaseException as error:
        try:
            if daemon.poll() is None:
                _terminate_daemon(daemon)
        except (OSError, subprocess.SubprocessError):
            error.add_note("verification daemon cleanup failed")
        raise


def _exercise_features(binary, daemon, discovery, disposable_windows):
    # Each fixture uses private, temporary profiles. Neither publishes a
    # listing nor touches the database or credentials of an installed hub.
    root = Path(__file__).resolve().parents[1]
    extra = ["--disposable-windows-runner"] if disposable_windows else []
    subprocess.run([sys.executable, "-B", root / "scripts/test_native_database.py",
                    "--binary", binary, "--daemon", daemon, *extra], check=True, timeout=180)
    subprocess.run([sys.executable, "-B", root / "src/bin/discovery/process.py", discovery],
                   check=True, timeout=180)


def verify(binary, expected, bundle=False, managed_clients=False, disposable_windows=False):
    """Test the version, daemon, isolated installer setup and optional bundled networking."""
    suffix = binary.suffix if binary.suffix.lower() == ".exe" else ""
    daemon_binary = binary.with_name("maircd" + suffix)
    network_binary = binary.with_name("mairc-net" + suffix)
    discovery_binary = binary.with_name("mairc-discovery" + suffix)
    if bundle and os.name == "nt" and not disposable_windows:
        raise ValueError("Windows bundle checks require --disposable-windows-runner")
    with tempfile.TemporaryDirectory(prefix="mairc-verify-") as temp:
        home = Path(temp).resolve()
        hub = home / "hub"
        hub.mkdir(mode=0o700)
        env = {key: os.environ[key] for key in ("SystemRoot", "COMSPEC", "PATHEXT", "WINDIR")
               if key in os.environ}
        env["PATH"] = (str(Path(env.get("SystemRoot", r"C:\Windows")) / "System32")
                       if os.name == "nt" else os.defpath)
        env.update(HOME=str(home), USERPROFILE=str(home), MAIRC_HOME=str(hub), APPDATA=str(home),
                   LOCALAPPDATA=str(home), XDG_CONFIG_HOME=str(home), XDG_DATA_HOME=str(home),
                   XDG_STATE_HOME=str(home), XDG_RUNTIME_DIR=str(home), TMPDIR=str(home),
                   TEMP=str(home), TMP=str(home))
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        (hub / "config.json").write_text(json.dumps({"listen": f"127.0.0.1:{port}"}), encoding="utf-8")

        def run(program, *args, expected_code=0):
            result = subprocess.run([program, *args], env=env, cwd=home, stdin=subprocess.DEVNULL, check=False,
                                    stdout=subprocess.PIPE, encoding="utf-8", timeout=20)
            if result.returncode != expected_code:
                print(result.stdout, file=sys.stderr)
                result.check_returncode()
                raise ValueError(f"{args[0]} unexpectedly succeeded")
            return result.stdout

        executables = (binary, daemon_binary, network_binary, discovery_binary) if bundle else (binary,)
        for executable in executables:
            if run(executable, "version").strip() != expected:
                raise ValueError(f"{executable.name} version differs from tag")
        if bundle:
            _exercise_features(binary, daemon_binary, discovery_binary, disposable_windows)
            _exercise_network(network_binary, home, env)
            if os.name == "nt":
                from test_windows_federation import verify as verify_windows_federation
                from test_windows_spoke import verify as verify_windows_spoke

                verify_windows_spoke(binary)
                verify_windows_federation(binary)

        clients = ["--only", "codex,gemini,agy"]
        settings = (
            home / ".codex/config.toml",
            home / ".gemini/settings.json",
            home / ".gemini/config/mcp_config.json",
            home / ".gemini/config/hooks.json",
        )
        run(binary, "install", *clients, "--dry-run", "--yes")
        if any(path.exists() for path in settings):
            raise ValueError("preview modified client settings")
        command = [daemon_binary] if bundle else [binary, "daemon"]
        flags = subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0
        daemon = subprocess.Popen(command, cwd=home, env=env, stdin=subprocess.DEVNULL,
                                  creationflags=flags)
        pid = hub / "daemon.pid"
        with _verify_shutdown(daemon, pid):
            deadline = time.monotonic() + 15
            while daemon.poll() is None and time.monotonic() < deadline:
                if pid.is_file() and pid.read_text(encoding="ascii").strip() == str(daemon.pid):
                    status = subprocess.run([binary, "status"], env=env, cwd=home, capture_output=True, check=False,
                                            encoding="utf-8", timeout=5)
                    if status.returncode == 0 and status.stdout.startswith(f"running {expected},"):
                        break
                time.sleep(0.1)
            else:
                raise RuntimeError("local verification daemon did not start")
            if _discovered_version(port, hub) != expected:
                raise ValueError("MCP discovery version differs from tag")
            run(binary, "install", *clients, "--yes")
            # A fresh Antigravity seat emits a join hint at SessionStart.
            # Doctor must probe the quiet PreInvocation handler instead.
            run(binary, "doctor", *clients)
            skill = (binary.parent / "skills/mairc/SKILL.md").read_bytes()
            for directory in (".agents", ".gemini", ".gemini/config"):
                if (home / directory / "skills/mairc/SKILL.md").read_bytes() != skill:
                    raise ValueError("embedded skill differs from archived skill")
            before = [path.read_bytes() for path in settings]
            run(binary, "install", *clients, "--yes")
            if [path.read_bytes() for path in settings] != before:
                raise ValueError("repeat installation changed client settings")
            run(binary, "install", *clients, "--uninstall", "--yes")
            if any(path.exists() for path in settings):
                raise ValueError("uninstall left managed settings")
            if managed_clients:
                from test_client_modes import check_install

                check_install(run, binary, home)


def main():
    """Run the original standalone smoke or exercise all sibling archive binaries."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("expected")
    parser.add_argument("--bundle", action="store_true")
    parser.add_argument("--managed-clients", action="store_true")
    parser.add_argument("--disposable-windows-runner", action="store_true")
    args = parser.parse_args()
    verify(args.binary.resolve(strict=True), args.expected, args.bundle, args.managed_clients,
           args.disposable_windows_runner)


if __name__ == "__main__":
    main()
