#!/usr/bin/env python3
"""Check staged enrollment with isolated homes and no running services."""

import argparse
import base64
import json
import os
import re
import shutil
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

from parity import check_binary, child_env

ROOT = Path(__file__).resolve().parents[1]
VECTORS = json.loads((ROOT / "testdata/vectors/federation/join.json").read_text())


@unittest.skipUnless(os.name == "posix", "private enrollment profile requires Unix")
class Enrollment(unittest.TestCase):
    """Exercise request and approval without using a live daemon or Tor."""

    mairc = None
    net = None

    def setUp(self):
        """Stage sibling binaries and independent temporary spoke homes."""
        self.tmp = tempfile.TemporaryDirectory(prefix="mairc-join-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name).resolve(strict=True)
        bindir = self.root / "bin"
        bindir.mkdir(mode=0o700)
        self.bin = bindir / "mairc"
        shutil.copy2(self.mairc, self.bin)
        shutil.copy2(self.net, bindir / "mairc-net")
        self.homes = [self.root / "one", self.root / "two"]
        for home in self.homes:
            home.mkdir(mode=0o700)

    def invoke(self, home, *args, stdin=""):
        """Invoke one staged command with all user directories redirected."""
        return subprocess.run([str(self.bin), "join", *args], input=stdin, text=True,
                              capture_output=True, timeout=10,
                              env=child_env(home, self.root), cwd=self.root)

    def make_request(self, home, label):
        """Create an enrollment request and check its public shape."""
        result = self.invoke(home, "--label", label)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")
        request = json.loads(result.stdout)
        self.assertEqual(list(request), VECTORS["request_keys"])
        self.assertEqual(request["v"], 1)
        self.assertEqual(request["label"], label)
        self.assertRegex(request["peer"], r"^[1-9A-HJ-NP-Za-km-z]+$")
        self.assertRegex(request["auth"], r"^[A-Z2-7]{52}$")
        self.assertTrue((home / "spoke").is_file())
        return request

    def approval(self, request, pin):
        """Build one short-lived approval without an additional exchange."""
        return {"v": 1, "peer": request["peer"], "auth": request["auth"], "hub": "a" * 32,
                "onion": "a" * 56 + ".onion:4278", "pin": pin,
                "expiresMs": int(time.time() * 1000) + 60000}

    def test_request_import_retry_and_cross_request_refusal(self):
        """Only the requester can import an approval and retry is idempotent."""
        one = self.make_request(self.homes[0], "desk_1")
        two = self.make_request(self.homes[1], "desk_2")
        self.assertEqual(one, self.make_request(self.homes[0], "desk_1"))
        self.assertNotEqual(one["peer"], two["peer"])
        self.assertNotEqual(one["auth"], two["auth"])
        approval = self.approval(one, two["peer"])
        raw = json.dumps(approval, separators=(",", ":")) + "\n"
        swapped = self.invoke(self.homes[1], "--approve", "--no-service", stdin=raw)
        self.assertNotEqual(swapped.returncode, 0)
        for _ in range(2):
            result = self.invoke(self.homes[0], "--approve", "--no-service", stdin=raw)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((result.stdout, result.stderr), ("", ""))
        private = (self.homes[0] / "spoke-profile" / "tor-client.key").read_bytes()
        self.assertEqual(len(private), 32)
        encoded = base64.b32encode(private).decode().rstrip("=")
        self.assertNotIn(encoded, raw)
        self.assertNotIn(encoded, json.dumps(one))
        self.assertNotIn(encoded, result.stderr)

    def test_bad_approvals_and_partial_role(self):
        """Reject malformed, expired, oversized, duplicate and mismatched approvals."""
        one = self.make_request(self.homes[0], "")
        two = self.make_request(self.homes[1], "")
        valid = self.approval(one, two["peer"])
        cases = [dict(valid, peer=two["peer"]), dict(valid, auth=two["auth"]),
                 dict(valid, expiresMs=0), dict(valid, expiresMs=int(time.time()*1000)+901000),
                 dict(valid, extra=True), dict(valid, onion="example.com:443"),
                 dict(valid, pin=one["peer"])]
        lines = [json.dumps(case, separators=(",", ":")) + "\n" for case in cases]
        lines += ['{"v":1,"v":1}\n', "x" * VECTORS["max_line_bytes"] + "\n", "{}"]
        for line in lines:
            result = self.invoke(self.homes[0], "--approve", "--no-service", stdin=line)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertTrue((self.homes[0] / "spoke").exists())
        self.assertFalse((self.homes[0] / "spoke-profile" / "approval.json").exists())

    def test_failed_helper_keeps_role_and_unsafe_profile_is_refused(self):
        """Partial enrollment never silently returns a machine to hub mode."""
        (self.bin.parent / "mairc-net").unlink()
        result = self.invoke(self.homes[0])
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue((self.homes[0] / "spoke").exists())
        shutil.copy2(self.net, self.bin.parent / "mairc-net")
        profile = self.homes[0] / "spoke-profile"
        profile.mkdir(mode=0o755)
        profile.chmod(0o755)
        self.assertNotEqual(self.invoke(self.homes[0]).returncode, 0)
        self.assertTrue((self.homes[0] / "spoke").exists())

    def test_label_validation(self):
        """Only short ASCII labels can enter the request."""
        for label in VECTORS["invalid_labels"]:
            self.assertNotEqual(self.invoke(self.homes[0], "--label", label).returncode, 0)
        for label in VECTORS["valid_labels"]:
            self.make_request(self.homes[0], label)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mairc", required=True)
    parser.add_argument("--mairc-net", required=True)
    args, rest = parser.parse_known_args()
    Enrollment.mairc = check_binary(args.mairc, "--mairc")
    Enrollment.net = check_binary(args.mairc_net, "--mairc-net")
    unittest.main(argv=[__file__, *rest])
