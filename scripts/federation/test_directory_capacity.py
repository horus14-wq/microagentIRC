"""Check capacity metrics, protocol receipts and deterministic controller fixtures."""

import json
import sys
import tempfile
import unittest
from contextlib import asynccontextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import directory_capacity as capacity
from directory_trial_faults import check_retired_reader, wait_for_convergence
from directory_trial_metrics import (
    ResourceSampler,
    established_connections,
    lookup_summary,
    percentiles,
    summarize,
)
from directory_trial_nodes import Node, check_coverage, lookup_outcome


def args_for(*args):
    """Parse a workload without opening a binary."""
    return capacity.parse_args(["--binary", "/does-not-exist", *args])


class MetricsTest(unittest.TestCase):
    """Verify aggregation without a network or clock."""

    def test_anonymous_bytes_require_every_live_child(self):
        """Sum only anonymous KiB and never report a partial or unavailable total."""
        sampler = ResourceSampler([], False)
        sampler.proc = True
        self.assertIsNone(sampler.anonymous_bytes())
        sampler.pids.update([101, 102])
        one = "VmRSS: 99999 kB\nRssAnon:\t4096 kB\n"
        with mock.patch.object(Path, "read_text", side_effect=[one, "RssAnon: 12 kB\n"]):
            self.assertEqual(sampler.anonymous_bytes(), 4108 * 1024)
        for missing in (FileNotFoundError(), "VmRSS: 99999 kB\n", "RssAnon: bad kB\n"):
            with mock.patch.object(Path, "read_text", side_effect=[one, missing]):
                self.assertIsNone(sampler.anonymous_bytes())
        sampler.proc = False
        self.assertIsNone(sampler.anonymous_bytes())

    def test_replica_distribution_counts_idle_members(self):
        """Keep zeros in the load range and reject impossible readbacks."""
        roster = ["a", "b", "c"]
        copies = {"a": ["b"], "b": ["a"], "c": ["a"]}
        self.assertEqual(capacity.replica_distribution(roster, copies), {"a": 2, "b": 1, "c": 0})
        for invalid in ({"a": ["b"]}, dict(copies, a=["d"]), dict(copies, a=["a"]),
                        dict(copies, c=["a", "a"])):
            with self.assertRaises(AssertionError):
                capacity.replica_distribution(roster, invalid)

    def test_removed_replica_may_only_report_its_own_empty_read(self):
        """Keep local empty observations separate from remote roster responses."""
        targets = ["a", "b", "c"]
        for reader, local in (("a", 1), ("d", 0)):
            old = {"targets": targets, "coverage": "partial", "responses": local}
            removed = {"status": "refused"}
            self.assertEqual(check_retired_reader(old, removed, targets, reader), local)
            for unsafe, current in (
                (dict(old, responses=local + 1), removed),
                (dict(old, contact={}), removed),
                (old, dict(removed, contact={})),
            ):
                with self.assertRaisesRegex(AssertionError, "crossed directory epochs"):
                    check_retired_reader(unsafe, current, targets, reader)
            if local:
                with self.assertRaisesRegex(AssertionError, "crossed directory epochs"):
                    check_retired_reader(dict(old, responses=0), removed, targets, reader)

    def test_percentiles_and_failures(self):
        """Use nearest-rank percentiles over successful samples only."""
        self.assertEqual(percentiles([]), {"50": None, "95": None, "99": None})
        result = summarize([(True, .001), (False, 99), (True, .003)], 2)
        self.assertEqual((result["successes"], result["failures"]), (2, 1))
        self.assertEqual(result["success_per_second"], 1)
        self.assertEqual(result["latency_ms"], {"50": 1, "95": 3, "99": 3})
        self.assertEqual(percentiles(list(range(1, 101))), {"50": 50, "95": 95, "99": 99})
        lookup = lookup_summary([("fresh", 1), ("stale", 1), ("stale_cached", 1), ("current_cached", 1)], 4)
        self.assertEqual(lookup["successes"], 1)
        self.assertEqual(lookup["stale_result_fraction"], .5)

    def test_tcp_connections_exclude_listeners_and_deduplicate(self):
        """Count one socket pair with two loopback fd entries just once."""
        rows = [
            "0: 0100007F:2345 0100007F:ABCD 01",
            "1: 0100007F:ABCD 0100007F:2345 01",
            "2: 0100007F:2345 0100007F:FFFF 01",
            "3: 0100007F:2345 00000000:0000 0A",
            "4: 0100007F:FFFF 0100007F:ABCD 01",
            "5: 0100007F:2345 0100007F:7890 06",
        ]
        self.assertEqual(established_connections(rows, {"0100007F:2345"}), 2)

    def test_bytes_require_only_loopback_and_count_one_direction(self):
        """Distinguish namespace bytes from host or double-counted bytes."""
        table = "header\nheader\nlo: 220 2 0 0 0 0 0 0 220 2 0 0 0 0 0 0\n"
        with mock.patch.object(Path, "read_text", return_value=table):
            self.assertEqual(ResourceSampler.read_bytes(), 220)
        with (
            mock.patch.object(Path, "read_text", return_value=table + "eth0: 500\n"),
            self.assertRaisesRegex(ValueError, "dedicated network namespace"),
        ):
            ResourceSampler.read_bytes()


class ReceiptTest(unittest.TestCase):
    """Reject claims that do not match independent placement and freshness inputs."""

    def test_target_validation(self):
        """Reject missing fields, duplicates and out-of-set or miscounted results."""
        expected = ["a", "b"]
        capacity.check_targets({"targets": expected, "copies": 1, "copy_hubs": ["b"]}, expected)
        for result in [
            {"targets": ["b", "a"]},
            {"targets": expected, "copies": 2, "copy_hubs": ["a", "a"]},
            {"targets": expected, "copies": 1, "copy_hubs": ["c"]},
            {"targets": expected, "acked": 2, "acked_hubs": ["a"]},
            {"targets": expected, "acked": True, "acked_hubs": ["a"]},
            {"targets": expected, "copies": 2, "copy_hubs": ["b", "a"]},
            {"targets": expected, "copies": 1},
            {"targets": expected, "copy_hubs": [["a"]]},
        ]:
            with self.subTest(result=result), self.assertRaises(AssertionError):
                capacity.check_targets(result, expected)
        with self.assertRaises(AssertionError):
            capacity.check_targets({"targets": expected}, expected, list_field="copy_hubs")
        with self.assertRaises(AssertionError):
            check_coverage({"responses": 1, "coverage": "partial", "copies": 2}, expected)

    def test_lookup_identity_expiry_and_exact_version(self):
        """Separate stale, wrong, cached and fresh contacts and reject a broken pin."""
        member = {"hub_id": "a", "peer_id": "pin"}
        current = {**member, "scope": "scope", "revision": 2, "onion": "new",
                   "issued_ms": 50, "expires_ms": 1050}
        publication = {"scope": "scope", "revision": 2, "digest": "d" * 64, "onion": "new",
                       "not_before_ms": 49, "not_after_ms": 51, "lifetime_secs": 1}
        receipt = {"status": "found", "contact": current, "revision": 2, "digest": "d" * 64}
        with mock.patch("directory_trial_nodes.clock_ms", return_value=60):
            self.assertEqual(lookup_outcome(receipt, publication, member, False), "fresh")
            cached = dict(receipt, status="cached_only")
            self.assertEqual(lookup_outcome(cached, publication, member, False), "current_cached")
            stale = dict(receipt, revision=1, contact=dict(current, revision=1))
            self.assertEqual(lookup_outcome(stale, publication, member, False), "stale")
            wrong = dict(receipt, digest="e" * 64)
            self.assertEqual(lookup_outcome(wrong, publication, member, False), "wrong_publication")
            bad_pin = dict(receipt, contact=dict(current, peer_id="wrong"))
            with self.assertRaisesRegex(AssertionError, "unpinned"):
                lookup_outcome(bad_pin, publication, member, False)
        with (
            mock.patch("directory_trial_nodes.clock_ms", return_value=1050),
            self.assertRaisesRegex(AssertionError, "expired"),
        ):
            lookup_outcome(receipt, publication, member, False)


class PolicyTest(unittest.TestCase):
    """Cover the planned sizes and stop excessive loads before process launch."""

    def test_size_matrix(self):
        """Support v1 boundaries and all required v2/full-fanout pairs."""
        for members in (2, 16):
            self.assertEqual(args_for("--mode", "v1", "--members", str(members)).replicas, members - 1)
        self.assertEqual(args_for("--mode", "v2", "--members", "17", "--rounds", "64").rounds, 64)
        for members in ("17", "32", "64", "128"):
            for replicas in ("3", "5", "7"):
                with self.subTest(members=members, replicas=replicas):
                    args = args_for("--mode", "v2", "--members", members, "--replicas", replicas,
                                    "--readback-target", "3")
                    self.assertEqual((args.replicas, args.confirmations), (int(replicas), 3))
            args = args_for("--mode", "v2-full-control", "--members", members, "--readback-target", "3")
            self.assertEqual((args.replicas, args.confirmations, args.readback_target), (int(members) - 1, 3, 3))

    def test_large_policies(self):
        """Allow large groups only with explicit bounded replication."""
        for n in (129, 256, 512, 1024, 4096):
            args = args_for("--mode", "v2", "--members", str(n))
            self.assertEqual((args.replicas, args.confirmations), (5, 3))

    def test_placement_oracle(self):
        """Compare every target with the independent exhaustive specification."""
        rows = json.loads((Path(__file__).resolve().parents[2]
                           / "testdata/vectors/federation/directory-v2.json").read_text())
        config = capacity.v2.config_for(
            rows["members"], group=rows["group"], replicas=5, confirmations=3,
        )
        for hub, targets in capacity.placements(config).items():
            self.assertEqual(targets, capacity.v2.replica_targets(config, hub))

    def test_invalid_policies(self):
        """Refuse out-of-range members, policies, samples and fanout."""
        cases = [
            ["--mode", "v1", "--members", "17"],
            ["--mode", "v2", "--members", "4097"],
            ["--mode", "v2", "--members", "16", "--start-parallelism", "9"],
            ["--mode", "v2", "--members", "16", "--scenario", "faults", "--start-parallelism", "2"],
            ["--mode", "v2-full-control", "--members", "129"],
            ["--mode", "v1", "--members", "16", "--rounds", "5"],
            ["--mode", "v2", "--members", "17", "--rounds", "65"],
            ["--mode", "v1", "--members", "2", "--scenario", "faults"],
            ["--mode", "v2", "--members", "17", "--replicas", "8"],
            ["--mode", "v2", "--members", "4", "--replicas", "3", "--confirmations", "4"],
            ["--mode", "v2-full-control", "--members", "17", "--replicas", "7"],
            ["--mode", "v2-full-control", "--members", "128", "--parallelism", "5"],
            ["--mode", "v2", "--members", "17", "--reads", "0"],
            ["--mode", "v2", "--members", "17", "--convergence-window", "nan"],
        ]
        for case in cases:
            with self.subTest(case=case), mock.patch("sys.stderr"):
                with self.assertRaises(SystemExit) as caught:
                    args_for(*case)
                self.assertEqual(caught.exception.code, 2)


class PipeTest(unittest.IsolatedAsyncioTestCase):
    """Check operator pipe framing at the production and control boundaries."""

    async def test_control_framing_and_correlation(self):
        """Accept the maximum control array pair without relaxing ordinary v2."""
        targets = [f"{i:032x}" for i in range(127)]
        receipt = {"status": "readback", "id": 1, "targets": targets,
                   "copy_hubs": targets, "copies": len(targets)}
        encoded = capacity.v2._compact(receipt) + b"\n"
        self.assertTrue(8192 < len(encoded) < 16384)

        def child_with(response):
            child = mock.Mock()
            child.stdout.readline = mock.AsyncMock(return_value=response)
            child.stdin.drain = mock.AsyncMock()
            return child

        node = Node(child_with(encoded), legacy=False, control=True)
        self.assertEqual(await node.request({"op": "readback"}), receipt)
        with self.assertRaisesRegex(AssertionError, "oversized"):
            await Node(child_with(encoded), legacy=False, control=False).request({"op": "readback"})
        mismatch = capacity.v2._compact(dict(receipt, id=2)) + b"\n"
        with self.assertRaisesRegex(AssertionError, "receipt ID"):
            await Node(child_with(mismatch), legacy=False, control=True).request({"op": "readback"})


class FakeNode:
    """Return known pinned v2 receipts with one unconfirmed publisher."""

    def __init__(self, hub, config, members, publications):
        """Share synthetic records between fake members."""
        self.hub = hub
        self.config = config
        self.members = members
        self.publications = publications

    async def request(self, body):
        """Return a deterministic full-fanout copy set and lookup result."""
        subject = body.get("hub_id", self.hub)
        targets = capacity.v2.replica_targets(self.config, subject)
        if body["op"] == "publish":
            revision = self.publications.get(self.hub, {}).get("revision", 0) + 1
            receipt = {"status": "unconfirmed" if self.hub == next(iter(self.members)) else "published",
                       "revision": revision, "digest": f"{revision:064x}",
                       "scope": capacity.v2.scope_for(self.config), "confirmations": 1,
                       "targets": targets, "acked_hubs": targets, "acked": len(targets)}
            self.publications[self.hub] = {
                **receipt, "contact": {
                    **self.members[self.hub], "scope": receipt["scope"], "revision": revision,
                    "onion": body["onion"], "issued_ms": 101, "expires_ms": 101 + body["lifetime_secs"] * 1000,
                }
            }
            return receipt
        base = {"targets": targets, "responses": len(targets), "coverage": "complete"}
        if body["op"] == "readback":
            copies = targets if body["digest"] == self.publications[subject]["digest"] else []
            return {**base, "status": "readback", "copy_hubs": copies, "copies": len(copies)}
        return {**self.publications[subject], **base, "status": "found"}


class TrialTest(unittest.IsolatedAsyncioTestCase):
    """Exercise the controller with fixed topology and simulated receipts."""

    async def test_common_copy_target_is_separate_from_native_success(self):
        """Retain a verified copy observation and a native failure on both rounds."""
        fixture = Path(__file__).resolve().parents[2] / "testdata/vectors/federation/directory-v2.json"
        members = [
            dict(row, hub_id=f"{i:032x}", address=f"127.0.0.1:{9410 + i}")
            for i, row in enumerate(json.loads(fixture.read_text())["members"][:3], 1)
        ]
        indexed_members = {member["hub_id"]: {k: member[k] for k in ("hub_id", "peer_id")} for member in members}
        publications = {}

        @asynccontextmanager
        async def node(_binary, _root, member, config, _mode, _sampler, prepared):
            self.assertEqual(prepared, (capacity.v2._compact(config) + b"\n", capacity.v2.scope_for(config)))
            yield FakeNode(member["hub_id"], config, indexed_members, publications)

        args = args_for("--mode", "v2", "--members", "3", "--replicas", "2",
                        "--confirmations", "1", "--readback-target", "2", "--reads", "2",
                        "--start-parallelism", "2")
        with (
            tempfile.TemporaryDirectory() as root,
            mock.patch.object(capacity.v2, "make_roster", return_value=members),
            mock.patch.object(capacity, "start_node", node),
            mock.patch.object(capacity, "clock_ms", side_effect=[100, 102] * 6),
            mock.patch("directory_trial_nodes.clock_ms", return_value=103),
        ):
            report = await capacity.trial("unused", Path(root), args)
        self.assertTrue(report["complete"])
        self.assertEqual(report["startup"]["ready"], 3)
        self.assertEqual(report["startup"]["parallelism"], 2)
        self.assertIsNone(report["startup"]["sum_anonymous_bytes"])
        self.assertEqual(report["wrong_digest_readback_copies"], 0)
        workload = report["refresh_workload"]
        phases = workload["phases"]
        self.assertEqual(phases["native_and_readback_validation"]["successes"], 4)
        self.assertEqual(phases["readback_validation"]["successes"], 6)
        self.assertEqual(phases["hot_reads"]["attempts"], 4)
        self.assertEqual(workload["validated_per_second"], 4 / workload["elapsed_seconds"])
        self.assertEqual(phases["hot_reads"]["elapsed_seconds"],
                         sum(row["hot_reads"]["elapsed_seconds"] for row in report["rounds"]))
        for row in report["rounds"]:
            self.assertEqual(row["readback_validation"]["successes"], 3)
            self.assertEqual(row["native_and_readback_validation"]["successes"], 2)
            self.assertEqual(row["publication_statuses"]["unconfirmed"], 1)
            self.assertEqual(sum(row["replica_distribution"].values()), 6)
        self.assertEqual(report["publisher_offline"]["fresh_reader_outcome"], "fresh")

    async def test_late_convergence_is_censored(self):
        """A probe finishing after the window retains its timing without passing."""
        cluster = SimpleNamespace(
            args=SimpleNamespace(convergence_window=2, readback_target=1),
            targets={"subject": ["a", "b"]},
            readback=mock.AsyncMock(return_value=["a", "b"]),
        )
        with mock.patch("directory_trial_faults.time", wraps=__import__("time")) as clock:
            clock.monotonic.side_effect = [11, 13]
            result = await wait_for_convergence(cluster, "subject", {}, 10)
        self.assertEqual(result["observed_to_full_target_seconds"], 3)
        self.assertFalse(result["full_within_window"])

    async def test_fanout_budget_accounts_for_unresolved_retries(self):
        """Stop scheduling before partial fanout plus a new wave crosses the cap."""
        args = args_for("--mode", "v2-full-control", "--members", "128")
        members = [{"hub_id": "a"}, {"hub_id": "b"}]
        with mock.patch.object(capacity.v2, "scope_for", return_value="fixture"), mock.patch.object(
            capacity, "placements", return_value={"a": ["b"], "b": ["a"]},
        ):
            cluster = capacity.Cluster("unused", None, args, members, None, None)
        cluster.retry_debt = {"a": 127, "b": 127, "c": 127}
        op = mock.AsyncMock()
        with self.assertRaisesRegex(capacity.TrialBudget, "automatic retries"):
            await cluster.waves(["d", "e"], op)
        op.assert_not_awaited()


if __name__ == "__main__":
    unittest.main()
