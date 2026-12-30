"""Synthetic-only measurement tests without network, binary or real profile access."""

import asyncio
import json
import os
import signal
import sqlite3
import tempfile
import threading
import unittest
from contextlib import closing
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, Mock, patch

from scripts.federation import measure, workloads


class MeasurementTests(unittest.TestCase):
    """Pin the numeric contract and resource bounds independently of deployment."""

    def setUp(self):
        """Give each case an independent fake profile."""
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        (self.home / "config.json").write_text("{}")

    def test_percentiles_and_missing(self):
        """Censored and refused samples cannot improve a published percentile."""
        samples = [("ok", n) for n in range(100, 0, -1)]
        others = [("timeout", 2000), ("refusal", 0), ("missing", None), ("failed", 1)]
        summary = measure.percentiles(samples + others)
        self.assertEqual(summary, dict(attempts=104, ok=100, timeout=1, missing=1,
                                       refusal=1, failed=1, p50_ms=50, p95_ms=95, p99_ms=99))
        for rows in ([], others):
            result = measure.percentiles(rows)
            self.assertEqual(result["ok"], 0)
            self.assertIsNone(result["p50_ms"])
            self.assertIsNone(result["p95_ms"])
            self.assertIsNone(result["p99_ms"])

    def test_snapshots_and_redaction(self):
        """Queue and receipt counts survive aggregation while row data stays private."""
        workloads.roster(self.home, 100, 20, 42, ["PrivateName"])
        with closing(sqlite3.connect(self.home / "mairc.db")) as db, db:
            db.executescript("""
                CREATE TABLE federation_outbox(state, size_bytes, attempts, body);
                INSERT INTO federation_outbox VALUES ('queued', 9, 2, 'private text'),
                                                     ('accepted', 0, 1, 'private token');
                CREATE TABLE federation_inbox_receipt(wire_id);
                INSERT INTO federation_inbox_receipt VALUES ('private id');
            """)
        rec = measure.Recorder(self.home)
        rec.homes = [self.home]
        rec.change("offline")
        for invalid in (("private", 1), ("enqueue", "private"),
                        ("enqueue", 0, "private"), ("enqueue", float("inf"))):
            with self.assertRaises(ValueError):
                rec.add(*invalid)
        client = Mock()
        client.call.return_value = ("private refusal at 127.0.0.1", True)
        self.assertIsNone(asyncio.run(workloads._enqueue(rec, client, "private", 0)))
        client.call.return_value = ("outbound queue full", True)
        self.assertIsNone(asyncio.run(workloads._enqueue(rec, client, "private", 1)))
        rec.change(None)
        raw = (self.home / "report").read_text()
        for secret in ("private", "127.0.0.1", str(self.home)):
            self.assertNotIn(secret, raw.lower())
        data = json.loads(raw)
        self.assertEqual(data["phases"]["offline"]["peak"],
                         dict(agents=100, messages=0, queued=1, queued_bytes=9,
                              receipts=1, attempts=3, wal_bytes=0,
                              db_bytes=(self.home / "mairc.db").stat().st_size))
        self.assertEqual(data["phases"]["offline"]["db_delta_bytes"], 0)
        self.assertEqual(measure.percentiles(data["raw"]["enqueue"])["refusal"], 1)
        self.assertEqual(measure.percentiles(data["raw"]["enqueue"])["failed"], 1)

    def test_rss_peak_and_tail_are_sampled_not_summed_independent_peaks(self):
        """Report the peak simultaneous total and a bounded tail median."""
        role_a = [100, 10, 20, 30, 40, 50]
        role_b = [5, 100, 5, 5, 5, 5]
        total = measure.rss_summary([a + b for a, b in zip(role_a, role_b)])
        self.assertEqual(total, {"peak":110, "tail_median":45, "samples":6})
        self.assertNotEqual(total["peak"], max(role_a) + max(role_b))

    def test_roster_scale(self):
        """Each size produces one room membership per agent and bounded readers."""
        for size in (100, 1000, 10000):
            first = None
            for i in range(2):
                home = self.home / f"{size}-{i}"
                home.mkdir()
                (home / "config.json").write_text("{}")
                readers = workloads.roster(home, size, 32, 42, ["Active"])
                self.assertEqual(len(set(readers)), 32)
                self.assertNotIn("Active", readers)
                if first is not None:
                    self.assertEqual(first, readers)
                first = readers
                with closing(sqlite3.connect(home / "mairc.db")) as db:
                    count = db.execute("SELECT count(*) FROM agent JOIN agent_room USING(name)")
                    self.assertEqual(count.fetchone(), (size,))
                with self.assertRaises(ValueError):
                    workloads.roster(home, size, 32, 42)

    def test_saturated_readers(self):
        """Saturating the 10k run excludes enrolled machines and reserved local names."""
        for size in (100, 1000, 10000):
            home = self.home / str(size)
            home.mkdir()
            (home / "config.json").write_text('{"private_enabled": false, "listen": "local"}')
            readers = workloads.roster(home, size - 8, size, 42, ["Alice", "Carol"])
            self.assertEqual(len(readers), size - 10)
            config = json.loads((home / "config.json").read_text())
            self.assertTrue(config["private_enabled"])
            self.assertEqual(config["private_cooldown_s"], 0)
            self.assertEqual(config["listen"], "local")
            with closing(sqlite3.connect(home / "mairc.db")) as db:
                self.assertEqual(set(readers), {name for name, in db.execute(
                    "SELECT name FROM agent WHERE seat IS NOT NULL")})

    def test_contention_writers_are_not_fanout_members_or_readers(self):
        """Reserved writer identities stay outside the measured fanout room."""
        readers = workloads.roster(self.home, 100, 100, 42, ["Alice", *workloads.WRITER_NAMES], workloads.WRITER_NAMES)
        self.assertEqual(len(readers), 95)
        self.assertTrue(set(readers).isdisjoint(workloads.WRITER_NAMES))
        with closing(sqlite3.connect(self.home / "mairc.db")) as db:
            members = {name for name, in db.execute("SELECT name FROM agent_room WHERE room='all'")}
        self.assertEqual(len(members), 96)
        self.assertTrue(members.isdisjoint(workloads.WRITER_NAMES))

    def test_pace_outside_timing(self):
        """Each accepted send restores a token before the next phase starts."""
        args = SimpleNamespace(samples=30, faults=True)
        rec = measure.Recorder(self.home)
        client = Mock()
        client.call.side_effect = [("queued " + "a" * 32, False), ("accepted", False)] * 31
        with patch.object(asyncio, "sleep", AsyncMock()) as pause:
            asyncio.run(workloads._paired(args, rec, client))
        self.assertEqual([call.args for call in pause.await_args_list], [(2.01,)] * 31)
        self.assertEqual(len(rec.samples["repeat_queued_accepted"]), 30)

    def test_partial_evidence(self):
        """Successful worker exit alone cannot qualify a censored measurement."""
        args = SimpleNamespace(samples=1, faults=True, spokes=1, readers=100, agents=100)
        phases = {k: {"duration_ms": 1, "latest": {"queued": 0}} for k in measure.STAGES}
        phases["room"]["delivered"] = 97
        phases["offline"]["quota_ok"] = True
        counts = dict(local_hook=1, room_write=4, room_hook=97, cold_queued_accepted=1,
                      repeat_queued_accepted=1, enqueue=12, spoke_cold_ready=1,
                      spoke_warm_read=1, buffered_hook=2, reconnect_first_delivery=1,
                      healthy_beside_slow=1, drain_accepted=8, retry_accepted=1, empty_hook=1)
        metrics = {k: measure.percentiles([("ok", 1)] * counts.get(k, 0))
                   for k in measure.METRICS}
        metrics["enqueue"] = measure.percentiles([("ok", 1)] * 12 + [("refusal", 1)])
        report = dict(phase=None, phases=phases, metrics=metrics)
        self.assertIsNone(measure.evidence_failure(args, report))
        empty = metrics.pop("empty_hook")
        self.assertEqual(measure.evidence_failure(args, report), "metrics_missing")
        metrics["empty_hook"] = measure.percentiles([])
        self.assertEqual(measure.evidence_failure(args, report), "empty_hook")
        metrics["empty_hook"] = empty
        args.contention = True
        phases["room"]["delivered"] = 93
        phases["contention"].update(writers=4, attempts=4, successful_responses=4, committed_messages=4)
        phases["contention_settle"].update(observations=4, settled=True)
        metrics["room_hook"] = measure.percentiles([("ok", 1)] * 93)
        metrics["contention_write"] = measure.percentiles([("ok", 1)] * 4)
        self.assertIsNone(measure.evidence_failure(args, report))
        phases["contention_settle"]["settled"] = False
        self.assertEqual(measure.evidence_failure(args, report), "contention_settle")
        phases["contention_settle"]["settled"] = True
        phases["contention"]["committed_messages"] = 3
        self.assertEqual(measure.evidence_failure(args, report), "contention")
        args.contention = False
        phases["room"]["delivered"] = 97
        metrics["room_hook"] = measure.percentiles([("ok", 1)] * 97)
        metrics["contention_write"] = measure.percentiles([])
        phases["writer"]["missed_snapshots"] = 1
        self.assertEqual(measure.evidence_failure(args, report), "snapshot")
        phases["writer"]["missed_snapshots"] = 0
        metrics["buffered_hook"] = measure.percentiles([("ok", 1), ("timeout", 20)])
        self.assertEqual(measure.evidence_failure(args, report), "buffered_hook")
        phases["offline"]["quota_ok"] = False
        self.assertEqual(measure.evidence_failure(args, report), "admission")
        phases["room"]["delivered"] -= 1
        self.assertEqual(measure.evidence_failure(args, report), "room_delivery")
        del phases["room"]
        self.assertEqual(measure.evidence_failure(args, report), "checkpoint")

    def test_opt_in_writers_compete_and_settle_without_real_processes(self):
        """Four independent clients start together and report every burst outcome."""
        barrier = threading.Barrier(4)
        lock = threading.Lock()
        counts = {"messages": 0}
        class Client:
            def __init__(self):
                self.first = True
            def call(self, tool, args):
                self_test.assertEqual((tool, args["to"]), ("irc_send", "#stress"))
                if self.first:
                    self.first = False
                    barrier.wait(timeout=2)
                with lock:
                    counts["messages"] += 1
                return ("sent", False)
        class FakeRecorder:
            def __init__(self):
                self.phases, self.samples, self.phase = {}, {"contention_write": []}, None
            def add(self, metric, duration, status):
                self.samples[metric].append((status, duration))
            def observe(self):
                snap = {"messages":counts["messages"], "queued":0, "queued_bytes":0}
                self.phases[self.phase].setdefault("initial", snap.copy())
                self.phases[self.phase]["latest"] = snap
            def change(self, phase):
                self.phase = phase
                self.phases[phase] = {}
                self.observe()
        self_test = self
        rec = FakeRecorder()
        hub = SimpleNamespace(agent=AsyncMock(side_effect=[Client() for _ in range(4)]))
        with patch.object(asyncio, "sleep", AsyncMock()):
            asyncio.run(workloads._contention(SimpleNamespace(samples=2), rec, hub))
        burst, tail = rec.phases["contention"], rec.phases["contention_settle"]
        self.assertEqual((burst["writers"], burst["attempts"], burst["successful_responses"], burst["committed_messages"]), (4, 8, 8, 8))
        self.assertEqual((tail["observations"], tail["settled"]), (4, True))
        self.assertEqual(len(rec.samples["contention_write"]), 8)

    def test_profile_helper_paths(self):
        """Exercise the real parity home and child environment with no listeners or children."""
        from scripts import parity

        with patch.object(tempfile, "tempdir", str(self.home)), \
                patch.object(parity, "quiet_port", return_value=12345), \
                patch.dict(os.environ, measure.isolated_env(self.home), clear=True):
            binary = str(Path(__file__).resolve())
            run = parity.Run(parity.Bins(*([binary] * 4)), "spoke", self.home / "logs")
            child = parity.child_env(run.home, run.work)
            self.assertTrue(run.home.resolve().is_relative_to(self.home))
            self.assertTrue(run.work.resolve().is_relative_to(self.home))
            self.assertEqual(child["MAIRC_HOME"], str(run.home))
            for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TMPDIR"):
                self.assertEqual(child[key], str(run.work))
            self.assertEqual(len(workloads.roster(run.home, 100, 100, 42, ["Alice"])), 99)
            config = json.loads((run.home / "config.json").read_text())
            self.assertEqual(config["listen"], "127.0.0.1:12345")

    def test_isolation_and_safety(self):
        """Replace ambient paths and reject excessive elapsed time, load, RSS or children."""
        with patch.dict(os.environ, {"TOKEN": "private", "HOME": "/other"}):
            env = measure.isolated_env(self.home)
        self.assertNotIn("TOKEN", env)
        for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TMPDIR", "MAIRC_HOME",
                    "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME"):
            self.assertEqual(env[key], str(self.home))
        args = SimpleNamespace(seconds=10, load_per_cpu=1, memory_mib=64)
        for sample, reason in [((2, 0, 500, 1), None), ((10, 0, 0, 0), "elapsed"),
                               ((1, 2, 0, 0), "load"), ((1, 0, 65537, 1), "memory"),
                               ((1, 0, 0, 49), "processes")]:
            self.assertEqual(measure.safety(args, *sample), reason)

    def test_bounded_cleanup(self):
        """Escalate only within the dedicated group and flag an unreaped group."""
        with patch.object(measure, "_group_exists", return_value=True), \
                patch.object(os, "killpg") as kill, \
                patch.object(measure.time, "monotonic", side_effect=[0, 3, 3, 6]):
            self.assertFalse(measure._cleanup(999, True))
            self.assertEqual([call.args for call in kill.call_args_list],
                             [(999, signal.SIGTERM), (999, signal.SIGKILL)])
        with patch.object(measure, "_group_exists", return_value=False), \
                patch.object(os, "killpg") as kill:
            self.assertTrue(measure._cleanup(999, True))
            kill.assert_not_called()

    def test_proxy_rejects_unknown_destination(self):
        """Unmapped requests cannot escape the fixture or trigger DNS."""
        async def check():
            gate = workloads.Gate(AsyncMock())
            reader = asyncio.StreamReader()
            reader.feed_data(bytes([5, 1, 0, 5, 1, 0, 3, 62]) + b"a" * 62 + (4278).to_bytes(2))
            writer = Mock(drain=AsyncMock())
            with patch.object(asyncio, "open_connection") as connect:
                await gate.forward(reader, writer)
                connect.assert_not_called()
            writer.close.assert_called_once()
            self.assertEqual(gate.attempts, 1)

        asyncio.run(check())
