"""Test per-cohort eligibility with synthetic summaries only."""

from copy import deepcopy
import contextlib
import io
import json
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cohort

SHA = "a" * 40
NOW = 10_000


def metric(p95=20, p99=30, errors=0):
    """Build a synthetic 1,000-attempt measurement including failures."""
    return {"attempts":1000+errors, "ok":1000, "timeout":errors, "refusal":0, "missing":0, "failed":0,
            "p50_ms":10, "p95_ms":p95, "p99_ms":p99}


def paired_events():
    """Build the two completion events separately from the measured sample."""
    return {"collection":{"stage":"measurement_collection", "complete":True,
                          "planned_per_operation":10, "planned_reconnects":1},
            "cleanup":{"stage":"both endpoints cleaned up"}}


def paired_sample():
    """Build a full measured sample, including the workload budget."""
    return {"stage":"sample", "transport":"tor", "operation":"who",
            "complete":True, "planned":10, "attempted":10, "count":10,
            "success":8, "timeouts":1, "errors":1, "missing":0, "unclassified":0,
            "p50_ms":1, "p95_ms":2, "p99_ms":3}


def document():
    """Build one fully evidenced synthetic group under explicit limits."""
    conditions = {"platform":"linux", "runner":"runner1", "hub":"hub1", "spoke":"spoke1",
                  "network":"network1", "payload":"small", "load":"low"}
    old = {key:metric() for key in cohort.MATCHED}
    old["hook_local"] = metric()
    tor = {key:metric() for key in (*cohort.MATCHED, *cohort.HOOKS, *cohort.RECOVERY)}
    group = {"group":"group1", "source":"source1", "candidate_sha":SHA, "supported":True,
             "candidate_binary_sha256":{"mairc":"a" * 64, "maircd":"b" * 64, "mairc-net":"c" * 64},
             **{key:conditions[key] for key in ("platform", "runner", "hub", "spoke", "network")},
             "captured_ms":9000, "valid_until_ms":11000,
             "rehearsal":{"candidate_sha":SHA, "source":"rehearsal1", "captured_ms":9000,
                          "migration":True, "rollback":True, "receipt_recovery":True},
             "old":{"conditions":conditions.copy(), "metrics":old, "source":"old1", "captured_ms":9000},
             "tor":{"conditions":conditions.copy(), "metrics":tor, "source":"tor1", "captured_ms":9000,
                    "config_sha256":"d" * 64,
                    "binary_sha256":{"mairc":"a" * 64, "maircd":"b" * 64, "mairc-net":"c" * 64}}}
    return {"candidate_sha":SHA, "supported_platforms":["linux"], "groups":[group],
            "policy":{"source":"policy1", "minimum_samples":1000, "max_age_ms":5000,
                      **cohort.ORIGINAL, "hook_p95_delta_ms":40, "hook_p99_delta_ms":50,
                      "reconnect_p95_ms":100, "recovery_p95_ms":100}}


class Assessment(unittest.TestCase):
    """Validate boundaries, independent groups and retained old paths."""

    def decision(self, data):
        """Return the first synthetic group decision."""
        return cohort.evaluate(data, NOW, SHA)["decisions"][0]

    def test_exact_budget_boundary_passes_without_approval(self):
        """Inclusive latency and error limits still require separate approval."""
        data = document()
        data["groups"][0]["tor"]["metrics"]["send"] = metric(270, 780, 1)
        result = cohort.evaluate(data, NOW, SHA)
        self.assertTrue(result["decisions"][0]["eligible"])
        self.assertEqual(result["decisions"][0]["old_path"], "retain_until_operator_approval")
        self.assertFalse(result["operator_approval"])

    def test_empty_read_has_its_own_matched_budget(self):
        """A fast buffered delivery cannot conceal a missing or slow empty read."""
        for path in ("old", "tor"):
            with self.subTest(missing=path):
                data = document()
                del data["groups"][0][path]["metrics"]["read"]
                decision = self.decision(data)
                self.assertEqual(decision["reasons"], ["read_missing"])
                self.assertEqual(decision["old_path"], "retain")
        for row, reason in [
            (metric(270, 780, 1), None),
            (metric(270.001, 780), "read_latency"),
            (metric(270, 780.001), "read_latency"),
            (metric(270, 780, 2), "read_errors"),
        ]:
            with self.subTest(measurement=row):
                data = document()
                data["groups"][0]["tor"]["metrics"]["read"] = row
                decision = self.decision(data)
                self.assertEqual(decision["eligible"], reason is None)
                self.assertEqual(decision["reasons"], [] if reason is None else [reason])

    def test_missing_stale_unsupported_and_rehearsal_refused(self):
        """Every missing prerequisite produces an ineligible result."""
        cases = []
        data = document(); del data["groups"][0]["tor"]["metrics"]["read_buffered"]; cases.append((data, "read_buffered_missing"))
        data = document(); data["groups"][0]["candidate_sha"] = "b" * 40; cases.append((data, "candidate_mismatch"))
        data = document(); data["groups"][0]["captured_ms"] = 1; cases.append((data, "evidence_stale"))
        data = document(); data["groups"][0]["platform"] = "other"; cases.append((data, "unsupported_platform"))
        data = document(); data["groups"][0]["rehearsal"]["receipt_recovery"] = False; cases.append((data, "rehearsal_missing_or_failed"))
        data = document(); data["groups"][0]["tor"]["conditions"]["load"] = "high"; cases.append((data, "conditions_mismatch"))
        data = document(); data["groups"][0]["tor"]["binary_sha256"]["mairc"] = "d" * 64; cases.append((data, "candidate_binaries_missing_or_mismatched"))
        data = document(); data["groups"][0]["old"]["captured_ms"] = 1; cases.append((data, "old_source_missing_or_stale"))
        for data, reason in cases:
            with self.subTest(reason=reason):
                result = self.decision(data)
                self.assertFalse(result["eligible"])
                self.assertEqual(result["old_path"], "retain")
                self.assertIn(reason, result["reasons"])

    def test_tor_measurements_require_a_configuration_digest_per_group(self):
        """Retain groups missing the measured configuration or recording an invalid hash."""
        for value in (None, True, {}, "", "a" * 63, "A" * 64, "z" * 64, "a" * 65):
            with self.subTest(value=value):
                data = document()
                group = deepcopy(data["groups"][0])
                group["group"] = "group2"
                data["groups"].append(group)
                if value is None:
                    del group["tor"]["config_sha256"]
                else:
                    group["tor"]["config_sha256"] = value
                first, second = cohort.evaluate(data, NOW, SHA)["decisions"]
                self.assertTrue(first["eligible"])
                self.assertFalse(second["eligible"])
                self.assertEqual(second["old_path"], "retain")

    def test_limits_and_documented_revisions(self):
        """Reject slow tails, excess error rates and unrecorded threshold changes."""
        data = document()
        data["groups"][0]["tor"]["metrics"]["send"] = metric(271, 781, 2)
        result = self.decision(data)
        self.assertIn("send_latency", result["reasons"])
        self.assertIn("send_errors", result["reasons"])
        data = document(); data["policy"]["warm_p95_delta_ms"] = 999
        self.assertIn("budget_missing_or_unrecorded", self.decision(data)["reasons"])
        data["policy"]["revision"] = {"source":"review1", "reason":"measured staged cohort"}
        self.assertTrue(self.decision(data)["eligible"])

    def test_failure_is_local_and_duplicates_refused(self):
        """A failing group does not disqualify a distinct eligible group."""
        data = document()
        other = deepcopy(data["groups"][0]); other["group"] = "group2"; other["supported"] = False
        data["groups"].append(other)
        decisions = cohort.evaluate(data, NOW, SHA)["decisions"]
        self.assertTrue(decisions[0]["eligible"])
        self.assertFalse(decisions[1]["eligible"])
        other["group"] = "group1"
        self.assertTrue(all(not row["eligible"] for row in cohort.evaluate(data, NOW, SHA)["decisions"]))

    def test_malformed_identifiers_cannot_hide_or_duplicate_a_valid_group(self):
        """Keep unnamed refusals distinct from the legal group named invalid."""
        data = document()
        data["groups"][0]["group"] = "invalid"
        data["groups"].extend([None, {}, {"group":[]}, {"group":"private/path"}])
        first, *others = cohort.evaluate(data, NOW, SHA)["decisions"]
        self.assertTrue(first["eligible"])
        self.assertEqual(first["group"], "invalid")
        for row in others:
            self.assertEqual(row["group"], "")
            self.assertEqual(row["old_path"], "retain")
            self.assertEqual(row["reasons"], ["invalid_group"])
        # Even a structurally broken row with the same valid identifier is ambiguous.
        data["groups"].append({"group":"invalid"})
        decisions = cohort.evaluate(data, NOW, SHA)["decisions"]
        for row in (decisions[0], decisions[-1]):
            self.assertFalse(row["eligible"])
            self.assertIn("duplicate_group", row["reasons"])

    def test_comparison_adapter_preserves_error_counts(self):
        """Map paired-spoke summaries without labeling unobserved reads."""
        sample = paired_sample()
        converted = cohort.comparison_metric(sample, **paired_events())
        self.assertEqual((converted["attempts"], converted["ok"], converted["timeout"], converted["failed"]), (10, 8, 1, 1))
        sample.update(success=6, missing=2)
        self.assertEqual(cohort.comparison_metric(sample, **paired_events())["missing"], 2)
        sample["count"] = 9
        with self.assertRaises(ValueError):
            cohort.comparison_metric(sample, **paired_events())

    def test_comparison_requires_collection_and_cleanup(self):
        """Reject truncated runs even if one operation produced enough successes."""
        row = paired_sample()
        events = paired_events()
        for change in ({}, {"collection":None}, {"cleanup":None},
                       {"cleanup":{"stage":"cleanup unconfirmed"}},
                       {"collection":events["collection"] | {"complete":False}},
                       {"collection":events["collection"] | {"planned_per_operation":11}}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                cohort.comparison_metric(row, **(events | change if change else {}))
        for change in ({"complete":False}, {"complete":1}, {"attempted":9}, {"planned":11},
                       {"stage":"controller_overhead"}, {"failed":True}, {"operation":"unknown"},
                       {"transport":"https", "operation":"read_hub"},
                       {"transport":"https", "operation":"read_buffered"},
                       {"operation":"reconnect_to_first_delivery"}, {"success":7, "unclassified":1}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                cohort.comparison_metric(row | change, **events)
        reconnect = row | {"operation":"reconnect_to_first_delivery", "success":1, "count":1,
                           "planned":1, "attempted":1, "errors":0, "timeouts":0}
        self.assertEqual(cohort.comparison_metric(reconnect, **events)["ok"], 1)

    def test_unknown_or_failed_evidence_is_not_ignored(self):
        """Contradictory status and undocumented fields cannot admit a cohort."""
        for scope, key, value in (("group", "complete", False), ("group", "result", "failed"),
                                  ("old", "complete", False), ("tor", "result", "failed"),
                                  ("metric", "cleanup_ok", False), ("rehearsal", "result", "failed"),
                                  ("conditions", "incomplete", True)):
            with self.subTest(scope=scope):
                data = document()
                group = data["groups"][0]
                target = {"group":group, "old":group["old"], "tor":group["tor"],
                          "metric":group["tor"]["metrics"]["send"], "rehearsal":group["rehearsal"],
                          "conditions":group["tor"]["conditions"]}[scope]
                target[key] = value
                result = self.decision(data)
                self.assertFalse(result["eligible"])
                self.assertEqual(result["old_path"], "retain")

    def test_missing_categories_are_unknown_not_zero(self):
        """Reject missing failure counters from paired-spoke output."""
        sample = paired_sample()
        for key in ("missing", "unclassified", "planned", "attempted", "complete"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                cohort.comparison_metric({k:v for k, v in sample.items() if k != key}, **paired_events())
        for missing, unclassified in ((-1, 1), (True, 0), (0, False)):
            with self.subTest(missing=missing, unclassified=unclassified), self.assertRaises(ValueError):
                cohort.comparison_metric({**sample, "missing":missing, "unclassified":unclassified}, **paired_events())

    def test_empty_revision_and_invalid_times_are_refused(self):
        """Budget revisions require a substantive reason and timestamps must be positive."""
        data = document()
        data["policy"]["warm_p95_delta_ms"] = 251
        data["policy"]["revision"] = {"source":"review", "reason":"   "}
        self.assertFalse(self.decision(data)["eligible"])
        for path in ("group", "old", "tor", "rehearsal"):
            data = document()
            group = data["groups"][0]
            (group if path == "group" else group[path])["captured_ms"] = 0
            self.assertFalse(self.decision(data)["eligible"])

    def test_duplicate_json_field_fails_cli(self):
        """Do not let a later duplicate field erase a contrary recorded result."""
        raw = json.dumps(document()).replace('"supported": true', '"supported": false, "supported": true')
        with TemporaryDirectory() as directory:
            source = Path(directory) / "evidence.json"
            source.write_text(raw)
            with contextlib.redirect_stdout(io.StringIO()) as output, patch.object(sys, "argv", ["cohort", str(source), "--candidate-sha", SHA]):
                self.assertEqual(cohort.main(), 1)
            self.assertEqual(json.loads(output.getvalue()), {"error":"invalid assessment document"})


if __name__ == "__main__":
    unittest.main()
