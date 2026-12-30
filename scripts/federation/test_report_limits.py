"""Synthetic-only tests for the sanitized capacity comparison."""

import copy
import json
import unittest

from scripts.federation import report_limits as report


class CapacityReport(unittest.TestCase):
    """Exercise nearest rank, censoring, completion and redaction."""

    def test_nearest_rank_and_outcomes(self):
        """Percentiles use successful values, while all outcomes remain visible."""
        value = report.summarize_samples([["ok", 30], ["ok", 10], ["ok", 20],
                                          ["refusal", 5], ["timeout", 7], ["missing", None]])
        self.assertEqual((value["p50_ms"], value["p95_ms"], value["p99_ms"]), (20, 30, 30))
        self.assertEqual((value["attempts"], value["ok"], value["refusal"],
                          value["timeout"], value["missing"], value["failed"]), (6, 3, 1, 1, 1, 0))
        self.assertIsNone(report.summarize_samples([["failed", 3]])["p99_ms"])
        for bad in ([["ok", float("nan")]], [["ok", -1]], [["unknown", 1]], [["missing", 1]]):
            with self.assertRaises(ValueError):
                report.summarize_samples(bad)

    @staticmethod
    def sample():
        """Construct an intentionally incomplete report with synthetic values."""
        return {
            "model": False, "network": "loopback SOCKS stand-in; real Noise",
            "binary_sha256": {"mairc": "a" * 64, "maircd": "b" * 64, "net": "c" * 64},
            "workload": {"agents": 100, "samples": 1, "seed": 42, "faults": False,
                         "spokes": 0, "readers": 1, "seconds": 60, "load_per_cpu": 1.5,
                         "memory_mib": 512},
            "raw": {"local_hook": [["ok", 10]], "private host": [["ok", 9]]},
            "phases": {}, "rss_kib": {}, "complete": False, "cleanup_ok": True,
            "stop": "elapsed", "failure": None, "secret": "private payload",
        }

    def test_partial_runs_stay_partial_and_do_not_leak_fields(self):
        """Fixed labels retain incomplete state without emitting arbitrary strings."""
        output = report.compare([self.sample()], "1" * 40)
        run = output["runs"][0]
        self.assertFalse(run["complete"])
        self.assertEqual(run["stop"], "elapsed")
        self.assertIn("required phase missing", run["limitations"])
        self.assertNotIn("private", json.dumps(output))
        self.assertIsNone(output["deployment_targets"])
        self.assertIsNone(output["database_file_bytes"])

    def test_rejects_mixed_builds_or_false_reported_percentiles(self):
        """Input hash disagreement and stale summaries cannot produce a comparison."""
        a = self.sample()
        b = copy.deepcopy(a)
        b["workload"]["agents"] = 1000
        b["binary_sha256"]["net"] = "d" * 64
        with self.assertRaises(ValueError):
            report.compare([a, b], "1" * 40)
        a["metrics"] = {"local_hook": {"p99_ms": 1}}
        with self.assertRaises(ValueError):
            report.summarize(a)
        with self.assertRaises(ValueError):
            report.compare([self.sample()], "abc")


if __name__ == "__main__":
    unittest.main()
