#!/usr/bin/env python3
"""Check private child startup without accessing a live network or user profile."""

import argparse
import json
import os
import subprocess
import time
import unittest
from pathlib import Path

from parity import check_binary, child_env
import test_federation_admin


@unittest.skipUnless(os.name == "posix", "Unix operator endpoint required")
class PrivateChild(test_federation_admin.FederationAdmin):
    """Start a fake child and inspect its isolated inherited environment."""

    def test_child_uses_only_private_pipes_and_scrubbed_environment(self):
        """A configured child receives explicit arguments without hub tokens or user paths."""
        profile = self.operator / "profile"
        profile.mkdir(mode=0o700)
        fake = self.operator / "fake-net"
        fake.write_text("""#!/usr/bin/python3
import json, os, pathlib, sys
profile = pathlib.Path(sys.argv[2])
(profile / "observed.json").write_text(json.dumps({"argv": sys.argv[1:], "env": dict(os.environ)}))
print(json.dumps({"op":"ready","peer":"test","listen":"127.0.0.1:4278"}), flush=True)
for line in sys.stdin:
    (profile / "message.json").write_text(line)
""")
        fake.chmod(0o700)
        args = [
            self.maircd,
            "--admin-socket",
            str(self.socket),
            "--admin-credential-file",
            str(self.credential),
            "--net-executable",
            str(fake),
            "--net-profile",
            str(profile),
            "--net-listen",
            "127.0.0.1:4278",
            "--net-socks",
            "127.0.0.1:9050",
        ]
        self.world.daemon = subprocess.Popen(
            args,
            env=child_env(self.world.home, self.world.work),
            cwd=self.world.work,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        observed = profile / "observed.json"
        deadline = time.monotonic() + 15
        while not observed.exists():
            if self.world.daemon.poll() is not None:
                self.fail("daemon stopped before starting child")
            if time.monotonic() >= deadline:
                self.fail("network child did not start")
            # Recheck child exit and endpoint readiness under the same deadline.
            os.sched_yield()
        result = json.loads(observed.read_text())
        self.assertEqual(
            result["argv"], ["hub", str(profile), "127.0.0.1:4278", "127.0.0.1:9050"]
        )
        for name in ("HOME", "USERPROFILE", "MAIRC_HOME", "MAIRC_TOKEN"):
            self.assertNotIn(name, result["env"])
        self.world.stop_daemon()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mairc", required=True)
    parser.add_argument("--maircd", required=True)
    args, rest = parser.parse_known_args()
    PrivateChild.mairc = check_binary(args.mairc, "--mairc")
    PrivateChild.maircd = check_binary(args.maircd, "--maircd")
    unittest.main(argv=[__file__, *rest])
