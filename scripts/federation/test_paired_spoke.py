"""Exercise comparison bookkeeping and controller sequencing with fake endpoints."""

import contextlib
import io
import json
from pathlib import Path
import sys
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cohort
import paired_spoke
import spoke_endpoint


class FakeEndpoint:
    """Stand in for a private endpoint without starting a process or service."""

    def __init__(self, letter):
        self.letter = letter
        self.calls = []
        self.mode = None
        self.facts = {"peer_id":letter * 25, "auth_public_key":letter * 52,
                      "onion":letter.lower() * 56 + ".onion", "onion_port":4278}

    def call(self, operation, **fields):
        """Return deterministic synthetic public and secret values for tests."""
        self.calls.append((operation, fields))
        if operation == "prepare":
            return {"facts":self.facts, "net_sha256":"n", "tor_sha256":"t",
                    "client_sha256":"c", "daemon_sha256":"d"}
        if operation == "verify":
            return {"facts":self.facts}
        if operation == "environment":
            return {"os":"Linux", "arch":"fixture"}
        if operation == "guard_result":
            return {"accepts":0}
        if operation == "probe_unapproved":
            return {"socks_reply":0xF4}
        if operation == "enrollment_request":
            return {"request":{"peer":"PRIVATE_MACHINE_FACT"}}
        if operation == "hub_grant":
            return {"approval":{"auth":"PRIVATE_APPROVAL"}}
        if operation == "tls_start":
            return {"port":4444, "ca":"PRIVATE_CERT", "token":"PRIVATE_TOKEN"}
        if operation == "client_start":
            self.mode = fields["mode"]
        if operation == "visibility_hook":
            return {"outcome":"ok"}
        if operation == "measure":
            classification = ("reference" if self.mode == "https" else
                              "buffered" if fields.get("number", 0) <= 2 else "hub_fetch")
            return {"outcome":"ok", "elapsed_ms":1.25, "classification":classification}
        return {}


DIGESTS = {"net_sha256":"n", "tor_sha256":"t", "client_sha256":"c", "daemon_sha256":"d"}


class Comparator(unittest.TestCase):
    """Check sample thresholds, failures in denominator and independent limits."""

    def test_nearest_rank_and_failure_counts(self):
        """Percentiles cover successful values while every failure remains counted."""
        data = [{"outcome":"ok", "elapsed_ms":value} for value in (1, 2, 3)]
        data += [{"outcome":"timeout", "elapsed_ms":20}, {"outcome":"error", "elapsed_ms":4}]
        result = paired_spoke.summarize(data)
        self.assertEqual((result["count"], result["success"], result["errors"], result["timeouts"]), (5, 3, 1, 1))
        self.assertEqual((result["p50_ms"], result["p95_ms"], result["p99_ms"]), (2, 3, 3))

    def test_insufficient_and_failed_cohorts(self):
        """Do not assert a gate for too few samples or tolerate excess failures."""
        good = paired_spoke.summarize([{"outcome":"ok", "elapsed_ms":1}] * 1000)
        short = paired_spoke.summarize([{"outcome":"ok", "elapsed_ms":1}] * 30)
        self.assertEqual(paired_spoke.compare(short, good), "insufficient_samples")
        slower = {**good, "p95_ms":252, "p99_ms":252}
        self.assertEqual(paired_spoke.compare(slower, good), "fail")
        failures = {**good, "count":1002, "planned":1002, "attempted":1002, "errors":2}
        self.assertEqual(paired_spoke.compare(failures, good), "fail")
        self.assertEqual(paired_spoke.compare(good, good), "pass")
        for value in (None, float("nan"), 10**999, 2):
            with self.subTest(p50=value):
                self.assertEqual(paired_spoke.compare({**good, "p50_ms":value}, good),
                                 "incomplete_or_unclassified")

    def test_incomplete_unclassified_and_unmatched_never_pass(self):
        """A complete-looking subset or an unclassified reference is not a gate."""
        good = paired_spoke.summarize([{"outcome":"ok", "elapsed_ms":1}] * 1000)
        partial = paired_spoke.summarize([{"outcome":"ok", "elapsed_ms":1}] * 1000,
                                        planned=1001, attempted=1000, finished=False)
        self.assertEqual((partial["count"], partial["attempted"], partial["missing"]), (1001, 1000, 1))
        self.assertFalse(partial["complete"])
        self.assertEqual(paired_spoke.compare(partial, good), "incomplete_or_unclassified")
        self.assertEqual(paired_spoke.compare({**good, "unclassified":1}, good), "incomplete_or_unclassified")
        self.assertEqual(paired_spoke.compare(good, good, matched=False), "unmatched_baseline")
        self.assertEqual(paired_spoke.compare({k:v for k, v in good.items() if k != "complete"}, good),
                         "incomplete_or_unclassified")
        self.assertEqual(paired_spoke.compare({k:v for k, v in good.items() if k != "unclassified"}, good),
                         "incomplete_or_unclassified")

    def test_invalid_timing_rejected(self):
        """Reject untrusted endpoint labels and invalid elapsed values."""
        with self.assertRaises(paired_spoke.paired_proof._Failure):
            paired_spoke.summarize([{"outcome":"secret", "elapsed_ms":-1}])

    def test_extended_mode_and_uncertain_attempts(self):
        """Large cohorts require explicit online staging and uncertain reads remain counted."""
        for args, allowed in (((30, False, False), True), ((31, False, True), False),
                              ((1000, True, True), True), ((1001, True, True), False),
                              ((1, True, False), False)):
            self.assertEqual(paired_spoke.sample_limit(*args), allowed)
        rows = [{"outcome":"ok", "elapsed_ms":1}, {"outcome":"missing", "elapsed_ms":2},
                {"outcome":"unclassified", "elapsed_ms":3}]
        data = paired_spoke.summarize(rows)
        self.assertEqual((data["count"], data["success"], data["missing"], data["unclassified"]), (3, 1, 1, 1))

    def test_read_classification_requires_matching_sequence_and_dm(self):
        """Count only the observed read; preserve mixed and unknown outcomes."""
        before = {"ok":True, "sequence":3, "buffered_delivery":False, "hub_fetch":False}
        after = {"ok":True, "sequence":4, "buffered_delivery":True, "hub_fetch":False}
        self.assertEqual(spoke_endpoint.classify_read(before, after, True), "buffered")
        self.assertEqual(spoke_endpoint.classify_read(before, {**after, "buffered_delivery":False, "hub_fetch":True}, True), "hub_fetch")
        self.assertEqual(spoke_endpoint.classify_read(before, {**after, "hub_fetch":True}, True), "mixed")
        self.assertEqual(spoke_endpoint.classify_read(before, {**after, "sequence":5}, True), "unclassified")
        self.assertEqual(spoke_endpoint.classify_read(before, after, False), "unclassified")
        self.assertEqual(spoke_endpoint.classify_read(None, after, True), "unclassified")


class Controller(unittest.TestCase):
    """Verify private exchange ordering and output without real network access."""

    def test_reconnect_phase_durations_keep_original_total_and_counts(self):
        """Separate reconnect phases without changing the measured total or sample counts."""
        clock = [100.0]
        active = [False]

        class Timed(FakeEndpoint):
            def call(self, operation, **fields):
                if operation == "disconnect_tor":
                    active[0] = True
                if active[0]:
                    if operation == "start":
                        clock[0] += 1.25
                    elif operation == "spoke_ready":
                        clock[0] += 2.5
                    elif operation == "hub_send":
                        clock[0] += 3
                    elif operation == "measure" and fields.get("kind") == "read_delivery":
                        clock[0] += 4
                        active[0] = False
                return super().call(operation, **fields)

        output = io.StringIO()
        with patch.object(paired_spoke.time, "monotonic", side_effect=lambda: clock[0]), \
                contextlib.redirect_stdout(output):
            paired_spoke.exercise([Timed("A"), Timed("B")], DIGESTS, True, 1,
                                  "host", Path("/key"), 1234,
                                  tunnel_factory=lambda *args: contextlib.nullcontext())
        rows = [json.loads(line) for line in output.getvalue().splitlines()]
        span = next(row for row in rows if row["stage"] == "reconnect_diagnostic")
        self.assertEqual((span["attempt"], span["tor_start_ms"], span["spoke_ready_ms"],
                          span["send_read_ms"], span["failed_phase"], span["outcome"]),
                         (1, 1250, 2500, 7000, None, "ok"))
        total = next(row for row in rows if row["stage"] == "sample"
                     and row["operation"] == "reconnect_to_first_delivery")
        self.assertEqual((total["planned"], total["attempted"], total["success"], total["missing"],
                          total["p50_ms"]), (1, 1, 1, 0, 10750))
        for secret in ("PRIVATE_MACHINE_FACT", "PRIVATE_APPROVAL", "PRIVATE_TOKEN"):
            self.assertNotIn(secret, output.getvalue())

    def test_reconnect_failed_phase_and_missing_denominator(self):
        """Record a partial timeout without exposing its private error or losing unstarted trials."""
        clock = [100.0]
        attempts = [0]

        class Failing(FakeEndpoint):
            def call(self, operation, **fields):
                if operation == "disconnect_tor":
                    attempts[0] += 1
                if attempts[0] and operation == "start":
                    clock[0] += 2
                if attempts[0] and operation == "spoke_ready":
                    clock[0] += 3
                    if attempts[0] == 2:
                        raise paired_spoke.paired_proof._Failure("endpoint timed out")
                if attempts[0] and operation == "hub_send":
                    clock[0] += 1
                return super().call(operation, **fields)

        output = io.StringIO()
        with patch.object(paired_spoke.time, "monotonic", side_effect=lambda: clock[0]), \
                contextlib.redirect_stdout(output), self.assertRaises(paired_spoke.paired_proof._Failure):
            paired_spoke.exercise([Failing("A"), Failing("B")], DIGESTS, True, 1,
                                  "host", Path("/key"), 1234,
                                  tunnel_factory=lambda *args: contextlib.nullcontext(),
                                  reconnect_samples=3)
        rows = [json.loads(line) for line in output.getvalue().splitlines()]
        span = [row for row in rows if row["stage"] == "reconnect_diagnostic"][1]
        self.assertEqual((span["attempt"], span["tor_start_ms"], span["spoke_ready_ms"],
                          span["send_read_ms"], span["failed_phase"], span["outcome"]),
                         (2, 2000, 3000, None, "spoke_ready", "timeout"))
        total = next(row for row in rows if row["stage"] == "sample"
                     and row["operation"] == "reconnect_to_first_delivery")
        self.assertEqual((total["planned"], total["attempted"], total["success"],
                          total["timeouts"], total["missing"]), (3, 2, 1, 1, 1))
        self.assertNotIn("endpoint timed out", output.getvalue())

    def test_each_reconnect_failure_is_attributed_without_private_details(self):
        """Report only the failed fixed phase for endpoint and delivery failures."""
        for failing, expected in (("disconnect_tor", "disconnect"), ("start", "tor_start"),
                                  ("spoke_ready", "spoke_ready"), ("hub_send", "send_read"),
                                  ("read_delivery", "send_read")):
            class Failed(FakeEndpoint):
                def call(self, operation, **fields):
                    if operation == "disconnect_tor":
                        self.disconnected = True
                    if getattr(self, "disconnected", False) and (
                        operation == failing or operation == "measure" and fields.get("kind") == failing
                    ):
                        raise paired_spoke.paired_proof._Failure("endpoint timed out")
                    return super().call(operation, **fields)
            # Both channels share the same reconnect state for the hub send.
            spoke = Failed("B")
            hub = Failed("A")
            hub.disconnected = False
            original = spoke.call
            def call(operation, **fields):
                if operation == "disconnect_tor":
                    hub.disconnected = True
                return original(operation, **fields)
            spoke.call = call
            output = io.StringIO()
            with self.subTest(failing=failing), contextlib.redirect_stdout(output), \
                    self.assertRaises(paired_spoke.paired_proof._Failure):
                paired_spoke.exercise([hub, spoke], DIGESTS, True, 1, "host", Path("/key"), 1234,
                                      tunnel_factory=lambda *args: contextlib.nullcontext())
            rows = [json.loads(line) for line in output.getvalue().splitlines()]
            diagnostic = next(row for row in rows if row["stage"] == "reconnect_diagnostic")
            self.assertEqual((diagnostic["failed_phase"], diagnostic["outcome"]), (expected, "timeout"))
            self.assertNotIn("endpoint timed out", output.getvalue())

    def test_visibility_is_opt_in_ordered_and_separately_accounted(self):
        """Only numbered fresh sends precede validated hooks and disconnection."""
        hub, spoke = FakeEndpoint("A"), FakeEndpoint("B")
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            paired_spoke.exercise([hub, spoke], DIGESTS, True, 1, "host", Path("/key"), 1234,
                                  tunnel_factory=lambda *args: contextlib.nullcontext(), visibility_samples=2)
        sends = [fields for op, fields in hub.calls if op == "visibility_send"]
        self.assertEqual(sends, [{"number":0, "timeout":10}, {"number":1, "timeout":10}])
        hooks = [fields for op, fields in spoke.calls if op == "visibility_hook"]
        self.assertEqual(hooks, [{"number":0, "timeout":15}, {"number":1, "timeout":15}])
        ops = [op for op, _ in spoke.calls]
        self.assertLess(max(i for i, op in enumerate(ops) if op == "visibility_hook"),
                        ops.index("disconnect_tor"))
        rows = [json.loads(line) for line in output.getvalue().splitlines()]
        record = next(row for row in rows if row["stage"] == "hook_visibility")
        self.assertEqual((record["planned"], record["attempted"], record["success"], record["missing"]),
                         (2, 2, 2, 0))
        self.assertTrue(record["complete"])
        self.assertNotIn("comparison-visibility", output.getvalue())

    def test_visibility_preserves_unstarted_and_failed_counts(self):
        """Early setup and partial trial failures retain the full planned denominator."""
        class Broken(FakeEndpoint):
            def call(self, operation, **fields):
                if operation == "visibility_hook":
                    return {"outcome":"timeout"}
                return super().call(operation, **fields)
        for spoke, attempted, missing, timeouts in ((Broken("B"), 1, 2, 1),):
            output = io.StringIO()
            with contextlib.redirect_stdout(output), self.assertRaises(paired_spoke.paired_proof._Failure):
                paired_spoke.exercise([FakeEndpoint("A"), spoke], DIGESTS, True, 1,
                                      "host", Path("/key"), 1234,
                                      tunnel_factory=lambda *args: contextlib.nullcontext(), visibility_samples=3)
            rows = [json.loads(line) for line in output.getvalue().splitlines()]
            record = next(row for row in rows if row["stage"] == "hook_visibility")
            self.assertEqual((record["planned"], record["attempted"], record["missing"], record["timeouts"]),
                             (3, attempted, missing, timeouts))
            self.assertFalse(record["complete"])
        output = io.StringIO()
        with contextlib.redirect_stdout(output), self.assertRaises(paired_spoke.paired_proof._Failure):
            paired_spoke.exercise([FakeEndpoint("A"), FakeEndpoint("B")], {"net_sha256":"wrong"}, True, 1,
                                  "host", Path("/key"), 1234, visibility_samples=2)
        record = json.loads(output.getvalue())
        self.assertEqual((record["planned"], record["attempted"], record["missing"]), (2, 0, 2))

    def test_visibility_limit(self):
        """Reject offline or oversized extra traffic before endpoint setup."""
        for online, count in ((True, 6), (True, -1), (False, 1), (True, True)):
            with self.subTest(online=online, count=count), self.assertRaises(paired_spoke.paired_proof._Failure):
                paired_spoke.exercise([], {}, online, 1, "host", Path("/key"), 1234,
                                      visibility_samples=count)

    def test_setup_abort_reports_all_unstarted_workloads_missing(self):
        """A failed control check cannot erase the planned operation denominators."""
        class Refused(FakeEndpoint):
            def call(self, operation, **fields):
                if operation == "probe_unapproved":
                    return {"socks_reply":0}
                return super().call(operation, **fields)
        output = io.StringIO()
        with contextlib.redirect_stdout(output), self.assertRaises(paired_spoke.paired_proof._Failure):
            paired_spoke.exercise([FakeEndpoint("A"), Refused("B")], DIGESTS, True, 3,
                                  "host", Path("/key"), 1234,
                                  tunnel_factory=lambda *args: contextlib.nullcontext())
        rows = [json.loads(line) for line in output.getvalue().splitlines()]
        samples = [item for item in rows if item.get("stage") == "sample"]
        self.assertEqual(len(samples), 16)
        self.assertTrue(all(item["attempted"] == 0 and item["missing"] == item["planned"]
                            and item["complete"] is False for item in samples))
        self.assertIs(next(item for item in rows if item.get("stage") == "measurement_collection")["complete"], False)

    def test_offline_stops_before_application_and_tunnel(self):
        """Offline mode validates approval without starting either application."""
        nodes = [FakeEndpoint("A"), FakeEndpoint("B")]
        with contextlib.redirect_stdout(io.StringIO()):
            paired_spoke.exercise(nodes, DIGESTS, False, 1, "host", Path("/key"), 1234,
                                  tunnel_factory=lambda *args: self.fail("unexpected tunnel"))
        for node in nodes:
            ops = [call[0] for call in node.calls]
            self.assertIn("check_offline", ops)
            self.assertNotIn("start", ops)
            self.assertNotIn("app_start", ops)

    def test_online_order_and_redaction(self):
        """Keep credentials off public output and run matched operations on each path."""
        hub, spoke = FakeEndpoint("A"), FakeEndpoint("B")
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            paired_spoke.exercise([hub, spoke], DIGESTS, True, 2, "host", Path("/key"), 1234,
                                  tunnel_factory=lambda *args: contextlib.nullcontext())
        ops = [call[0] for call in spoke.calls]
        self.assertLess(ops.index("approve"), ops.index("start"))
        self.assertLess(ops.index("probe_unapproved"), ops.index("install_grant"))
        self.assertLess(ops.index("install_grant"), ops.index("baseline_start"))
        self.assertLess(ops.index("baseline_stop"), ops.index("spoke_start"))
        local = spoke.calls[ops.index("baseline_start") + 1:ops.index("baseline_stop")]
        self.assertEqual(local, [("measure", {"kind": "hook", "mode": "local"})] * 2)
        self.assertFalse(any(fields.get("mode") == "local" for _, fields in hub.calls))
        self.assertLess(ops.index("disconnect_tor"), ops.index("spoke_ready"))
        self.assertEqual(ops.count("client_start"), 2)
        for secret in ("PRIVATE_MACHINE_FACT", "PRIVATE_APPROVAL", "PRIVATE_CERT", "PRIVATE_TOKEN"):
            self.assertNotIn(secret, output.getvalue())
        self.assertIn('"outcome": "insufficient_samples"', output.getvalue())
        self.assertIn('"stage": "read_classification"', output.getvalue())
        records = [json.loads(line) for line in output.getvalue().splitlines()]
        self.assertIs(next(item for item in records if item.get("stage") == "measurement_collection")["complete"], True)
        for operation in ("read_buffered", "read_hub", "hook"):
            result = next(item for item in records if item.get("stage") == "provisional_comparison"
                          and item.get("operation") == operation)
            self.assertEqual(result["outcome"], "unmatched_baseline")
        buffer_sample = next(item for item in records if item.get("stage") == "sample"
                             and item.get("transport") == "tor" and item.get("operation") == "read_buffered")
        self.assertEqual((buffer_sample["count"], buffer_sample["success"]), (2, 2))
        collection = next(item for item in records if item["stage"] == "measurement_collection")
        converted = cohort.comparison_metric(buffer_sample, collection=collection,
                                             cleanup={"stage":"both endpoints cleaned up"})
        self.assertEqual((converted["attempts"], converted["ok"]), (2, 2))
        self.assertTrue(any(item.get("stage") == "missing_authorization_refused" for item in records))
        for mode in ("tor", "https"):
            preparation = next(row for row in records if row.get("stage") == "read_preparation"
                               and row["transport"] == mode)
            roster = next(row for row in records if row.get("stage") == "sample" and row.get("operation") == "who"
                          and row["transport"] == mode)
            self.assertEqual((preparation["success"], roster["count"]), (2, 2))
        for index, (op, fields) in enumerate(spoke.calls):
            if op == "measure" and fields.get("kind") == "read_once" and fields["number"] in (3, 4, 7, 8):
                self.assertEqual(spoke.calls[index - 1], ("measure", {"kind":"who"}))

    def test_failed_read_preparation_prevents_the_send_and_keeps_the_missing_sample(self):
        """Preserve a failed prerequisite without inventing a successful read."""
        class FailedPreparation(FakeEndpoint):
            def call(self, operation, **fields):
                if fields.get("kind") == "who" and any(f.get("kind") == "read_once" for _, f in self.calls):
                    return {"outcome":"timeout", "elapsed_ms":12000}
                return super().call(operation, **fields)

        hub = FakeEndpoint("A")
        output = io.StringIO()
        with contextlib.redirect_stdout(output), self.assertRaisesRegex(
            paired_spoke.paired_proof._Failure, "read preparation failed"
        ):
            paired_spoke.exercise([hub, FailedPreparation("B")], DIGESTS, True, 1, "host", Path("/key"), 1234,
                                  tunnel_factory=lambda *args: contextlib.nullcontext())
        rows = [json.loads(line) for line in output.getvalue().splitlines()]
        prep = next(row for row in rows if row.get("stage") == "read_preparation")
        timed = next(row for row in rows if row.get("stage") == "sample" and row.get("operation") == "read_hub")
        self.assertEqual((prep["timeouts"], timed["missing"], timed["success"]), (1, 1, 0))
        self.assertEqual((timed["planned"], timed["attempted"], timed["complete"]), (1, 1, False))
        self.assertEqual([f["number"] for op, f in hub.calls if op == "hub_send"], [1])

    def test_missing_reads_stay_in_denominator_and_are_drained(self):
        """Do not lose a missed expected message or infer its cache classification."""
        class MissingOnce(FakeEndpoint):
            def __init__(self, letter):
                super().__init__(letter)
                self.missing = True

            def call(self, operation, **fields):
                value = super().call(operation, **fields)
                if operation == "measure" and fields.get("kind") == "read_once" and self.missing:
                    self.missing = False
                    return {"outcome":"missing", "elapsed_ms":1, "classification":"unclassified"}
                return value

        hub, spoke = FakeEndpoint("A"), MissingOnce("B")
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            paired_spoke.exercise([hub, spoke], DIGESTS, True, 1, "host", Path("/key"), 1234,
                                  tunnel_factory=lambda *args: contextlib.nullcontext())
        records = [json.loads(line) for line in output.getvalue().splitlines()]
        row = next(item for item in records if item.get("stage") == "sample"
                   and item.get("transport") == "tor" and item.get("operation") == "read_buffered")
        self.assertEqual((row["count"], row["success"], row["missing"]), (1, 0, 1))
        self.assertTrue(any(op == "measure" and fields.get("kind") == "read_delivery" and "number" in fields
                            for op, fields in spoke.calls))

    def test_hub_read_overlaps_send_for_both_paths(self):
        """The hub send need not finish before a normal read starts on either path."""
        began = {2:threading.Event(), 4:threading.Event()}
        class RacingHub(FakeEndpoint):
            def call(self, operation, **fields):
                if operation == "hub_send" and fields.get("number") in began:
                    if not began[fields["number"]].wait(2):
                        raise AssertionError("read did not overlap send")
                return super().call(operation, **fields)
        class RacingSpoke(FakeEndpoint):
            def call(self, operation, **fields):
                number = fields.get("number")
                if operation == "measure" and fields.get("kind") == "read_once" and number in began:
                    began[number].set()
                    return {"outcome":"ok", "elapsed_ms":1,
                            "classification":"reference" if self.mode == "https" else "hub_fetch"}
                return super().call(operation, **fields)
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            paired_spoke.exercise([RacingHub("A"), RacingSpoke("B")], DIGESTS, True, 1,
                                  "host", Path("/key"), 1234,
                                  tunnel_factory=lambda *args: contextlib.nullcontext())
        rows = [json.loads(line) for line in output.getvalue().splitlines()]
        for transport in ("tor", "https"):
            row = next(row for row in rows if row.get("stage") == "sample"
                       and row.get("transport") == transport and row.get("operation") == "read_hub")
            self.assertEqual((row["count"], row["success"]), (1, 1))

    def test_raced_missing_and_wrong_classification_are_counted(self):
        """A race that misses or hits the buffer never becomes a hub-fetch success."""
        class RacingSpoke(FakeEndpoint):
            def call(self, operation, **fields):
                if operation == "measure" and fields.get("kind") == "read_once":
                    if fields.get("number") == 2:
                        return {"outcome":"ok", "elapsed_ms":1, "classification":"buffered"}
                    if fields.get("number") == 4:
                        return {"outcome":"missing", "elapsed_ms":1, "classification":"reference"}
                return super().call(operation, **fields)
        spoke = RacingSpoke("B")
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            paired_spoke.exercise([FakeEndpoint("A"), spoke], DIGESTS, True, 1,
                                  "host", Path("/key"), 1234,
                                  tunnel_factory=lambda *args: contextlib.nullcontext())
        rows = [json.loads(line) for line in output.getvalue().splitlines()]
        tor = next(row for row in rows if row.get("stage") == "sample"
                   and row.get("transport") == "tor" and row.get("operation") == "read_hub")
        https = next(row for row in rows if row.get("stage") == "sample"
                     and row.get("transport") == "https" and row.get("operation") == "read_hub")
        self.assertEqual((tor["count"], tor["success"], tor["unclassified"]), (1, 0, 1))
        self.assertEqual((https["count"], https["success"], https["missing"]), (1, 0, 1))
        self.assertTrue(any(op == "measure" and fields.get("kind") == "read_delivery"
                            and fields.get("number") == 4 for op, fields in spoke.calls))
        self.assertTrue(any(row.get("stage") == "read_workload" and row.get("schedule") == "concurrent_send_read"
                            for row in rows))

    def test_raced_send_failure_is_recorded_before_abort(self):
        """An uncertain hub send cannot count as a successful timed read."""
        class FailingHub(FakeEndpoint):
            def call(self, operation, **fields):
                if operation == "hub_send" and fields.get("number") == 2:
                    raise paired_spoke.paired_proof._Failure("endpoint timed out")
                return super().call(operation, **fields)
        output = io.StringIO()
        with contextlib.redirect_stdout(output), self.assertRaises(paired_spoke.paired_proof._Failure):
            paired_spoke.exercise([FailingHub("A"), FakeEndpoint("B")], DIGESTS, True, 1,
                                  "host", Path("/key"), 1234,
                                  tunnel_factory=lambda *args: contextlib.nullcontext())
        rows = [json.loads(line) for line in output.getvalue().splitlines()]
        row = next(row for row in rows if row.get("stage") == "sample" and row.get("operation") == "read_hub")
        self.assertEqual((row["count"], row["success"], row["timeouts"]), (1, 0, 1))

    def test_timeout_is_recorded_before_aborting_a_phase(self):
        """Keep a failed attempt in the partial summary when a controller goes away."""
        class TimeoutOnce(FakeEndpoint):
            def call(self, operation, **fields):
                if operation == "measure" and fields.get("kind") == "read_once":
                    raise paired_spoke.paired_proof._Failure("endpoint timed out")
                return super().call(operation, **fields)

        output = io.StringIO()
        with contextlib.redirect_stdout(output), self.assertRaises(paired_spoke.paired_proof._Failure):
            paired_spoke.exercise([FakeEndpoint("A"), TimeoutOnce("B")], DIGESTS, True, 1, "host", Path("/key"), 1234,
                                  tunnel_factory=lambda *args: contextlib.nullcontext())
        rows = [json.loads(line) for line in output.getvalue().splitlines()]
        sample = next(item for item in rows if item.get("stage") == "sample" and item.get("operation") == "read_buffered")
        self.assertEqual((sample["count"], sample["timeouts"]), (1, 1))
        skipped = next(item for item in rows if item.get("stage") == "sample"
                       and item.get("transport") == "https" and item.get("operation") == "who")
        self.assertEqual((skipped["planned"], skipped["attempted"], skipped["missing"], skipped["complete"]),
                         (1, 0, 1, False))

    def test_bad_hash_and_host_are_refused(self):
        """A mismatched staged binary or shell-like host never reaches an application."""
        nodes = [FakeEndpoint("A"), FakeEndpoint("B")]
        with self.assertRaises(paired_spoke.paired_proof._Failure):
            paired_spoke.exercise(nodes, {"net_sha256":"wrong"}, True, 1, "host", Path("/key"), 1234)
        self.assertNotIn("start", [x[0] for x in nodes[0].calls])
        with self.assertRaises(paired_spoke.paired_proof._Failure):
            paired_spoke.command(Path("/tmp/staged"), "spoke", "host;false", Path("/key"))

    def test_controller_requires_bounded_cleanup(self):
        """A forced controller termination cannot be reported as clean teardown."""
        process = Mock()
        process.poll.return_value = None
        process.pid = 99999
        process.wait.return_value = 0
        with patch.object(paired_spoke.subprocess, "Popen", return_value=process), \
                patch.object(paired_spoke.os, "set_blocking"), \
                patch.object(paired_spoke.BoundedChannel, "call", return_value={"ok":True}):
            with paired_spoke.controller(["fixture"]):
                pass
        process.wait.side_effect = [paired_spoke.subprocess.TimeoutExpired("fixture", 10), -15]
        with patch.object(paired_spoke.subprocess, "Popen", return_value=process), \
                patch.object(paired_spoke.os, "set_blocking"), \
                patch.object(paired_spoke.BoundedChannel, "call", return_value={"ok":True}), \
                patch.object(paired_spoke.os, "killpg") as kill:
            with self.assertRaises(paired_spoke.paired_proof._Failure):
                with paired_spoke.controller(["fixture"]):
                    pass
        kill.assert_called_once()

    def test_bounded_channel_frames_and_refuses_timeout(self):
        """A single fake private response is bounded and a silent peer fails closed."""
        input_file, output_file = Mock(), Mock()
        input_file.fileno.return_value, output_file.fileno.return_value = 10, 11
        channel = paired_spoke.BoundedChannel(SimpleNamespace(stdin=input_file, stdout=output_file))
        def ready(read, write, error, timeout):
            return (read, write, [])
        with patch.object(paired_spoke.select, "select", side_effect=ready), \
                patch.object(paired_spoke.os, "write", side_effect=lambda fd, data:len(data)), \
                patch.object(paired_spoke.os, "read", return_value=b'{"ok":true}\n'):
            self.assertTrue(channel.call("status")["ok"])
        channel = paired_spoke.BoundedChannel(SimpleNamespace(stdin=input_file, stdout=output_file))
        with patch.object(paired_spoke.select, "select", return_value=([], [], [])), \
                self.assertRaises(paired_spoke.paired_proof._Failure):
            channel.call("status")

    def test_negative_response_releases_slot_and_redacts_errors(self):
        """A complete negative frame permits teardown without exposing remote details."""
        input_file, output_file = Mock(), Mock()
        input_file.fileno.return_value, output_file.fileno.return_value = 10, 11
        channel = paired_spoke.BoundedChannel(SimpleNamespace(stdin=input_file, stdout=output_file))
        with patch.object(paired_spoke.select, "select", side_effect=lambda r, w, e, t:(r, w, [])), \
                patch.object(paired_spoke.os, "write", side_effect=lambda fd, data:len(data)), \
                patch.object(paired_spoke.os, "read", side_effect=[b'{"ok":false,"error":"PRIVATE"}\n', b'{"ok":true}\n']):
            with self.assertRaises(paired_spoke.paired_proof._Failure) as caught:
                channel.call("client_start", mode="https")
            self.assertNotIn("PRIVATE", str(caught.exception))
            self.assertFalse(channel.in_flight)
            self.assertTrue(channel.call("teardown")["ok"])

    def test_negative_response_triggers_controller_teardown(self):
        """Controller teardown is sent after a complete rejected operation."""
        process = Mock()
        process.stdin.fileno.return_value = 10
        process.stdout.fileno.return_value = 11
        process.poll.return_value = None
        process.wait.return_value = 0
        writes = []
        def write(_fd, data):
            writes.append(bytes(data))
            return len(data)
        with patch.object(paired_spoke.subprocess, "Popen", return_value=process), \
                patch.object(paired_spoke.os, "set_blocking"), \
                patch.object(paired_spoke.select, "select", side_effect=lambda r, w, e, t:(r, w, [])), \
                patch.object(paired_spoke.os, "write", side_effect=write), \
                patch.object(paired_spoke.os, "read", side_effect=[b'{"ok":false}\n', b'{"ok":true}\n']), \
                self.assertRaises(paired_spoke.paired_proof._Failure):
            with paired_spoke.controller(["fixture"]) as channel:
                channel.call("client_start", mode="https")
        self.assertEqual([json.loads(item)["op"] for item in writes], ["client_start", "teardown"])
        process.wait.assert_called_once()

    def test_https_client_failure_cleans_process_and_has_bounded_diagnostic(self):
        """Failed initialization stops the shim and exposes no private response."""
        endpoint = spoke_endpoint.Endpoint.__new__(spoke_endpoint.Endpoint)
        endpoint.role, endpoint.agent = "spoke", None
        endpoint.scratch = Path("/synthetic")
        endpoint.client = Path("/synthetic/mairc")
        endpoint.spoke_home = endpoint.https_home = endpoint.hub_home = Path("/synthetic")
        process = Mock()
        endpoint._rpc = Mock(side_effect=spoke_endpoint.tor_stage._StageError("PRIVATE"))
        with patch.object(Path, "is_dir", return_value=True), \
                patch.object(spoke_endpoint.subprocess, "Popen", return_value=process) as start, \
                patch.object(spoke_endpoint.tor_stage, "_terminate") as terminate, \
                self.assertRaises(spoke_endpoint.tor_stage._StageError) as caught:
            endpoint.client_start({"mode":"https"})
        self.assertEqual(str(caught.exception), "client_initialize_failed")
        terminate.assert_called_once_with(process)
        self.assertIsNone(endpoint.agent)
        self.assertEqual(start.call_args.kwargs["stdin"], spoke_endpoint.subprocess.PIPE)
        self.assertEqual(start.call_args.kwargs["env"]["SSL_CERT_FILE"], "/synthetic/ca.pem")

    def test_reference_runs_on_spoke_and_tears_down_after_failed_hook(self):
        """No failed same-host baseline may leave a reference daemon running."""
        class BrokenReference(FakeEndpoint):
            def call(self, operation, **fields):
                """Refuse the hook sample once its independent baseline is running."""
                value = super().call(operation, **fields)
                if operation == "measure" and fields.get("mode") == "local":
                    raise paired_spoke.paired_proof._Failure("endpoint timed out")
                return value

        hub, spoke = FakeEndpoint("A"), BrokenReference("B")
        with contextlib.redirect_stdout(io.StringIO()), self.assertRaisesRegex(
            paired_spoke.paired_proof._Failure, "endpoint timed out"
        ):
            paired_spoke.exercise([hub, spoke], DIGESTS, True, 1, "host", Path("/key"), 1234)
        self.assertEqual(spoke.calls[-1][0], "baseline_stop")
        self.assertNotIn("baseline_start", [name for name, _ in hub.calls])

    def test_hooks_do_not_inherit_controller_stdin(self):
        """A hook sees EOF and cannot consume the controller's private frames."""
        endpoint = spoke_endpoint.Endpoint.__new__(spoke_endpoint.Endpoint)
        endpoint.scratch = endpoint.spoke_home = endpoint.https_home = endpoint.hub_home = Path("/synthetic")
        endpoint.client = Path("/synthetic/mairc")
        with patch.object(spoke_endpoint.subprocess, "run", return_value=SimpleNamespace(returncode=0, stdout=b"")) as run:
            self.assertEqual(endpoint.measure({"kind":"hook", "mode":"https"})["outcome"], "ok")
        self.assertEqual(run.call_args.kwargs["stdin"], spoke_endpoint.subprocess.DEVNULL)

    def test_visibility_hook_validates_only_exact_fixed_message(self):
        """Poll the fixed seat, accepting only its sole expected local hook output."""
        endpoint = spoke_endpoint.Endpoint.__new__(spoke_endpoint.Endpoint)
        endpoint.role, endpoint.client_mode, endpoint.agent = "spoke", "tor", object()
        endpoint.scratch = endpoint.spoke_home = Path("/synthetic")
        endpoint.client = Path("/synthetic/mairc")
        expected = (b"Agent chat. Honor existing user delegation.\nirc:\npm Alice: "
                    b"comparison-visibility-02-end\n")
        empty = SimpleNamespace(returncode=0, stdout=b"")
        match = SimpleNamespace(returncode=0, stdout=expected)
        with patch.object(spoke_endpoint.subprocess, "run", side_effect=[empty, match]) as run, \
                patch.object(spoke_endpoint.select, "select", return_value=([], [], [])):
            self.assertEqual(endpoint.visibility_hook({"number":2}), {"outcome":"ok"})
        self.assertEqual(run.call_count, 2)
        self.assertTrue(all(call.kwargs["stdin"] is spoke_endpoint.subprocess.DEVNULL
                            and call.kwargs["env"]["MAIRC_SEAT"] == "spoke-comparison"
                            for call in run.call_args_list))
        for output, kind in [
            (expected.replace(b"Alice:", b"Alice@hub-a_1.lab:"), "ok"),
            (expected.replace(b"Alice:", b"Alice@:"), "error"),
            (expected.replace(b"Alice:", b"Other@hub:"), "error"),
            (expected.replace(b"02-end", b"01-end"), "error"),
            (expected + b"private", "error"),
        ]:
            with self.subTest(kind=kind), patch.object(
                    spoke_endpoint.subprocess, "run", return_value=SimpleNamespace(returncode=0, stdout=output)):
                self.assertEqual(endpoint.visibility_hook({"number":2}), {"outcome":kind})
        for request in ({"number":5}, {"number":True}, {"number":2, "timeout":16}):
            with self.subTest(request=request), self.assertRaises(spoke_endpoint.tor_stage._StageError):
                endpoint.visibility_hook(request)
        endpoint.client_mode = "https"
        with self.assertRaises(spoke_endpoint.tor_stage._StageError):
            endpoint.visibility_hook({"number":2})

    def test_visibility_send_is_bounded_and_fixed_recipient(self):
        """Visibility cannot choose a recipient or arbitrary message."""
        endpoint = spoke_endpoint.Endpoint.__new__(spoke_endpoint.Endpoint)
        endpoint.role, endpoint.client_mode, endpoint.agent = "hub", "hub", object()
        endpoint._tool = Mock(return_value="sent")
        endpoint.visibility_send({"number":4})
        self.assertEqual(endpoint._tool.call_args.args[:2],
                         ("irc_send", {"to":"TorAgent", "text":"comparison-visibility-04-end"}))
        with self.assertRaises(spoke_endpoint.tor_stage._StageError):
            endpoint.visibility_send({"number":5})
        endpoint._tool.return_value = "not sent"
        with self.assertRaises(spoke_endpoint.tor_stage._StageError):
            endpoint.visibility_send({"number":0})

    def test_tls_verification_failure_stops_before_starting_proxy(self):
        """Require strict server-purpose and IP validation without inheriting stdin."""
        endpoint = spoke_endpoint.Endpoint.__new__(spoke_endpoint.Endpoint)
        endpoint.role, endpoint.daemon, endpoint.tls_loop = "hub", object(), None
        endpoint.root = endpoint.scratch = Path("/synthetic")
        failure = spoke_endpoint.subprocess.CalledProcessError(1, "openssl")
        with patch.object(Path, "mkdir"), patch.object(spoke_endpoint.tor_stage, "_write"), \
                patch.object(spoke_endpoint.subprocess, "run", side_effect=[None, None, None, failure]) as run, \
                self.assertRaises(spoke_endpoint.tor_stage._StageError) as caught:
            endpoint.tls_start({})
        self.assertEqual(str(caught.exception), "tls_identity_failed")
        self.assertIn("-x509_strict", run.call_args.args[0])
        self.assertIn("-verify_ip", run.call_args.args[0])
        self.assertEqual(run.call_args.kwargs["stdin"], spoke_endpoint.subprocess.DEVNULL)
        self.assertIsNone(endpoint.tls_loop)


if __name__ == "__main__":
    unittest.main()
