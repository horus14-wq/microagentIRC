"""Conservation and reproducibility checks for the offline sizing model."""

import io
import json
import subprocess
import sys
import unittest
from dataclasses import asdict, replace
from pathlib import Path

from scripts.federation import sizing

_ROOT = Path(__file__).resolve().parents[2]
_FIXTURES = _ROOT / "docs/federation/calibration"


class Sizing(unittest.TestCase):
    """Pin the illustrative scale examples and stress-model invariants."""

    def test_examples(self):
        """Seed 42 starts a fresh stream of randrange draws for each window."""
        model = sizing.examples()
        self.assertTrue(model["model"])
        self.assertEqual(model["outage"]["attempts"], 600)
        self.assertEqual(model["outage"]["refused"], 88)
        fleet = model["fleet"]
        self.assertEqual((fleet["hubs"], fleet["machines"]), (10000, 100000))
        self.assertAlmostEqual(fleet["sends_per_s"], 10000 / 3)
        self.assertAlmostEqual(fleet["cross_origins_per_s"], 1000 / 3)
        self.assertEqual(fleet["local_checks_per_s"], 100000)
        self.assertEqual((fleet["sparse_pairs"], fleet["mesh_pairs"]), (50000, 49995000))
        self.assertEqual(model["hotspot"]["deliveries_per_s"], 1000)
        self.assertEqual([r["peak_tor_per_s"] for r in model["reconnect"]], [100000, 1754, 374])

    def test_uneven_memberships(self):
        """One extra grant per machine doubles reconnect demand only."""
        balanced = sizing.reconnect(1, machines=1000, hubs=100)
        skew = sizing.reconnect(1, machines=1000, hubs=100, memberships=2, skew=5)
        self.assertEqual(skew["attempts"], 2 * balanced["attempts"])
        self.assertGreater(skew["peak_hub_per_s"], 2 * balanced["peak_hub_per_s"])

    def test_axes_and_conservation(self):
        """Cross only lifetime with slots and account for every distinct send."""
        base = sizing.Workload(duration=90, outage=70)
        grid = set()
        for axis, w in sizing.sweep(base):
            if axis == "slots_ttl":
                grid.add((w.slots, w.ttl))
            else:
                changed = {k for k, v in asdict(w).items() if v != getattr(base, k)}
                self.assertEqual(changed, {axis})
            result = sizing.simulate(w)
            self.assertTrue(result["model"])
            for peer in result["peers"]:
                self.assertEqual(sum(peer["states"].values()), peer["offered"])
                self.assertEqual(peer["states"]["queued"], 0)
                d = peer["distributions"]
                self.assertLessEqual(d["depth"]["p100"], w.slots)
                self.assertLessEqual(d["hook_bytes"]["p100"], w.hook_bytes)
                self.assertLessEqual(d["attempts_per_s"]["p100"], w.drain)
                self.assertLess(d["latency_s"]["p100"] or 0, w.ttl)
        self.assertEqual(grid, {(q, t) for q in (128, 512, 1024) for t in (300, 900)})

    def test_refusals_and_quiet_peer(self):
        """Isolate byte, owner and slot caps during a stalled origin burst."""
        w = sizing.Workload(rate=5, duration=120, stop=120, outage=120, loss_pct=0)
        for shape, reason, queued in [
            (w, "slots", 512),
            (replace(w, byte_cap=4096), "bytes", 8),
            (replace(w, agent_cap=1), "agent", 8),
        ]:
            busy, _, quiet = sizing.simulate(shape)["peers"]
            self.assertEqual(busy["states"]["queued"], queued)
            self.assertEqual(busy["counts"]["refused_" + reason], 600 - queued)
            self.assertGreater(quiet["states"]["acknowledged"], 0)
            self.assertEqual(quiet["states"]["refused"], 0)

    def test_lost_ack_dedup_and_fixed_expiry(self):
        """All ACKs can be lost without a replay increasing delivery or lifetime."""
        w = sizing.Workload(duration=10, outage=0, rate=1, ttl=40, loss_pct=100)
        result = sizing.simulate(w)
        self.assertEqual(result, sizing.simulate(w))
        busy = result["peers"][0]
        self.assertEqual(busy["counts"]["deliveries"], 10)
        self.assertGreater(busy["counts"]["replays"], 0)
        self.assertEqual(busy["states"]["unconfirmed"], 10)
        late = sizing.simulate(replace(w, deadline=1, cold=2))["peers"][0]
        self.assertEqual(late["states"]["expired"], 10)
        self.assertEqual(late["distributions"]["latency_s"]["n"], 0)

    def test_local_checks_do_not_change_remote_demand(self):
        """Changing hook capacity cannot create transport retries or sends."""
        w = sizing.Workload(outage=0, duration=30)
        a = sizing.simulate(w)
        b = sizing.simulate(replace(w, hook_interval=1, hook_bytes=5))
        self.assertEqual(a["tor_attempts_per_s"], b["tor_attempts_per_s"])
        self.assertEqual(a["peers"][0]["states"], b["peers"][0]["states"])
        self.assertEqual(b["peers"][0]["distributions"]["hook_bytes"]["p100"], 0)
        self.assertGreater(b["peers"][0]["local_checks"], a["peers"][0]["local_checks"])


class Calibration(unittest.TestCase):
    """Keep sanitized timing inputs separate and compare against a fixed synthetic baseline."""

    def test_linux_calibrations_preserve_measured_counts_and_units(self):
        """Keep the failed exchange visible and use only complete trials as proxies."""
        report = json.loads((_FIXTURES.parent / "results" / "linux-network-1f96b6a.json").read_bytes())
        self.assertTrue(report["diagnostic_only"])
        self.assertEqual(report["paired_combined"]["events"][-1]["stage"], "B app_measure deadline_expired")
        spoke = report["spoke"]["events"]
        measured = json.loads((_FIXTURES / "spoke-2800-30.json").read_bytes())
        ready, = (e for e in spoke if e["stage"] == "tor_initial_connection")
        self.assertEqual(measured["initial_ready"]["p95_ms"], ready["elapsed_ms"])
        for key, op in (("empty_read", "read"), ("reconnect_delivery", "reconnect_to_first_delivery")):
            row, = (e for e in spoke if e["stage"] == "sample" and e["operation"] == op and e["transport"] == "tor")
            self.assertEqual(row["count"], row["success"])
            self.assertEqual((measured[key]["ok"], measured[key]["p95_ms"]), (row["success"], row["p95_ms"]))
        for direction in ("forward", "reverse"):
            paired = report["paired_split"]["events"]
            row, = (e for e in paired if e["stage"] == "measurement summary" and e["direction"] == direction)
            self.assertTrue(row["complete"])
            self.assertEqual(row["completed"], row["attempts"])
            values = json.loads((_FIXTURES / f"paired-split-{direction}.json").read_bytes())
            self.assertEqual(values["first_acceptance"]["p95_ms"], row["cold"]["accepted_us"] / 1000)
            later = values["subsequent_acceptance"]
            self.assertEqual(later["ok"], row["completed"] - 1)
            self.assertEqual(later["p95_ms"], row["warm_percentiles_us"]["accepted_us"]["p95"] / 1000)

    def test_profile_sensitivity(self):
        """Pin input conversion, measured coverage and first busy peer simulation outcomes."""
        base = sizing.Workload()
        baseline = sizing.simulate(base)
        for name, cold, warm, recovery, acknowledged in (
            ("paired-forward", 13, 4, None, 0),
            ("paired-reverse", 12, 6, None, 0),
            ("spoke-1100", 109, 2, 77, 396),
            ("spoke-2200", 8, 2, 43, 490),
            ("loopback-100", 1, 1, 2, 599),
            ("durable-10000", 1, 1, 2, 599),
            ("spoke-2800-6", 7, 2, 12, 584),
            ("spoke-2800-30", 5, 2, 46, 481),
            ("paired-split-forward", 12, 4, None, 0),
            ("paired-split-reverse", 7, 4, None, 587),
        ):
            with self.subTest(name=name):
                data = (_FIXTURES / f"{name}.json").read_bytes()
                rows = list(sizing.calibrate(base, io.BytesIO(data)))
                expected = ["baseline", "cold", "warm"]
                if recovery is not None:
                    expected.append("reconnect")
                self.assertEqual([r["axis"] for r in rows], expected + ["combined"])
                self.assertEqual({k: rows[0][k] for k in baseline}, baseline)
                for row in rows:
                    self.assertTrue(row["model"] and row["simulation"])
                    self.assertEqual(row["timing_proxies"], json.loads(data))
                    self.assertEqual(row["reconnect_observed"], recovery is not None)
                    axis = row["axis"]
                    inputs = asdict(base)
                    if axis in ("cold", "combined"):
                        inputs["cold"] = cold
                    if axis in ("warm", "combined"):
                        inputs["warm"] = warm
                    if recovery is not None and axis in ("reconnect", "combined"):
                        inputs["reconnect_first_s"] = recovery
                    self.assertEqual(row["inputs"], inputs)
                    for peer in row["peers"]:
                        self.assertEqual(peer["offered"], sum(peer["states"].values()))
                self.assertEqual(rows[-1]["peers"][0]["states"]["acknowledged"], acknowledged)

    def test_recovery_does_not_shift_expiry_or_charge_unaffected_peers(self):
        """A retry at second four can first arrive at second six, exactly once."""
        base = sizing.Workload(duration=1, rate=1, correlated=1, outage=1,
                               ttl=12, deadline=3, cold=3, loss_pct=0)
        baseline = sizing.simulate(base)
        result = sizing.simulate(base, reconnect_first_s=5)
        self.assertEqual(result["peers"][1:], baseline["peers"][1:])
        peer = result["peers"][0]
        self.assertEqual(peer["distributions"]["latency_s"]["p100"], 6)
        self.assertEqual(peer["counts"]["deliveries"], 1)
        late = sizing.simulate(replace(base, ttl=6), reconnect_first_s=5)["peers"][0]
        self.assertEqual(late["states"]["expired"], 1)
        self.assertEqual(late["distributions"]["latency_s"]["n"], 0)
        for value in (0, 3601, True, 1.5):
            with self.assertRaises(ValueError):
                sizing.simulate(base, reconnect_first_s=value)

    def test_incomplete_and_invalid_timings_rejected_before_output(self):
        """Require all selected operations, successful counts and bounded numeric timing only."""
        data = (_FIXTURES / "spoke-2200.json").read_bytes()

        def reject(raw):
            with self.assertRaises(ValueError):
                next(sizing.calibrate(sizing.Workload(), io.BytesIO(raw)))

        for bad in (b"[]", b"{}", b"null", b"{", b"\xff", b" " * 4096 + data,
                    data.replace(b'"ok": 1', b'"ok": 1, "ok": 1')):
            reject(bad)
        for field in json.loads(data):
            doc = json.loads(data)
            del doc[field]
            reject(json.dumps(doc).encode())
        for bad in (False, [], "tor_paired", "unknown"):
            reject(json.dumps(dict(json.loads(data), profile=bad)).encode())
        for field in json.loads(data)["empty_read"]:
            doc = json.loads(data)
            del doc["empty_read"][field]
            reject(json.dumps(doc).encode())
        for key, values in {
            "planned": (6, 5.0), "ok": (4, -1), "attempts": (0, True),
            "failed": (1, False), "timeout": (1,), "refusal": (1,),
            "missing": (1,), "unclassified": (1,), "private": ("unwanted",),
            "p95_ms": (0, False, None, -1, 3_600_001, "1", float("nan"), float("inf")),
        }.items():
            for bad in values:
                doc = json.loads(data)
                doc["empty_read"][key] = bad
                reject(json.dumps(doc).encode())
        for n in (0, 1_000_001):
            doc = json.loads(data)
            doc["empty_read"].update(planned=n, attempts=n, ok=n)
            reject(json.dumps(doc).encode())

    def test_cli_is_deterministic_and_hides_rejected_input(self):
        """The CLI consumes one summary, emitting no partial records on invalid input."""
        def run(data):
            return subprocess.run(
                [sys.executable, "-B", "-m", "scripts.federation.sizing", "calibrate",
                 "--duration", "3", "--ttl", "10", "--outage", "1", "--seed", "17"],
                input=data, capture_output=True, cwd=_ROOT, timeout=10, check=False,
            )

        data = (_FIXTURES / "paired-forward.json").read_bytes()
        valid = run(data)
        self.assertEqual(valid.returncode, 0, valid.stderr)
        self.assertEqual(valid.stdout, run(data).stdout)
        rows = [json.loads(line) for line in valid.stdout.splitlines()]
        self.assertEqual(len(rows), 4)
        self.assertTrue(all(row["inputs"]["seed"] == 17 for row in rows))
        invalid = run(data.replace(b'{', b'{"unexpected":"private-marker",', 1))
        self.assertNotEqual(invalid.returncode, 0)
        self.assertEqual(invalid.stdout, b"")
        self.assertNotIn(b"private-marker", invalid.stderr)
        self.assertNotIn(b"Traceback", invalid.stderr)


if __name__ == "__main__":
    unittest.main()
