"""Prove protected federation between two separately staged disposable Linux hubs."""

import argparse
import os
import re
import shlex
import signal
import sys
from contextlib import ExitStack
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import paired_proof
import protected_pair_endpoint as endpoint

_require = paired_proof._require
_event = paired_proof._event
_BINARIES = endpoint._BINARIES
_ROUTES = ("tor", "direct", "circuit", "circuit-dcutr", "iroh-direct")


def _stage_path(directory):
    _require(
        directory.is_absolute() and ".." not in directory.parts
        and re.fullmatch(r"/[A-Za-z0-9_./-]+", str(directory)),
        "unsafe staging directory",
    )


def _command(directory, side):
    _stage_path(directory)
    return [
        "python3", "-I", str(directory / "protected_pair_endpoint.py"),
        "--root", str(directory / "session"),
        "--net", str(directory / _BINARIES["net_sha256"]),
        "--client", str(directory / _BINARIES["client_sha256"]),
        "--daemon", str(directory / _BINARIES["daemon_sha256"]),
        "--tor", str(directory / _BINARIES["tor_sha256"]),
        "--side", side,
    ]


def _ssh_command(command, host, port, identity, known_hosts):
    _require(re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]*@[A-Za-z0-9][A-Za-z0-9_.-]*", host),
             "SSH endpoint must be user@host")
    _require(type(port) is int and 1 <= port <= 65535, "invalid SSH port")
    _require(
        all(path.is_absolute() and re.fullmatch(r"/[A-Za-z0-9_./-]+", str(path))
            for path in (identity, known_hosts)),
        "unsafe SSH pin or identity path",
    )
    return [
        "ssh", "-F", "/dev/null", "-T", "-p", str(port),
        "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
        "-o", f"UserKnownHostsFile={known_hosts}", "-o", "GlobalKnownHostsFile=/dev/null",
        "-o", "UpdateHostKeys=no", "-o", "IdentitiesOnly=yes", "-o", "IdentityAgent=none",
        "-o", "ForwardAgent=no", "-o", "ClearAllForwardings=yes",
        "-o", "ConnectTimeout=15", "-o", "ServerAliveInterval=15",
        "-o", "ServerAliveCountMax=3", "-i", str(identity),
        host, "exec " + shlex.join(command),
    ]


def _validate(args):
    _require(args.approve_ephemeral_identities, "operator approval of fresh synthetic identities required")
    _require(not args.require_upgrade or args.route == "circuit-dcutr",
             "proof of a direct upgrade requires circuit-dcutr")
    options = (args.a_address, args.b_address, args.relay_address)
    needed = {
        "tor": (False, False, False),
        "direct": (False, True, False),
        "circuit": (False, False, True),
        "circuit-dcutr": (True, True, True),
        "iroh-direct": (True, True, False),
    }[args.route]
    _require(tuple(value is not None for value in options) == needed,
             "unexpected or missing private transport addresses")
    _require(args.online or args.route == "tor", "optional routes require online approval")
    addresses = [endpoint.private_address(value) for value in options if value is not None]
    _require(len(set(addresses)) == len(addresses), "private transport addresses overlap")
    if args.a_address and args.b_address:
        _require(args.a_address.split(":")[0] != args.b_address.split(":")[0],
                 "private link requires distinct endpoint addresses")


def _bootstrap(nodes, digests):
    # The controller retains the endpoint's success flag in every reply.
    expected = {"ok": True, **digests}
    _require(paired_proof._both(nodes, "verify_stage") == [expected, expected],
             "staged executable mismatch")
    prepared = paired_proof._both(nodes, "prepare")
    _require(all(all(data.get(key) == val for key, val in digests.items()) for data in prepared),
             "staged executable mismatch")
    facts = [item["facts"] for item in prepared]
    paired_proof._approve(nodes, facts)

    hubs = [item["hub"] for item in paired_proof._both(nodes, "app_start")]
    _require(hubs[0]["hub_id"] != hubs[1]["hub_id"], "duplicate federation hub identity")
    a, b = nodes
    a.call("app_pair", hub=hubs[1])
    b.call("app_pair", hub=hubs[0])
    paired_proof._both(nodes, "managed_open", pin="missing")
    identities = paired_proof._both(nodes, "public_identity")
    _require(identities[0]["conversation"] != identities[1]["conversation"]
             and identities[0]["document"]["fingerprint"] != identities[1]["document"]["fingerprint"],
             "duplicate protected identity")
    for node, peer in zip(nodes, reversed(identities), strict=True):
        node.call("trust_peer", conversation=peer["conversation"], document=peer["document"])
    paired_proof._both(nodes, "pair_grant", allow=True)
    paired_proof._both(nodes, "refuse_send")
    paired_proof._both(nodes, "agent_close")
    paired_proof._both(nodes, "managed_open", pin="wrong")
    paired_proof._both(nodes, "refuse_send")
    paired_proof._both(nodes, "agent_close")
    paired_proof._both(nodes, "scan_hub")
    _event("paired identities and missing or mismatched pins verified with Tor offline")


def _configure_optional(nodes, args):
    a, b = nodes
    if args.route == "direct":
        offer = b.call("direct_offer", address=args.b_address)["offer"]
        b.call("configure_path", kind="direct", fields={"listen": args.b_address})
        a.call("configure_path", kind="direct", fields={"offer": offer})
    elif args.route == "iroh-direct":
        local, remote = [result["endpoint_id"] for result in paired_proof._both(nodes, "iroh_id")]
        for node, own, peer, listen, address in (
            (a, local, remote, args.a_address, args.b_address),
            (b, remote, local, args.b_address, args.a_address),
        ):
            node.call("configure_path", kind=args.route, fields={
                "local_id": own, "peer_id": peer, "listen": listen, "remote": address,
            })
    elif args.route in ("circuit", "circuit-dcutr"):
        relay = b.call("relay_start", address=args.relay_address)["relay_id"]
        for node, listen, address in (
            (a, args.a_address, args.b_address), (b, args.b_address, args.a_address),
        ):
            fields = {"relay": args.relay_address, "relay_id": relay}
            if args.route == "circuit-dcutr":
                fields.update(listen=listen, remote=address)
            node.call("configure_path", kind=args.route, fields=fields)


def _receive(destination, identifier, phase, pending):
    destination.call("managed_open")
    destination.call("receive", phase=phase)
    consumed = destination.call("inbox_row", id=identifier, state="delivered")
    _require(consumed == {"ok": True, "digest": pending["digest"], "envelope": None},
             "recipient acknowledgment did not clear the same envelope")
    destination.call("agent_close")


def _baseline(source, destination, phase):
    source.call("managed_open")
    identifier = source.call("queue", phase=phase)["id"]
    accepted = source.call("source_row", id=identifier, state="accepted", timeout=200)
    pending = destination.call("inbox_row", id=identifier, state="pending")
    _require(accepted["digest"] == pending["digest"] and accepted["envelope"] is None,
             "baseline receipt did not match the offline inbox")
    _receive(destination, identifier, phase, pending)
    source.call("agent_close")
    if phase == "upgrade":
        _event("circuit established with both Tor proxies disabled")
    elif phase != "upgrade-check":
        _event("Tor delivery and offline recipient verified", direction=phase)


def _retry(nodes, args):
    a, b = nodes
    optional = args.route != "tor"
    paired_proof._both(nodes, "app_stop")
    _configure_optional(nodes, args)
    b.call("app_start", paths=optional, block_tor=args.require_upgrade)
    a.call("app_start", paths=optional, fault=True, block_tor=optional)
    if args.require_upgrade:
        # B sends first so A's outbound receipt fault is still armed. Stop
        # and reap the relay *before* creating the message we want to prove.
        # A successful subsequent delivery now needs the live direct connection.
        _baseline(b, a, "upgrade")
        before = b.call("upgrade_sample")
        _baseline(b, a, "upgrade-check")
        after = b.call("upgrade_sample")
        _require(
            after["bytes_acked"] - before["bytes_acked"] >= len(endpoint._MARKERS["upgrade-check"].encode())
            and after["bytes_received"] > before["bytes_received"],
            "no bidirectional traffic on the upgraded connection",
        )
        _event("bidirectional traffic verified on the approved direct connection")
        b.call("relay_stop")
        _event("relay stopped before sending the protected retry message")
    a.call("managed_open")
    identifier = a.call("queue", phase="retry")["id"]
    pending = b.call("inbox_row", id=identifier, state="pending", timeout=90)
    queued = a.call("source_row", id=identifier, state="queued", withheld=True)
    _require(
        queued["digest"] == pending["digest"] and queued["envelope"] == pending["envelope"]
        and queued["envelope"] is not None,
        "committed inbox did not match the still queued envelope",
    )
    paired_proof._both(nodes, "scan_hub")
    _event("committed envelope with sender receipt withheld", route=args.route)
    if args.require_upgrade:
        _event("protected direct delivery verified without relay or Tor")

    # Retain A's optional route configuration. Remove B's listener/reservation
    # before re-enabling A's real Tor SOCKS and releasing its retry.
    paired_proof._both(nodes, "app_stop")
    if args.route in ("circuit", "circuit-dcutr") and not args.require_upgrade:
        b.call("relay_stop")
    b.call("app_start")
    a.call("app_start", paths=optional)
    a.call("managed_open")
    accepted = a.call("source_row", id=identifier, state="accepted", timeout=150)
    _require(
        accepted["digest"] == queued["digest"] and accepted["attempts"] > queued["attempts"]
        and accepted["envelope"] is None,
        "original message did not settle after a durable retry",
    )
    pending_after = b.call("inbox_row", id=identifier, state="pending")
    _require(pending_after == pending, "retry changed the pending inbox envelope")
    _receive(b, identifier, "retry", pending)
    a.call("agent_close")
    paired_proof._both(nodes, "scan_hub")
    _event("original delivery settled over Tor after restart", attempts=accepted["attempts"])


def _exercise(nodes, digests, args):
    _bootstrap(nodes, digests)
    if not args.online:
        return
    paired_proof._start(nodes)
    a, b = nodes
    _baseline(a, b, "baseline-a")
    _baseline(b, a, "baseline-b")
    _retry(nodes, args)
    paired_proof._both(nodes, "legacy_open")
    a.call("legacy_check", mode="send", timeout=150)
    b.call("legacy_check", mode="receive")
    paired_proof._both(nodes, "app_stop")
    paired_proof._both(nodes, "scan_hub")
    _event("ordinary DM/1 coexistence and hub plaintext scans verified")


def main():
    """Run the approved private control session and emit a redacted JSON report."""
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--local-dir", type=Path, required=True)
    parser.add_argument("--remote-dir", type=Path, required=True)
    parser.add_argument("--ssh-host", required=True, help="approved user@host")
    parser.add_argument("--ssh-port", type=int, default=22)
    parser.add_argument("--identity", type=Path, required=True)
    parser.add_argument("--known-hosts", type=Path, required=True)
    parser.add_argument("--approve-ephemeral-identities", action="store_true")
    parser.add_argument("--online", action="store_true")
    parser.add_argument("--route", choices=_ROUTES, default="tor")
    parser.add_argument("--require-upgrade", action="store_true",
                        help="require direct delivery after closing the DCUtR relay")
    parser.add_argument("--a-address", help="A's private IPv4:port (Iroh or DCUtR)")
    parser.add_argument("--b-address", help="B's private IPv4:port (direct, Iroh or DCUtR)")
    parser.add_argument("--relay-address", help="B's private Circuit Relay IPv4:port")
    args = parser.parse_args()
    signal.signal(signal.SIGTERM, paired_proof._interrupted)
    try:
        _require(sys.platform == "linux" and os.geteuid() != 0, "requires unprivileged Linux")
        _validate(args)
        local_command = _command(args.local_dir, "A")
        remote_command = _ssh_command(
            _command(args.remote_dir, "B"), args.ssh_host, args.ssh_port, args.identity, args.known_hosts,
        )
        _require(args.identity.is_file() and args.known_hosts.is_file(), "SSH pin or identity file missing")
        digests = endpoint._stage_digests(args.local_dir)
        with ExitStack() as stack:
            local = stack.enter_context(paired_proof._controller("A", local_command))
            remote = stack.enter_context(paired_proof._controller("B", remote_command))
            _exercise((local, remote), digests, args)
        _event("both endpoints cleaned up")
    except (paired_proof._Failure, endpoint.tor_stage._StageError) as error:
        _event(str(error))
        return 1
    except (OSError, ValueError, KeyError, TypeError, RecursionError, KeyboardInterrupt):
        _event("interrupted or invalid endpoint response")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
