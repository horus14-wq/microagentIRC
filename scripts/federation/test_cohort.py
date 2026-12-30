"""Test per-cohort eligibility with synthetic summaries only."""

from copy import deepcopy
import unittest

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

    def test_comparison_adapter_preserves_error_counts(self):
        """Map paired-spoke summaries without labeling unobserved reads."""
        sample = {"count":10, "success":8, "timeouts":1, "errors":1, "p50_ms":1, "p95_ms":2, "p99_ms":3}
        converted = cohort.comparison_metric(sample)
        self.assertEqual((converted["attempts"], converted["ok"], converted["timeout"], converted["failed"]), (10, 8, 1, 1))
        sample.update(count=12, missing=1, unclassified=1)
        self.assertEqual(cohort.comparison_metric(sample)["missing"], 2)
        sample["count"] = 9
        with self.assertRaises(ValueError):
            cohort.comparison_metric(sample)


if __name__ == "__main__":
    unittest.main()
