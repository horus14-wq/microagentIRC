"""Offline tests for paired proof orchestration and output redaction."""

import contextlib
import io
import sys
import unittest
from unittest.mock import patch

from scripts.federation import paired_proof as proof


class Endpoint:
    """Deterministic private endpoint with configurable protocol faults."""

    def __init__(self, suffix, **faults):
        """Initialize stable public facts, matching digests, and fault switches."""
        self.facts = {
            "peer_id": f"peer-{suffix}",
            "auth_public_key": f"key-{suffix}",
            "onion": f"{suffix}.onion",
        }
        self.faults = faults
        self.starts = 0
        self.dials = 0
        self.accepts = 0
        self.data = {"net_sha256": "net", "tor_sha256": "tor"}

    def call(self, operation, **fields):
        """Return allowlisted fake endpoint replies for driver operations."""
        if operation == "prepare":
            return {**self.data, "facts": self.facts.copy()}
        if operation == "verify":
            if self.faults.get("changed_facts"):
                return {"facts": {**self.facts, "onion": "changed.onion"}}
            return {"facts": self.facts.copy()}
        if operation in {
            "approve",
            "check_offline",
            "listen",
            "cancel",
            "stop",
            "guard",
        }:
            return {"ok": True}
        if operation == "start":
            self.starts += 1
            return {"ok": True}
        if operation == "dial":
            self.dials += 1
            if self.faults.get("retry_once") and self.dials == 1:
                return {"result": "SOCKS failed"}
            return {
                "result": "yamux negotiation failed"
                if fields.get("wrong_key")
                else "ok",
                "connect_us": 11,
                "first_us": 22,
                "warm_us": 33,
            }
        if operation == "receive":
            self.accepts += 1
            if self.faults.get("wrong_identity") and self.accepts == 3:
                return {"result": "peer mismatch"}
            return {"result": "ok", "connect_us": 44, "first_us": 55, "warm_us": 66}
        if operation == "probe_unapproved":
            return {"socks_reply": self.faults.get("socks_reply", 0xF4)}
        if operation == "guard_result":
            return {"accepts": self.faults.get("backend_accepts", 0)}
        if operation == "rotate":
            self.facts["onion"] = "moved.onion"
            if self.faults.get("bad_rotation"):
                self.facts["auth_public_key"] = "rotated-key"
            return {"facts": self.facts.copy()}
        raise AssertionError(operation)


class PairedProofTests(unittest.TestCase):
    """Exercise paired staging checks without launching endpoint processes."""

    def nodes(self, **faults):
        """Create independent A and B fake endpoints."""
        return [Endpoint("a", **faults), Endpoint("b", wrong_identity=True)]

    def test_online_success_and_exact_metrics(self):
        """Complete online flow emits only aggregate timing metrics."""
        nodes = self.nodes(retry_once=True)
        output = io.StringIO()
        with patch.object(proof.time, "sleep"), contextlib.redirect_stdout(output):
            proof._exercise(nodes, nodes[0].data, online=True)
        self.assertEqual(nodes[0].starts, 2)
        self.assertIn(
            '{"attempts": 2, "connect_us": 11, "first_us": 22, "stage": "A to B", "warm_us": 33}',
            output.getvalue(),
        )
        self.assertIn(
            '{"backend_connections": 0, "socks_reply": 244, "stage": "missing authorization refused"}',
            output.getvalue(),
        )
        self.assertNotIn("peer-a", output.getvalue())
        self.assertNotIn("key-a", output.getvalue())
        self.assertNotIn(".onion", output.getvalue())

    def test_offline_never_starts_network(self):
        """Offline verification approves facts without starting either endpoint."""
        nodes = self.nodes()
        with contextlib.redirect_stdout(io.StringIO()):
            proof._exercise(nodes, nodes[0].data, online=False)
        self.assertEqual([node.starts for node in nodes], [0, 0])

    def test_mismatched_digest_and_changed_facts_fail_closed(self):
        """Digest drift and facts changed after preparation are rejected."""
        nodes = self.nodes()
        with self.assertRaisesRegex(proof._Failure, "staged executable mismatch"):
            proof._exercise(nodes, {"net_sha256": "wrong", "tor_sha256": "tor"}, False)
        nodes = self.nodes(changed_facts=True)
        with self.assertRaisesRegex(
            proof._Failure, "public facts changed during verification"
        ):
            proof._exercise(nodes, nodes[0].data, False)

    def test_rotation_must_preserve_pins(self):
        """A moved onion address cannot change the peer identity pins."""
        nodes = self.nodes()
        nodes[1].faults["bad_rotation"] = True
        with (
            patch.object(proof.time, "sleep"),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            with self.assertRaisesRegex(
                proof._Failure, "address change did not preserve pins"
            ):
                proof._exercise(nodes, nodes[0].data, online=True)

    def test_denial_requires_f4_and_zero_backend_accepts(self):
        """A timeout or backend connection does not prove Tor refusal."""
        for faults in ({"socks_reply": 0x05}, {"backend_accepts": 1}):
            with self.subTest(faults=faults):
                nodes = self.nodes(**faults)
                if "backend_accepts" in faults:
                    nodes[1].faults["backend_accepts"] = faults["backend_accepts"]
                with (
                    patch.object(proof.time, "sleep"),
                    contextlib.redirect_stdout(io.StringIO()),
                ):
                    with self.assertRaisesRegex(
                        proof._Failure, "Tor denial unconfirmed"
                    ):
                        proof._exercise(nodes, nodes[0].data, online=True)

    def test_wrong_noise_identity_must_be_refused(self):
        """The wrong-key exchange requires both peer mismatch and dial failure."""
        nodes = self.nodes()
        nodes[1].faults["wrong_identity"] = False
        with (
            patch.object(proof.time, "sleep"),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            with self.assertRaisesRegex(
                proof._Failure, "wrong Noise identity refusal unconfirmed"
            ):
                proof._exchange("wrong Noise identity refused", *nodes, wrong=True)

    def test_pipe_rejects_arbitrary_diagnostics_and_reaps_child(self):
        """An endpoint cannot include unreviewed private details in the public report."""
        command = [
            sys.executable,
            "-I",
            "-c",
            """
import json
assert json.loads(input())["op"] == "prepare"
print(json.dumps({"ok":False, "error":"secret.onion"}), flush=True)
assert json.loads(input())["op"] == "teardown"
print(json.dumps({"ok":True}), flush=True)
""",
        ]
        with self.assertRaisesRegex(proof._Failure, "^B prepare failed$"):
            with proof._controller("B", command) as endpoint:
                endpoint.call("prepare")
        self.assertEqual(endpoint.process.returncode, 0)


if __name__ == "__main__":
    unittest.main()
