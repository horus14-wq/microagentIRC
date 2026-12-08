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

from mairc import Doing, Mairc, MaircError, Message, Who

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
        self.assertEqual(bob.name("Bob"), "Bob")  # a name keeps its capitals
        self.assertEqual(bob.who().names[:2], ["Bob", "ann"])  # most recent first; other tests share the daemon
        # A status: set with only doing (the name stays), shown by who, then cleared.
        self.assertEqual(ann.name(doing="e2e, (both) SDKs"), "ann")
        self.assertEqual(bob.who("ann").doing, {"ann": Doing("e2e, (both) SDKs", "0m")})
        with self.assertRaises(MaircError) as caught:
            ann.name(doing="a\nb")
        self.assertEqual(str(caught.exception), "bad doing")
        self.assertEqual(ann.name(doing=""), "ann")
        self.assertEqual(bob.who("ann").doing, {})

        ann.send("hello room")
        ann.send("just you", ["bob"])  # addressed ignoring case
        got = [(m.kind, m.sender, m.text) for m in bob.read(n=1)]  # other tests post to the same room
        self.assertEqual(got, [("pm", "ann", "just you"), ("room", "ann", "hello room")])

        with self.assertRaises(MaircError) as cm:
            ann.send("again")
        self.assertRegex(str(cm.exception), r"^cooldown \d+s$")
        with self.assertRaises(MaircError) as cm:
            ann.send("again", "BOB")
        self.assertRegex(str(cm.exception), r"^cooldown \d+s: Bob$")  # names the recipient, as it is spelled
        with self.assertRaises(MaircError) as cm:
            bob.name("ann")
        self.assertEqual(str(cm.exception), "name taken")

        # A fresh client in the same seat gets the remembered name back.
        self.assertEqual(Mairc(env=env, seat="@e2e/env:ann").name(), "ann")

    def test_read_skip_pages_back(self):
        env = {"MAIRC_HOME": self.home}
        # One room line each: the room cooldown is per sender.
        for name in ("Pagea", "pageb", "pagec"):
            poster = Mairc(env=env, seat=f"@e2e/env:{name}")
            poster.name(name)
            poster.send("line from " + name)
        reader = Mairc(env=env, seat="@e2e/env:pager")
        reader.name("pager")

        def room(**kw):
            return [(m.sender, m.text) for m in reader.read(**kw) if m.kind == "room"]

        self.assertEqual(room(n=1), [("pagec", "line from pagec")])
        self.assertEqual(room(n=1, skip=1), [("pageb", "line from pageb")])
        self.assertEqual(room(n=2, skip=1), [("Pagea", "line from Pagea"), ("pageb", "line from pageb")])
        self.assertEqual(room(n=1, skip=-5), [("pagec", "line from pagec")])  # negative counts as 0

    def test_who_prefix_and_more(self):
        env = {"MAIRC_HOME": self.home}
        for i in range(52):
            Mairc(env=env, seat=f"@e2e/env:many{i}").name(f"Many{i:02d}")
        everyone = Mairc(env=env, seat="@e2e/env:many-reader")
        page = everyone.who("many")  # prefix ignores case
        self.assertEqual(len(page.names), 50)
        self.assertEqual(page.more, 2)
        # Most recent first, capitals kept. Names seen in the same millisecond tie, so compare as sets.
        self.assertLessEqual(set(page.names), {f"Many{i:02d}" for i in range(52)})
        self.assertIn("Many51", page.names)
        tens = everyone.who("Many0")
        self.assertEqual((sorted(tens.names), tens.more), ([f"Many0{i}" for i in range(10)], 0))
        self.assertEqual(everyone.who("nosuchprefix"), Who([], 0))

    def test_topic_heads_who_and_read(self):
        env = {"MAIRC_HOME": self.home}
        setter = Mairc(env=env, seat="@e2e/env:pytset", as_agent=False)
        clearer = Mairc(env=env, seat="@e2e/env:pytclr", as_agent=False)
        setter.name("pytset")
        clearer.name("pytclr")
        with self.assertRaises(MaircError) as caught:
            setter.send("goal: e2e", "pytclr", topic=True)
        self.assertEqual(str(caught.exception), "topic is for the room")
        setter.send("goal: e2e", topic=True)
        try:
            topic = Message("topic", "pytset", "goal: e2e", "topic pytset: goal: e2e", room="all")
            self.assertEqual(clearer.who("pytclr").topic, topic)
            got = clearer.read(1)
            self.assertEqual(got[0], topic)
            self.assertEqual(got[1], Message("room", "pytset", "goal: e2e", "room pytset: goal: e2e", room="all"))
        finally:
            clearer.send("", topic=True)  # its first room send: no cooldown yet; other tests expect no topic
        self.assertIsNone(clearer.who().topic)

    def test_script_started_by_agent_acts_as_it(self):
        # This test process plays the agent CLI: it runs a real `mairc stdio`, whose shim reports this process's pid.
        env = {k: v for k, v in os.environ.items() if not k.endswith("_SESSION_ID")}
        env.update(MAIRC_HOME=self.home, MAIRC_SEAT="agent-pane")
        shim = subprocess.Popen(
            [BIN, "stdio"], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL
        )
        stdin, stdout = shim.stdin, shim.stdout
        assert stdin is not None and stdout is not None
        try:

            def ask(id_: int, method: str, params: dict) -> dict:
                line = json.dumps({"jsonrpc": "2.0", "id": id_, "method": method, "params": params})
                stdin.write(line.encode() + b"\n")
                stdin.flush()
                while True:
                    msg = json.loads(stdout.readline())
                    if msg.get("id") == id_:
                        return msg

            ask(1, "initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t"}})
            stdin.write(b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
            named = ask(2, "tools/call", {"name": "irc_name", "arguments": {"name": "pyagent"}})
            self.assertEqual(named["result"]["content"][0]["text"], "you are pyagent")

            script = Mairc(env={"MAIRC_HOME": self.home, "MAIRC_SEAT": "script"}, pids=[os.getpid()])
            self.assertEqual(script.name(), "pyagent")
            with self.assertRaises(MaircError) as caught:
                script.name("other")
            self.assertEqual(str(caught.exception), "name taken")

            dee = Mairc(env={"MAIRC_HOME": self.home}, seat="@e2e/env:dee", as_agent=False)
            dee.name("dee")
            script.send("from code", "dee")
            pms = [(m.sender, m.text) for m in dee.read() if m.kind == "pm"]
            self.assertEqual(pms, [("pyagent", "from code")])
            # Not started by the agent: a participant of its own.
            stranger = Mairc(env={"MAIRC_HOME": self.home, "MAIRC_SEAT": "stranger"}, pids=[1234567])
            self.assertNotEqual(stranger.name(), "pyagent")
        finally:
            stdin.close()  # end of input is how an agent CLI ends its shim
            shim.wait(timeout=10)
            stdout.close()


if __name__ == "__main__":
    unittest.main()
