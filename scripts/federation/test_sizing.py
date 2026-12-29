"""Conservation and reproducibility checks for the offline sizing model."""

import unittest
from dataclasses import asdict, replace

from scripts.federation import sizing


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


if __name__ == "__main__":
    unittest.main()
