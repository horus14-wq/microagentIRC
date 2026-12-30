#!/usr/bin/env python3
"""Smoke-test staged Windows binaries with a disposable enrollment and local spoke pipe."""

import argparse
import asyncio
from contextlib import asynccontextmanager
import json
import os
from pathlib import Path
import re
import socket
import sys
import tempfile
import time


SERVICE_DOWN = b"spoke service unavailable, Tor unknown, hub unknown\n"
SERVICE_READY = b"spoke service ready, Tor unavailable, hub unavailable\n"
UNAVAILABLE = {"code": -32000, "message": "spoke service unavailable"}
PEER = re.compile(r"[1-9A-HJ-NP-Za-km-z]{1,128}")


def _check(condition, message):
    if not condition:
        raise RuntimeError(message)


def _environment(root, home):
    # Do not inherit MAIRC settings, proxy configuration, user credentials, or
    # developer binaries from PATH. All supported settings roots are disposable.
    env = {key: os.environ[key] for key in ("SystemRoot", "COMSPEC", "PATHEXT", "WINDIR")
           if key in os.environ}
    env["PATH"] = str(Path(env.get("SystemRoot", r"C:\Windows")) / "System32")
    env.update(dict.fromkeys(("HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "XDG_CONFIG_HOME",
                              "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "TEMP", "TMP",
                              "TMPDIR"), str(root)))
    env["MAIRC_HOME"] = str(home)
    return env


def _frame(value):
    return json.dumps(value, separators=(",", ":")).encode("ascii") + b"\n"


def _bundle(binary, *siblings):
    requested = Path(binary)
    binary = requested.resolve(strict=True)
    _check(requested.name.lower() == "mairc.exe" and binary.is_file()
           and binary == requested.parent.resolve(strict=True) / requested.name,
           "expected the staged mairc.exe")
    paths = [binary]
    for name in siblings:
        path = binary.with_name(name)
        _check(path.is_file() and path.resolve(strict=True) == path, "expected a staged sibling executable")
        paths.append(path)
    return paths


class _Spoke:
    """Own all CLI subprocesses for one disposable Windows home."""

    def __init__(self, root, binary, net):
        self.root = root
        self.home = root / "s"
        self.profile = self.home / "spoke-profile"
        self.binary = binary
        self.net = net
        self.env = _environment(root, self.home)

    @asynccontextmanager
    async def child(self, program, *args, stdin=asyncio.subprocess.PIPE):
        """Start a directly owned process and reap it on every exit path."""
        process = await asyncio.create_subprocess_exec(
            program, *map(str, args), cwd=self.root, env=self.env, stdin=stdin,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE,
        )
        try:
            yield process
        finally:
            if process.returncode is None:
                try:
                    process.kill()
                except ProcessLookupError:
                    pass
                await asyncio.wait_for(process.communicate(), 5)

    async def command(self, program, *args, data=b"", code=0):
        """Run a bounded command without putting its output into CI logs."""
        async with self.child(program, *args) as process:
            out, err = await asyncio.wait_for(process.communicate(data), 10)
            _check(process.returncode == code, f"{args[0]} returned {process.returncode}, expected {code}")
            return out, err

    async def mairc(self, *args, **kwargs):
        """Run a CLI command in the fixture home."""
        return await self.command(self.binary, *args, **kwargs)

    async def status(self):
        """Read the exact offline or disconnected Windows spoke status."""
        out, err = await self.mairc("status", code=1)
        _check(not err, "the spoke status command wrote diagnostics")
        return out.replace(b"\r\n", b"\n")

    async def wait_for_pipe(self, process):
        """Synchronize on a real status exchange across the service pipe."""
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            _check(process.returncode is None, "the network helper exited before its pipe was ready")
            if await self.status() == SERVICE_READY:
                return
            await asyncio.sleep(0.05)
        raise RuntimeError("the Windows spoke pipe never became ready")

    async def empty_hook(self):
        """Check that the configured offline hook returns silently."""
        async with asyncio.timeout(5):
            out, err = await self.mairc("hook", "--client", "plain")
        _check(not out and not err, "the disconnected hook produced output")

    def no_daemon_files(self):
        """Check durable witnesses that a local daemon was never attempted."""
        for item in ("daemon.log", "daemon.pid", "token", "mairc.db"):
            _check(not (self.home / item).exists(), f"spoke created an unexpected {item}")

    async def deny_local_daemons(self, expected_status):
        """Refuse both local daemon entry points without changing spoke availability."""
        self.no_daemon_files()
        for binary, args in ((self.binary, ("daemon",)), (self.binary.with_name("maircd.exe"), ("--",))):
            out, err = await self.command(binary, *args, code=1)
            _check(not out and err.replace(b"\r\n", b"\n") == b"spoke cannot start a local daemon\n",
                   "configured spoke did not refuse the local daemon")
            _check(await self.status() == expected_status, "daemon refusal changed spoke status")
            self.no_daemon_files()


async def _ping(shim, request_id):
    shim.stdin.write(_frame({"jsonrpc": "2.0", "id": request_id, "method": "ping"}))
    await asyncio.wait_for(shim.stdin.drain(), 5)
    line = await asyncio.wait_for(shim.stdout.readline(), 5)
    _check(bool(line), "the stdio shim closed while the test session remained active")
    response = json.loads(line)
    _check(response.get("id") == request_id and response.get("jsonrpc") == "2.0",
           "the stdio response did not match its request")
    return response.get("error")


async def _enroll(spoke, daemon_port):
    args = ("join", "--label", "test-spoke")
    first, err = await spoke.mairc(*args)
    _check(not err, "the synthetic enrollment request wrote diagnostics")
    request = json.loads(first)
    _check(set(request) == {"v", "peer", "auth", "label"} and request["v"] == 1
           and request["label"] == "test-spoke" and PEER.fullmatch(request["peer"])
           and re.fullmatch(r"[A-Z2-7]{52}", request["auth"]), "unexpected public enrollment request")
    _check((spoke.home / "spoke").is_file(), "the pending enrollment did not persist the spoke role")
    await spoke.mairc("config", "set", "listen", f"127.0.0.1:{daemon_port}")
    _check(await spoke.mairc(*args) == (first, b""), "retry changed the enrollment request")
    _check(await spoke.status() == SERVICE_DOWN, "pending enrollment did not route to spoke status")
    await spoke.empty_hook()
    spoke.no_daemon_files()
    return first, request


async def _approve(spoke, first, request):
    pin, err = await spoke.command(spoke.net, "init", spoke.root / "p")
    pin = pin.decode("ascii").strip()
    _check(not err and PEER.fullmatch(pin) and pin != request["peer"], "fixture hub identity was invalid")
    approval = {
        "v": 1, "peer": request["peer"], "auth": request["auth"], "hub": "f" * 32,
        "onion": "b" * 54 + "ad.onion:4278", "pin": pin,
        "expiresMs": int(time.time() * 1000) + 300_000,
    }
    key = request["auth"]
    wrong_key = ("A" if key[0] != "A" else "B") + key[1:]
    flags = ("join", "--approve", "--no-service")
    out, err = await spoke.mairc(*flags, data=_frame(dict(approval, auth=wrong_key)), code=1)
    _check(not out and err.strip() == b"enrollment failed", "approval for another key was not rejected")
    _check(not (spoke.profile / "approval.json").exists(), "rejected approval left an installed grant")
    for _ in range(2):
        out, err = await spoke.mairc(*flags, data=_frame(approval))
        _check(not out and not err, "valid offline approval wrote unexpected output")
    _check(await spoke.mairc("join", "--label", "test-spoke") == (first, b""),
           "claiming the approved profile changed its public identity")


async def _configure(spoke, port, daemon_port):
    file = spoke.home / "config.json"
    buffer_args = ("config", "set", "spoke_buffer_ms", "1000")
    await spoke.mairc(*buffer_args)
    before = file.read_bytes()
    await spoke.mairc(*buffer_args)
    _check(file.read_bytes() == before, "identical settings changed the serialized configuration")
    await spoke.mairc("config", "set", "spoke_buffer_ms", "30001", code=1)
    _check(file.read_bytes() == before, "an invalid buffer setting changed the configuration")

    # Moving a file inside a single NTFS directory preserves its explicit ACL.
    # Produce a synthetic proxy setting from the protected file before recreating config.json.
    socks = file.rename(spoke.home / "spoke-socks")
    socks.write_bytes(f"127.0.0.1:{port}\n".encode("ascii"))
    await spoke.mairc(*buffer_args)
    await spoke.mairc("config", "set", "listen", f"127.0.0.1:{daemon_port}")
    await spoke.mairc("config", "set", "hook_timeout_ms", "50")
    _check(json.loads(file.read_bytes()) == {"spoke_buffer_ms": 1000, "hook_timeout_ms": 50,
                                              "listen": f"127.0.0.1:{daemon_port}"},
           "protected configuration did not survive replacement")


async def _exercise(spoke, port, daemon_port):
    first, request = await _enroll(spoke, daemon_port)
    await spoke.deny_local_daemons(SERVICE_DOWN)
    async with spoke.child(spoke.binary, "stdio") as shim:
        _check(await _ping(shim, 1) == UNAVAILABLE, "pending stdio did not fail closed")
        await _approve(spoke, first, request)
        await _configure(spoke, port, daemon_port)
        await spoke.deny_local_daemons(SERVICE_DOWN)
        for index in (2, 4):
            async with spoke.child(spoke.net, "spoke", spoke.home, stdin=asyncio.subprocess.DEVNULL) as service:
                await spoke.wait_for_pipe(service)
                if index == 2:
                    await spoke.deny_local_daemons(SERVICE_READY)
                gateway_error = await _ping(shim, index)
                _check(gateway_error is not None and gateway_error.get("code") == -32000
                       and gateway_error.get("message") in {"Tor unavailable", "hub unavailable"},
                       "stdio did not reach the service pipe")
                await spoke.empty_hook()
                if index == 2:
                    out, err = await spoke.command(spoke.net, "spoke", spoke.home, code=1)
                    _check(not out and err.strip() == b"mairc-net: spoke service unavailable",
                           "a duplicate service did not refuse the home pipe")
            _check(await spoke.status() == SERVICE_DOWN, "stopped spoke service still reported ready")
            _check(await _ping(shim, index + 1) == UNAVAILABLE, "stdio did not notice the pipe shutdown")
        shim.stdin.close()
        await asyncio.wait_for(shim.wait(), 5)
        _check(shim.returncode == 0 and not await shim.stderr.read(), "stdio failed to exit cleanly")
    await spoke.empty_hook()
    spoke.no_daemon_files()


def verify(binary):
    """Exercise staged Windows siblings without registering any supervisor or contacting Tor."""
    _check(sys.platform == "win32", "native Windows is required for the spoke pipe smoke test")
    binary, net, _ = _bundle(binary, "mairc-net.exe", "maircd.exe")
    with tempfile.TemporaryDirectory(prefix="ms-") as directory, socket.socket() as reserved, \
            socket.socket() as daemon_reserved:
        # Keep the port reserved without listening. Even a retry can reach only this
        # refused loopback endpoint, never a user's default Tor SOCKS listener.
        reserved.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        reserved.bind(("127.0.0.1", 0))
        daemon_reserved.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        daemon_reserved.bind(("127.0.0.1", 0))
        spoke = _Spoke(Path(directory).resolve(), binary, net)
        asyncio.run(_exercise(spoke, reserved.getsockname()[1], daemon_reserved.getsockname()[1]))


def main():
    """Run the smoke against a freshly staged Windows release directory."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True, help="staged mairc.exe with mairc-net.exe beside it")
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("this smoke test requires native Windows")
    verify(args.binary)
    print("Windows spoke process checks passed")


if __name__ == "__main__":
    main()
