"""Test Linux Tor authorization against a disposable, simulated Unix control socket."""

import argparse
import base64
import json
import os
import socket
import stat
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path


def _call(binary, *args, data=None, success=True):
    result = subprocess.run(
        [binary, *args],
        input=json.dumps(data).encode() + b"\n" if data is not None else b"",
        capture_output=True,
        timeout=20,
        check=False,
    )
    if success:
        assert result.returncode == 0 and not result.stderr
    else:
        assert result.returncode != 0 and result.stderr and not result.stdout
    return result.stdout + result.stderr


def _check(path, mode=0o600):
    info = path.lstat()
    assert info.st_uid == os.geteuid() and stat.S_IMODE(info.st_mode) == mode
    if mode == 0o600:
        assert stat.S_ISREG(info.st_mode) and info.st_nlink == 1
    else:
        assert stat.S_ISDIR(info.st_mode)


def _write(path, data):
    with path.open("xb") as file:
        os.fchmod(file.fileno(), 0o600)
        file.write(data)


class _Controller:
    def __init__(self, root):
        self.root = root
        self.cookie = os.urandom(32)
        _write(root / "cookie", self.cookie)
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.bind(str(root / "control"))
        (root / "control").chmod(0o600)
        self.sock.listen(1)
        self.sock.settimeout(8)

    def handle(self, command, foreign=False, fail=False):
        """Respond only to authenticated, scope-checked control commands."""
        connection, _ = self.sock.accept()
        with connection, connection.makefile("rb") as reader:
            connection.settimeout(8)
            expected = b"AUTHENTICATE " + self.cookie.hex().encode() + b"\r\n"
            assert reader.readline(256) == expected
            connection.sendall(b"250 OK\r\n")
            assert reader.readline(256) == (
                b"GETCONF DataDirectory ClientOnionAuthDir HiddenServiceOptions\r\n"
            )
            service = "other" if foreign else "service"
            connection.sendall((
                f"250-DataDirectory={self.root}/data\r\n"
                f"250-ClientOnionAuthDir={self.root}/auth\r\n"
                f"250-HiddenServiceDir={self.root}/{service}\r\n"
                "250 HiddenServicePort=4278 127.0.0.1:4278\r\n"
            ).encode())
            if command is None:
                assert not reader.readline(256)
                return
            assert reader.readline(256) == b"SIGNAL " + command + b"\r\n"
            connection.sendall(b"552 refused\r\n" if fail else b"250 OK\r\n")


def _exercise(binary, root):
    profile = root / "machine"
    pin = _call(binary, "init", root / "hub").decode().strip()
    request = json.loads(_call(binary, "join-request", profile, "machine"))
    stem = "b" * 54 + "ad"
    approve = dict(v=1, peer=request["peer"], auth=request["auth"], hub="f" * 32,
                   onion=stem + ".onion:4278", pin=pin, expiresMs=int(time.time() * 1000) + 60000)
    _call(binary, "join-approve", profile, data=approve)
    secret = base64.b32encode((profile / "tor-client.key").read_bytes()).rstrip(b"=")
    tor = root / "tor"
    tor.mkdir(mode=0o700)
    auth = tor / "auth"
    auth.mkdir(mode=0o700)
    (tor / "data").mkdir(mode=0o700)
    _call(binary, "tor-auth", tor, data=dict(op="guard"))
    clients = tor / "service" / "authorized_clients"
    guard = clients / "mairc-guard.auth"
    _check(clients, 0o700)
    _check(guard)
    preserved = guard.read_bytes()
    assert preserved.startswith(b"descriptor:x25519:") and preserved.endswith(b"\n")
    assert len(base64.b32decode(preserved.split(b":")[-1].strip() + b"====")) == 32
    machine = "1" * 32
    entry = clients / f"mairc-{machine}.auth"
    install = dict(op="approve", machine=machine, public=request["auth"])
    revoke = dict(op="revoke", machine=machine)
    provision = dict(op="provision", profile=str(profile))
    control = _Controller(tor)
    with control.sock, ThreadPoolExecutor(max_workers=1) as worker:
        def apply(data, command=b"RELOAD", *, foreign=False, fail=False):
            task = worker.submit(control.handle, command, foreign, fail)
            success = command is not None and not fail
            output = _call(binary, "tor-auth", tor, data=data, success=success)
            task.result()
            assert secret not in output and request["auth"].encode() not in output
            assert control.cookie.hex().encode() not in output
            assert (b"restart required" in output) == success

        apply(install, None, foreign=True)
        assert not entry.exists()
        _write(clients / ".mairc-auth-write", b"interrupted")
        apply(install, fail=True)
        _check(entry)
        assert entry.read_text() == "descriptor:x25519:" + request["auth"] + "\n"
        assert not (clients / ".mairc-auth-write").exists()
        apply(install)
        apply(install)
        entry.chmod(0o644)
        apply(revoke, None)
        assert entry.exists()
        entry.chmod(0o600)

        target = auth / f"mairc-{stem}.auth_private"
        other = tor / "unrelated"
        _write(other, b"untouched")
        target.symlink_to(other)
        apply(provision, None)
        assert other.read_bytes() == b"untouched"
        target.unlink()
        _write(auth / ".mairc-auth-write", b"partial")
        apply(provision)
        apply(provision)
        _check(target)
        assert target.read_bytes() == stem.encode() + b":descriptor:x25519:" + secret + b"\n"
        unrelated = clients / "operator.auth"
        _write(unrelated, preserved)
        apply(revoke, b"SHUTDOWN")
        assert unrelated.read_bytes() == preserved and not entry.exists()
        unrelated.unlink()
        apply(install)
        apply(revoke, b"SHUTDOWN", fail=True)
        assert not entry.exists() and guard.read_bytes() == preserved
        apply(revoke, b"SHUTDOWN")
        assert list(clients.glob("*.auth")) == [guard]
        _check(guard)


def main():
    """Run against an explicit staged Linux binary without contacting Tor."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        _exercise(args.binary.resolve(strict=True), Path(tmp).resolve())
    print("Tor authorization file and simulated control checks passed")


if __name__ == "__main__":
    main()
