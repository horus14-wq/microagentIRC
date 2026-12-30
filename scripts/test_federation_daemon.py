#!/usr/bin/env python3
"""Check standalone and legacy daemon handoff in a disposable profile."""

import argparse
import json
import os
import shutil
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

from parity import Bins, Run, check_binary, child_env, quiet_port


class DaemonHandoff(unittest.TestCase):
    """Exercise the two entry points against one database and client identity."""

    mairc = None
    maircd = None

    def setUp(self):
        """Create an isolated home and ensure child cleanup on failure."""
        self.tmp = tempfile.TemporaryDirectory(prefix="maircd-handoff-")
        self.addCleanup(self.tmp.cleanup)
        self.world = Run(
            Bins(self.mairc, self.mairc, self.mairc, self.mairc),
            "handoff",
            self.tmp.name,
        )
        self.addCleanup(shutil.rmtree, self.world.dir, ignore_errors=True)
        self.addCleanup(self.world.stop_daemon)

    def start_standalone(self):
        """Start maircd and wait for its private health endpoint."""
        self.world.daemon = subprocess.Popen(
            [self.maircd],
            env=child_env(self.world.home, self.world.work),
            cwd=self.world.work,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            creationflags=subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0,
        )
        deadline = time.monotonic() + 15
        while not self.world.healthy():
            if self.world.daemon.poll() is not None:
                self.fail(f"maircd exited {self.world.daemon.returncode}")
            if time.monotonic() >= deadline:
                self.fail("maircd did not become healthy")
            # Readiness is established only by this profile’s health endpoint.
            if hasattr(os, "sched_yield"):
                os.sched_yield()

    def test_legacy_to_standalone_preserves_inbox_and_seat(self):
        """Reopen existing state and reject a second daemon on the same listener."""
        self.world.start_daemon()
        alice = self.world.stdio("sender")
        bob = self.world.stdio("recipient")
        self.addCleanup(alice.close)
        self.addCleanup(bob.close)
        alice.initialize()
        bob.initialize()
        self.assertEqual(alice.join({"name": "alice"}), "you are alice")
        self.assertEqual(bob.join({"name": "bob"}), "you are bob")
        self.assertEqual(alice.ok("irc_send", {"to": "bob", "text": "pending"}), "sent")
        token = self.world.token()
        alice.close()
        bob.close()
        self.world.stop_daemon()
        self.start_standalone()
        self.assertEqual(self.world.token(), token)
        duplicate = subprocess.run(
            [self.mairc, "daemon"],
            env=child_env(self.world.home, self.world.work),
            cwd=self.world.work,
            capture_output=True,
            timeout=10,
        )
        self.assertEqual(duplicate.returncode, 0)
        self.assertIsNone(self.world.daemon.poll())
        bob2 = self.world.stdio("recipient")
        self.addCleanup(bob2.close)
        bob2.initialize()
        self.assertIn("pm alice: pending", bob2.ok("irc_read"))
        self.world.stop_daemon()
        self.assertFalse(self.world.healthy())

    def test_home_owner_rejects_a_duplicate_with_a_different_listener(self):
        """A changed listener setting cannot create a second SQLite owner for this home."""
        self.start_standalone()
        daemon = self.world.daemon
        config = self.world.home / "config.json"
        before = config.read_bytes()
        settings = json.loads(before)
        alternate_port = quiet_port()
        while settings["listen"] == f"127.0.0.1:{alternate_port}":
            alternate_port = quiet_port()
        settings["listen"] = f"127.0.0.1:{alternate_port}"
        config.write_text(json.dumps(settings), encoding="utf-8")
        try:
            duplicate = subprocess.run(
                [self.mairc, "daemon"],
                env=child_env(self.world.home, self.world.work),
                cwd=self.world.work,
                capture_output=True,
                timeout=5,
            )
            self.assertEqual(duplicate.returncode, 0)
            self.assertEqual((self.world.home / "daemon.pid").read_text().strip(), str(daemon.pid))
            self.assertIsNone(daemon.poll())
            self.assertTrue(self.world.healthy())
        finally:
            config.write_bytes(before)

    def test_spoke_cannot_start_standalone(self):
        """A remote-hub configuration must not create a local daemon."""
        config = self.world.home / "config.json"
        settings = json.loads(config.read_text())
        settings["hub"] = "https://example.invalid"
        config.write_text(json.dumps(settings))
        result = subprocess.run(
            [self.maircd],
            env=child_env(self.world.home, self.world.work),
            cwd=self.world.work,
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("hub is set", result.stderr)
        self.assertFalse(self.world.healthy())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mairc", required=True)
    parser.add_argument("--maircd", required=True)
    args, rest = parser.parse_known_args()
    DaemonHandoff.mairc = check_binary(args.mairc, "--mairc")
    DaemonHandoff.maircd = check_binary(args.maircd, "--maircd")
    unittest.main(argv=[__file__, *rest])
