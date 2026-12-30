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
        if op == "app_queue":
            return {"queued_us": 150}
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
        self.assertEqual(output.getvalue().count('"queued_us": 150'), 4)
        self.assertEqual(output.getvalue().count('"accepted_us": 123456'), 2)
        for node in (a, b):
            operations = [op for op, _ in node.calls]
            self.assertLess(operations.index("approve"), operations.index("start"))
            self.assertLess(operations.index("app_pair"), operations.index("app_queue"))
            self.assertLess(
                operations.index("app_queue"), operations.index("app_stop")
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

    def test_repeated_offline_mode_never_starts_network(self):
        """Repeated measurement settings do not override offline mode."""
        nodes = [FakeEndpoint("A"), FakeEndpoint("B")]
        with contextlib.redirect_stdout(io.StringIO()):
            paired_dm._exercise(nodes, {"net_sha256": "n"}, False, samples=10, seconds=600)
        for node in nodes:
            self.assertNotIn("start", [op for op, _ in node.calls])
            self.assertNotIn("app_queue", [op for op, _ in node.calls])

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

class RepeatedMeasurement(unittest.TestCase):
    """Exercise pacing and result accounting without network or real clocks."""

    def setUp(self):
        """Create an artificial monotonic clock and two fake endpoints."""
        self.now = 100.0
        self.a, self.b = FakeEndpoint("A"), FakeEndpoint("B")
        self.hubs = [self.a.hub, self.b.hub]

    def clock(self):
        """Read the synthetic monotonic clock."""
        return self.now

    def sleep(self, seconds):
        """Advance time without waiting or starting a process."""
        self.now += seconds

    def test_both_directions_are_paced_and_summarized(self):
        """Cold and warm samples have separately reported nearest-rank metrics."""
        import json
        from unittest.mock import patch

        out = io.StringIO()
        with patch.object(paired_dm.time, "monotonic", self.clock), patch.object(
            paired_dm.time, "sleep", self.sleep
        ), contextlib.redirect_stdout(out):
            paired_dm._measure([self.a, self.b], self.hubs, 3, 60)
        summaries = [json.loads(line) for line in out.getvalue().splitlines()
                     if '"measurement summary"' in line]
        self.assertEqual(self.now, 115.0)
        self.assertEqual(len(summaries), 2)
        for result in summaries:
            self.assertEqual(result["attempts"], 3)
            self.assertEqual(result["accepted"], 3)
            self.assertEqual(result["completed"], 3)
            self.assertEqual(result["warm_samples"], 2)
            self.assertEqual(result["cold"]["queue_to_accept_us"], 123306)
            self.assertEqual(result["all_percentiles_us"]["accepted_us"]["p95"], 123456)
            self.assertEqual(result["errors"], 0)
            self.assertEqual(result["timeouts"], 0)
        for endpoint in (self.a, self.b):
            self.assertEqual(sum(op == "app_queue" for op, _ in endpoint.calls), 3)
            self.assertEqual(sum(op == "app_receive" for op, _ in endpoint.calls), 3)
            self.assertNotIn(endpoint.hub["hub_id"], out.getvalue())
            self.assertNotIn(endpoint.facts["onion"], out.getvalue())

    def test_timeout_stops_immediately_and_is_counted(self):
        """A timeout is reported without leaking endpoint details or sending again."""
        import json
        from unittest.mock import patch

        def fail(op, **fields):
            raise paired_dm.paired_proof._Failure("A app_queue deadline_expired")

        self.a.call = fail
        out = io.StringIO()
        with patch.object(paired_dm.time, "monotonic", self.clock), contextlib.redirect_stdout(out):
            with self.assertRaises(paired_dm.paired_proof._Failure):
                paired_dm._measure([self.a, self.b], self.hubs, 3, 60)
        summaries = [json.loads(line) for line in out.getvalue().splitlines()
                     if '"measurement summary"' in line]
        self.assertEqual(summaries[0]["attempts"], 1)
        self.assertEqual(summaries[0]["errors"], 1)
        self.assertEqual(summaries[0]["timeouts"], 1)
        self.assertFalse(summaries[0]["complete"])
        self.assertEqual(summaries[1]["attempts"], 0)
        self.assertEqual(self.b.calls, [])

    def test_queued_sample_survives_acceptance_timeout_without_private_data(self):
        """Keep the successful queue timing, count the timeout and stop sending."""
        import json
        from unittest.mock import patch

        original = self.a.call
        def fail_acceptance(op, **fields):
            if op == "app_accepted":
                raise paired_dm.paired_proof._Failure("A app_accepted deadline_expired")
            return original(op, **fields)
        self.a.call = fail_acceptance
        output = io.StringIO()
        with patch.object(paired_dm.time, "monotonic", self.clock), contextlib.redirect_stdout(output):
            with self.assertRaises(paired_dm.paired_proof._Failure):
                paired_dm._measure([self.a, self.b], self.hubs, 3, 60)
        reports = [json.loads(line) for line in output.getvalue().splitlines()]
        forward = next(item for item in reports if item.get("stage") == "measurement summary"
                       and item.get("direction") == "forward")
        self.assertEqual(forward["cold"], {"queued_us": 150, "accepted_us": None,
                                            "queue_to_accept_us": None})
        self.assertEqual(forward["all_percentiles_us"]["queued_us"]["p95"], 150)
        self.assertIsNone(forward["all_percentiles_us"]["accepted_us"])
        self.assertEqual(forward["operations"]["queue"],
                         {"attempts": 1, "success": 1, "errors": 0, "timeouts": 0, "missing": 2})
        self.assertEqual(forward["operations"]["acceptance"],
                         {"attempts": 1, "success": 0, "errors": 1, "timeouts": 1, "missing": 2})
        self.assertEqual(forward["operations"]["receipt"]["missing"], 3)
        self.assertFalse(self.b.calls)
        for secret in (self.a.hub["hub_id"], self.a.facts["onion"], self.a.facts["auth_public_key"],
                       "deadline_expired"):
            self.assertNotIn(secret, output.getvalue())

    def test_two_operations_share_the_240_second_deadline(self):
        """The acceptance request receives only the remaining per-message budget."""
        from unittest.mock import patch
        original = self.a.call
        def slow(op, **fields):
            if op == "app_queue":
                self.now += 100
            return original(op, **fields)
        self.a.call = slow
        with patch.object(paired_dm.time, "monotonic", self.clock), contextlib.redirect_stdout(io.StringIO()):
            paired_dm._delivery(self.a, "Bob", "forward")
        calls = dict(self.a.calls)
        self.assertEqual(calls["app_queue"]["timeout"], 240)
        self.assertEqual(calls["app_accepted"]["timeout"], 140)
        self.assertEqual(calls["app_accepted"]["_controller_deadline"], 340)

    def test_deadline_between_operations_keeps_queue_without_claiming_a_poll(self):
        """A late queue result is retained even when no acceptance request can start."""
        import json
        from unittest.mock import patch
        original = self.a.call
        def delayed(op, **fields):
            result = original(op, **fields)
            if op == "app_queue":
                self.now += 60
            return result
        self.a.call = delayed
        output = io.StringIO()
        with patch.object(paired_dm.time, "monotonic", self.clock), contextlib.redirect_stdout(output):
            with self.assertRaises(paired_dm.paired_proof._Failure):
                paired_dm._measure([self.a, self.b], self.hubs, 2, 30)
        reports = [json.loads(line) for line in output.getvalue().splitlines()]
        result = next(item for item in reports if item.get("stage") == "measurement summary"
                      and item.get("direction") == "forward")
        self.assertEqual(result["cold"]["queued_us"], 150)
        self.assertEqual(result["operations"]["queue"]["success"], 1)
        self.assertEqual(result["operations"]["queue"]["errors"], 0)
        self.assertEqual(result["operations"]["acceptance"]["attempts"], 0)
        self.assertEqual(result["operations"]["acceptance"]["missing"], 2)
        self.assertEqual(result["timeouts"], 1)

    def test_receiver_failure_never_counts_a_completed_sample(self):
        """A durable acceptance without attributed receipt fails the proof."""
        import json
        from unittest.mock import patch

        original = self.b.call
        def reject(op, **fields):
            if op == "app_receive":
                raise paired_dm.paired_proof._Failure("B app_receive failed")
            return original(op, **fields)
        self.b.call = reject
        output = io.StringIO()
        with patch.object(paired_dm.time, "monotonic", self.clock), contextlib.redirect_stdout(output):
            with self.assertRaises(paired_dm.paired_proof._Failure):
                paired_dm._measure([self.a, self.b], self.hubs, 2, 30)
        summaries = [json.loads(line) for line in output.getvalue().splitlines()
                     if '"measurement summary"' in line]
        self.assertEqual(summaries[0]["attempts"], 1)
        self.assertEqual(summaries[0]["accepted"], 1)
        self.assertEqual(summaries[0]["completed"], 0)
        self.assertEqual(summaries[0]["errors"], 1)
        self.assertEqual(summaries[0]["all_percentiles_us"]["accepted_us"]["p95"], 123456)
        self.assertFalse(any(op == "app_queue" for op, _ in self.b.calls))

    def test_measurement_deadline_prevents_later_sends(self):
        """Time spent in pacing does not permit a send after the deadline."""
        import json
        from unittest.mock import patch

        def oversleep(_seconds):
            self.now += 100
        output = io.StringIO()
        with patch.object(paired_dm.time, "monotonic", self.clock), patch.object(
            paired_dm.time, "sleep", oversleep
        ), contextlib.redirect_stdout(output):
            with self.assertRaises(paired_dm.paired_proof._Failure):
                paired_dm._measure([self.a, self.b], self.hubs, 2, 30)
        self.assertEqual(sum(op == "app_queue" for op, _ in self.a.calls), 1)
        self.assertEqual(sum(op == "app_queue" for op, _ in self.b.calls), 0)
        summaries = [json.loads(line) for line in output.getvalue().splitlines()
                     if '"measurement summary"' in line]
        self.assertEqual(summaries[1]["timeouts"], 1)
        self.assertFalse(summaries[1]["complete"])

    def test_private_controller_deadline_is_not_sent(self):
        """Controller-only deadlines never change the endpoint wire format."""
        import json
        from types import SimpleNamespace
        from unittest.mock import MagicMock, patch

        stdin = io.BytesIO()
        process = SimpleNamespace(stdin=SimpleNamespace(fileno=lambda: 124), stdout=SimpleNamespace(fileno=lambda: 123))
        selector = MagicMock()
        selector.__enter__.return_value = selector
        selector.select.return_value = [object()]
        with patch.object(paired_dm.paired_proof.selectors, "DefaultSelector", return_value=selector), patch.object(
            paired_dm.paired_proof.os, "read", return_value=b'{"ok":true}\n'
        ), patch.object(paired_dm.paired_proof.os, "get_blocking", return_value=True), patch.object(
            paired_dm.paired_proof.os, "set_blocking"
        ), patch.object(paired_dm.paired_proof.os, "write", side_effect=lambda fd, data: stdin.write(data)):
            result = paired_dm.paired_proof._Channel(process, "A").call(
                "app_measure", target="Bob", timeout=10, _controller_deadline=paired_dm.time.monotonic() + 2.5
            )
        self.assertTrue(result["ok"])
        self.assertEqual(json.loads(stdin.getvalue()), {"op": "app_measure", "target": "Bob", "timeout": 10})

    def test_bounds_and_nearest_rank(self):
        """Reject oversized runs and report well-defined small-sample percentiles."""
        for samples, seconds in ((0, 600), (101, 600), (2, 9), (2, 601), (True, 100)):
            with self.assertRaises(paired_dm.paired_proof._Failure):
                paired_dm._validate_measurement(samples, seconds)
        self.assertEqual(paired_dm._percentiles([]), None)
        self.assertEqual(paired_dm._percentiles([10, 1, 5]), {"p50": 5, "p95": 10, "p99": 10})


if __name__ == "__main__":
    unittest.main()
