"""Exercise stage 5 evidence and isolation with local, network-free fixtures."""

import argparse
import contextlib
import io
import json
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import protected_pair_trial as trial

endpoint = trial.endpoint
_ID = "1" * 32
_DIGEST = "2" * 64
_ENVELOPE = "3" * 64
_PENDING = {"digest": _DIGEST, "envelope": _ENVELOPE}
_CONSUMED = {"digest": _DIGEST, "envelope": None}
_QUEUED = {**_PENDING, "attempts": 1}
_ACCEPTED = {**_CONSUMED, "attempts": 2}


def _args(**overrides):
    return argparse.Namespace(**{
        "route": "tor", "online": False, "a_address": None, "b_address": None,
        "relay_address": None, "approve_ephemeral_identities": True, "require_upgrade": False,
        **overrides,
    })


class ControllerTest(unittest.TestCase):
    """Check fail-closed launch validation and the order of evidence collection."""

    def test_explicit_ssh_pin(self):
        """The one fixed remote invocation disables inherited SSH policies and forwarding."""
        command = trial._command(Path("/stage/b"), "B")
        ssh = trial._ssh_command(
            command, "fixture@isolated.example", 2200, Path("/stage/key"), Path("/stage/pins")
        )
        for expected in (
            "StrictHostKeyChecking=yes", "UserKnownHostsFile=/stage/pins",
            "GlobalKnownHostsFile=/dev/null", "UpdateHostKeys=no", "IdentityAgent=none",
            "ForwardAgent=no", "ClearAllForwardings=yes", "BatchMode=yes",
        ):
            self.assertIn(expected, ssh)
        self.assertEqual(ssh[:4], ["ssh", "-F", "/dev/null", "-T"])
        self.assertEqual(ssh[-2], "fixture@isolated.example")
        self.assertTrue(ssh[-1].endswith("--side B"))
        for host in ("-oProxyCommand=bad", "fixture@example;true", "example"):
            with self.subTest(host=host), self.assertRaises(trial.paired_proof._Failure):
                trial._ssh_command(command, host, 22, Path("/key"), Path("/pins"))

    def test_transport_requires_matching_approval(self):
        """Optional paths require online opt-in and only the addresses they use."""
        for args in (
            _args(approve_ephemeral_identities=False),
            _args(online=True, require_upgrade=True),
            _args(route="direct", b_address="10.1.2.3:1245"),
            _args(route="tor", b_address="10.1.2.3:1245", online=True),
            _args(route="iroh-direct", online=True, a_address="10.1.2.3:1", b_address="10.1.2.3:2"),
        ):
            with self.subTest(args=args), self.assertRaises(trial.paired_proof._Failure):
                trial._validate(args)
        trial._validate(_args(route="direct", b_address="10.1.2.3:1245", online=True))
        for address in (
            "localhost:1", "127.0.0.1:1", "8.8.8.8:443", "0.0.0.0:1", "10.1.2.3:0",
            "10.1.2.3:65536", "10.01.2.3:123", "[fc00::1]:1", "10.1.2.3:1\n",
        ):
            with self.subTest(address=address), self.assertRaises(endpoint.tor_stage._StageError):
                endpoint.private_address(address)

    def test_shared_address_requires_a_verified_private_interface(self):
        """CGNAT space must never authorize an unrelated ISP or local network."""
        host = "100.80.1.10"
        peer = "100.80.2.20"
        interface = {"ifname": "tailscale0", "flags": ["UP"], "addr_info": [{"family": "inet", "local": host}]}
        for address, device, source, kind, ok in (
            (peer, "tailscale0", host, "unicast", True),
            (host, "lo", host, "local", True),
            (peer, "lo", peer, "local", False),
            (peer, "eth0", host, "unicast", False),
            (peer, "tailscale0", "100.80.3.30", "unicast", False),
        ):
            route = {"dev": device, "dst": address, "prefsrc": source, "type": kind}
            replies = [Mock(stdout=json.dumps([item])) for item in (interface, route)]
            with self.subTest(route=route), patch.object(endpoint.subprocess, "run", side_effect=replies):
                if ok:
                    self.assertEqual(endpoint.private_address(address + ":1001"), address + ":1001")
                else:
                    with self.assertRaises(endpoint.tor_stage._StageError):
                        endpoint.private_address(address + ":1001")
        with patch.object(endpoint.subprocess, "run", side_effect=FileNotFoundError), \
                self.assertRaises(endpoint.tor_stage._StageError):
            endpoint.private_address(peer + ":1001")

    def test_offline_never_starts_tor(self):
        """Offline checks use only the operator and local client RPC sequence."""
        nodes = (Mock(), Mock())
        prepared = [
            {"hub": {"hub_id": "1" * 32}}, {"hub": {"hub_id": "2" * 32}},
        ]
        identities = [
            {"conversation": "a" * 32, "document": {"fingerprint": "a" * 64}},
            {"conversation": "b" * 32, "document": {"fingerprint": "b" * 64}},
        ]
        operations = []

        def both(_nodes, op, **_fields):
            operations.append(op)
            return {
                "verify_stage": [{"ok": True, "net_sha256": _DIGEST} for _ in nodes],
                "prepare": [{"net_sha256": _DIGEST, "facts": {}}, {"net_sha256": _DIGEST, "facts": {}}],
                "app_start": prepared, "public_identity": [{"ok": True, **i} for i in identities],
            }.get(op)

        with (
            patch.object(trial.paired_proof, "_both", side_effect=both),
            patch.object(trial.paired_proof, "_approve") as approve,
            patch.object(trial.paired_proof, "_start") as online,
            patch.object(trial, "_event"),
        ):
            trial._exercise(nodes, {"net_sha256": _DIGEST}, _args())
            approve.assert_called_once_with(nodes, [{}, {}])
            online.assert_not_called()
        self.assertEqual(operations, [
            "verify_stage", "prepare", "app_start", "managed_open", "public_identity",
            "pair_grant", "refuse_send", "agent_close", "managed_open",
            "refuse_send", "agent_close", "scan_hub",
        ])
        nodes[0].call.assert_any_call("trust_peer", **identities[1])
        nodes[1].call.assert_any_call("trust_peer", **identities[0])

    def test_binary_mismatch_stops_before_approval(self):
        """A mismatched staged executable is rejected before opening local hubs."""
        nodes = (Mock(), Mock())
        with (
            patch.object(trial.paired_proof, "_both", return_value=[{"net_sha256": "wrong"}]) as both,
            patch.object(trial.paired_proof, "_approve") as approve,
            self.assertRaises(trial.paired_proof._Failure),
        ):
            trial._bootstrap(nodes, {"net_sha256": _DIGEST})
        both.assert_called_once_with(nodes, "verify_stage")
        approve.assert_not_called()

    def _retry(self, route, *, after=_ACCEPTED, saved=_PENDING, direct_bytes=2000):
        operations = []

        def call(side, op, **fields):
            operations.append((side, op, fields))
            if op == "direct_offer":
                return {"offer": {"fixture": True}}
            if op == "relay_start":
                return {"relay_id": "fixture"}
            if op == "upgrade_sample":
                samples = sum(name == op for _, name, _ in operations)
                return {"bytes_acked": 100 + direct_bytes * samples, "bytes_received": 75 * samples}
            if op == "queue":
                return {"id": _ID}
            if op == "source_row":
                return _QUEUED if fields["state"] == "queued" else after
            if op == "inbox_row":
                if fields["state"] == "delivered":
                    return {"ok": True, **_CONSUMED}
                return saved if sum(op == "inbox_row" for _, op, _ in operations) == 1 else _PENDING
            return None

        nodes = tuple(Mock(call=lambda op, side=side, **kw: call(side, op, **kw)) for side in "AB")
        configs = {
            "tor": {},
            "direct": {"b_address": "10.1.2.3:1212"},
            "circuit": {"relay_address": "10.1.2.3:1010"},
            "circuit-dcutr": {"relay_address": "10.1.2.3:1010", "a_address": "10.1.2.2:1111",
                              "b_address": "10.1.2.3:1212"},
        }
        output = io.StringIO()
        return nodes, operations, output, _args(route=route, online=True, **configs[route])

    def test_optional_retry_preserves_the_message(self):
        """Withdraw B's route before reconnecting A with Tor and the existing queue."""
        for route in ("direct", "circuit", "circuit-dcutr", "tor"):
            with self.subTest(route=route):
                nodes, ops, output, args = self._retry(route)
                with contextlib.redirect_stdout(output):
                    trial._retry(nodes, args)
                alt = route != "tor"
                self.assertIn(("A", "app_start", {"paths": alt, "fault": True, "block_tor": alt}), ops)
                self.assertLess(
                    ops.index(("B", "app_start", {})),
                    ops.index(("A", "app_start", {"paths": alt})),
                )
                if route in ("circuit", "circuit-dcutr"):
                    self.assertLess(ops.index(("B", "relay_stop", {})), ops.index(("B", "app_start", {})))
                self.assertEqual([op for _, op, _ in ops].count("queue"), 1)
                self.assertIn(("A", "source_row", {"id": _ID, "state": "accepted", "timeout": 150}), ops)
                self.assertIn(("B", "inbox_row", {"id": _ID, "state": "delivered"}), ops)
                reports = [json.loads(line) for line in output.getvalue().splitlines()]
                self.assertEqual(reports[-1]["attempts"], 2)
                self.assertNotIn(_ID, output.getvalue())
                self.assertNotIn(_DIGEST, output.getvalue())

    def test_upgrade_stops_relay_and_blocks_both_proxies_before_new_send(self):
        """Prove the upgrade using a new message after the relay has been reaped."""
        nodes, ops, output, args = self._retry("circuit-dcutr")
        args.require_upgrade = True
        trial._validate(args)
        with contextlib.redirect_stdout(output):
            trial._retry(nodes, args)
        self.assertIn(("A", "app_start", {"paths": True, "fault": True, "block_tor": True}), ops)
        self.assertIn(("B", "app_start", {"paths": True, "block_tor": True}), ops)
        should_precede = [
            ("B", "queue", {"phase": "upgrade"}),
            ("A", "receive", {"phase": "upgrade"}),
            ("B", "upgrade_sample", {}),
            ("B", "queue", {"phase": "upgrade-check"}),
            ("A", "receive", {"phase": "upgrade-check"}),
            ("B", "relay_stop", {}),
            ("A", "queue", {"phase": "retry"}),
            ("A", "source_row", {"id": _ID, "state": "queued", "withheld": True}),
            ("B", "app_start", {}),
        ]
        positions = [ops.index(item) for item in should_precede]
        self.assertEqual(sorted(positions), positions)
        self.assertEqual(ops.count(("B", "relay_stop", {})), 1)
        self.assertEqual(ops.count(("B", "upgrade_sample", {})), 2)
        self.assertIn("verified without relay or Tor", output.getvalue())

    def test_circuit_only_does_not_qualify_as_an_upgrade(self):
        """A live relay and an idle direct TCP connection cannot establish delivery."""
        nodes, ops, output, args = self._retry("circuit-dcutr", direct_bytes=1)
        args.require_upgrade = True
        with contextlib.redirect_stdout(output), self.assertRaises(trial.paired_proof._Failure):
            trial._retry(nodes, args)
        self.assertNotIn(("A", "queue", {"phase": "retry"}), ops)
        self.assertNotIn("verified without relay or Tor", output.getvalue())

    def test_missing_retry_or_mismatched_envelope_fails(self):
        """An acceptance alone cannot establish the withheld-receipt retry."""
        for after, saved in (
            ({**_ACCEPTED, "attempts": 1}, _PENDING),
            ({**_ACCEPTED, "digest": "4" * 64}, _PENDING),
            (_ACCEPTED, {**_PENDING, "envelope": "5" * 64}),
        ):
            nodes, ops, output, args = self._retry("direct", after=after, saved=saved)
            with (
                contextlib.redirect_stdout(output),
                self.assertRaises(trial.paired_proof._Failure),
            ):
                trial._retry(nodes, args)
            self.assertNotIn("receive", [op for _, op, _ in ops])


class EndpointTest(unittest.TestCase):
    """Check the endpoint's evidence extraction without opening network sockets."""

    def test_direct_sample_selects_only_the_configured_socket(self):
        """Both TCP counters must be present on one established connection."""
        local, peer = "10.1.2.3:4000", "10.1.2.4:5500"
        active = "bytes_sent:9 bytes_acked:8 bytes_received:20 "
        with patch.object(endpoint.subprocess, "run") as probe:
            for text in ("", active * 2, "bytes_acked:1", "bytes_acked:1 bytes_received:0"):
                probe.return_value.stdout = text
                self.assertIsNone(endpoint._direct_traffic(local, peer))
            probe.return_value.stdout = active
            self.assertEqual(
                endpoint._direct_traffic(local, peer), {"bytes_acked": 8, "bytes_received": 20}
            )
            self.assertEqual(probe.call_args.args[0][-1], f"( src {local} and dst {peer} )")

    def test_stage_digests_refuse_symlinked_executables(self):
        """Only owner-staged, matching executables qualify for the proof."""
        with tempfile.TemporaryDirectory() as directory:
            stage = Path(directory).resolve()
            for filename in endpoint._BINARIES.values():
                artifact = stage / filename
                artifact.parent.mkdir(parents=True, exist_ok=True)
                artifact.write_bytes(b"x")
                artifact.chmod(0o700)
            self.assertEqual(set(endpoint._stage_digests(stage)), set(endpoint._BINARIES))
            (stage / "mairc").unlink()
            (stage / "mairc").symlink_to("maircd")
            with self.assertRaises(endpoint.tor_stage._StageError):
                endpoint._stage_digests(stage)

    def test_iroh_paths_pin_only_the_approved_private_peer(self):
        """Use static direct endpoints with no implicit Iroh relay."""
        node = endpoint._ProtectedEndpoint.__new__(endpoint._ProtectedEndpoint)
        node.running = object()
        node.daemon = None
        node.pair = {"hub_id": _ID, "peer_id": "fixture-noise-peer", "generation": 7}
        node._net_command = Mock(return_value="")
        node.configure_path({
            "kind": "iroh-direct",
            "fields": {"local_id": _DIGEST, "peer_id": _ENVELOPE,
                       "listen": "10.1.2.3:10", "remote": "10.4.5.6:10"},
        })
        node._net_command.assert_called_once_with("paths", {
            "version": 1,
            "iroh": {
                "endpoint_id": _DIGEST,
                "allow_direct": True,
                "bind": "10.1.2.3:10",
                "peers": [{"pair": node.pair, "endpoint_id": _ENVELOPE, "direct": "10.4.5.6:10"}],
            },
        })

    def test_read_only_inbox_records(self):
        """Check the offline row and cleared acknowledgment in actual SQLite data."""
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            peer = "6" * 32
            recipient = "7" * 32
            inbox = endpoint._ProtectedEndpoint.__new__(endpoint._ProtectedEndpoint)
            inbox.peer_hub = peer
            inbox.id = recipient
            inbox.hub_home = home
            inbox.agent = None
            with contextlib.closing(sqlite3.connect(home / "mairc.db")) as writer, writer:
                writer.executescript("""
                    CREATE TABLE protected_mail_v1 (id,sender,digest,state,envelope,recipient);
                    CREATE TABLE fed_protected_receipt_v2 (id,sender,digest,origin,outcome);
                """)
                writer.execute("INSERT INTO protected_mail_v1 VALUES (?,?,?,?,?,?)",
                               (_ID, "sender", _DIGEST, "pending", b"opaque bytes", recipient))
                writer.execute("INSERT INTO fed_protected_receipt_v2 VALUES (?,?,?,?,?)",
                               (_ID, "sender", _DIGEST, peer, "accepted"))
                writer.commit()
                before = inbox.inbox_row({"id": _ID, "state": "pending"})
                self.assertEqual(before, {"digest": _DIGEST, "envelope": endpoint._opaque(b"opaque bytes")})
                inbox.agent = object()
                with self.assertRaises(endpoint.tor_stage._StageError):
                    inbox.inbox_row({"id": _ID, "state": "pending"})
                writer.execute("UPDATE protected_mail_v1 SET state='delivered',envelope=NULL")
                writer.commit()
                self.assertEqual(inbox.inbox_row({"id": _ID, "state": "delivered"}), _CONSUMED)

    def test_raw_scan_rejects_marker_across_chunks(self):
        """Look for the synthetic prefix even when it straddles two reads."""
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            (home / "mairc.db").write_bytes(b"fake opaque database")
            endpoint._scan(home)
            body = endpoint._MARKERS["retry"].encode()
            (home / "mairc.db-wal").write_bytes(b"x" * (65536 - 4) + body)
            with self.assertRaises(endpoint.tor_stage._StageError):
                endpoint._scan(home)

    def test_fault_proxy_forwards_only_unaffected_frames(self):
        """Run the proxy against a deterministic local stream, without a net binary."""
        with tempfile.TemporaryDirectory() as directory:
            marker = Path(directory) / "withheld"
            child_code = (
                "import sys; "
                "print(sys.stdin.readline().strip(), flush=True); "
                "print('{\"op\":\"result\",\"result\":\"reply\"}', flush=True); "
                "print('{\"op\":\"result\",\"result\":\"unavailable\"}', flush=True)"
            )
            result = subprocess.run(
                [sys.executable, "-I", str(Path(endpoint.__file__)), "--withhold",
                 sys.executable, str(marker), "-u", "-c", child_code],
                input=b'{"op":"ready"}\n', capture_output=True, timeout=10, check=True,
            )
            self.assertEqual(
                [json.loads(line) for line in result.stdout.splitlines()],
                [{"op": "ready"}, {"op": "result", "result": "unavailable"}],
            )
            self.assertEqual(result.stderr, b"")
            self.assertTrue(marker.is_file())


if __name__ == "__main__":
    unittest.main()
