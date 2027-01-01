"""Exercise MAIRC_BIN or the local Rust release build. Skip if neither exists."""

import json
import os
import socket
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.request
from pathlib import Path

from mairc import Doing, Mairc, MaircError, MaircNoticeError, MaircReviewError, Message, MessageEnvelope, NoticeProducer, Who

_EXE = "mairc.exe" if os.name == "nt" else "mairc"
BIN = os.environ.get("MAIRC_BIN") or str(Path(__file__).resolve().parents[3] / "target" / "release" / _EXE)


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def stop_daemon(daemon: subprocess.Popen) -> None:
    if daemon.poll() is None:
        daemon.terminate()
    daemon.wait(timeout=5)


def start_daemon(home: str) -> tuple[subprocess.Popen, str]:
    listen = f"127.0.0.1:{free_port()}"
    Path(home, "config.json").write_text(json.dumps({"listen": listen}))
    url = f"http://{listen}"
    daemon = subprocess.Popen(
        [BIN, "daemon"],
        env={**os.environ, "MAIRC_HOME": home},
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    # The daemon is a separate process: wait until /healthz answers ok, at most 5 s.
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    for _ in range(250):
        if daemon.poll() is not None:
            raise RuntimeError(f"daemon exited with {daemon.returncode}")
        try:
            with opener.open(url + "/healthz", timeout=1) as response:
                if response.read() == b"ok":
                    return daemon, url
        except OSError:
            pass
        time.sleep(0.02)
    stop_daemon(daemon)
    raise RuntimeError("daemon did not become healthy in 5 s")


@unittest.skipUnless(Path(BIN).exists(), f"no mairc binary at {BIN} (run: task build, or set MAIRC_BIN)")
class DaemonTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.home = tempfile.mkdtemp(prefix="mairc-sdk-e2e-")
        cls.daemon, cls.url = start_daemon(cls.home)
        cls.addClassCleanup(stop_daemon, cls.daemon)

    def issue_machine_token(self, home, host):
        issued = subprocess.run(
            [BIN, "token", "add", host], env={**os.environ, "MAIRC_HOME": home},
            capture_output=True, text=True, timeout=5,
        )
        self.assertEqual(issued.returncode, 0, issued.stderr)
        token = issued.stdout.splitlines()[1]
        self.assertEqual(len(token), 64)
        return token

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

    def test_poll_pages_messages_without_consuming_unread(self):
        env = {"MAIRC_HOME": self.home}
        reader = Mairc(env=env, seat="@e2e/env:pollreader", as_agent=False)
        one = Mairc(env=env, seat="@e2e/env:pollsender", as_agent=False)
        two = Mairc(env=env, seat="@e2e/env:pollother", as_agent=False)
        reader.name("PollReader", rooms=["#pollroom", "#pollother"])
        one.name("PollSender")
        two.name("PollOther")
        private = reader.poll_events("mairc.pm")
        room = reader.poll_events("mairc.room")
        self.assertEqual(private.events, [])
        self.assertEqual(room.events, [])

        one.send_private("first private", to="PollReader")
        two.send("second private", "PollReader")
        one.send("chosen room", "#pollroom")
        two.send("other room", "#pollother")

        first = reader.poll_events("mairc.pm", cursor=private.cursor, max_events=1)
        self.assertTrue(first.has_more)
        self.assertEqual([e.data["text"] for e in first.events], ["first private"])
        second = reader.poll_events("mairc.pm", cursor=first.cursor, max_events=1)
        self.assertFalse(second.has_more)
        self.assertEqual([e.data["text"] for e in second.events], ["second private"])
        self.assertEqual(reader.poll_events("mairc.pm", cursor=second.cursor).events, [])
        filtered = reader.poll_events("mairc.room", cursor=room.cursor, arguments={"room": "#POLLROOM"})
        self.assertEqual([(e.data["room"], e.data["text"]) for e in filtered.events], [
            ("pollroom", "chosen room"),
        ])
        self.assertTrue(reader.poll_events("mairc.room", cursor="expired-cursor").truncated)
        self.assertIn("PollReader", reader.who("PollReader").names)
        self.assertEqual([m.text for m in reader.read() if m.kind == "pm"], ["first private", "second private"])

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

    def test_structured_handoff_returns_a_receipt_and_delivers_once(self):
        env = {"MAIRC_HOME": self.home}
        sender = Mairc(env=env, seat="@e2e/env:handoff", as_agent=False)
        reader = Mairc(env=env, seat="@e2e/env:review", as_agent=False)
        sender.name("Handoff")
        reader.name("Review")
        message = MessageEnvelope("handoff", "item-3", "queue-3", ref="notes.md")
        receipt = sender.send_structured("review the notes", "Review", message)
        self.assertEqual(receipt.message, message)
        self.assertGreater(receipt.message_id, 0)
        self.assertGreater(receipt.accepted_at_ms, 0)
        self.assertEqual(sender.send_structured("review the notes", "Review", message), receipt)
        self.assertEqual([m.text for m in reader.read() if m.kind == "pm"],
                         ["v=1 kind=handoff id=item-3 corr=queue-3 ref=notes.md | review the notes"])

    def test_private_notice_producer_has_only_its_grant(self):
        owner = Mairc(env={"MAIRC_HOME": self.home}, seat="@e2e/env:notice-owner", as_agent=False)
        owner.name("NoticeOwner")
        inbox = owner.notice_inbox()
        route = inbox.register("job-fixture")
        producer = NoticeProducer(owner.url, route.grant)
        self.assertEqual(producer.status().items, [])

        first = producer.report("step-1", "completed", "Fixture completed")
        self.assertEqual(producer.report("step-1", "completed", "Fixture completed").cursor, first.cursor)
        self.assertEqual([n.summary for n in inbox.poll().items], ["Fixture completed"])
        self.assertEqual(inbox.poll(first.cursor, wait_ms=10).items, [])
        self.assertEqual(owner.notice_inbox().poll().items, [])
        self.assertEqual([m for m in owner.read() if m.kind == "pm"], [])
        self.assertEqual(inbox.hook().items, first.items)
        self.assertTrue(producer.status().offered)
        self.assertEqual(inbox.hook().items, [])
        self.assertTrue(inbox.ack(first.cursor).acknowledged)
        self.assertTrue(producer.status().acknowledged)
        inbox.revoke("job-fixture")
        with self.assertRaises(MaircNoticeError) as denied:
            producer.status()
        self.assertEqual(denied.exception.status, 404)

    def test_peer_review_lifecycle_is_private_and_revision_checked(self):
        clients = [
            Mairc(home=self.home, seat=f"@e2e/env:{name}", as_agent=False)
            for name in ("ReviewAuthor", "ReviewPeer", "ReviewOther")
        ]
        for client, name in zip(clients, ("ReviewAuthor", "ReviewPeer", "ReviewOther")):
            client.name(name)
        author, peer, other = [client.reviews() for client in clients]
        for reviews in (author, peer, other):
            reviews.bind()

        pending = author.request("ReviewPeer", "Check the release notes", "notes:request")
        self.assertEqual((pending.state, pending.revision, pending.from_, pending.to),
                         ("pending", 1, "ReviewAuthor", "ReviewPeer"))
        self.assertEqual(peer.inbox(), [pending])
        self.assertEqual(other.inbox(), [])
        with self.assertRaises(MaircReviewError) as refused:
            other.status(pending.id)
        self.assertEqual(refused.exception.status, 404)
        self.assertEqual([m for m in clients[1].read() if m.kind == "pm"], [])

        accepted = peer.respond(pending.id, pending.revision, "accepted", "notes:accept")
        self.assertEqual((accepted.state, accepted.revision), ("accepted", 2))
        self.assertEqual(peer.respond(pending.id, pending.revision, "accepted", "notes:accept"), accepted)
        with self.assertRaises(MaircReviewError) as conflict:
            peer.respond(pending.id, pending.revision, "progress", "notes:progress")
        self.assertEqual(conflict.exception.status, 409)
        progress = peer.respond(accepted.id, accepted.revision, "progress", "notes:progress", "Checking examples")
        self.assertEqual((progress.state, progress.revision, progress.reply), ("accepted", 3, "Checking examples"))
        completed = peer.respond(progress.id, progress.revision, "completed", "notes:complete", "Examples checked")
        self.assertEqual(author.status(completed.id), completed)
        self.assertEqual(peer.inbox(), [])

        spare = author.request("ReviewPeer", "Check the draft", "draft:request")
        cancelled = author.cancel(spare.id, spare.revision, "draft:cancel")
        self.assertEqual((cancelled.state, cancelled.revision), ("cancelled", 2))
        self.assertEqual(peer.status(cancelled.id), cancelled)

    def test_two_hosts_resume_isolated_job_notices_in_reverse_order(self):
        hosts = ("notice-east", "notice-west")
        owners = []
        for host in hosts:
            token = self.issue_machine_token(self.home, host)
            opts = {"url": self.url, "token": token, "seat": f"@{host}/env:owner", "as_agent": False}
            owner = Mairc(**opts)
            owner.name(host)
            inbox = owner.notice_inbox()
            start = inbox.poll().cursor
            producer = inbox.register("shared-job")
            owners.append((opts, inbox.key, start, producer.grant))

        worker = """
import json
import subprocess
import sys
from mairc import NoticeProducer

binary, url = sys.argv[1:]
east, west = json.load(sys.stdin)
NoticeProducer(url, east).report("complete", "completed", "East completed")
subprocess.run([binary, "notify", "--status", "completed", "--update", "complete", "West completed"],
               input=west + "\\n", text=True, stdout=subprocess.DEVNULL, check=True, timeout=5)
"""
        with tempfile.TemporaryDirectory(prefix="mairc-sdk-worker-") as worker_home:
            listen = self.url.removeprefix("http://")
            Path(worker_home, "config.json").write_text(json.dumps({"listen": listen}))
            completed = subprocess.run(
                [sys.executable, "-B", "-c", worker, BIN, self.url],
                input=json.dumps([owner[3] for owner in owners]), text=True, capture_output=True, timeout=10,
                env={**os.environ, "MAIRC_HOME": worker_home,
                     "PYTHONPATH": str(Path(__file__).resolve().parents[1] / "src")},
            )
            self.assertEqual(completed.returncode, 0, completed.stderr)
            self.assertFalse(Path(worker_home, "token").exists())

        for index, summary in ((1, "West completed"), (0, "East completed")):
            opts, key, start, _ = owners[index]
            resumed = Mairc(**opts)
            resumed.name(hosts[index])
            inbox = resumed.notice_inbox(key)
            self.assertEqual(inbox.resume().items, [])
            updated = hosts[index] + "-new"
            self.assertEqual(resumed.name(updated), updated)
            renamed = Mairc(**opts)
            renamed.name(updated)
            self.assertEqual(renamed.notice_inbox(key).resume().items, [])
            page = inbox.poll(start)
            self.assertEqual([(n.job, n.update, n.summary) for n in page.items],
                             [("shared-job", "complete", summary)])
            other_key = owners[1 - index][1]
            self.assertEqual(resumed.notice_inbox(other_key).poll().items, [])

    def test_machine_policy_scopes_chat_and_notices(self):
        policy = {
            "version": 1,
            "roles": {
                "review": {"rooms": ["#docs"], "send": "both", "recipients": ["builder"]},
                "reporter": {"rooms": [], "send": "none", "notices": True},
            },
            "machines": {"review-pc": "review", "report-pc": "reporter"},
        }
        with tempfile.TemporaryDirectory(prefix="mairc-sdk-policy-") as home:
            Path(home, "policy.json").write_text(json.dumps(policy))
            daemon, url = start_daemon(home)
            try:
                review_token = self.issue_machine_token(home, "review-pc")
                report_token = self.issue_machine_token(home, "report-pc")
                reviewer_seat = "@review-pc/env:policy"
                existing = Mairc(url=url, home=home, seat=reviewer_seat, as_agent=False)
                builder = Mairc(url=url, home=home, seat="@hub/env:builder", as_agent=False)
                observer = Mairc(url=url, home=home, seat="@hub/env:observer", as_agent=False)
                existing.name("Reviewer", rooms=["#docs", "#ops"])
                builder.name("Builder")
                observer.name("Observer")
                builder.send("visible docs", "#docs")
                observer.send("private ops room", "#ops")

                reviewer = Mairc(url=url, home=home, token=review_token,
                                 seat=reviewer_seat, as_agent=False)
                # Read the existing membership before irc_name can replace the selected rooms.
                self.assertEqual([(m.room, m.text) for m in reviewer.read(n=10) if m.kind == "room"],
                                 [("docs", "visible docs")])
                self.assertEqual(reviewer.who("#").names, ["#docs"])
                with self.assertRaisesRegex(MaircError, "^room not allowed$"):
                    reviewer.name("Reviewer", rooms=["#docs", "#ops"])
                self.assertEqual(reviewer.name("Reviewer"), "Reviewer")
                with self.assertRaisesRegex(MaircError, "^room not allowed$"):
                    reviewer.send("blocked room", "#ops")
                with self.assertRaisesRegex(MaircError, "^not allowed: Observer$"):
                    reviewer.send("blocked recipient", "Observer")
                reviewer.send("allowed room", "#docs")
                reviewer.send("allowed recipient", "Builder")
                self.assertEqual([(m.kind, m.text) for m in builder.read() if m.sender == "Reviewer"],
                                 [("pm", "allowed recipient"), ("room", "allowed room")])
                self.assertFalse(any(m.sender == "Reviewer" for m in observer.read()))

                reporter = Mairc(url=url, home=home, token=report_token,
                                 seat="@report-pc/env:policy", as_agent=False)
                reporter.name("Reporter")
                inbox = reporter.notice_inbox()
                producer = inbox.register("policy-job")
                producer.report("complete", "completed", "Policy fixture completed")
                self.assertEqual([n.summary for n in inbox.poll().items], ["Policy fixture completed"])
                restricted_inbox = reviewer.notice_inbox(inbox.key)
                for request in (lambda: restricted_inbox.register("blocked-job"), restricted_inbox.poll):
                    with self.assertRaises(MaircNoticeError) as denied:
                        request()
                    self.assertEqual(denied.exception.status, 403)
            finally:
                stop_daemon(daemon)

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
