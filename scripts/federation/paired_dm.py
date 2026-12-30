"""Verify staged two-way application delivery through two protected Tor endpoints."""

import argparse
from contextlib import ExitStack
import hashlib
import math
import os
from pathlib import Path
import re
import shlex
import signal
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import paired_proof

_require = paired_proof._require
_event = paired_proof._event


def _command(directory, host=None, identity=None):
    """Build a fixed local or strictly verified SSH endpoint invocation."""
    _require(
        directory.is_absolute() and ".." not in directory.parts, "unsafe staging path"
    )
    command = [
        "python3",
        "-I",
        str(directory / "application_endpoint.py"),
        "--root",
        str(directory / "session"),
        "--net",
        str(directory / "mairc-net"),
        "--client",
        str(directory / "mairc"),
        "--daemon",
        str(directory / "maircd"),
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


def _delivery(node, target, label, *, budget=None, phase=None, sample=None):
    """Measure sender-local queue reply and first observed acceptance from the same start."""
    deadline = time.monotonic() + 240
    if budget is not None:
        deadline = min(deadline, budget)
    options = _budget(deadline)
    if phase:
        phase("queue")
    queued = node.call("app_queue", target=target, **options)["queued_us"]
    _require(type(queued) is int and queued >= 0, "invalid timing")
    if sample:
        sample("queue", queued)
    _event("queue committed", direction=label, queued_us=queued)
    options = _budget(deadline)
    if phase:
        phase("acceptance")
    accepted = node.call("app_accepted", **options)["accepted_us"]
    _require(type(accepted) is int and accepted >= queued, "invalid timing")
    if sample:
        sample("acceptance", accepted)
    _event(label, queued_us=queued, accepted_us=accepted)
    return queued, accepted


# At most one send every three seconds globally keeps each direction below
# the default 30-per-minute ingress rate, even with immediate acknowledgments.
_PACE_SECONDS = 3


def _validate_measurement(samples, seconds):
    """Reject unbounded or internally impossible measurement settings."""
    _require(type(samples) is int and 1 <= samples <= 100, "invalid sample count")
    _require(
        type(seconds) is int and 1 <= seconds <= 600, "invalid measurement deadline"
    )
    if samples > 1:
        _require(
            seconds > _PACE_SECONDS * (2 * samples - 1), "measurement deadline too short"
        )


def _budget(deadline):
    """Bound both the endpoint request and controller wait by one deadline."""
    left = deadline - time.monotonic()
    _require(left >= 1, "measurement deadline expired")
    return {"timeout": min(240, int(left)), "_controller_deadline": deadline}


def _percentiles(values):
    """Return nearest-rank percentiles in integer microseconds, or null if empty."""
    ordered = sorted(values)
    if not ordered:
        return None
    return {
        f"p{p}": ordered[math.ceil(p * len(ordered) / 100) - 1]
        for p in (50, 95, 99)
    }


def _measure(nodes, hubs, samples, seconds):
    """Measure two attributed directions under a single bounded time budget."""
    _validate_measurement(samples, seconds)
    a, b = nodes
    directions = (
        ("forward", a, b, "Bob", "Alice", hubs[0]["handle"]),
        ("reverse", b, a, "Alice", "Bob", hubs[1]["handle"]),
    )
    stats = {
        label: {
            "attempts": 0,
            "accepted": 0,
            "completed": 0,
            "errors": 0,
            "timeouts": 0,
            "cold": None,
            "warm": [],
            "operations": {name: {"attempts": 0, "success": 0, "errors": 0, "timeouts": 0}
                           for name in ("queue", "acceptance", "receipt")},
        }
        for label, *_ in directions
    }
    deadline = time.monotonic() + seconds
    last_send = None
    complete = False
    _event(
        "measurement started",
        samples_per_direction=samples,
        seconds=seconds,
        pace_seconds=_PACE_SECONDS,
        cold_definition="first send in each direction; no forced reconnect",
        acceptance_definition="sender-local first poll after controller round trip",
    )
    try:
        for index in range(samples):
            for label, source, receiver, target, sender, handle in directions:
                state = stats[label]
                current = None
                point = {"queued_us": None, "accepted_us": None, "queue_to_accept_us": None}

                def phase(name):
                    nonlocal current
                    current = name
                    state["operations"][name]["attempts"] += 1

                def sample(name, value):
                    nonlocal current
                    state["operations"][name]["success"] += 1
                    current = None
                    if name == "queue":
                        point["queued_us"] = value
                        if index == 0:
                            state["cold"] = point
                        else:
                            state["warm"].append(point)
                    else:
                        point["accepted_us"] = value
                        point["queue_to_accept_us"] = value - point["queued_us"]

                try:
                    if last_send is not None:
                        pause = _PACE_SECONDS - (time.monotonic() - last_send)
                        if pause > 0:
                            _require(
                                time.monotonic() + pause < deadline,
                                "measurement deadline expired",
                            )
                            time.sleep(pause)
                    _budget(deadline)
                    last_send = time.monotonic()
                    state["attempts"] += 1
                    _delivery(source, target, label, budget=deadline, phase=phase, sample=sample)
                    state["accepted"] += 1
                    options = _budget(deadline)
                    phase("receipt")
                    receiver.call(
                        "app_receive", sender=sender, handle=handle, **options
                    )
                    state["operations"]["receipt"]["success"] += 1
                    current = None
                    state["completed"] += 1
                except BaseException as error:
                    state["errors"] += 1
                    timed_out = isinstance(error, paired_proof._Failure) and (
                        "timed out" in str(error)
                        or "deadline_expired" in str(error)
                        or "deadline expired" in str(error)
                    )
                    if current is not None:
                        state["operations"][current]["errors"] += 1
                        state["operations"][current]["timeouts"] += int(timed_out)
                    if timed_out:
                        state["timeouts"] += 1
                    raise
        complete = True
    finally:
        for label, state in stats.items():
            warm = state.pop("warm")
            all_samples = ([state["cold"]] if state["cold"] is not None else []) + warm
            keys = ("queued_us", "accepted_us", "queue_to_accept_us")
            for operation in state["operations"].values():
                operation["missing"] = samples - operation["attempts"]
            _event(
                "measurement summary",
                direction=label,
                complete=complete,
                **state,
                warm_samples=len(warm),
                all_percentiles_us={
                    key: _percentiles([point[key] for point in all_samples if point[key] is not None])
                    for key in keys
                },
                warm_percentiles_us={
                    key: _percentiles([point[key] for point in warm if point[key] is not None]) for key in keys
                },
            )


def _exercise(nodes, digests, online, *, samples=1, seconds=600):
    """Verify facts offline, then run a protected two-way application exchange."""
    _validate_measurement(samples, seconds)
    prepared = paired_proof._both(nodes, "prepare")
    for data in prepared:
        _require(
            all(data[k] == digest for k, digest in digests.items()),
            "staged executable mismatch",
        )
    facts = [entry["facts"] for entry in prepared]
    paired_proof._approve(nodes, facts)
    if not online:
        return
    paired_proof._start(nodes)
    a, b = nodes
    hubs = [entry["hub"] for entry in paired_proof._both(nodes, "app_start")]
    a.call("app_pair", hub=hubs[1])
    b.call("app_pair", hub=hubs[0])
    a.call("app_agent", name="Alice")
    b.call("app_agent", name="Bob")
    if samples == 1:
        _delivery(a, "Bob", "forward")
        b.call("app_receive", sender="Alice", handle=hubs[0]["handle"], timeout=240)
        _delivery(b, "Alice", "reverse")
        a.call("app_receive", sender="Bob", handle=hubs[1]["handle"], timeout=240)
    else:
        _measure(nodes, hubs, samples, seconds)
    _event("bidirectional delivery accepted")
    paired_proof._both(nodes, "app_stop")
    reopened = [entry["hub"] for entry in paired_proof._both(nodes, "app_start")]
    _require(reopened == hubs, "hub identity changed on restart")
    a.call("app_agent", name="Alice")
    b.call("app_agent", name="Bob")
    paired_proof._both(nodes, "app_accepted", timeout=240)
    paired_proof._both(nodes, "app_empty")
    _event("durable status and consumed inbox survived restart")


def main():
    """Run offline verification by default; `--online` explicitly starts Tor traffic."""
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--local-dir", type=Path, required=True)
    parser.add_argument("--remote-dir", type=Path, required=True)
    parser.add_argument("--ssh-host", required=True)
    parser.add_argument("--identity", type=Path, required=True)
    parser.add_argument("--online", action="store_true")
    parser.add_argument(
        "--samples", type=int, default=1, help="messages per direction (1-100)"
    )
    parser.add_argument(
        "--seconds", type=int, default=600,
        help="repeated measurement deadline, excluding setup and cleanup (1-600 seconds)",
    )
    args = parser.parse_args()
    signal.signal(signal.SIGTERM, paired_proof._interrupted)
    try:
        _validate_measurement(args.samples, args.seconds)
        digests = {}
        for field, path in (
            ("net_sha256", "mairc-net"),
            ("tor_sha256", "app/usr/bin/tor"),
            ("client_sha256", "mairc"),
            ("daemon_sha256", "maircd"),
        ):
            with (args.local_dir / path).open("rb") as binary:
                digests[field] = hashlib.file_digest(binary, "sha256").hexdigest()
        with ExitStack() as stack:
            local = stack.enter_context(
                paired_proof._controller("A", _command(args.local_dir))
            )
            remote = stack.enter_context(
                paired_proof._controller(
                    "B", _command(args.remote_dir, args.ssh_host, args.identity)
                )
            )
            _exercise(
                [local, remote], digests, args.online,
                samples=args.samples, seconds=args.seconds,
            )
        _event("both endpoints cleaned up")
    except paired_proof._Failure as error:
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
