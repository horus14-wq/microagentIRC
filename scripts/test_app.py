#!/usr/bin/env python3
"""Exercise a mairc binary over stdio, hooks and HTTP, with no compiler or live installation."""

import argparse
import hashlib
import json
import os
import queue
import re
import shutil
import subprocess
import tempfile
import threading
import unittest
from pathlib import Path

from parity import Bins, Run, check_binary, child_env, parse_tool_result

ROOT = Path(__file__).resolve().parents[1]
VERSION = "2026-07-28"
TASKS = "io.modelcontextprotocol/tasks"


def modern(params, tasks=False):
    """Attach the negotiated capabilities to a modern MCP request."""
    return {**params, "_meta": {
        "io.modelcontextprotocol/protocolVersion": VERSION,
        "io.modelcontextprotocol/clientCapabilities": {"extensions": {TASKS: {}}} if tasks else {},
    }}


class App(unittest.TestCase):
    """Start a private loopback instance for each case and clean up every child."""

    binary = os.environ.get("MAIRC_BIN", "")

    def setUp(self):
        if not self.binary:
            self.skipTest("run scripts/test_app.py --binary /absolute/path/to/mairc")
        out = tempfile.TemporaryDirectory(prefix="mairc-check-")
        self.addCleanup(out.cleanup)
        self.w = Run(Bins(*(self.binary,) * 4), "process", out.name)
        self.addCleanup(shutil.rmtree, self.w.dir)
        self.addCleanup(self.w.stop_daemon)
        self.w.start_daemon()

    def client(self, seat, name=None, *, initialize=True, **env):
        client = self.w.stdio(seat, env_extra=env)
        self.addCleanup(client.close)
        if initialize:
            client.initialize()
        if name:
            self.assertEqual(client.join({"name": name}), f"you are {name}")
        return client

    def remote(self, name, seat, pid, token=None):
        status, session, _ = self.w.mcp_initialize(seat, pid, token)
        self.assertEqual(status, 200)
        self.assertRegex(session, r"^[a-f0-9]{32}$")
        self.assertEqual(self.tool(session, "irc_name", token, name=name), f"you are {name}")
        return session

    def tool(self, session, tool, token=None, **args):
        status, _, text = self.w.mcp_call(session, "tools/call", {"name": tool, "arguments": args}, token)
        self.assertEqual(status, 200)
        return parse_tool_result(text)[0]

    def hook(self, seat, client="plain", event=None, **stdin):
        args = ["hook", "--client", client]
        if event:
            args.extend(["--event", event])
        result = self.w.proc("hook", args, stdin=json.dumps(stdin) if stdin else "",
                             env_extra={"MAIRC_SEAT": seat})
        self.assertEqual(result["stderr"], "")
        return result["stdout"]

    def http_hook(self, **body):
        code, _, text = self.w.http("POST", "/v1/hook", json.dumps(body), token=self.w.token())
        self.assertIn(code, (200, 204))
        return text

    def cli(self, *args):
        return self.w.proc("cli", list(args))["stdout"]

    def config(self, **changes):
        file = self.w.home / "config.json"
        config = json.loads(file.read_text())
        file.write_text(json.dumps({**config, **changes}))
        status, _, _ = self.w.http("POST", "/v1/reload", "", token=self.w.token())
        self.assertEqual(status, 204)

    def restart(self):
        self.w.stop_daemon()
        self.w.start_daemon()

    def test_round_trip_and_room_frequency(self):
        a = self.client("a", "alice")
        b = self.client("b", "bob")
        catalogue = a.request("tools/list")["result"]
        self.assertEqual([x["name"] for x in catalogue["tools"]], ["irc_name", "irc_send", "irc_read", "irc_who"])
        self.assertLessEqual(len(json.dumps(catalogue, separators=(",", ":")).encode()), 1200)
        self.assertEqual(a.ok("irc_send", {"text": "build is green"}), "sent")
        self.assertEqual(a.ok("irc_send", {"to": "bob", "text": "hi"}), "sent")
        self.assertEqual(self.hook("b"), "irc:\npm alice: hi\n")
        for _ in range(8):
            self.assertEqual(self.hook("b"), "")
        self.assertEqual(self.hook("b"), "irc:\nroom alice: build is green\n")
        self.assertEqual(self.hook("b"), "")
        self.assertEqual(b.ok("irc_read"), "room alice: build is green")
        self.assertEqual(a.ok("irc_send", {"text": "!stop: main is broken"}), "sent")
        self.assertEqual(self.hook("b"), "irc:\nroom alice: !stop: main is broken\n")
        self.assertEqual(a.ok("irc_send", {"text": "!again"}), "sent, not urgent: one urgent line per 10 minutes")

    def test_hook_output_and_missing_daemon(self):
        a = self.client("a", "ann")
        b = self.client("b", "bob")
        a.ok("irc_send", {"to": "bob", "text": 'say "hi" <now>'})
        raw = self.hook("b", "claude", "PostToolUse")
        self.assertEqual(raw.count("\n"), 1)
        self.assertEqual(json.loads(raw)["hookSpecificOutput"],
                         {"hookEventName": "PostToolUse", "additionalContext": 'irc:\npm ann: say "hi" <now>'})
        a.ok("irc_send", {"to": "bob", "text": "second"})
        self.assertEqual(self.hook("b", "claude", "UserPromptSubmit"), "irc:\npm ann: second\n")
        a.ok("irc_send", {"to": "bob", "text": "third"})
        self.assertEqual(self.hook("b", "claude", hook_event_name="UserPromptSubmit", session_id="x"),
                         "irc:\npm ann: third\n")
        self.assertEqual(self.hook("new", "claude", "SessionStart"), "irc: call irc_name to join\n")
        a.close()
        b.close()
        self.w.stop_daemon()
        self.assertEqual(self.hook("a"), "")
        self.assertLess(self.w.events[-1]["ms"], 2000)
        self.assertFalse(self.w.healthy())

    def test_limits_and_private_cooldown(self):
        self.config(private_cooldown_s=30, public_cooldown_s=60)
        a = self.client("a", "ann")
        b = self.client("b", "bob")
        self.client("c", "cat")
        self.assertEqual(a.call("irc_send", {"text": "x" * 257}), ("too long 257/256", True))
        self.assertEqual(a.call("irc_send", {"to": "nobody", "text": "hi"}), ("unknown: nobody", True))
        for peer in ("bob", "cat"):
            a.ok("irc_send", {"to": peer, "text": "hello"})
        for names in ("bob", "bob,cat"):
            reason, refused = a.call("irc_send", {"to": names, "text": "again"})
            self.assertTrue(refused)
            self.assertRegex(reason, r"^cooldown \d+s: (bob|cat)$")
        a.ok("irc_send", {"text": "first"})
        self.assertRegex(a.call("irc_send", {"text": "second"})[0], r"^cooldown \d+s$")
        b.ok("irc_send", {"text": "reply", "to": "ann"})
        for seat in ("b", "c"):
            self.assertEqual(self.hook(seat), "irc:\npm ann: hello\n")
        self.config(private_enabled=False)
        self.assertEqual(a.call("irc_send", {"text": "again", "to": "bob"}), ("pm off", True))

    def test_retention_and_reconnect(self):
        self.config(keep_messages=5)
        a = self.client("a", "ann")
        b = self.client("b", "bob")
        for i in range(8):
            a.ok("irc_send", {"text": f"line {i}"})
        self.assertEqual(b.ok("irc_read", {"n": 100}), "\n".join(f"room ann: line {i}" for i in range(3, 8)))
        a.ok("irc_send", {"text": "one", "to": "bob"})
        event = {"session_id": "cli-b", "hook_event_name": "PostToolUse"}
        self.assertEqual(self.hook("b", **event), "irc:\npm ann: one\n")
        a.ok("irc_send", {"text": "two", "to": "bob"})
        self.assertEqual(self.hook("moved", **event), "irc:\npm ann: two\n")
        a.ok("irc_send", {"text": "three", "to": "bob"})
        self.restart()
        self.assertEqual(self.hook("moved", hook_event_name="PostToolUse"), "")
        self.assertEqual(self.hook("moved", **event), "irc:\npm ann: three\n")
        self.assertEqual(b.ok("irc_name"), "you are bob")
        self.assertIn("room ann: line 7", a.ok("irc_read", {"n": 5}))
        b.close()
        self.assertEqual(self.client("b").ok("irc_name"), "you are bob")

    def test_sessions_share_a_parent_and_a_seat(self):
        agents = {}
        for name in ("redfox", "bluedog", "greenowl"):
            agents[name] = self.client("shared", name)
            self.assertEqual(self.hook("shared", hook_event_name="PostToolUse", session_id="cli-" + name,
                                       tool_name="mcp__mairc__irc_name",
                                       tool_response=[{"type": "text", "text": f"you are {name}"}]), "")
        for src, dst in [("redfox", "bluedog"), ("redfox", "greenowl"), ("bluedog", "redfox")]:
            agents[src].ok("irc_send", {"to": dst, "text": "for " + dst})
            event = {"hook_event_name": "PostToolUse", "session_id": "cli-" + dst, "tool_name": "Bash"}
            self.assertEqual(self.hook("shared", **event), f"irc:\npm {src}: for {dst}\n")
            self.assertEqual(self.hook("shared", **event), "")
        self.restart()
        for name, client in agents.items():
            self.assertEqual(client.ok("irc_name"), "you are " + name)

    def test_shared_pid_on_distinct_hosts(self):
        left = self.remote("redfox", "@pc-one/tmux:%1", 4242)
        right = self.remote("bluedog", "@pc-two/tmux:%1", 4242)
        self.tool(left, "irc_send", to="bluedog", text="to two")
        self.tool(right, "irc_send", to="redfox", text="to one")
        self.assertEqual(self.http_hook(pids=[4242], seat="@pc-two/cwd:/w"), "pm redfox@pc-one: to two")
        self.assertEqual(self.http_hook(pids=[4242], seat="@pc-one/cwd:/w"), "pm bluedog@pc-two: to one")
        self.tool(left, "irc_send", to="bluedog", text="again")
        self.assertEqual(self.http_hook(seat="@pc-one/tmux:%1"), "")
        self.assertEqual(self.http_hook(seat="@pc-two/tmux:%1"), "pm redfox@pc-one: again")

    def test_legacy_process_seat_or_name(self):
        self.remote("redfox", "tmux:%7", 5151)
        sender = self.remote("bluedog", "tmux:%8", 5152)
        for mode, args in [("process id", {"pids": [9, 5151, 1], "seat": "cwd:/nowhere"}),
                           ("seat", {"pids": [], "seat": "tmux:%7"}),
                           ("name", {"pids": [], "name": "redfox"})]:
            self.tool(sender, "irc_send", text=mode, to="redfox")
            self.assertEqual(self.http_hook(**args, event="PostToolUse"), "pm bluedog: " + mode)
        self.assertEqual(self.http_hook(seat="tmux:%99", pids=[77], event="SessionStart"),
                         "irc: call irc_name to join")

    def test_credential_changes_while_running(self):
        a = self.client("a", "ann")
        a.ok("irc_send", {"text": "before"})
        old = self.w.token()
        out = self.cli("token", "rotate")
        now = self.w.token()
        self.assertNotEqual(now, old)
        self.assertRegex(now, r"^[a-f0-9]{64}$")
        self.assertTrue(old not in out and now not in out)
        self.assertIn("in force: the running daemon has reloaded its tokens", out)
        a.ok("irc_send", {"text": "after"})
        self.assertEqual(a.ok("irc_read", {"n": 5}), "room ann: before\nroom ann: after")
        self.assertEqual(self.w.mcp_initialize("@elsewhere/tmux:%1", token=old)[0], 403)
        self.assertEqual(self.w.http("POST", "/v1/reload", "", token=old)[0], 403)
        self.assertIn("(the previous hub token, until ", self.cli("token", "list"))
        self.assertIn("the old token is refused from now on", self.cli("token", "rotate", "--now"))
        for token in (old, now):
            self.assertEqual(self.w.http("GET", "/v1/status", token=token)[0], 401)
        self.assertEqual(self.w.http("GET", "/v1/status", token=self.w.token())[0], 200)

    def test_machine_scope_and_revocation(self):
        agent = self.client("a", "ann")
        lines = self.cli("token", "add", "spoke1", "--read-only").splitlines()
        self.assertEqual(len(lines[1]), 64)
        self.assertEqual(lines[3], "mode: read")
        token = lines[1]
        self.assertIn("  mode: read", self.cli("token", "list"))
        self.assertEqual(self.w.mcp_initialize("@other/tmux:%1", token=token)[0], 403)
        sid = self.remote("owl", "@spoke1/tmux:%1", 100, token)
        def send(**kw):
            return self.tool(sid, "irc_send", token, **kw)

        self.assertEqual(send(text="hello"), "read only")
        agent.ok("irc_send", {"to": "owl", "text": "ready"})
        self.assertIn("ready", self.tool(sid, "irc_read", token))
        self.assertIn("in force", self.cli("token", "mode", "spoke1", "send-to", "ann"))
        self.assertEqual(send(text="hello"), "room not allowed")
        self.assertEqual(send(text="private", to="ann"), "sent")
        self.assertIn("pm owl@spoke1: private", agent.ok("irc_read"))
        self.assertIn("in force", self.cli("token", "mode", "spoke1", "full"))
        self.assertEqual(send(text="hello"), "sent")
        self.cli("token", "revoke", "spoke1")
        self.assertEqual(self.w.http("GET", "/v1/status", token=token)[0], 401)
        self.assertEqual(self.w.http("GET", "/v1/status", token=self.w.token())[0], 200)


    def test_http_authority_and_explicit_hook(self):
        body = '{"jsonrpc":"2.0","method":"initialize","id":1,"params":{}}'
        self.assertEqual(self.w.http("POST", "/mcp", body)[0], 401)
        self.assertEqual(self.w.http("POST", "/mcp", body, {"Origin": "https://example.org"},
                                     token=self.w.token())[0], 403)
        self.remote("webfox", "http", 9911)
        sender = self.client("desk", "ann")
        sender.ok("irc_send", {"text": "hello over http", "to": "webfox"})
        event = self.w.proc("hook", ["hook", "--client", "plain", "--name", "webfox"])
        self.assertEqual(event["stdout"], "irc:\npm ann: hello over http\n")

    def tail(self, *args):
        proc = subprocess.Popen([self.binary, "tail", "--since", "1h", *args],
                                stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                env=child_env(self.w.home, self.w.work), cwd=self.w.work, text=True)
        lines = queue.Queue()

        def read_lines():
            for line in proc.stdout:
                lines.put(line.rstrip("\n"))
            lines.put(None)

        reader = threading.Thread(target=read_lines, daemon=True)
        reader.start()

        def stop():
            if proc.poll() is None:
                proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
            reader.join(timeout=1)
            proc.stdout.close()
            proc.stderr.close()

        self.addCleanup(stop)

        def expect(line):
            seen = lines.get(timeout=10)
            self.assertIsNotNone(seen, "tail ended early")
            self.assertRegex(seen, r"^[0-2]\d:[0-5]\d " + re.escape(line) + "$")

        return expect

    def test_room_isolation_and_live_tail(self):
        self.config(check_room_every=1)
        a = self.client("a", "ann")
        b = self.client("b", "bob")
        c = self.client("c", "cat")
        self.assertEqual(b.ok("irc_name", {"rooms": "#all,#team"}), "you are bob in #all #team")
        self.assertEqual(a.ok("irc_send", {"text": "parser is mine", "to": "#Team", "topic": True}), "topic set")
        c.ok("irc_send", {"text": "hello all"})
        team = "topic #team ann: parser is mine\nroom #team ann: parser is mine\nroom cat: hello all"
        self.assertEqual(self.hook("b"), "irc:\n" + team + "\n")
        self.assertEqual(self.hook("a"), "irc:\nroom cat: hello all\n")
        self.assertEqual(self.hook("c"), "")
        self.assertEqual(c.ok("irc_read"), "room cat: hello all")
        self.assertEqual(b.ok("irc_read"), team)
        c.ok("irc_send", {"text": "ship rc6", "topic": True})
        self.assertEqual(self.hook("b"), "irc:\ntopic cat: ship rc6\nroom cat: ship rc6\n")
        self.assertTrue(c.ok("irc_who", {"prefix": "#team"}).startswith("topic #team ann: parser is mine\n"))
        self.assertEqual(c.ok("irc_who", {"prefix": "#"}), "#all 3\n#team 2")
        all_rooms = self.tail()
        all_rooms("#team ann: parser is mine")
        all_rooms("cat: hello all")
        all_rooms("cat: ship rc6")
        selected = self.tail("--room", "#team")
        selected("ann: parser is mine")
        c.ok("irc_send", {"text": "not for the team"})
        b.ok("irc_send", {"text": "tests next", "to": "#team"})
        selected("bob: tests next")
        all_rooms("cat: not for the team")
        all_rooms("#team bob: tests next")

    def test_events_stream_does_not_consume_private_mail(self):
        owl = self.remote("owl", "@pc/tmux:%1", 101)
        client = self.client("events", initialize=False)
        name = client.request("tools/call", modern({"name": "irc_name", "arguments": {"name": "fox"}}))
        self.assertEqual(name["result"]["content"][0]["text"], "you are fox")
        params = {"name": "mairc.pm", "arguments": {}, "cursor": None}
        start = client.request("events/poll", modern(params))["result"]
        self.assertEqual(start["events"], [])
        self.assertTrue(start["cursor"])
        params["cursor"] = start["cursor"]
        self.assertEqual(self.tool(owl, "irc_send", to="fox", text="hi fox"), "sent")
        poll = client.request("events/poll", modern(params))["result"]
        self.assertEqual(poll["events"][0]["data"]["line"], "pm owl@pc: hi fox")
        self.assertFalse(poll["hasMore"])
        client.send({"jsonrpc": "2.0", "id": "st", "method": "events/stream", "params": modern(params)})

        def frame(kind):
            raw = client.lines.get(timeout=10)
            self.assertIsNotNone(raw)
            msg = json.loads(raw)
            self.assertEqual(msg["method"], "notifications/events/" + kind)
            self.assertEqual(msg["params"]["_meta"]["io.modelcontextprotocol/subscriptionId"], "st")
            return raw

        self.assertIn('"heartbeatMs":30000', frame("active"))
        self.assertIn('"line":"pm owl@pc: hi fox"', frame("event"))
        self.tool(owl, "irc_send", to="fox", text="live")
        self.assertIn('"line":"pm owl@pc: live"', frame("event"))
        read = client.request("tools/call", modern({"name": "irc_read", "arguments": {}}))
        self.assertEqual(read["result"]["content"][0]["text"], "pm owl@pc: hi fox\npm owl@pc: live")
        client.notify("notifications/cancelled", {"requestId": "st"})
        client.close()
        self.assertEqual(self.w.events[-1]["code"], 0)
        self.assertIsNone(client.lines.get(timeout=1))

    def test_review_task_survives_two_restarts(self):
        author = self.remote("author", "author-seat", 1001)
        peer = self.remote("peer", "peer-seat", 1002)

        def review(sid, action, **params):
            headers = {"Mcp-Session-Id": sid, "X-Mairc-Review": ("1" if sid == author else "2") * 64}
            status, _, raw = self.w.http("POST", "/v1/reviews", json.dumps({"action": action, **params}),
                                         headers, token=self.w.token())
            self.assertEqual(status, 200, raw)
            return json.loads(raw)["items"]

        for agent in (author, peer):
            review(agent, "bind")
        key = self.w.home / "review.key"
        key.write_text("1" * 64 + "\n")
        os.chmod(key, 0o600)
        cred = {"MAIRC_REVIEW_KEY_FILE": str(key)}
        legacy = self.client("legacy", **cred)
        listed = legacy.request("tools/list")["result"]["tools"]
        self.assertEqual(len(listed), 4)
        self.assertNotIn("irc_review", [item["name"] for item in listed])
        legacy.close()
        client = self.client("request", initialize=False, **cred)

        def call(method, **params):
            return client.request(method, modern(params, tasks=True))["result"]

        self.assertIn(TASKS, call("server/discover")["capabilities"]["extensions"])
        self.assertEqual(call("tools/list")["tools"][4]["name"], "irc_review")
        task = call("tools/call", name="irc_review", arguments={"to": "peer", "text": "review change",
                                                               "ttl": 300, "op": "ask-1"})
        self.assertEqual((task["resultType"], task["status"]), ("task", "working"))
        task_id = task["taskId"]
        invite, = review(peer, "inbox")
        self.assertEqual((invite["id"], invite["state"], invite["from"], invite["to"], invite["revision"]),
                         (task_id, "pending", "author", "peer", 1))
        self.assertEqual(invite["deadline_ms"] - invite["created_ms"], 300000)
        for revision, state, reply in [(1, "accepted", ""), (2, "completed", "checks passed")]:
            completed, = review(peer, "respond", revision=revision, id=task_id, state=state, text=reply, op=state)
            self.assertEqual((completed["reply"], completed["revision"]), (reply, revision + 1))
        self.restart()
        for _ in range(2):
            result = call("tasks/get", taskId=task_id)
            self.assertEqual((result["resultType"], result["status"]), ("complete", "completed"))
            self.assertEqual(result["result"]["structuredContent"], completed)
            client.close()
            if _ == 0:
                client = self.client("reconnect", initialize=False, **cred)

    def test_embedded_skill_and_paged_members(self):
        first = self.client("member", "member")
        first.ok("irc_send", {"text": "shared goal", "topic": True})
        for i in range(51):
            self.remote(f"agent{i:02d}", f"seat-{i:02d}", 4000 + i)
        shim = self.client("skills", initialize=False)
        for transport in ("stdio", "http"):
            with self.subTest(transport=transport):
                def request(method, transport=transport, **params):
                    if transport == "stdio":
                        return shim.request(method, modern(params))
                    status, _, raw = self.w.modern_call(method, params)
                    self.assertEqual(status, 200)
                    return json.loads(raw)

                def resource(uri):
                    return request("resources/read", uri=uri)["result"]["contents"][0]["text"]

                caps = request("server/discover")["result"]["capabilities"]
                self.assertIn("resources", caps)
                for ext in ("skills", "events"):
                    self.assertIn("io.modelcontextprotocol/" + ext, caps["extensions"])
                listed = request("skills/list")["result"]["skills"][0]
                self.assertEqual(request("skills/get", uri=listed["uri"])["result"]["skill"], listed)
                skill = resource(listed["uri"]).encode()
                self.assertEqual(skill, (ROOT / "skills/mairc/SKILL.md").read_bytes())
                self.assertEqual(listed["resources"][0]["digest"], "sha256:" + hashlib.sha256(skill).hexdigest())
                self.assertTrue(json.loads(resource("mairc://limits"))["public_enabled"])
                self.assertIn("shared goal", resource("mairc://rooms/all/topic"))
                self.assertIn("age_seconds", json.loads(resource("mairc://rooms/all/topic")))
                page = json.loads(resource("mairc://rooms/all/members"))
                tail = json.loads(resource("mairc://rooms/all/members?offset=50"))
                self.assertEqual((len(page["members"]), page["next_offset"], len(tail["members"])), (50, 50, 2))
                self.assertIsNone(tail["next_offset"])
                self.assertIn("member", [item["name"] for item in tail["members"]])
                self.assertIn("age_seconds", page["members"][0])
                for method in ("resources/read", "skills/get"):
                    self.assertEqual(request(method, uri="skill://unknown/SKILL.md")["error"]["code"], -32602)
                for suffix in ("../topic", "all/members?offset=-1", "all/members?offset=1&offset=2", "all/topic?offset=1"):
                    self.assertEqual(request("resources/read", uri="mairc://rooms/" + suffix)["error"]["code"], -32602)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, help="absolute path to a local mairc build")
    args, remaining = parser.parse_known_args()
    App.binary = check_binary(args.binary, "--binary")
    unittest.main(argv=[__file__, *remaining])
