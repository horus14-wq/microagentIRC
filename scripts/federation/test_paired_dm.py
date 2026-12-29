"""Offline controller tests using fake endpoints only, with no Tor or services."""

import contextlib
import io
import unittest

if __package__:
    from . import paired_dm
else:
    import paired_dm


class FakeEndpoint:
    """Record controller operations and return synthetic private endpoint facts."""

    def __init__(self, letter):
        """Give each simulated endpoint its own stable identity and call ledger."""
        self.letter = letter
        self.calls = []
        self.facts = {
            "peer_id": letter * 25,
            "auth_public_key": letter * 52,
            "onion": letter.lower() * 56 + ".onion",
            "onion_port": 4278,
        }
        self.hub = {
            "hub_id": ("a" if letter == "A" else "b") * 32,
            "display": "StageHub",
            "handle": "StageHub-" + letter * 7,
        }

    def call(self, op, **fields):
        """Return only fixed synthetic values and remember the operation order."""
        self.calls.append((op, fields))
        if op == "prepare":
            return {
                "facts": self.facts,
                "net_sha256": "n",
                "tor_sha256": "t",
                "client_sha256": "c",
                "daemon_sha256": "d",
            }
        if op == "verify":
            return {"facts": self.facts}
        if op == "app_measure":
            return {"queued_us": 150, "accepted_us": 123456}
        if op == "app_accepted":
            return {"accepted_us": 123456}
        if op == "app_start":
            return {"hub": self.hub}
        return {}


class Controller(unittest.TestCase):
    """Validate stage ordering, offline mode and redaction without subprocesses."""

    def test_online_order_and_public_report_redaction(self):
        """The controller proves both directions and persists state without logging facts."""
        a, b = FakeEndpoint("A"), FakeEndpoint("B")
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            paired_dm._exercise(
                [a, b],
                {
                    "net_sha256": "n",
                    "tor_sha256": "t",
                    "client_sha256": "c",
                    "daemon_sha256": "d",
                },
                True,
            )
        self.assertEqual(output.getvalue().count('"queued_us": 150'), 2)
        self.assertEqual(output.getvalue().count('"accepted_us": 123456'), 2)
        for node in (a, b):
            operations = [op for op, _ in node.calls]
            self.assertLess(operations.index("approve"), operations.index("start"))
            self.assertLess(operations.index("app_pair"), operations.index("app_measure"))
            self.assertLess(
                operations.index("app_measure"), operations.index("app_stop")
            )
            self.assertEqual(operations.count("app_start"), 2)
            self.assertIn("app_empty", operations)
            self.assertNotIn(node.hub["hub_id"], output.getvalue())
            self.assertNotIn(node.facts["onion"], output.getvalue())
            self.assertNotIn(node.facts["auth_public_key"], output.getvalue())

    def test_offline_never_starts_network(self):
        """Offline preparation verifies both approvals and never starts Tor or maircd."""
        nodes = [FakeEndpoint("A"), FakeEndpoint("B")]
        with contextlib.redirect_stdout(io.StringIO()):
            paired_dm._exercise(
                nodes,
                {
                    "net_sha256": "n",
                    "tor_sha256": "t",
                    "client_sha256": "c",
                    "daemon_sha256": "d",
                },
                False,
            )
        for node in nodes:
            operations = [op for op, _ in node.calls]
            self.assertIn("check_offline", operations)
            self.assertNotIn("start", operations)
            self.assertNotIn("app_start", operations)

    def test_wrong_binary_stops_before_approval(self):
        """Hash mismatch stops before network or peer approval is enabled."""
        nodes = [FakeEndpoint("A"), FakeEndpoint("B")]
        with self.assertRaises(paired_dm.paired_proof._Failure):
            paired_dm._exercise(nodes, {"net_sha256": "wrong"}, True)
        for node in nodes:
            self.assertNotIn("start", [op for op, _ in node.calls])
            self.assertNotIn("approve", [op for op, _ in node.calls])

    def test_command_is_fixed_and_disables_agent_forwarding(self):
        """Only fixed endpoint paths and verified-host SSH arguments are generated."""
        from pathlib import Path

        command = paired_dm._command(
            Path("/tmp/staged"), "user@example.org", Path("/tmp/key")
        )
        self.assertIn("ForwardAgent=no", command)
        self.assertIn("StrictHostKeyChecking=yes", command)
        self.assertIn("application_endpoint.py", command[-1])
        with self.assertRaises(paired_dm.paired_proof._Failure):
            paired_dm._command(Path("/tmp/staged"), "host;false", Path("/tmp/key"))


if __name__ == "__main__":
    unittest.main()
