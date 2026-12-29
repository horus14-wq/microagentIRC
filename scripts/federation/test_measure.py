"""Synthetic-only measurement tests without network, binary or real profile access."""

import asyncio
import json
import os
import signal
import sqlite3
import tempfile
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
        rec.change(None)
        raw = (self.home / "report").read_text()
        for secret in ("private", "127.0.0.1", str(self.home)):
            self.assertNotIn(secret, raw.lower())
        data = json.loads(raw)
        self.assertEqual(data["phases"]["offline"]["peak"],
                         dict(agents=100, messages=0, queued=1, queued_bytes=9,
                              receipts=1, attempts=3, wal_bytes=0))
        self.assertEqual(measure.percentiles(data["raw"]["enqueue"])["refusal"], 1)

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
