"""Run one federation proof endpoint for the private two-host controller."""

import hashlib
import importlib.util
import os
import re
import selectors
import socket
import stat
import subprocess
from contextlib import ExitStack, contextmanager
from functools import partial
from pathlib import Path

if __package__:
    from . import tor_stage
else:
    # Isolated Python omits the script directory from sys.path.
    _spec = importlib.util.spec_from_file_location(
        "tor_stage", Path(__file__).with_name("tor_stage.py")
    )
    tor_stage = importlib.util.module_from_spec(_spec)
    _spec.loader.exec_module(tor_stage)

_LOOPBACK = tor_stage._LOOPBACK
_require = tor_stage._require
_deadline = tor_stage._deadline
_remaining = tor_stage._remaining
_ONION_PORT = 4278
_MAX_OUTPUT = 1024
_PROOF_OK = re.compile(
    rb"ok connect_us=(0|[1-9][0-9]{0,38}) first_us=(0|[1-9][0-9]{0,38}) "
    rb"warm_us=(0|[1-9][0-9]{0,38})\n"
)
# Exact static errors in mairc-net. Candidate-provided diagnostics are never forwarded.
_PROOF_FAILURES = frozenset(
    (
        b"usage: mairc-net init|peer PROFILE or listen|dial PROFILE PIN LOOPBACK:PORT",
        b"output failed",
        b"invalid peer",
        b"invalid or inaccessible identity profile",
        b"identity profiles are unsupported on this platform",
        b"peer must be distinct",
        b"runtime unavailable",
        b"deadline expired",
        b"expected numeric loopback address",
        b"invalid endpoint",
        b"listen failed",
        b"accept failed",
        b"nonlocal connection",
        b"socket setup failed",
        b"invalid SOCKS proxy",
        b"invalid onion endpoint",
        b"Tor authorization required",
        b"SOCKS failed",
        b"Noise setup failed",
        b"Noise negotiation failed",
        b"Noise authentication failed",
        b"peer mismatch",
        b"yamux negotiation failed",
        b"yamux setup failed",
        b"yamux close failed",
        b"proof negotiation failed",
        b"proof stream failed",
        b"invalid proof",
    )
)


def _proof_result(status, output, errors):
    success = _PROOF_OK.fullmatch(output)
    if status == 0 and success and not errors:
        connect, first, warm = map(int, success.groups())
        _require(max(connect, first, warm) < 1 << 128, "invalid_proof_output")
        return {
            "result": "ok",
            "connect_us": connect,
            "first_us": first,
            "warm_us": warm,
        }
    prefix = b"mairc-net: "
    if (
        status == 1
        and not output
        and errors.startswith(prefix)
        and errors.endswith(b"\n")
    ):
        message = errors[len(prefix) : -1]
        if message in _PROOF_FAILURES:
            return {"result": message.decode("ascii")}
    raise tor_stage._StageError("invalid_proof_output")


def _digest(path):
    digest = hashlib.sha256()
    with path.open("rb") as binary:
        for block in iter(lambda: binary.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def _allocate_ports():
    # Keep every selection bound until all three ports are distinct.
    with ExitStack() as reserved:
        ports = []
        for _ in range(3):
            sock = reserved.enter_context(socket.socket(socket.AF_INET))
            sock.bind((_LOOPBACK, 0))
            ports.append(sock.getsockname()[1])
        return ports


class _Capture:
    """Read bounded output from both proof pipes under controller deadlines."""

    def __init__(self, process, selector):
        self.process = process
        self.selector = selector
        self.stdout = bytearray()
        self.stderr = bytearray()
        selector.register(process.stdout, selectors.EVENT_READ, self.stdout)
        selector.register(process.stderr, selectors.EVENT_READ, self.stderr)

    def _read(self, deadline):
        ready = self.selector.select(_remaining(deadline))
        _require(ready, "deadline_expired")
        for event, _ in ready:
            output = event.data
            part = os.read(event.fd, _MAX_OUTPUT + 1 - len(output))
            if part:
                output.extend(part)
                _require(len(output) <= _MAX_OUTPUT, "invalid_proof_output")
            else:
                self.selector.unregister(event.fileobj)

    def wait_ready(self, expected, deadline):
        """Consume exactly the listener readiness line."""
        while self.selector.get_map() and b"\n" not in self.stdout:
            self._read(deadline)
        line, separator, remaining = self.stdout.partition(b"\n")
        _require(
            separator and line == expected and not self.stderr, "proof_listener_failed"
        )
        self.stdout[:] = remaining

    def finish(self, deadline):
        """Collect one child's exit status and private bounded output."""
        while self.selector.get_map():
            self._read(deadline)
        code = self.process.wait(timeout=_remaining(deadline))
        return code, bytes(self.stdout), bytes(self.stderr)


class _Endpoint(tor_stage._Stage):
    """Manage staged Tor, a Noise profile and at most one backend listener."""

    def __init__(self, root, binary, *, net):
        super().__init__(root, binary)
        _require(
            net.is_absolute() and net.is_file() and os.access(net, os.X_OK),
            "proof_binary_unavailable",
        )
        self.net = net
        self.profile = root / "noise"
        self.scratch = root / "proof-home"
        self.negative_port = None
        self.listener = None
        self.guard_socket = None

    @contextmanager
    def _child(self, command, input_bytes=None):
        with subprocess.Popen(
            [str(self.net), *command],
            cwd=self.scratch,
            env=tor_stage._private_environment(self.scratch, self.scratch),
            stdin=subprocess.DEVNULL if input_bytes is None else subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        ) as process:
            try:
                if input_bytes is not None:
                    process.stdin.write(input_bytes)
                    process.stdin.close()
                with selectors.DefaultSelector() as selector:
                    yield _Capture(process, selector)
            finally:
                tor_stage._terminate(process)

    def _identity(self, operation, profile, deadline):
        with self._child([operation, str(profile)]) as process:
            status, stdout, stderr = process.finish(deadline)
        _require(
            status == 0 and not stderr and stdout.endswith(b"\n"),
            "proof_identity_failed",
        )
        try:
            peer_id = stdout[:-1].decode("ascii")
        except UnicodeDecodeError:
            raise tor_stage._StageError("proof_identity_failed") from None
        tor_stage._peer_id(peer_id)
        return peer_id

    def prepare(self, request):
        """Allocate loopback ports and initialize independent proof identities."""
        _require(self.local is None, "already_prepared")
        deadline = _deadline(request, 30)
        self.scratch.mkdir(mode=0o700, exist_ok=True)
        tor_stage._private(self.scratch, stat.S_ISDIR, 0o700)
        backend, socks, negative = _allocate_ports()
        peer_id = self._identity("init", self.profile, deadline)
        net_digest = _digest(self.net)
        tor_digest = _digest(self.binary)
        facts = super().prepare(
            {
                "peer_id": peer_id,
                "backend_port": backend,
                "socks_port": socks,
                "onion_port": _ONION_PORT,
            }
        )
        self.negative_port = negative
        return {**facts, "net_sha256": net_digest, "tor_sha256": tor_digest}

    def verify(self, request):
        """Reload the local public identity facts independently from disk."""
        _require(self.local is not None, "prepare_required")
        peer_id = self._identity("peer", self.profile, _deadline(request, 30))
        _require(peer_id == self.local["peer_id"], "approval_mismatch")
        self._approved_auth_key()
        return {"facts": self.local}

    def probe_unapproved(self, request):
        """Check the approved remote onion from a separately allocated keyless client."""
        _require(self.negative_port is not None, "prepare_required")
        return super().probe_unapproved({**request, "socks_port": self.negative_port})

    def _available_backend(self):
        _require(self.remote is not None, "approval_required")
        _require(self.listener is None and self.guard_socket is None, "backend_in_use")
        return self.ports["backend_port"]

    def guard(self, _request):
        """Monitor the loopback backend for connections during a negative Tor probe."""
        backend_port = self._available_backend()
        with ExitStack() as pending:
            guard = pending.enter_context(socket.socket(socket.AF_INET))
            guard.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            guard.bind((_LOOPBACK, backend_port))
            guard.listen(1)
            guard.setblocking(False)
            self.guard_socket = guard
            pending.pop_all()

    def guard_result(self, _request):
        """Close the guard and succeed only when its accept queue is empty."""
        _require(self.guard_socket is not None, "guard_required")
        guard, self.guard_socket = self.guard_socket, None
        with guard:
            try:
                connection, _ = guard.accept()
            except BlockingIOError:
                return {"accepts": 0}
            connection.close()
            raise tor_stage._StageError("guard_unexpected_connection")

    def listen(self, request):
        """Start the pinned one-connection proof listener and wait for its exact ready line."""
        backend = f"{_LOOPBACK}:{self._available_backend()}"
        deadline = _deadline(request, 15)
        with ExitStack() as pending:
            process = pending.enter_context(
                self._child(
                    ["listen", str(self.profile), self.remote["peer_id"], backend]
                )
            )
            process.wait_ready(f"ready {backend}".encode("ascii"), deadline)
            self.listener = (process, pending.pop_all())

    def dial(self, request):
        """Dial the approved onion through this endpoint's local Tor SOCKS listener."""
        wrong_key = request.get("wrong_key", False)
        _require(type(wrong_key) is bool, "bad_request")
        _require(self.remote is not None, "approval_required")
        _require(self.running is not None, "tor_not_running")
        deadline = _deadline(request, 135)
        profile = self.profile
        if wrong_key:
            profile = self.root / "wrong-noise"
            peer_id = self._identity("init", profile, deadline)
            _require(
                peer_id not in (self.local["peer_id"], self.remote["peer_id"]),
                "identities_not_independent",
            )
        command = [
            "dial",
            str(profile),
            self.remote["peer_id"],
            f"{_LOOPBACK}:{self.ports['socks_port']}",
        ]
        destination = f"{self.remote['onion']}:{self.remote['onion_port']}\n".encode(
            "ascii"
        )
        with self._child(command, destination) as process:
            return _proof_result(*process.finish(deadline))

    def receive(self, request):
        """Collect the last listener's result and reap its process."""
        _require(self.listener is not None, "listener_required")
        deadline = _deadline(request, 135)
        (process, lifetime), self.listener = self.listener, None
        with lifetime:
            return _proof_result(*process.finish(deadline))

    def cancel(self, _request):
        """Stop and reap an idle or failed proof listener."""
        if self.listener is not None:
            (_, lifetime), self.listener = self.listener, None
            lifetime.close()

    def stop(self):
        """Close proof listeners and guard sockets before stopping Tor."""
        try:
            self.cancel({})
        finally:
            try:
                if self.guard_socket is not None:
                    guard, self.guard_socket = self.guard_socket, None
                    guard.close()
            finally:
                super().stop()


_OPERATIONS = {
    **tor_stage._REQUESTS,
    "prepare": (set(), set()),
    "verify": (set(), {"timeout"}),
    "probe_unapproved": (set(), {"timeout"}),
    "guard": (set(), set()),
    "guard_result": (set(), set()),
    "listen": (set(), {"timeout"}),
    "dial": (set(), {"wrong_key", "timeout"}),
    "receive": (set(), {"timeout"}),
    "cancel": (set(), set()),
}


def main():
    """Run the endpoint protocol until explicit teardown, EOF or a signal."""
    parser = tor_stage._Arguments(description=__doc__, allow_abbrev=False)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--tor", required=True, type=Path)
    parser.add_argument("--net", required=True, type=Path)
    args = parser.parse_args()
    return tor_stage._run_controller(
        args,
        stage_factory=partial(_Endpoint, net=args.net),
        dispatch=partial(tor_stage._dispatch, operations=_OPERATIONS),
    )


if __name__ == "__main__":
    raise SystemExit(main())
