"""Synthetic tests for hook metrics, route evidence and first delivery."""

import asyncio
import io
import json
import subprocess
import unittest
from contextlib import redirect_stdout
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock, patch

from scripts.federation import hook_latency as bench


class ReportTest(unittest.TestCase):
    """Exercise timings and rejection cases without running a process."""

    def test_percentiles_use_successful_samples_and_keep_attempt_denominator(self):
        """Report nearest ranks and account for the failed and censored observations."""
        observations = [("ok", float(value)) for value in range(20, 0, -1)]
        observations.extend([("timeout", 999), ("failed", 888)])
        self.assertEqual(bench.summary(observations), {
            "attempts": 22, "successes": 20, "timeouts": 1, "failures": 1,
            "p50_ms": 10, "p95_ms": 19, "p99_ms": 20, "max_ms": 20,
        })
        self.assertIsNone(bench.summary([("timeout", 999)])["p95_ms"])

    def test_offline_proof_rejects_unavailable_service_or_live_route(self):
        """Require the correct outage state and a separate blocked or held route."""
        self.assertTrue(bench.offline(bench.UNAVAILABLE, "cold", False, set(), 1))
        self.assertTrue(bench.offline(bench.UNAVAILABLE, "disconnected", True, set(), 0))
        for args in (
            ({}, "cold", False, set(), 1),
            (bench.ONLINE, "disconnected", True, set(), 0),
            (dict(bench.UNAVAILABLE, ok=1), "cold", False, set(), 1),
            (dict(bench.UNAVAILABLE, tor="ready"), "disconnected", True, set(), 0),
            (bench.UNAVAILABLE, "cold", True, set(), 1),
            (bench.UNAVAILABLE, "cold", False, set(), 0),
            (bench.UNAVAILABLE, "cold", False, set(), 2),
            (bench.UNAVAILABLE, "disconnected", False, set(), 0),
            (bench.UNAVAILABLE, "disconnected", True, {"forwarding"}, 0),
            (bench.UNAVAILABLE, "disconnected", True, set(), 1),
        ):
            with self.subTest(args=args):
                self.assertFalse(bench.offline(*args))

    def test_ports_reject_fixture_collisions_and_default_services(self):
        """Keep local candidates and SOCKS away from default and overlapping ports."""
        self.assertTrue(bench.safe_ports(20001, 20002, 20003, 20004, 45000))
        for ports in ((4747,), (9050,), (9051,), (20001, 20001), (0,), (65536,)):
            with self.subTest(ports=ports):
                self.assertFalse(bench.safe_ports(*ports))

    def test_marker_requires_expected_single_private_line(self):
        """Reject spoofed, stale, truncated, extra and duplicate lines."""
        line = b"pm Alice: marker\n"
        self.assertTrue(bench.pm_matches(bench.HEADER + line, "marker"))
        self.assertTrue(bench.pm_matches(bench.HEADER + b"pm Alice@desk-2: marker\n", "marker"))
        for output in (
            line, bench.HEADER + line * 2, bench.HEADER + line.rstrip(),
            bench.HEADER + b"room Alice: marker\n", bench.HEADER + b"pm Alice: marker-old\n",
            bench.HEADER + b"pm Mallory: marker\n", bench.HEADER + line + b"unsolicited\n",
        ):
            self.assertFalse(bench.pm_matches(output, "marker"))

    def test_failed_runner_emits_safe_partial_report(self):
        """Report the failure category and completed samples without raw diagnostics."""
        async def fail(_paths, _root, _count, records, report):
            report["stage"] = "established_disconnect"
            records[bench.MODES[0]].append(("ok", 2.0))
            raise RuntimeError("private marker and path")

        output = io.StringIO()
        args = ["--mairc", "/candidate", "--maircd", "/hub", "--mairc-net", "/service"]
        with (patch.object(bench, "binary_path", side_effect=lambda value: value),
              patch.object(bench, "digest", return_value="a" * 64),
              patch.object(bench, "scenario", side_effect=fail), redirect_stdout(output)):
            self.assertEqual(bench.main(args), 1)
        self.assertNotIn("private marker", output.getvalue())
        self.assertNotIn("/candidate", output.getvalue())
        report = json.loads(output.getvalue())
        self.assertFalse(report["passed"])
        self.assertEqual(report["stage"], "established_disconnect")
        self.assertEqual(report["failure_kind"], "fixture")
        self.assertEqual(report["samples_per_mode"], 30)
        self.assertEqual(report["modes"][bench.MODES[0]]["successes"], 1)
        self.assertEqual(report["modes"][bench.MODES[1]]["attempts"], 0)

    def test_child_statuses_use_exit_stderr_and_deadline(self):
        """Failed launches or hooks do not export subprocess output."""
        cases = (
            (subprocess.CompletedProcess([], 0, b"output", b""), "ok", b"output"),
            (subprocess.CompletedProcess([], 0, b"sensitive", b"diagnostic"), "failed", b""),
            (subprocess.CompletedProcess([], 1, b"sensitive", b""), "failed", b""),
            (subprocess.TimeoutExpired([], 3, output=b"sensitive"), "timeout", b""),
            (OSError("sensitive"), "failed", b""),
        )
        for result, kind, output in cases:
            options = {"side_effect": result} if isinstance(result, Exception) else {"return_value": result}
            with patch.object(bench.subprocess, "run", **options) as run:
                got_kind, ms, got_output = bench.child("/fixture", ("hook",), {}, "/work")
            self.assertEqual((got_kind, got_output), (kind, output))
            self.assertGreaterEqual(ms, 0)
            self.assertEqual(run.call_args.kwargs["timeout"], 3)
            self.assertEqual(run.call_args.kwargs["input"], b"")


class AsyncEvidenceTest(unittest.IsolatedAsyncioTestCase):
    """Exercise transport gates and delivery probes with in-memory fixture doubles."""

    async def test_cold_parks_greeting_and_cut_refuses_without_forwarding(self):
        """Observe the live parked greeting then close it and reject another dial."""
        proxy = SimpleNamespace(blocked=False, forward=AsyncMock())
        gate = bench.RouteGate(proxy)
        gate.cold = True
        reader = asyncio.StreamReader()
        writer = Mock(wait_closed=AsyncMock())
        reader.feed_data(b"\x05\x01\x00")
        task = asyncio.create_task(gate.forward(reader, writer))
        await asyncio.wait_for(gate.arrived.wait(), 1)
        self.assertIn(writer, gate.parked)
        self.assertEqual(gate.cold_dials, 1)
        proxy.forward.assert_not_called()
        writer.close.assert_not_called()
        reader.feed_eof()
        await task
        self.assertFalse(gate.parked)
        writer.close.assert_called_once()
        proxy.blocked = True
        gate.cold = False
        await gate.forward(asyncio.StreamReader(), writer)
        self.assertEqual(gate.cut_dials, 1)
        proxy.forward.assert_not_called()

    async def test_delivery_times_first_exact_matching_hook_after_accepted_reply(self):
        """Attribute only the first expected marker to the send being measured."""
        send = AsyncMock(return_value="sent")
        probe = AsyncMock(side_effect=[
            ("ok", 1, b""), ("ok", 1, bench.HEADER + b"pm Alice: marker\n"),
        ])
        counters = {"probes": 0, "probe_timeouts": 0}
        with (patch.object(bench, "CLOCK", side_effect=[1_000_000, 2_000_000, 6_000_000]),
              patch.object(bench, "POLL_INTERVAL", 0)):
            self.assertEqual(await bench.delivery(send, probe, "marker", counters), ("ok", 5.0))
        send.assert_awaited_once_with("marker")
        self.assertEqual(counters, {"probes": 2, "probe_timeouts": 0})

    async def test_delivery_refusal_timeout_and_unexpected_output_fail_closed(self):
        """Keep refusals, hook timeouts and foreign output out of successful timings."""
        for reply, hook, expected, counts in (
            ("refused", ("ok", 0, b""), "failed", (0, 0)),
            ("sent", ("timeout", 3000, b""), "timeout", (1, 1)),
            ("sent", ("ok", 1, b"other"), "failed", (1, 0)),
        ):
            with self.subTest(reply=reply, expected=expected):
                counters = {"probes": 0, "probe_timeouts": 0}
                outcome, _ = await bench.delivery(AsyncMock(return_value=reply),
                                                  AsyncMock(return_value=hook), "marker", counters)
                self.assertEqual(outcome, expected)
                self.assertEqual((counters["probes"], counters["probe_timeouts"]), counts)


if __name__ == "__main__":
    unittest.main()
