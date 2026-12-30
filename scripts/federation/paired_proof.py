"""Run the two private endpoints over a trusted local pipe and verified SSH session."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import selectors
import shlex
import signal
import subprocess
import time

# Never pass arbitrary controller responses to a terminal or an exception message.
_DIAGNOSTICS = {
    "approval_mismatch",
    "authorization_refusal_unconfirmed",
    "deadline_expired",
    "guard_unexpected_connection",
    "invalid_proof_output",
    "invalid_socks_reply",
    "io_failed",
    "network_enabled",
    "proof_listener_failed",
    "proof_identity_failed",
    "tor_control_failed",
    "tor_config_invalid",
    "tor_exited",
    "unexpected_socks_listener",
    "unsafe_path",
    "private_ipc_required",
    "bad_request",
}
_TIMES = ("connect_us", "first_us", "warm_us")


class _Failure(Exception):
    """Report only a local stage name and the allowlisted failure class."""


def _require(ok, reason):
    if not ok:
        raise _Failure(reason)


def _event(label, **numbers):
    print(json.dumps({"stage": label, **numbers}, sort_keys=True), flush=True)


def _command(directory, host=None, identity=None):
    _require(
        directory.is_absolute() and ".." not in directory.parts, "unsafe staging path"
    )
    command = [
        "python3",
        "-I",
        str(directory / "proof_endpoint.py"),
        "--root",
        str(directory / "session"),
        "--net",
        str(directory / "mairc-net"),
        "--tor",
        str(directory / "app/usr/bin/tor"),
    ]
    if host is None:
        return command
    _require(re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9@_:.-]*", host), "invalid SSH host")
    return [
        "ssh",
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "IdentitiesOnly=yes",
        "-o",
        "ForwardAgent=no",
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        "ConnectTimeout=15",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "-i",
        str(identity),
        host,
        "exec " + shlex.join(command),
    ]


class _Channel:
    """Keep one bounded, sequential private request in flight per endpoint."""

    def __init__(self, process, name):
        self.process = process
        self.name = name
        self.in_flight = False

    def call(self, operation, *, _controller_deadline=None, **fields):
        """Read one bounded response, suppressing all unrecognized diagnostics.

        Raises:
            _Failure: The deadline, private protocol or requested operation failed.
        """
        _require(not self.in_flight, "overlapping operations")
        now = time.monotonic()
        if _controller_deadline is not None:
            _require(
                isinstance(_controller_deadline, (int, float))
                and not isinstance(_controller_deadline, bool)
                and now < _controller_deadline <= now + 600,
                "measurement deadline expired",
            )
        self.in_flight = True
        prefix = f"{self.name} {operation}"
        payload = json.dumps({"op": operation, **fields}).encode() + b"\n"
        _require(len(payload) <= 8192, "oversized request")
        deadline = now + fields.get("timeout", 150) + 30
        if _controller_deadline is not None:
            deadline = min(deadline, _controller_deadline)
        if _controller_deadline is None:
            self.process.stdin.write(payload)
            self.process.stdin.flush()
        else:
            # One writer owns the channel; direct nonblocking writes bound a
            # stalled endpoint without exposing controller-only fields on wire.
            fd = self.process.stdin.fileno()
            was_blocking = os.get_blocking(fd)
            try:
                os.set_blocking(fd, False)
                with selectors.DefaultSelector() as selector:
                    selector.register(fd, selectors.EVENT_WRITE)
                    view = memoryview(payload)
                    while view:
                        left = deadline - time.monotonic()
                        _require(
                            left > 0 and selector.select(left), f"{prefix} timed out"
                        )
                        try:
                            written = os.write(fd, view)
                        except BlockingIOError:
                            continue
                        _require(written > 0, f"{prefix} request failed")
                        view = view[written:]
            finally:
                os.set_blocking(fd, was_blocking)
        data = bytearray()
        with selectors.DefaultSelector() as selector:
            selector.register(self.process.stdout, selectors.EVENT_READ)
            while b"\n" not in data:
                left = deadline - time.monotonic()
                _require(left > 0 and selector.select(left), f"{prefix} timed out")
                part = os.read(self.process.stdout.fileno(), 8193 - len(data))
                _require(
                    part and len(part) + len(data) <= 8192,
                    f"{prefix} response missing or too large",
                )
                data.extend(part)
        _require(
            data.count(b"\n") == 1 and data.endswith(b"\n"), f"{prefix} bad framing"
        )
        result = json.loads(data)
        self.in_flight = False
        _require(isinstance(result, dict), f"{prefix} bad response")
        if result.get("ok") is not True:
            error = result.get("error")
            raise _Failure(
                f"{prefix} {error}"
                if isinstance(error, str) and error in _DIAGNOSTICS
                else f"{prefix} failed"
            )
        return result


@contextmanager
def _controller(name, command):
    with subprocess.Popen(
        command,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    ) as process:
        endpoint = _Channel(process, name)
        try:
            yield endpoint
        finally:
            try:
                if not endpoint.in_flight and process.poll() is None:
                    endpoint.call("teardown")
            finally:
                process.stdin.close()
                try:
                    status = process.wait(timeout=20)
                except subprocess.TimeoutExpired:
                    process.terminate()
                    raise _Failure(f"{name} cleanup unconfirmed") from None
                _require(status == 0, f"{name} endpoint exit")


def _both(nodes, operation, **fields):
    with ThreadPoolExecutor(max_workers=2) as pool:
        tasks = [pool.submit(node.call, operation, **fields) for node in nodes]
        return [task.result() for task in tasks]


def _approve(nodes, observations):
    checked = [entry["facts"] for entry in _both(nodes, "verify")]
    _require(checked == observations, "public facts changed during verification")
    for key in ("peer_id", "auth_public_key", "onion"):
        _require(checked[0][key] != checked[1][key], "duplicate identity")
    for index, node in enumerate(nodes):
        node.call(
            "approve",
            local_approved=checked[index],
            remote_observed=observations[1 - index],
            remote_approved=checked[1 - index],
        )
    _both(nodes, "check_offline")
    _event("approved and checked offline")


def _exchange(label, source, destination, wrong=False):
    # Tor may need time to distribute a fresh descriptor. Retry only dial failures.
    deadline = time.monotonic() + 240
    for attempt in range(1, 13):
        destination.call("listen")
        dial = source.call("dial", wrong_key=wrong)
        if dial["result"] in {
            "SOCKS failed",
            "Tor authorization required",
            "deadline expired",
        }:
            destination.call("cancel")
            _require(
                dial["result"] == "SOCKS failed",
                f"{label} Tor connection refused or expired",
            )
            if attempt == 12 or time.monotonic() >= deadline:
                raise _Failure(f"{label} onion unavailable")
            time.sleep(min(2**attempt, 15, max(0, deadline - time.monotonic())))
            _require(time.monotonic() < deadline, f"{label} onion unavailable")
            continue
        accepted = destination.call("receive")
        if wrong:
            _require(
                accepted["result"] == "peer mismatch"
                and dial["result"] == "yamux negotiation failed",
                "wrong Noise identity refusal unconfirmed",
            )
            _event(label, attempts=attempt)
            return
        for side in (accepted, dial):
            _require(side["result"] == "ok", f"{label} authenticated exchange failed")
            _require(
                all(
                    type(side[k]) is int and 0 <= side[k] <= 120_000_000 for k in _TIMES
                ),
                "invalid proof timings",
            )
        _event(label, attempts=attempt, **{k: dial[k] for k in _TIMES})
        return


def _start(nodes):
    start = time.monotonic()
    _both(nodes, "start", timeout=240)
    _event("bootstrapped", elapsed_ms=round(1000 * (time.monotonic() - start)))


def _exercise(nodes, digests, online):
    prepared = _both(nodes, "prepare")
    for data in prepared:
        _require(
            all(data[k] == digest for k, digest in digests.items()),
            "staged executable mismatch",
        )
    facts = [entry["facts"] for entry in prepared]
    _approve(nodes, facts)
    if not online:
        return
    a, b = nodes
    _start(nodes)
    _exchange("A to B", a, b)
    _exchange("B to A", b, a)
    _exchange("A reconnect", a, b)
    _exchange("wrong Noise identity refused", a, b, wrong=True)
    b.call("guard")
    denial = a.call("probe_unapproved", timeout=240)
    _require(
        denial["socks_reply"] == 0xF4 and b.call("guard_result")["accepts"] == 0,
        "Tor denial unconfirmed",
    )
    _event("missing authorization refused", socks_reply=0xF4, backend_connections=0)
    _exchange("authorized after refusal", a, b)
    _both(nodes, "stop")
    moved = b.call("rotate")["facts"]
    _require(
        moved["onion"] != facts[1]["onion"]
        and (facts[1] | {"onion": moved["onion"]}) == moved,
        "address change did not preserve pins",
    )
    _approve(nodes, [facts[0], moved])
    _start(nodes)
    _exchange("A to moved B", a, b)
    _exchange("moved B to A", b, a)


def _interrupted(_signal, _frame):
    raise KeyboardInterrupt


def main():
    """Verify a matching pair offline, enabling Tor traffic only with explicit opt-in."""
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--local-dir", type=Path, required=True)
    parser.add_argument("--remote-dir", type=Path, required=True)
    parser.add_argument("--ssh-host", required=True)
    parser.add_argument("--identity", type=Path, required=True)
    parser.add_argument("--online", action="store_true")
    args = parser.parse_args()
    signal.signal(signal.SIGTERM, _interrupted)
    try:
        digests = {}
        for field, path in (
            ("net_sha256", "mairc-net"),
            ("tor_sha256", "app/usr/bin/tor"),
        ):
            with (args.local_dir / path).open("rb") as binary:
                digests[field] = hashlib.file_digest(binary, "sha256").hexdigest()
        with ExitStack() as stack:
            local = stack.enter_context(_controller("A", _command(args.local_dir)))
            command = _command(args.remote_dir, args.ssh_host, args.identity)
            remote = stack.enter_context(_controller("B", command))
            _exercise([local, remote], digests, args.online)
        _event("both endpoints cleaned up")
    except _Failure as error:
        _event(str(error))
        return 1
    except (
        OSError,
        ValueError,
        KeyError,
        TypeError,
        RecursionError,
        KeyboardInterrupt,
    ):
        _event("interrupted or invalid endpoint response")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
