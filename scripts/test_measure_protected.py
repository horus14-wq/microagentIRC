"""Deterministic checks for the isolated release measurement driver."""

import argparse
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import nullcontext, redirect_stdout
from pathlib import Path
from unittest.mock import Mock, patch

if __package__:
    from . import measure_protected as m
else:
    import measure_protected as m


class MeasurementTests(unittest.TestCase):
    """Verify the workload without starting any services."""

    def test_paths_and_disposable_profiles(self):
        """Reject relative paths and isolate client policy, homes and credentials."""
        with self.assertRaises(argparse.ArgumentTypeError):
            m._binary("mairc")
        self.assertTrue(m._binary(sys.executable).is_absolute())
        with tempfile.TemporaryDirectory() as folder, patch.dict(
            os.environ, MAIRC_PRIVATE="required", MAIRC_TOKEN="ambient", HTTPS_PROXY="ambient"
        ):
            root = Path(folder)
            env = m._env(root)
            self.assertFalse({"MAIRC_PRIVATE", "MAIRC_TOKEN", "HTTPS_PROXY"} & env.keys())
            for key, value in env.items():
                if key != "PATH":
                    self.assertTrue(Path(value).is_relative_to(root))
            settings = json.loads((root / "hub/config.json").read_text())
            self.assertRegex(settings["listen"], r"^127\.0\.0\.1:[1-9]\d*$")
            legacy = m._client(env, "sender", "legacy")
            managed = m._client(env, "sender", "managed")
            protected = m._client(env, "reader", "protected")
            self.assertNotIn("MAIRC_MANAGED_CLI", legacy)
            self.assertNotIn("MAIRC_PRIVATE", managed)
            self.assertNotEqual(managed["MAIRC_KEY_HOME"], protected["MAIRC_KEY_HOME"])
            self.assertEqual(protected["MAIRC_PRIVATE"], "required")
            self.assertNotIn("CREDENTIALS_DIRECTORY", legacy)

    def test_protection_negotiation(self):
        """Fail closed before sending private arguments to an incompatible shim."""
        for marker in (None, True, "1", 0, 1):
            result = {"protocolVersion": "2025-06-18", "_meta": {"mairc/protected": marker}}
            valid = type(marker) is int and marker == 1
            with nullcontext() if valid else self.assertRaises(m._Failure):
                m._initialize(Mock(return_value=result), True)

    def test_catalogues(self):
        """Keep the two wire formats distinct and record every budget miss."""
        default = ["irc_name", "irc_who", "irc_send", "irc_read"]
        for required in (True, False):
            names = default + (["irc_protected_review", "irc_protected_notice"] if required else [])
            first = {"tools": [{"name": name} for name in names], "text": "🍎"}
            second = dict(first, text="🍎" * 300)
            rpc = Mock(side_effect=[first, second])
            before, after = m._catalogues(rpc, required).values()
            self.assertEqual(rpc.call_args_list[0].args, ("tools/list", {}))
            self.assertIn("_meta", rpc.call_args_list[1].args[1])
            self.assertEqual(after["bytes"] - before["bytes"], 299 * 4)
            self.assertTrue(before["target_met"])
            self.assertFalse(after["target_met"])
            with self.assertRaises(m._Failure):
                m._catalogues(Mock(return_value=first), not required)
            first["tools"].append({"name": "irc_read"})
            with self.assertRaises(m._Failure):
                m._catalogues(Mock(return_value=first), required)

    def test_service_counters(self):
        """Read user and system CPU and both private memory fields for one PID."""
        stat = "12 (worker ) test) S " + "0 " * 10 + "13 27 90 20"
        memory = "Rss: 123 kB\nPrivate_Dirty: 22 kB\nPrivate_Clean: 8 kB\nShared_Clean: 60 kB"
        with patch.object(Path, "read_text", side_effect=[stat, memory]):
            service = Mock(pid=12)
            service.poll.return_value = None
            self.assertEqual(m._stats(service), {"cpu_ticks": 40, "rss_kib": 123, "private_kib": 30})

    def test_storage(self):
        """Observe the WAL separately and refuse a successful-looking plaintext migration."""
        with tempfile.TemporaryDirectory() as folder:
            env = m._env(Path(folder))
            home = Path(env["MAIRC_HOME"])
            (home / "mairc.db").write_bytes(b"SQLite format 3\0")
            self.assertEqual(m._sizes(home), {"db": 16, "wal": 0})
            (home / "mairc.db-wal").write_bytes(b"x" * 42)
            self.assertEqual(m._sizes(home), {"db": 16, "wal": 42})
            with patch.object(m, "_service", return_value=nullcontext()), patch.object(
                m.subprocess, "run", return_value=Mock(stdout=b"key version 1")
            ), self.assertRaises(m._Failure):
                m._encrypt(None, env)

    def test_percentiles(self):
        """Match measure.py ranks for unordered samples and short runs."""
        values = [i * 1_000_000 for i in reversed(range(100))]
        self.assertEqual(m._summary(values), {
            "n": 100, "p50_ms": 50, "p95_ms": 95, "p99_ms": 99,
        })
        self.assertEqual(m._summary([123400])["p99_ms"], 0.1234)

    def test_hook_bytes(self):
        """Require byte-exact silence on both streams and a complete delivered line."""
        delivered = m._HEADER + "pm Ember: synthetic\n"
        for stdout, stderr, expected, ok in (
            (b"", b"", "", True), (b"\n", b"", "", False), (b"", b"x", "", False),
            (b"", b"", delivered, False), (delivered.encode(), b"", delivered, True),
            ((delivered * 2).encode(), b"", delivered, False),
        ):
            with self.subTest(ok=ok, size=len(stdout)), patch.object(
                m.subprocess, "run", return_value=Mock(stdout=stdout, stderr=stderr)
            ), nullcontext() if ok else self.assertRaises(m._Failure):
                m._hook("/unused", {"HOME": "/unused"}, expected)

    def test_warm_delivery(self):
        """Reject lost or duplicated PMs after successful hook output."""
        for last in ("nothing new", "pm Ember: synthetic-hook-000"):
            reader = Mock(side_effect=["pm Ember: synthetic-read-000", last])
            sender = Mock(return_value="sent")
            with patch.object(m, "_hook", return_value=1000) as hook:
                if last != "nothing new":
                    with self.assertRaises(m._Failure):
                        m._warm(None, {}, sender, reader, 1)
                    continue
                times = m._warm(None, {}, sender, reader, 1)
                self.assertEqual(hook.call_args_list[0].args[-1], "")
                self.assertEqual(hook.call_args.args[-1], m._HEADER + "pm Ember: synthetic-hook-000\n")
                self.assertEqual(set(times), {"send", "read", "empty_hook", "delivered_hook"})

    def test_backlog(self):
        """Accept batched or single offers and reject reordering, loss and duplication."""
        lines = [f"pm Ember: offline-{index:03d}" for index in range(m._DEPTH)]
        for replies, ok in (
            (lines, True), (["\n".join(lines)], True), (lines[::-1], False),
            (lines[:-1], False), (lines + lines[:1], False),
        ):
            reader = Mock(side_effect=["you are Brook", *replies, "nothing new"])
            report = {}
            with patch.object(m, "_shim", return_value=nullcontext((reader, None))):
                with nullcontext() if ok else self.assertRaises(m._Failure):
                    m._pressure(None, {}, Mock(return_value="sent"), report)
                self.assertEqual(report["queue"]["accepted"], m._DEPTH)
                if ok:
                    self.assertEqual(report["queue"]["drained"], m._DEPTH)

    def test_failures(self):
        """Count deadlines, discard raw diagnostic text and clean failed trial homes."""
        for exc, count in (
            (TimeoutError("sensitive"), 1), (subprocess.TimeoutExpired("sensitive", 5), 1),
            (ValueError("sensitive"), 0),
        ):
            with patch.object(m, "_trial", side_effect=exc) as trial:
                result = m._case(None, "managed", False, 1)
                self.assertFalse(Path(trial.call_args.args[1]["HOME"]).exists())
                self.assertEqual(result["timeouts"], count)
                self.assertIn("error", result)
                self.assertNotIn("sensitive", json.dumps(result))

    def test_matrix(self):
        """Require all candidate storage pairs and a failing exit for any failed mode."""
        output = io.StringIO()
        with patch.object(m, "_case", side_effect=[{}] * 6 + [{"error": "timeout"}]) as case, \
                patch.object(m.subprocess, "run", return_value=Mock(
                    returncode=0, stdout=b"0.1.0-rc12\n"
                )), redirect_stdout(output):
            self.assertEqual(m._compare(__file__, __file__, 3), 1)
        self.assertEqual([call.args[1:] for call in case.call_args_list], [
            ("legacy", False, 3),
            *((mode, encrypted, 3) for encrypted in (False, True)
              for mode in ("legacy", "managed", "protected")),
        ])
        self.assertIn("error", json.loads(output.getvalue())["candidate"]["cases"][-1])

    def test_sqlite_only(self):
        """A default build still has to run managed and protected mail."""
        with patch.object(m, "_case", return_value={}) as case, \
                patch.object(m.subprocess, "run", return_value=Mock(
                    returncode=0, stdout=b"0.1.0-rc12\n"
                )), redirect_stdout(io.StringIO()):
            self.assertEqual(m._compare(__file__, __file__, 3, sqlite_only=True), 0)
        self.assertEqual([call.args[1:] for call in case.call_args_list], [
            ("legacy", False, 3), ("legacy", False, 3), ("managed", False, 3),
            ("protected", False, 3),
        ])


if __name__ == "__main__":
    unittest.main()
