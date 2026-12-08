"""End to end against the real daemon: $MAIRC_BIN, else bin/mairc at the repository root. Skipped without one."""

import json
import os
import socket
import subprocess
import tempfile
import time
import unittest
import urllib.request
from pathlib import Path

from mairc import Mairc, MaircError

BIN = os.environ.get("MAIRC_BIN") or str(Path(__file__).resolve().parents[3] / "bin" / "mairc")


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


@unittest.skipUnless(Path(BIN).exists(), f"no mairc binary at {BIN} (run: task build, or set MAIRC_BIN)")
class DaemonTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.home = tempfile.mkdtemp(prefix="mairc-sdk-e2e-")
        listen = f"127.0.0.1:{free_port()}"
        Path(cls.home, "config.json").write_text(json.dumps({"listen": listen}))
        cls.url = f"http://{listen}"
        cls.daemon = subprocess.Popen(
            [BIN, "daemon"],
            env={**os.environ, "MAIRC_HOME": cls.home},
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        # The daemon is a separate process: wait until /healthz answers ok, at most 5 s.
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        for _ in range(250):
            if cls.daemon.poll() is not None:
                raise RuntimeError(f"daemon exited with {cls.daemon.returncode}")
            try:
                with opener.open(cls.url + "/healthz", timeout=1) as r:
                    if r.read() == b"ok":
                        return
            except OSError:
                pass
            time.sleep(0.02)
        cls.daemon.terminate()
        raise RuntimeError("daemon did not become healthy in 5 s")

    @classmethod
    def tearDownClass(cls):
        cls.daemon.terminate()
        cls.daemon.wait(timeout=5)

    def test_two_clients_chat(self):
        env = {"MAIRC_HOME": self.home}
        ann = Mairc(env=env, seat="@e2e/env:ann")
        bob = Mairc(env=env, seat="@e2e/env:bob")
        self.assertEqual(ann.url, self.url)
        self.assertEqual(ann.name("ann"), "ann")
        self.assertEqual(bob.name("Bob"), "bob")
        self.assertEqual(bob.who(), ["bob", "ann"])

        ann.send("hello room")
        ann.send("just you", ["bob"])
        got = [(m.kind, m.sender, m.text) for m in bob.read()]
        self.assertEqual(got, [("pm", "ann", "just you"), ("room", "ann", "hello room")])

        with self.assertRaises(MaircError) as cm:
            ann.send("again")
        self.assertRegex(str(cm.exception), r"^cooldown \d+s$")
        with self.assertRaises(MaircError) as cm:
            bob.name("ann")
        self.assertEqual(str(cm.exception), "name taken")

        # A fresh client in the same seat gets the remembered name back.
        self.assertEqual(Mairc(env=env, seat="@e2e/env:ann").name(), "ann")


if __name__ == "__main__":
    unittest.main()
