"""Verify staged two-way application delivery through two protected Tor endpoints."""

import argparse
from contextlib import ExitStack
import hashlib
import os
from pathlib import Path
import re
import shlex
import signal
import sys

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


def _delivery(node, target, label):
    """Measure sender-local queue reply and first observed acceptance from the same start."""
    elapsed = node.call("app_measure", target=target, timeout=240)
    queued, accepted = elapsed["queued_us"], elapsed["accepted_us"]
    _require(
        type(queued) is int and type(accepted) is int and 0 <= queued <= accepted,
        "invalid timing",
    )
    _event(label, queued_us=queued, accepted_us=accepted)


def _exercise(nodes, digests, online):
    """Verify facts offline, then run a protected two-way application exchange."""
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
    _delivery(a, "Bob", "forward")
    b.call("app_receive", sender="Alice", handle=hubs[0]["handle"], timeout=240)
    _delivery(b, "Alice", "reverse")
    a.call("app_receive", sender="Bob", handle=hubs[1]["handle"], timeout=240)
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
    args = parser.parse_args()
    signal.signal(signal.SIGTERM, paired_proof._interrupted)
    try:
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
            _exercise([local, remote], digests, args.online)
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
