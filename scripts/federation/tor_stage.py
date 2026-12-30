"""Supervise a disposable Tor endpoint over private JSON lines on stdio."""

import argparse
import base64
import binascii
import json
import os
import re
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tempfile
import time
from contextlib import ExitStack, contextmanager
from pathlib import Path

try:
    from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey
except ImportError:
    X25519PrivateKey = None

_LOOPBACK = "127.0.0.1"
_MAX_REQUEST = 8192
_MISSING_AUTH = 0xF4
_PORTS = {"backend_port", "socks_port", "onion_port"}
_FACTS = {"peer_id", "auth_public_key", "onion", "onion_port"}
_ONION = re.compile(r"[a-z2-7]{56}\.onion")
_PEER_ID = re.compile(r"[1-9A-HJ-NP-Za-km-z]{20,128}")
_TOR_PATH = re.compile(r"/[A-Za-z0-9_./-]+")


class _StageError(Exception):
    """Carry an error code safe to return over the controller pipe."""


def _require(ok, code):
    if not ok:
        raise _StageError(code)


def _private(path, kind, mode):
    entry = path.lstat()
    _require(
        kind(entry.st_mode)
        and entry.st_uid == os.geteuid()
        and stat.S_IMODE(entry.st_mode) == mode,
        "unsafe_path",
    )


def _create_root(path):
    # Paths are interpolated in torrc and must be literal, unquoted tokens.
    _require(
        _TOR_PATH.fullmatch(str(path))
        and len(os.fsencode(path / "r12345678" / "control")) < 104,
        "unsafe_path",
    )
    try:
        _require(path == path.resolve(), "unsafe_path")
    except RuntimeError:
        raise _StageError("unsafe_path") from None
    _private(path.parent, stat.S_ISDIR, 0o700)
    path.mkdir(mode=0o700)


def _private_input_output(stream):
    entry = os.fstat(stream.fileno())
    _require(
        stat.S_ISFIFO(entry.st_mode)
        or stat.S_ISSOCK(entry.st_mode)
        or (
            stat.S_ISREG(entry.st_mode)
            and entry.st_uid == os.geteuid()
            and stat.S_IMODE(entry.st_mode) == 0o600
        ),
        "private_ipc_required",
    )


def _write(path, data):
    # Every input to Tor is a new owner-only file under an owner-only directory.
    with open(
        path, "xb", opener=lambda name, flags: os.open(name, flags, 0o600)
    ) as file:
        file.write(data)


def _read(path, limit):
    _private(path, stat.S_ISREG, 0o600)
    with path.open("rb") as file:
        value = file.read(limit + 1)
    _require(len(value) <= limit, "bad_private_file")
    return value


def _b32(raw):
    return base64.b32encode(raw).decode("ascii").rstrip("=")


def _validate_public_key(value):
    _require(
        isinstance(value, str) and re.fullmatch(r"[A-Z2-7]{52}", value),
        "bad_facts",
    )
    raw = base64.b32decode(value + "====")
    _require(any(raw) and _b32(raw) == value, "bad_facts")


def _port(value):
    _require(type(value) is int and 1 <= value <= 65535, "bad_port")
    return value


def _peer_id(value):
    _require(isinstance(value, str) and _PEER_ID.fullmatch(value), "bad_facts")


def _facts(value):
    _require(isinstance(value, dict) and value.keys() == _FACTS, "bad_facts")
    _peer_id(value["peer_id"])
    _validate_public_key(value["auth_public_key"])
    _require(
        isinstance(value["onion"], str) and _ONION.fullmatch(value["onion"]),
        "bad_facts",
    )
    _port(value["onion_port"])


def _deadline(request, default):
    seconds = request.get("timeout", default)
    _require(type(seconds) is int and 1 <= seconds <= 600, "bad_timeout")
    return time.monotonic() + seconds


def _remaining(deadline):
    time_left = deadline - time.monotonic()
    _require(time_left > 0, "deadline_expired")
    return time_left


class _Control:
    """Send bounded Tor control requests over a cookie-authenticated local socket."""

    def __init__(self, connection, reader):
        self.connection = connection
        self.reader = reader

    def command(self, command, deadline, discard_private=False):
        self.connection.settimeout(_remaining(deadline))
        self.connection.sendall(command + b"\r\n")
        fields = {}
        for _ in range(12):
            self.connection.settimeout(_remaining(deadline))
            line = self.reader.readline(1024)
            if line == b"250 OK\r\n":
                return fields
            _require(
                line[:4] in (b"250-", b"250 ") and line.endswith(b"\r\n"),
                "tor_control_failed",
            )
            label, separator, value = line[4:-2].partition(b"=")
            _require(separator and label not in fields, "tor_control_failed")
            _require(
                not discard_private or label != b"PrivateKey", "tor_control_failed"
            )
            fields[label] = value
            if line.startswith(b"250 "):
                return fields
        raise _StageError("tor_control_failed")


def _terminate(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def _config(run, data, socks_port, publish):
    socks = "0"
    if socks_port is not None:
        socks = f"{_LOOPBACK}:{socks_port} OnionTrafficOnly ExtendedErrors"
    return (
        f"DataDirectory {data}\n"
        f"ControlSocket {run / 'control'}\n"
        f"CookieAuthFile {run / 'cookie'}\n"
        f"ClientOnionAuthDir {run / 'auth'}\n"
        f"SocksPort {socks}\n"
        "CookieAuthentication 1\n"
        "ControlPort 0\n"
        "ClientOnly 1\n"
        "RunAsDaemon 0\n"
        "SafeLogging 1\n"
        "SafeSocks 1\n"
        "DisableNetwork 1\n"
        f"PublishHidServDescriptors {int(publish)}\n"
    ).encode("ascii")


def _wait_for_control(process, run, deadline):
    control = run / "control"
    cookie = run / "cookie"
    while True:
        _require(process.poll() is None, "tor_exited")
        if control.exists() and cookie.exists():
            break
        time.sleep(min(0.05, _remaining(deadline)))
    entry = control.lstat()
    _require(
        stat.S_ISSOCK(entry.st_mode)
        and entry.st_uid == os.geteuid()
        and not entry.st_mode & 0o077,
        "unsafe_path",
    )
    return control, cookie


def _private_environment(home, temporary):
    return {
        "HOME": str(home),
        "USERPROFILE": str(home),
        "APPDATA": str(home),
        "LOCALAPPDATA": str(home),
        "XDG_STATE_HOME": str(home),
        "XDG_RUNTIME_DIR": str(home),
        "XDG_CONFIG_HOME": str(home),
        "XDG_DATA_HOME": str(home),
        "XDG_CACHE_HOME": str(home),
        "TMPDIR": str(temporary),
        "LC_ALL": "C",
        "PATH": os.defpath,
    }


@contextmanager
def _tor(
    binary,
    root,
    deadline,
    *,
    socks_port=None,
    data=None,
    client_auth=None,
    publish=False,
):
    with tempfile.TemporaryDirectory(prefix="r", dir=root) as temporary:
        run = Path(temporary)
        auth = run / "auth"
        auth.mkdir(mode=0o700)
        if client_auth is not None:
            _write(auth / "peer.auth_private", client_auth)
        data = data if data is not None else run / "data"
        data.mkdir(mode=0o700, exist_ok=True)
        _private(data, stat.S_ISDIR, 0o700)
        home = run / "home"
        home.mkdir(mode=0o700)
        _write(run / "defaults", b"")
        _write(run / "torrc", _config(run, data, socks_port, publish))
        command = [
            str(binary),
            "--defaults-torrc",
            str(run / "defaults"),
            "-f",
            str(run / "torrc"),
        ]
        launch = {
            "cwd": run,
            "env": _private_environment(home, run),
            "stdin": subprocess.DEVNULL,
            "stdout": subprocess.DEVNULL,
            "stderr": subprocess.DEVNULL,
            "start_new_session": True,
        }
        checked = subprocess.run(
            [*command, "--verify-config"],
            check=False,
            timeout=_remaining(deadline),
            **launch,
        )
        _require(checked.returncode == 0, "tor_config_invalid")
        with subprocess.Popen(command, **launch) as process:
            try:
                control_path, cookie_path = _wait_for_control(process, run, deadline)
                cookie = _read(cookie_path, 32)
                _require(len(cookie) == 32, "tor_control_failed")
                with socket.socket(socket.AF_UNIX) as connection:
                    connection.settimeout(_remaining(deadline))
                    connection.connect(str(control_path))
                    with connection.makefile("rb") as reader:
                        control = _Control(connection, reader)
                        control.command(
                            b"AUTHENTICATE " + cookie.hex().encode("ascii"), deadline
                        )
                        yield control
            finally:
                _terminate(process)


def _add_onion(control, key, client_public, ports, deadline, *, generate=False):
    flags = "V3Auth" if generate else "V3Auth,DiscardPK"
    options = (
        f" Flags={flags} Port={ports['onion_port']},{_LOOPBACK}:{ports['backend_port']}"
        f" ClientAuthV3={client_public}"
    ).encode("ascii")
    reply = control.command(
        b"ADD_ONION " + key + options, deadline, discard_private=not generate
    )
    stem = reply.get(b"ServiceID", b"")
    _require(re.fullmatch(rb"[a-z2-7]{56}", stem), "tor_control_failed")
    return stem.decode("ascii") + ".onion", reply.get(b"PrivateKey")


def _validate_onion_key(value):
    prefix = b"ED25519-V3:"
    _require(isinstance(value, bytes) and value.startswith(prefix), "bad_onion_key")
    encoded = value[len(prefix) :]
    _require(re.fullmatch(rb"[A-Za-z0-9+/]{86}(?:==)?", encoded), "bad_onion_key")
    try:
        raw = base64.b64decode(encoded + b"=" * (-len(encoded) % 4), validate=True)
    except binascii.Error:
        raise _StageError("bad_onion_key") from None
    _require(len(raw) == 64, "bad_onion_key")


def _bootstrap(control, port, deadline):
    control.command(b"SETCONF DisableNetwork=0", deadline)
    while True:
        phase = control.command(b"GETINFO status/bootstrap-phase", deadline)
        if b" PROGRESS=100 " in phase.get(b"status/bootstrap-phase", b""):
            break
        time.sleep(min(0.2, _remaining(deadline)))
    listeners = control.command(b"GETINFO net/listeners/socks", deadline)
    expected = f'"{_LOOPBACK}:{port}"'.encode("ascii")
    _require(
        listeners.get(b"net/listeners/socks") == expected, "unexpected_socks_listener"
    )


def _receive(sock, size, deadline):
    data = bytearray()
    while len(data) < size:
        sock.settimeout(_remaining(deadline))
        part = sock.recv(size - len(data))
        _require(part, "invalid_socks_reply")
        data.extend(part)
    return bytes(data)


def _probe_socks(local_port, facts, deadline):
    host = facts["onion"].encode("ascii")
    port = facts["onion_port"].to_bytes(2, "big")
    with socket.socket(socket.AF_INET) as sock:
        sock.settimeout(_remaining(deadline))
        sock.connect((_LOOPBACK, local_port))
        sock.sendall(b"\x05\x01\x00")
        _require(_receive(sock, 2, deadline) == b"\x05\x00", "invalid_socks_reply")
        sock.sendall(b"\x05\x01\x00\x03" + bytes([len(host)]) + host + port)
        version, reply, reserved, address_type = _receive(sock, 4, deadline)
        _require((version, reserved) == (5, 0), "invalid_socks_reply")
        sizes = {1: 4, 4: 16}
        size = sizes.get(address_type)
        if address_type == 3:
            size = _receive(sock, 1, deadline)[0]
        _require(size, "invalid_socks_reply")
        _receive(sock, size + 2, deadline)
        return reply


class _Stage:
    """Own the local service, its keys and the current bilateral approval."""

    def __init__(self, root, binary):
        self.root = root
        self.binary = binary
        self.local = None
        self.remote = None
        self.ports = None
        self.running = None
        self.closed = False

    def prepare(self, request):
        """Create a distinct local authorization key and an offline onion identity."""
        _require(self.local is None, "already_prepared")
        _peer_id(request.get("peer_id"))
        ports = {name: _port(request.get(name)) for name in _PORTS}
        _require(ports["backend_port"] != ports["socks_port"], "port_conflict")
        deadline = _deadline(request, 30)
        secret = X25519PrivateKey.generate()
        onion, onion_key = self._generate_onion(ports, deadline)
        with ExitStack() as failed:
            for name, value in (
                ("auth.key", secret.private_bytes_raw()),
                ("onion.key", onion_key),
            ):
                target = self.root / name
                failed.callback(target.unlink, missing_ok=True)
                _write(target, value)
            failed.pop_all()
        self.ports = ports
        self.local = {
            "peer_id": request["peer_id"],
            "auth_public_key": _b32(secret.public_key().public_bytes_raw()),
            "onion": onion,
            "onion_port": ports["onion_port"],
        }
        return {"facts": self.local}

    def _generate_onion(self, ports, deadline):
        # The offline placeholder has a throwaway client key and no descriptor publication.
        placeholder = _b32(X25519PrivateKey.generate().public_key().public_bytes_raw())
        with _tor(self.binary, self.root, deadline) as control:
            onion, private = _add_onion(
                control, b"NEW:ED25519-V3", placeholder, ports, deadline, generate=True
            )
        _validate_onion_key(private)
        return onion, private

    def approve(self, request):
        """Bind explicitly verified public facts to this local endpoint and its peer."""
        _require(self.running is None, "already_running")
        self.remote = None
        local = request.get("local_approved")
        remote = request.get("remote_approved")
        observed = request.get("remote_observed")
        for facts in (local, remote, observed):
            _facts(facts)
        _require(local == self.local and remote == observed, "approval_mismatch")
        _require(
            all(
                local[field] != remote[field]
                for field in ("peer_id", "auth_public_key", "onion")
            ),
            "identities_not_independent",
        )
        self.remote = remote.copy()

    def start(self, request):
        """Start an approved protected onion service and wait for Tor bootstrap."""
        deadline = _deadline(request, 180)
        with ExitStack() as started:
            control = started.enter_context(
                self._protected_service(deadline, publish=True)
            )
            _bootstrap(control, self.ports["socks_port"], deadline)
            self.running = started.pop_all()

    def check_offline(self, request):
        """Load the approved service and verify that networking stays disabled."""
        deadline = _deadline(request, 30)
        with self._protected_service(deadline, publish=False) as control:
            network = control.command(b"GETCONF DisableNetwork", deadline)
            listeners = control.command(b"GETINFO net/listeners/socks", deadline)
            _require(network.get(b"DisableNetwork") == b"1", "network_enabled")
            _require(
                listeners.get(b"net/listeners/socks") == b"",
                "unexpected_socks_listener",
            )

    def _approved_auth_key(self):
        auth_key = _read(self.root / "auth.key", 32)
        secret = X25519PrivateKey.from_private_bytes(auth_key)
        _require(
            _b32(secret.public_key().public_bytes_raw())
            == self.local["auth_public_key"],
            "approval_mismatch",
        )
        return auth_key

    @contextmanager
    def _protected_service(self, deadline, *, publish):
        _require(self.running is None, "already_running")
        _require(self.remote is not None, "approval_required")
        auth_key = self._approved_auth_key()
        stem = self.remote["onion"].removesuffix(".onion")
        auth = f"{stem}:descriptor:x25519:{_b32(auth_key)}\n".encode("ascii")
        key = _read(self.root / "onion.key", 128)
        _validate_onion_key(key)
        with _tor(
            self.binary,
            self.root,
            deadline,
            socks_port=self.ports["socks_port"],
            data=self.root / "data",
            client_auth=auth,
            publish=publish,
        ) as control:
            onion, _ = _add_onion(
                control, key, self.remote["auth_public_key"], self.ports, deadline
            )
            _require(onion == self.local["onion"], "approval_mismatch")
            yield control

    def stop(self):
        """Stop the service and keep the prepared profile and approval."""
        if self.running is not None:
            running, self.running = self.running, None
            running.close()

    def teardown(self):
        """Stop the service and delete the owned profile once."""
        if not self.closed:
            try:
                self.stop()
            finally:
                shutil.rmtree(self.root)
                self.closed = True

    def rotate(self, request):
        """Replace the stopped onion identity and require fresh approvals."""
        _require(self.running is None, "already_running")
        _require(self.local is not None, "prepare_required")
        deadline = _deadline(request, 30)
        with tempfile.TemporaryDirectory(prefix="key", dir=self.root) as temporary:
            replacement = Path(temporary) / "onion.key"
            onion, private = self._generate_onion(self.ports, deadline)
            _require(onion != self.local["onion"], "identities_not_independent")
            _write(replacement, private)
            replacement.replace(self.root / "onion.key")
            self.remote = None
            self.local = {**self.local, "onion": onion}
        return {"facts": self.local}

    def probe_unapproved(self, request):
        """Require Tor's missing-authorization reply from an empty client profile."""
        _require(self.remote is not None, "approval_required")
        port = _port(request.get("socks_port"))
        _require(
            port not in (self.ports["backend_port"], self.ports["socks_port"]),
            "port_conflict",
        )
        deadline = _deadline(request, 180)
        with _tor(self.binary, self.root, deadline, socks_port=port) as control:
            _bootstrap(control, port, deadline)
            reply = _probe_socks(port, self.remote, deadline)
        _require(reply == _MISSING_AUTH, "authorization_refusal_unconfirmed")
        return {"socks_reply": reply}


_REQUESTS = {
    "prepare": ({"peer_id"} | _PORTS, {"timeout"}),
    "approve": ({"local_approved", "remote_observed", "remote_approved"}, set()),
    "check_offline": (set(), {"timeout"}),
    "start": (set(), {"timeout"}),
    "stop": (set(), set()),
    "rotate": (set(), {"timeout"}),
    "probe_unapproved": ({"socks_port"}, {"timeout"}),
    "teardown": (set(), set()),
}


def _dispatch(stage, request, operations=_REQUESTS):
    _require(isinstance(request, dict), "bad_request")
    operation = request.get("op")
    _require(isinstance(operation, str) and operation in operations, "bad_request")
    required, optional = operations[operation]
    fields = request.keys() - {"op"}
    _require(required <= fields <= required | optional, "bad_request")
    command = getattr(stage, operation)
    result = command() if operation in {"stop", "teardown"} else command(request)
    return result or {}


def _respond(output, **fields):
    print(json.dumps(fields, separators=(",", ":")), file=output, flush=True)


def _unique_object(pairs):
    result = dict(pairs)
    _require(len(result) == len(pairs), "bad_request")
    return result


def _serve(stage, source, output, dispatch=_dispatch):
    while line := source.readline(_MAX_REQUEST + 1):
        if len(line) > _MAX_REQUEST or not line.endswith(b"\n"):
            _respond(output, ok=False, error="bad_request")
            return
        try:
            request = json.loads(line, object_pairs_hook=_unique_object)
            result = dispatch(stage, request)
        except _StageError as error:
            _respond(output, ok=False, error=str(error))
        except (TimeoutError, subprocess.TimeoutExpired):
            _respond(output, ok=False, error="deadline_expired")
        except (ValueError, RecursionError):
            _respond(output, ok=False, error="bad_request")
        except OSError:
            _respond(output, ok=False, error="io_failed")
        else:
            _respond(output, ok=True, **result)
            if request["op"] == "teardown":
                return


class _Arguments(argparse.ArgumentParser):
    def error(self, _message):
        _respond(sys.stdout, ok=False, error="bad_arguments")
        raise SystemExit(2)


def _interrupted(_signal, _frame):
    raise KeyboardInterrupt


def _run(args, stage_factory, dispatch):
    _private_input_output(sys.stdin)
    _private_input_output(sys.stdout)
    _require(hasattr(X25519PrivateKey, "private_bytes_raw"), "cryptography_unavailable")
    _require(
        args.tor.is_absolute() and args.tor.is_file() and os.access(args.tor, os.X_OK),
        "tor_binary_unavailable",
    )
    stage = stage_factory(args.root, args.tor)
    _create_root(args.root)
    try:
        _serve(stage, sys.stdin.buffer, sys.stdout, dispatch)
    finally:
        # Once cleanup starts, a repeated signal must not strand the child.
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        signal.signal(signal.SIGINT, signal.SIG_IGN)
        stage.teardown()


def _run_controller(args, stage_factory=_Stage, dispatch=_dispatch):
    os.umask(0o077)
    signal.signal(signal.SIGTERM, _interrupted)
    signal.signal(signal.SIGINT, _interrupted)
    try:
        _run(args, stage_factory, dispatch)
    except KeyboardInterrupt:
        return 130
    except BrokenPipeError:
        return 1
    except _StageError as error:
        _respond(sys.stdout, ok=False, error=str(error))
        return 2
    except OSError:
        _respond(sys.stdout, ok=False, error="io_failed")
        return 2
    return 0


def main():
    """Run the private controller protocol until teardown, EOF or a signal."""
    parser = _Arguments(description=__doc__, allow_abbrev=False)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--tor", required=True, type=Path)
    return _run_controller(parser.parse_args())


if __name__ == "__main__":
    raise SystemExit(main())
