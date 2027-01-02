"""Smoke-test a staged mairc on native IPC with an isolated loopback hub."""

import argparse
import contextlib
import http.client
import json
import os
import queue
import re
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

_TIMEOUT = 15
_INIT = {
    "protocolVersion": "2025-06-18",
    "capabilities": {},
    "clientInfo": {"name": "native-managed-smoke", "version": "1"},
}
_PROOF_UNAVAILABLE = "conversation proof unavailable: check the local key service and hub"
_PENDING = "conversation pending: run a session hook or select a dedicated conversation and retry"
_OFFLINE = "key service unavailable\n"
_CONFLICT = "conversation conflict: close the other owner and reconnect"
_UNAVAILABLE = "protected delivery unavailable: check attachment, key service and peer pins"


def _expect(actual, expected, step):
    if actual != expected:
        raise AssertionError(f"{step}: unexpected result")


def _environment(root):
    # An allowlist drops proxy, MAIRC, desktop session and credential settings from the runner.
    env = {name: str(root) for name in (
        "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
        "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR",
        "TMPDIR", "TEMP", "TMP", "MAIRC_HOME",
    )}
    if os.name == "nt":
        env["SystemRoot"] = os.environ["SystemRoot"]
    return env


def _profile(env, root, tag, seat):
    home = root / tag
    profile = dict(env, MAIRC_KEY_HOME=str(home), MAIRC_MANAGED_CLI="codex",
                   MAIRC_CONVERSATION_ID="native-managed-smoke", MAIRC_SEAT=seat,
                   MAIRC_PRIVATE="required")
    if os.name == "nt":
        # keyd creates its own private ACLs. Keep the genuine DPAPI blob inside this home.
        return profile, home / "vault.dpapi"
    credentials = root / f"{tag}-credentials"
    credentials.mkdir(mode=0o700)
    wrapping = credentials / "mairc-vault"
    with open(wrapping, "xb", opener=_private_create) as stream:
        stream.write(secrets.token_bytes(32))
    return dict(profile, CREDENTIALS_DIRECTORY=str(credentials)), wrapping


def _private_create(path, flags):
    return os.open(path, flags, 0o600)


def _command(binary, env, *args, data=""):
    return subprocess.run(
        [binary, *args], cwd=env["MAIRC_HOME"], env=env, input=data, capture_output=True,
        encoding="utf-8", timeout=_TIMEOUT, check=False,
    )


def _keys(binary, env, *args, data=None):
    result = _command(binary, env, "keys", *args, data="" if data is None else json.dumps(data))
    _expect(result.returncode, 0, f"keys {args[0]}")
    return json.loads(result.stdout)


@contextlib.contextmanager
def _process(binary, env, *args, pipes=False, creationflags=0):
    with subprocess.Popen(
        [binary, *args], cwd=env["MAIRC_HOME"], env=env, encoding="utf-8",
        stdin=subprocess.PIPE if pipes else subprocess.DEVNULL,
        stdout=subprocess.PIPE if pipes else subprocess.DEVNULL,
        stderr=subprocess.DEVNULL, creationflags=creationflags,
    ) as process:
        try:
            yield process
        finally:
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=3)


def _await_ready(process, ready, label):
    deadline = time.monotonic() + _TIMEOUT
    while process.poll() is None and time.monotonic() < deadline:
        if ready():
            return
        try:
            process.wait(timeout=0.05)
        except subprocess.TimeoutExpired:
            continue
    raise RuntimeError(f"{label} failed to become ready (exit {process.poll()})")


@contextlib.contextmanager
def _daemon(binary, env, port, *, standalone=False):
    pidfile = Path(env["MAIRC_HOME"]) / "daemon.pid"

    args = () if standalone else ("daemon",)
    with _process(binary, env, *args) as process:
        def ready():
            try:
                if pidfile.read_text(encoding="ascii").strip() != str(process.pid):
                    return False
                with contextlib.closing(http.client.HTTPConnection("127.0.0.1", port, timeout=0.5)) as conn:
                    conn.request("GET", "/healthz")
                    response = conn.getresponse()
                    return response.status == 200 and response.read(3) == b"ok"
            except OSError:
                return False

        _await_ready(process, ready, "disposable hub")
        yield


def _hub_id(env, port):
    # Read only our loopback daemon after verifying its PID and readiness. The pin prevents
    # a test shim from starting a replacement daemon if the supervised listener goes down.
    token = (Path(env["MAIRC_HOME"]) / "token").read_text(encoding="ascii").strip()
    with contextlib.closing(http.client.HTTPConnection("127.0.0.1", port, timeout=3)) as conn:
        conn.request("POST", "/mcp", json.dumps({
            "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": _INIT,
        }), {"Authorization": f"Bearer {token}", "Content-Type": "application/json",
             "Accept": "application/json", "X-Mairc-Conversation": "1"})
        response = conn.getresponse()
        _expect(response.status, 200, "managed hub initialize")
        _expect(response.getheader("X-Mairc-Conversation"), "1", "managed hub capability")
        hub_id = response.getheader("X-Mairc-Hub", "")
        if not re.fullmatch(r"[0-9a-f]{32}", hub_id):
            raise AssertionError("managed hub did not advertise a valid ID")
        return hub_id


def _offline(binary, env):
    result = _command(binary, env, "keys", "status")
    _expect((result.returncode, result.stderr), (1, _OFFLINE), "offline key service status")


@contextlib.contextmanager
def _keyd(binary, env):
    with _process(binary, env, "keyd") as process:
        try:
            _await_ready(process, lambda: _command(binary, env, "keys", "status").returncode == 0,
                         "disposable key service")
        except RuntimeError:
            # Report only milestones. Vault bytes, process output and paths stay private.
            home = Path(env["MAIRC_KEY_HOME"])
            print("key service startup", "directory", home.is_dir(), "lock",
                  (home / "daemon.lock").is_file(), "vault", (home / "vault.v1").is_file(),
                  "DPAPI", (home / "vault.dpapi").is_file(), flush=True)
            raise
        try:
            yield
        finally:
            _keys(binary, env, "stop")
            _expect(process.wait(timeout=_TIMEOUT), 0, "key service shutdown")


@contextlib.contextmanager
def _shim(binary, env, *args, launcher=None, creationflags=0):
    command = launcher or (binary, "stdio", *args)
    with _process(command[0], env, *command[1:], pipes=True, creationflags=creationflags) as process:
        lines = queue.Queue()

        def read_stdout():
            # Windows select() accepts sockets only. The queue gives pipes an RPC deadline.
            for line in process.stdout:
                lines.put(line)
            lines.put(None)

        reader = threading.Thread(target=read_stdout, daemon=True)
        reader.start()
        serial = 0

        def rpc(method, params):
            nonlocal serial
            serial += 1
            process.stdin.write(json.dumps({
                "jsonrpc": "2.0", "id": serial, "method": method, "params": params,
            }) + "\n")
            process.stdin.flush()
            try:
                line = lines.get(timeout=_TIMEOUT)
            except queue.Empty:
                raise TimeoutError(f"stdio {method} reply") from None
            if line is None:
                raise RuntimeError(f"stdio closed during {method}")
            response = json.loads(line)
            _expect(response.get("id"), serial, "stdio reply id")
            return response

        def call(tool, **arguments):
            response = rpc("tools/call", {"name": f"irc_{tool}", "arguments": arguments})
            if "error" in response:
                return response["error"]["message"]
            return response["result"]["content"][0]["text"]

        try:
            init = rpc("initialize", _INIT)
            _expect(init.get("result", {}).get("protocolVersion"), "2025-06-18", "stdio initialize")
            yield call
        finally:
            process.stdin.close()
            _expect(process.wait(timeout=_TIMEOUT), 0, "stdio shutdown")
            reader.join(timeout=1)


def _silent_hook(binary, env):
    result = _command(binary, env, "hook", "--managed-cli=codex", data=json.dumps({
        "session_id": env["MAIRC_CONVERSATION_ID"], "hook_event_name": "PostToolUse",
    }))
    _expect((result.returncode, result.stdout), (0, ""), "unrelated managed hook silence")


def _identity(binary, env):
    agents = _keys(binary, env, "status")["agents"]
    _expect(len(agents), 1, "vault registration count")
    _expect(agents[0]["private"], "required", "vault protection policy")
    return agents[0]["agent"]


def _enrol(binary, left, right, left_id, right_id):
    aster = _keys(binary, left, "public", left_id, "Aster")
    birch = _keys(binary, right, "public", right_id, "Birch")
    _keys(binary, left, "trust", left_id, birch["fingerprint"], data=birch)
    _keys(binary, right, "trust", right_id, aster["fingerprint"], data=aster)


@contextlib.contextmanager
def _missing_file(wrapping):
    hidden = wrapping.with_suffix(".held")
    wrapping.rename(hidden)
    try:
        yield
        _expect(wrapping.exists(), False, "missing wrapping material was not replaced")
    finally:
        hidden.replace(wrapping)


def _change_owner(binary, left, right, left_id, right_id, aster, birch):
    """Exercise name reuse and one-use takeover with a protected PM still queued."""
    _expect(aster("send", to="Birch", text="before-rename"), "sent", "queue before rename")
    _expect(birch("name", name="Cedar"), "you are Cedar", "rename protected recipient")
    _expect(_identity(binary, right), right_id, "rename preserved recipient identity")

    # The new conversation uses the same OS user, vault and old spelling.
    fresh = dict(right, MAIRC_CONVERSATION_ID="native-new-chat")
    with _shim(binary, fresh) as other:
        _expect(other("name", name="Birch"), "you are Birch", "fresh registration reused name")
        _expect(other("read"), "nothing new", "fresh owner cannot read previous mail")
        _expect(aster("send", to="Birch", text="old-pin"), _UNAVAILABLE,
                "reused name does not inherit peer verification")
        _expect(other("read"), "nothing new", "unverified send delivered nothing")

    # Only an approved owner may replace a live attachment. The old connection must
    # lose both send and read access before the replacement recovers the queued PM.
    takeover = dict(right, MAIRC_TAKEOVER="1")
    with _shim(binary, takeover) as refused:
        _expect(refused("name"), _PROOF_UNAVAILABLE, "takeover without owner approval")
    _keys(binary, right, "takeover", right_id)
    with _shim(binary, takeover) as successor:
        _expect(successor("name"), "you are Cedar", "approved takeover")
        _expect(birch("read"), _CONFLICT, "old reader fenced")
        _expect(birch("send", to="Aster", text="stale"), _CONFLICT, "old sender fenced")
        _expect(successor("read"), "pm Aster: before-rename", "mail retained after rename")
        _expect(successor("read"), "nothing new", "recovered mail drained once")
        _expect(aster("read"), "nothing new", "stale sender delivered nothing")
        _expect(aster("send", to="Cedar", text="before-pin"), _UNAVAILABLE,
                "new spelling needs a new verified card")
        cedar = _keys(binary, right, "public", right_id, "Cedar")
        _keys(binary, left, "trust", left_id, cedar["fingerprint"], data=cedar)
        _expect(aster("send", to="Cedar", text="verified"), "sent", "accept updated card")
        _expect(successor("read"), "pm Aster: verified", "new PM after verification")
        _expect(successor("read"), "nothing new", "no other PM after verification")
        with _shim(binary, takeover) as replay:
            _expect(replay("name"), _PROOF_UNAVAILABLE, "takeover approval already spent")


# PowerShell can return while a native command still owns the redirected
# Windows pipes. Pump bytes both ways and wait for the actual child to exit
# before replacing its profile or removing the staged executable.
_POWERSHELL_STDIO = """\
$ErrorActionPreference = 'Stop'
$start = [System.Diagnostics.ProcessStartInfo]::new(
    [IO.Path]::Combine([Environment]::CurrentDirectory, 'cli with spaces', 'mairc.exe'), 'stdio')
$start.UseShellExecute = $false
$start.RedirectStandardInput = $true
$start.RedirectStandardOutput = $true
$child = [System.Diagnostics.Process]::Start($start)
try {
    $outTask = $child.StandardOutput.BaseStream.CopyToAsync([Console]::OpenStandardOutput())
    # Windows backs the child's input with a buffered FileStream. The
    # StreamWriter's AutoFlush does not apply when copying raw bytes.
    $source = [Console]::OpenStandardInput()
    $sink = $child.StandardInput.BaseStream
    $buffer = [byte[]]::new(4096)
    while (($count = $source.Read($buffer, 0, $buffer.Length)) -gt 0) {
        $sink.Write($buffer, 0, $count)
        $sink.Flush()
    }
    $child.StandardInput.Close()
    $outTask.GetAwaiter().GetResult()
    $child.WaitForExit()
    exit $child.ExitCode
} finally {
    if (!$child.HasExited) { $child.Kill() }
    $child.Dispose()
}
"""


def _launch_profiles(binary, left, right, powershell):
    """Recover the renamed profile under different parents without changing its identity."""
    root = Path(right["MAIRC_HOME"])
    directory = root / "cli with spaces"
    directory.mkdir(mode=0o700)
    staged = directory / ("mairc.exe" if os.name == "nt" else "mairc")
    shutil.copy(binary, staged)
    launches = [("spaces", (staged, "stdio"), 0)]
    if powershell is not None:
        # Keep all shell input static. No profile, message or operator-supplied path
        # is interpolated. Use cmd /d to suppress AutoRun in the test VM.
        system = Path(os.environ["SystemRoot"]) / "System32"
        (root / "launch.cmd").write_bytes(b'@".\\cli with spaces\\mairc.exe" stdio\r\n')
        launches = [
            ("no-console", (staged, "stdio"), subprocess.CREATE_NO_WINDOW),
            ("cmd", (system / "cmd.exe", "/d", "/q", "/c", "launch.cmd"), 0),
            ("powershell", (powershell, "-NoLogo", "-NoProfile", "-NonInteractive", "-Command",
                            _POWERSHELL_STDIO), 0),
        ]
    with _shim(binary, left) as sender:
        _expect(sender("name"), "you are Aster", "sender reattached")
        for label, command, flags in launches:
            _expect(sender("send", to="Cedar", text=label), "sent", f"{label} queue")
            with _shim(staged, right, launcher=command, creationflags=flags) as reader:
                _expect(reader("name"), "you are Cedar", f"{label} profile")
                _expect(reader("read"), f"pm Aster: {label}", f"{label} delivery")
                _expect(reader("read"), "nothing new", f"{label} single delivery")
            print(f"PASS {label} profile recovery")


def _exercise(binary, env, port, left, right, outage, powershell=None):
    with _daemon(binary, env, port):
        hub_id = _hub_id(env, port)
        left["MAIRC_MANAGED_HUB"] = right["MAIRC_MANAGED_HUB"] = hub_id
        _silent_hook(binary, right)
        _offline(binary, right)
        with _keyd(binary, left), _keyd(binary, right), _shim(binary, left) as aster:
            _expect(aster("name", name="Aster"), "you are Aster", "first profile registration")
            with _shim(binary, left) as duplicate:
                _expect(duplicate("name"), _CONFLICT, "second live owner refused")
            with _shim(binary, right) as birch:
                # A separate vault sees the same public conversation hint and cannot claim Aster.
                _expect(birch("name", name="Aster"), "name taken", "different vault cannot claim Aster")
                _expect(birch("name", name="Birch"), "you are Birch", "second profile registration")
                left_id, right_id = _identity(binary, left), _identity(binary, right)
                if left_id == right_id:
                    raise AssertionError("isolated profiles shared a registration")
                _enrol(binary, left, right, left_id, right_id)
            _expect(aster("send", to="Birch", text="only-birch"), "sent", "send to offline Birch")
            _silent_hook(binary, right)
            with _shim(binary, right, "--managed-cli=codex") as unverified:
                _expect(unverified("read"), _PENDING, "installed shim ignored the inherited profile")

    left["MAIRC_SEAT"], right["MAIRC_SEAT"] = right["MAIRC_SEAT"], left["MAIRC_SEAT"]
    with _daemon(binary, env, port), _keyd(binary, right):
        _expect(_hub_id(env, port), hub_id, "hub identity after restart")
        # Birch queues a reply while Aster and its key service are offline, after reversing startup order.
        with _shim(binary, right) as birch:
            _expect(birch("name"), "you are Birch", "Birch resumed after restart")
            _expect(_identity(binary, right), right_id, "Birch registration after restart")
            _expect(birch("read"), "pm Aster: only-birch", "Birch recovered queued mail")
            _expect(birch("read"), "nothing new", "Birch inbox drained once")
            _expect(birch("send", to="Aster", text="only-aster"), "sent", "send to offline Aster")

        with _shim(binary, left) as aster:
            # Enter and leave the supervised service with the same shim attached.
            with _keyd(binary, left):
                _expect(aster("name"), "you are Aster", "Aster resumed after restart")
                _expect(_identity(binary, left), left_id, "Aster registration after restart")
            _offline(binary, left)
            with outage:
                result = _command(binary, left, "keyd")
                _expect((result.returncode, result.stderr), (1, "key vault locked or unavailable\n"),
                        "existing vault requires its wrapping material")
                _expect(aster("read"), _PROOF_UNAVAILABLE, "attached reader fails closed during outage")
                _expect(aster("send", to="Birch", text="must-not-send"), _PROOF_UNAVAILABLE,
                        "attached sender fails closed during outage")
                _offline(binary, left)

        with _keyd(binary, left):
            with _shim(binary, left) as aster, _shim(binary, right) as birch:
                _expect(aster("name"), "you are Aster", "fresh attachment after key service recovery")
                _expect(_identity(binary, left), left_id, "Aster registration survived the outage")
                _expect(aster("read"), "pm Birch: only-aster", "pending mail recovered after outage")
                _expect(aster("read"), "nothing new", "Aster inbox drained once")
                _expect(birch("read"), "nothing new", "blocked send did not reach Birch")
                _change_owner(binary, left, right, left_id, right_id, aster, birch)
            _launch_profiles(binary, left, right, powershell)


def main():
    """Run the native smoke with new loopback, hub, vault and client state."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="staged native mairc executable")
    parser.add_argument("--temp-parent", type=Path, help="trusted local parent for a new temporary home")
    parser.add_argument("--windows-disposable-profile", action="store_true",
                        help="confirm Windows is running under a disposable, loaded OS user profile")
    parser.add_argument("--windows-pwsh", type=Path,
                        help="also test CMD, console-free launch and this trusted PowerShell executable")
    args = parser.parse_args()
    if sys.platform not in {"linux", "darwin", "win32"}:
        parser.error("expected Linux, macOS or Windows")
    if os.name == "nt" and not (args.windows_disposable_profile and args.temp_parent):
        parser.error("Windows requires --windows-disposable-profile and --temp-parent for DPAPI")
    if args.windows_pwsh is not None and (
        os.name != "nt" or not args.windows_pwsh.is_absolute()
        or args.windows_pwsh.name.lower() != "pwsh.exe" or not args.windows_pwsh.is_file()
    ):
        parser.error("--windows-pwsh requires an absolute path to pwsh.exe on Windows")
    binary = args.binary.resolve(strict=True)
    if not binary.is_file() or (os.name == "nt" and binary.suffix.lower() != ".exe"):
        parser.error("binary must be a staged native executable")
    parent = (args.temp_parent or Path("/tmp")).resolve(strict=True)
    for key in ("MAIRC_HOME", "MAIRC_KEY_HOME"):
        if key in os.environ and parent.is_relative_to(Path(os.environ[key]).resolve()):
            parser.error("temporary home must be outside inherited mairc homes")

    with tempfile.TemporaryDirectory(dir=parent, prefix="mairc-smoke-") as directory:
        root = Path(directory)
        if sys.platform == "darwin" and len(os.fsencode(root / "a" / "owner.sock")) >= 104:
            parser.error("use a shorter --temp-parent for macOS Unix sockets")
        env = _environment(root)
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        (root / "config.json").write_text(json.dumps({
            "listen": f"127.0.0.1:{port}", "private_cooldown_s": 0,
        }), encoding="utf-8")
        left, wrapping = _profile(env, root, "a", "one")
        right, _ = _profile(env, root, "b", "two")
        _exercise(binary, env, port, left, right, _missing_file(wrapping), args.windows_pwsh)
    provider = "Windows DPAPI" if os.name == "nt" else "service credential"
    print(f"PASS {sys.platform} ({provider}): ownership, recovery, name reuse and takeover")


if __name__ == "__main__":
    main()
