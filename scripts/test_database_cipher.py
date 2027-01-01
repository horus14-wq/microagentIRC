"""Exercise a staged SQLCipher mairc on disposable Linux homes and loopback listeners."""

import argparse
import contextlib
import json
import os
import secrets
import shutil
import socket
import sqlite3
import subprocess
import tempfile
from pathlib import Path

if __package__:
    from .test_conversations import _daemon, _shim
else:
    from test_conversations import _daemon, _shim

_BEFORE = "fixture-message-1258-before-conversion"
_AFTER = "fixture-message-2349-after-conversion"


def _run(binary, env, action, *, ok=True):
    result = subprocess.run(
        [binary, "database", action], cwd=env["MAIRC_HOME"], env=env, timeout=30, check=False,
        stdin=subprocess.DEVNULL, capture_output=True, text=True,
    )
    if (result.returncode == 0) != ok:
        raise AssertionError(f"unexpected database {action} exit {result.returncode}")
    return result.stdout.strip()


def _inspect(root):
    for path in root.rglob("*"):
        if path.is_file():
            data = path.read_bytes()
            if any(marker.encode() in data for marker in (_BEFORE, _AFTER)):
                raise AssertionError(f"plaintext in {path.name}")


def _credential(path):
    path.touch(mode=0o600)
    path.write_bytes(secrets.token_bytes(32))


def _exercise(binary, plain, root):
    home, creds = root / "hub", root / "credentials"
    for folder in (home, creds):
        folder.mkdir(mode=0o700)
    env = {name: str(root) for name in (
        "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TMPDIR", "XDG_CONFIG_HOME",
        "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "XDG_DATA_HOME",
    )}
    env.update(MAIRC_HOME=str(home), PATH=os.defpath, CREDENTIALS_DIRECTORY=str(creds))
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    config = home / "config.json"
    config.write_text(json.dumps({"listen": f"127.0.0.1:{port}", "private_cooldown_s": 0}))
    path = home / "mairc.db"
    record = home / "mairc.db.cipher"
    service = creds / "mairc-database"
    recovery = creds / "mairc-database-recovery"
    sender = dict(env, MAIRC_SEAT="sender")
    recipient = dict(env, MAIRC_SEAT="recipient")
    _run(binary, env, "status", ok=False)
    assert not path.exists()
    with _daemon(plain or binary, env), _shim(plain or binary, sender) as a, _shim(
        plain or binary, recipient
    ) as b:
        assert a("name").startswith("you are ")
        recipient_name = b("name").removeprefix("you are ").split()[0]
        assert a("send", to=recipient_name, text=_BEFORE) == "sent"
        _run(binary, env, "enable", ok=False)
    assert _run(binary, env, "status") == "plaintext SQLite"
    assert "SQLCipher" in _run(binary, env, "preview")
    with contextlib.closing(sqlite3.connect(path)) as db:
        assert db.execute("select body from message").fetchone() == (_BEFORE,)
    _credential(service)
    _run(binary, env, "enable", ok=False)
    recovery.touch(mode=0o600)
    recovery.write_bytes(service.read_bytes())
    _run(binary, env, "enable", ok=False)
    _credential(recovery)
    assert "key version 1" in _run(binary, env, "enable")
    assert not path.read_bytes().startswith(b"SQLite format 3")
    _inspect(root)
    with contextlib.closing(sqlite3.connect(path)) as db:
        try:
            db.execute("select count(*) from sqlite_schema")
        except sqlite3.DatabaseError:
            pass
        else:
            raise AssertionError("ordinary SQLite read encrypted storage")
    if plain:
        _run(plain, env, "status", ok=False)
    record.rename(home / "saved")
    _run(binary, env, "status", ok=False)
    (home / "saved").rename(record)
    path.rename(home / "saved")
    _run(binary, env, "status", ok=False)
    assert not path.exists()
    (home / "saved").rename(path)
    with _daemon(binary, env), _shim(binary, sender) as a:
        assert a("name").startswith("you are ")
        assert a("send", to=recipient_name, text=_AFTER) == "sent"
        assert (home / "mairc.db-wal").stat().st_size > 32
        _inspect(root)
        _run(binary, env, "rotate", ok=False)
    previous = record.read_bytes()
    assert _run(binary, env, "preview").endswith("next key version 2")
    assert record.read_bytes() == previous
    assert "key version 2" in _run(binary, env, "rotate")
    current = record.read_bytes()
    record.write_bytes(previous)
    _run(binary, env, "status", ok=False)
    record.write_bytes(current)
    saved = service.read_bytes()
    for bad in (b"", bytes(32), secrets.token_bytes(31), secrets.token_bytes(33),
                secrets.token_bytes(32)):
        service.write_bytes(bad)
        _run(binary, env, "status", ok=False)
    recovery.rename(creds / "offline")
    _run(binary, env, "restore", ok=False)
    (creds / "offline").rename(recovery)
    assert "key version 3" in _run(binary, env, "restore")
    replacement = service.read_bytes()
    service.write_bytes(saved)
    _run(binary, env, "status", ok=False)
    service.write_bytes(replacement)
    exported = home / _run(binary, env, "export").split()[-1]
    drill = root / "drill"
    shutil.copytree(exported, drill)
    shutil.copyfile(config, drill / "config.json")
    trial = dict(env, MAIRC_HOME=str(drill))
    damaged = drill / "mairc.db"
    data = bytearray(damaged.read_bytes())
    data[-64] ^= 1
    damaged.write_bytes(data)
    _run(binary, trial, "preview", ok=False)
    shutil.copyfile(exported / "mairc.db", damaged)
    assert "SQLCipher" in _run(binary, trial, "restore")
    for profile in (trial, env):
        with _daemon(binary, profile), _shim(binary, dict(profile, MAIRC_SEAT="recipient")) as b:
            assert b("name") == f"you are {recipient_name}"
            messages = b("read")
            assert _BEFORE in messages and _AFTER in messages
            assert _AFTER not in b("read")
    _inspect(root)


def main():
    """Run against explicit staged binaries, with optional ordinary-reader checks."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--plain", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="mairc-cipher-") as tmp:
        _exercise(args.binary.resolve(strict=True),
                  args.plain.resolve(strict=True) if args.plain else None, Path(tmp))
    print("SQLCipher migration, WAL, credentials, rotation, export and restore passed")


if __name__ == "__main__":
    main()
