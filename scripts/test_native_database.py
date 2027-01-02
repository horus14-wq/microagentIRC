"""Smoke a staged SQLCipher binary in a disposable native profile and loopback hub."""

import argparse
import contextlib
import json
import os
import secrets
import socket
import sqlite3
import subprocess
import tempfile
from pathlib import Path

if __package__:
    from .test_native_managed import _daemon
else:
    from test_native_managed import _daemon

_MARKER = "fixture-native-database-message-71349"


def _windows_private(root):
    # The reader requires one protected allow entry and the token user's SID.
    # Removing inheritance leaves the explicit entries from Python's mode 0700.
    shell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    script = """
    $ErrorActionPreference = 'Stop'
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $sddl = "O:${sid}D:P(A;;FA;;;${sid})"
    $dir = [Security.AccessControl.DirectorySecurity]::new()
    $dir.SetSecurityDescriptorSddlForm($sddl)
    $file = [Security.AccessControl.FileSecurity]::new()
    $file.SetSecurityDescriptorSddlForm($sddl)
    foreach ($sub in 'hub','credentials') {
        $path = [IO.Path]::Combine($env:FIXTURE_ROOT, $sub)
        [void][IO.Directory]::CreateDirectory($path, $dir)
    }
    foreach ($name in 'mairc-database','mairc-database-recovery') {
        $path = [IO.Path]::Combine($env:FIXTURE_ROOT, 'credentials', $name)
        [IO.File]::Create($path, 4096, [IO.FileOptions]::None, $file).Dispose()
    }
    """
    subprocess.run([shell, "-NoProfile", "-NonInteractive", "-Command", script],
                   cwd=root, env={"SystemRoot": os.environ["SystemRoot"], "FIXTURE_ROOT": str(root)},
                   check=True, timeout=20, stdin=subprocess.DEVNULL)


def _environment(root, home, credentials):
    env = {key: str(root) for key in (
        "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TMP", "TEMP", "TMPDIR",
        "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "XDG_DATA_HOME",
    )}
    env.update(MAIRC_HOME=str(home), CREDENTIALS_DIRECTORY=str(credentials), PATH=os.defpath)
    if os.name == "nt":
        # Required by Windows process and system APIs; do not inherit profile or mairc settings.
        env["SystemRoot"] = os.environ["SystemRoot"]
    return env


def _run(binary, env, action, *, success=True):
    result = subprocess.run([str(binary), "database", action], cwd=env["MAIRC_HOME"],
                            env=env, stdin=subprocess.DEVNULL, capture_output=True,
                            text=True, timeout=60, check=False)
    if (result.returncode == 0) != success:
        raise AssertionError(f"database {action} returned {result.returncode}")
    return result.stdout.strip()


def _exercise(binary, root, plain=None, daemon=None):
    home, credentials = root / "hub", root / "credentials"
    if os.name == "nt":
        _windows_private(root)
    else:
        home.mkdir(mode=0o700)
        credentials.mkdir(mode=0o700)
    env = _environment(root, home, credentials)
    for name in ("mairc-database", "mairc-database-recovery"):
        path = credentials / name
        if os.name != "nt":
            path.touch(mode=0o600, exist_ok=False)
        with path.open("r+b") as file:
            file.write(secrets.token_bytes(32))
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    (home / "config.json").write_text(json.dumps({"listen": f"127.0.0.1:{port}"}), encoding="utf-8")
    # Wait for the new process's PID and health endpoint before stopping it.
    with _daemon(plain or binary, env, port):
        pass
    path = home / "mairc.db"
    with contextlib.closing(sqlite3.connect(path)) as db:
        db.execute("INSERT INTO message(at_ms,sender,kind,body) VALUES(1,'fixture','pm',?)", (_MARKER,))
        db.commit()
    assert _run(binary, env, "status") == "plaintext SQLite"
    if plain:
        assert _run(plain, env, "status") == "plaintext SQLite"
    assert "SQLCipher" in _run(binary, env, "preview")
    assert "key version 1" in _run(binary, env, "enable")
    if plain:
        _run(plain, env, "status", success=False)
    assert not path.read_bytes().startswith(b"SQLite format 3\x00")
    with contextlib.closing(sqlite3.connect(path)) as db:
        try:
            db.execute("SELECT count(*) FROM sqlite_schema").fetchone()
        except sqlite3.DatabaseError:
            pass
        else:
            raise AssertionError("ordinary SQLite read encrypted storage")
    # The newly switched database is closed with every page in the main file.
    needed = 4 * path.stat().st_size + 16 * 1024 * 1024
    assert _run(binary, env, "preview").endswith(
        f"estimated free space required {needed} bytes, next key version 2"
    )
    assert "key version 2" in _run(binary, env, "rotate")
    service = credentials / "mairc-database"
    saved = service.read_bytes()
    service.write_bytes(secrets.token_bytes(32))
    _run(binary, env, "status", success=False)
    service.write_bytes(saved)
    assert "key version 3" in _run(binary, env, "restore")
    assert "SQLCipher" in _run(binary, env, "status")
    with _daemon(daemon or binary, env, port, standalone=daemon is not None):
        pass
    assert "verified encrypted export" in _run(binary, env, "export")
    for file in root.rglob("*"):
        if file.is_file() and _MARKER.encode() in file.read_bytes():
            raise AssertionError(f"plaintext fixture in {file.name}")


def main():
    """Run only an explicit staged binary; Windows requires a disposable runner account."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--plain", type=Path)
    parser.add_argument("--daemon", type=Path, help="standalone maircd for encrypted restart")
    parser.add_argument("--disposable-windows-runner", action="store_true")
    args = parser.parse_args()
    if not args.binary.is_absolute():
        parser.error("--binary must be an absolute staged executable path")
    binary = args.binary.resolve(strict=True)
    if args.plain and not args.plain.is_absolute():
        parser.error("--plain must be an absolute staged executable path")
    plain = args.plain.resolve(strict=True) if args.plain else None
    if args.daemon and not args.daemon.is_absolute():
        parser.error("--daemon must be an absolute staged executable path")
    daemon = args.daemon.resolve(strict=True) if args.daemon else None
    if os.name == "nt" and not args.disposable_windows_runner:
        parser.error("Windows requires --disposable-windows-runner")
    with tempfile.TemporaryDirectory(prefix="mairc-native-cipher-") as temp:
        root = Path(temp).resolve()
        _exercise(binary, root, plain, daemon)
    print("native SQLCipher conversion, rotation, recovery and export smoke passed")


if __name__ == "__main__":
    main()
