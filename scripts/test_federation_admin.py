#!/usr/bin/env python3
"""Exercise operator isolation against a staged standalone daemon in a disposable home."""

import argparse
import json
import os
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

from parity import Bins, Run, check_binary, child_env


@unittest.skipUnless(os.name == "posix", "restricted operator socket requires Unix")
class FederationAdmin(unittest.TestCase):
    """Create a private operator endpoint and test authenticated transitions."""

    mairc = None
    maircd = None
    check_other_user = False

    def setUp(self):
        """Set up a throwaway hub and a separately provisioned operator credential."""
        self.tmp = tempfile.TemporaryDirectory(prefix="mairc-admin-",
                                               dir="/private/tmp" if sys.platform == "darwin" else None)
        self.addCleanup(self.tmp.cleanup)
        self.world = Run(
            Bins(self.mairc, self.mairc, self.mairc, self.mairc), "admin", self.tmp.name
        )
        self.addCleanup(shutil.rmtree, self.world.dir, ignore_errors=True)
        self.addCleanup(self.world.stop_daemon)
        self.operator = Path(self.tmp.name).resolve(strict=True) / "operator"
        self.operator.mkdir(mode=0o700)
        self.socket = self.operator / "admin.sock"
        self.secret = "operator-test-credential-0123456789abcdef"
        self.credential = self.operator / "credential"
        self.credential.write_text(self.secret)
        self.credential.chmod(0o600)

    def start(self):
        """Run the staged daemon and wait for the bound endpoint."""
        self.world.daemon = subprocess.Popen(
            [
                self.maircd,
                "--admin-socket",
                str(self.socket),
                "--admin-credential-file",
                str(self.credential),
            ],
            env=child_env(self.world.home, self.world.work),
            cwd=self.world.work,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        deadline = time.monotonic() + 15
        while not self.socket.exists() or not self.world.healthy():
            if self.world.daemon.poll() is not None:
                self.fail(f"daemon exited {self.world.daemon.returncode}")
            if time.monotonic() >= deadline:
                self.fail("operator endpoint unavailable")
            # Recheck child exit and endpoint readiness under the same deadline.
            os.sched_yield()

    def request(self, body, credential=None):
        """Send one JSON request and decode its single response if authorized."""
        body = {"credential": self.secret if credential is None else credential, **body}
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(5)
            client.connect(str(self.socket))
            client.sendall(json.dumps(body).encode() + b"\n")
            data = bytearray()
            while not data.endswith(b"\n"):
                block = client.recv(8192)
                if not block:
                    break
                data.extend(block)
            return json.loads(data) if data else None

    def test_private_endpoint_rejects_an_unrelated_principal(self):
        """Opt in to an unprivileged Linux user probing only our temporary fixture."""
        if not self.check_other_user:
            self.skipTest("requires --check-other-user with a local nobody account")
        import pwd
        import sys

        self.assertEqual(sys.platform, "linux")
        nobody = pwd.getpwnam("nobody")
        self.assertNotIn(nobody.pw_uid, (0, os.geteuid()))
        self.assertNotEqual(nobody.pw_gid, 0)
        self.start()
        self.assertEqual(self.request({"op": "status"})["state"], "disabled")
        # This is a fixed system interpreter running as nobody. Pass only two
        # disposable paths. Do not grant directory traversal or send any secret.
        probe = """
import os, socket, sys
if os.getuid() != int(sys.argv[1]) or os.geteuid() != os.getuid():
    raise SystemExit(2)
try:
    with open(sys.argv[2], "rb"):
        raise SystemExit(3)
except PermissionError:
    pass
with socket.socket(socket.AF_UNIX) as client:
    client.settimeout(2)
    try:
        client.connect(sys.argv[3])
        raise SystemExit(4)
    except PermissionError:
        pass
"""
        done = subprocess.run(
            ["/usr/bin/sudo", "-n", "-u", "nobody", "--", "/usr/bin/python3",
             "-I", "-S", "-B", "-c", probe, str(nobody.pw_uid),
             str(self.credential), str(self.socket)],
            cwd="/tmp", env={"PATH": os.defpath, "LC_ALL": "C"}, timeout=10,
            stdin=subprocess.DEVNULL, capture_output=True, check=False,
        )
        self.assertEqual(done.returncode, 0, "different-principal denial was not established")
        self.assertEqual(done.stdout, b"")
        self.assertEqual(self.request({"op": "status"})["state"], "disabled")

    def test_admin_roles_and_state(self):
        """Reject ordinary hub credentials and record explicit pair lifecycle changes."""
        self.start()
        self.assertEqual(self.request({"op": "status"}, self.world.token()), None)
        self.assertEqual(self.request({"op": "status"})["state"], "disabled")
        hub = self.request({"op": "initialize", "display": "HomeHub"})
        self.assertEqual(len(hub["hub_id"]), 32)
        peer = "a" * 32
        approval = {
            "op": "approve",
            "hub_id": peer,
            "alias": "other",
            "handle": "OtherHub",
            "peer_id": "Peer123",
            "onion": "a" * 56 + ".onion:4278",
            "auth_public_key": "A" * 52,
            "recipients": ["bob"],
        }
        result = self.request(approval)
        self.assertEqual(result["hub_id"], peer)
        self.assertEqual(self.request({"op": "status"})["pairs"][0]["state"], "active")
        result = self.request({"op": "revoke", "hub_id": peer})
        self.assertGreater(result["generation"], 1)
        self.assertEqual(self.request({"op": "status"})["pairs"][0]["state"], "revoked")
        self.assertIn("error", self.request({"op": "retry", "hub_id": peer}))
        self.world.stop_daemon()
        self.assertFalse(self.socket.exists())

    def test_operator_socket_recovers_after_crash(self):
        """Reopen the recorded socket and retain the hub identity after an abrupt exit."""
        self.start()
        before = self.request({"op": "initialize", "display": "HomeHub"})
        daemon = self.world.daemon
        daemon.kill()
        daemon.wait(timeout=5)
        self.assertTrue(stat.S_ISSOCK(self.socket.lstat().st_mode))
        self.start()
        after = self.request({"op": "status"})
        self.assertEqual(after["hub"], before)
        self.assertEqual(after["state"], "enabled")
        self.world.stop_daemon()
        self.assertFalse(self.socket.exists())

    def test_operator_command_keeps_secrets_off_the_command_line(self):
        """Accept one stdin operation and reject a second credential supplied by the caller."""
        self.start()
        for command, expected in [
            ({"op": "status"}, 0),
            ({"op": "status", "credential": "forged"}, 1),
        ]:
            result = subprocess.run(
                [
                    self.mairc,
                    "federation",
                    "--socket",
                    str(self.socket),
                    "--credential-file",
                    str(self.credential),
                ],
                env=child_env(self.world.home, self.world.work),
                cwd=self.world.work,
                input=json.dumps(command),
                text=True,
                capture_output=True,
                timeout=10,
                check=False,
            )
            self.assertEqual(result.returncode, expected)
            self.assertNotIn(self.secret, result.stdout + result.stderr)
            if not expected:
                self.assertEqual(json.loads(result.stdout)["state"], "disabled")

    def test_insecure_credential_fails_closed(self):
        """Do not start an operator endpoint with a world-readable credential."""
        self.credential.chmod(0o644)
        result = subprocess.run(
            [
                self.maircd,
                "--admin-socket",
                str(self.socket),
                "--admin-credential-file",
                str(self.credential),
            ],
            env=child_env(self.world.home, self.world.work),
            cwd=self.world.work,
            capture_output=True,
            timeout=10,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(self.socket.exists())
        self.assertFalse(self.world.healthy())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mairc", required=True)
    parser.add_argument("--maircd", required=True)
    parser.add_argument("--check-other-user", action="store_true",
                        help="also check Linux directory denial as nobody via noninteractive sudo")
    args, rest = parser.parse_known_args()
    FederationAdmin.check_other_user = args.check_other_user
    FederationAdmin.mairc = check_binary(args.mairc, "--mairc")
    FederationAdmin.maircd = check_binary(args.maircd, "--maircd")
    unittest.main(argv=[__file__, *rest])
