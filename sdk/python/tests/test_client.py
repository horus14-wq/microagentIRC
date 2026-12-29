import json
import os
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from mairc import (
    Doing,
    Mairc,
    MaircConnectionError,
    MaircError,
    MaircEventsUnsupportedError,
    MaircNoticeError,
    MaircReviewError,
    MaircStructuredUnsupportedError,
    Message,
    MessageEnvelope,
    NoticeProducer,
    Review,
    Who,
    base_url,
    data_dir,
    default_seat,
    host_name,
    parent_chain,
    parse_lines,
    parse_who,
)

ENV = {"HOME": "/nonexistent"}


class FakeDaemon:
    """Records every request and answers with ``reply`` (status, headers, body) or the happy path."""

    def __init__(self, reply=None):
        self.seen = []
        self.sessions = 0
        fake = self

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                fake.seen.append({"headers": dict(self.headers), "body": None, "path": self.path})
                self.send_response(200)
                self.end_headers()

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                seen = {"headers": {k.lower(): v for k, v in self.headers.items()}, "body": body, "path": self.path}
                fake.seen.append(seen)
                answer = reply(seen) if reply else None
                if answer is None:
                    answer = fake.default(body)
                status, headers, out = answer
                data = b"" if out is None else json.dumps(out).encode()
                self.send_response(status)
                for k, v in headers.items():
                    self.send_header(k, v)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, format, *args):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        self.thread = threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True)
        self.thread.start()

    def default(self, body):
        if body["method"] == "initialize":
            self.sessions += 1
            return 200, {"Mcp-Session-Id": f"s{self.sessions}"}, {"jsonrpc": "2.0", "id": body["id"], "result": {}}
        if "id" not in body:
            return 202, {}, None
        text = "you are bob" if body["params"]["name"] == "irc_name" else "sent"
        return 200, {}, tool(body, text)

    def methods(self):
        return [s["body"]["method"] for s in self.seen]

    def close(self):
        self.server.shutdown()
        self.server.server_close()


def tool(body, text, is_error=False):
    result: dict = {"content": [{"type": "text", "text": text}]}
    if is_error:
        result["isError"] = True
    return {"jsonrpc": "2.0", "id": body["id"], "result": result}


class ClientTest(unittest.TestCase):
    def daemon(self, reply=None):
        d = FakeDaemon(reply)
        self.addCleanup(d.close)
        return d

    def test_initialize_notify_then_call(self):
        d = self.daemon()
        irc = Mairc(url=d.url + "/", token="t0k", seat="@pc/env:w", env=ENV, pids=[812, 640])
        self.assertEqual(irc.name("bob"), "bob")
        self.assertEqual(d.methods(), ["initialize", "notifications/initialized", "tools/call"])
        init, note, call = d.seen
        self.assertEqual(init["headers"]["authorization"], "Bearer t0k")
        self.assertEqual(init["headers"]["x-mairc-seat"], "@pc/env:w")
        self.assertEqual(init["headers"]["x-mairc-pids"], "812,640")
        self.assertNotIn("x-mairc-pids", call["headers"])
        self.assertNotIn("mcp-session-id", init["headers"])
        self.assertEqual(init["headers"]["accept"], "application/json")
        self.assertEqual(init["body"]["params"]["clientInfo"], {"name": "mairc-sdk-py", "version": "0.3.0rc3"})
        self.assertEqual(note["headers"]["mcp-session-id"], "s1")
        self.assertEqual(call["headers"]["mcp-session-id"], "s1")
        self.assertEqual(call["body"]["params"], {"name": "irc_name", "arguments": {"name": "bob"}})

    def test_process_chain_header(self):
        d = self.daemon()
        Mairc(url=d.url, token="t", seat="s", env=ENV, as_agent=False, pids=[5]).who()
        Mairc(url=d.url, token="t", seat="s", env=ENV).who()
        inits = [s for s in d.seen if s["body"].get("method") == "initialize"]
        self.assertNotIn("x-mairc-pids", inits[0]["headers"])
        if sys.platform != "win32":
            self.assertEqual(inits[1]["headers"]["x-mairc-pids"].split(",")[0], str(os.getppid()))

    def test_poll_does_not_fall_back_when_events_are_unsupported(self):
        def reply(seen):
            body = seen["body"]
            if body["method"] == "server/discover":
                return 400, {}, {"jsonrpc": "2.0", "id": body["id"],
                                 "error": {"code": -32601, "message": "method not found"}}
            return None

        d = self.daemon(reply)
        irc = Mairc(url=d.url, token="t", seat="s", env=ENV, as_agent=False)
        with self.assertRaisesRegex(MaircEventsUnsupportedError, "does not support MCP Events"):
            irc.poll_events("mairc.pm")
        self.assertEqual(d.methods(), ["initialize", "notifications/initialized", "server/discover"])
        self.assertEqual(d.seen[-1]["headers"]["mcp-method"], "server/discover")
        self.assertEqual(d.seen[-1]["headers"]["mcp-session-id"], "s1")

    def test_structured_send_checks_discovery_and_never_replays_after_session_loss(self):
        message = MessageEnvelope("handoff", "job-3", "queue-3", ref="notes.md")

        for version in (None, True, 1):
            with self.subTest(version=version):
                def reply(seen):
                    body = seen["body"]
                    if body["method"] == "server/discover":
                        result = {"resultType": "complete", "_meta": {"mairc/features": {"message": version}}}
                        return 200, {}, {"jsonrpc": "2.0", "id": body["id"], "result": result}
                    if body.get("params", {}).get("name") == "irc_send":
                        return 404, {}, None
                    return None

                daemon = self.daemon(reply)
                irc = Mairc(url=daemon.url, token="t", seat="s", env=ENV, as_agent=False)
                irc.name("bob")
                if type(version) is int:
                    with self.assertRaisesRegex(MaircConnectionError, "answered 404"):
                        irc.send_structured("take this", "ann", message)
                    self.assertEqual(daemon.methods(), [
                        "initialize", "notifications/initialized", "tools/call", "server/discover", "tools/call",
                    ])
                    sent = daemon.seen[-1]
                    self.assertEqual(sent["headers"]["mcp-protocol-version"], "2026-07-28")
                    self.assertEqual(sent["headers"]["mcp-name"], "irc_send")
                    self.assertEqual(sent["headers"]["mcp-session-id"], "s1")
                    self.assertEqual(sent["body"]["params"]["_meta"]["mairc/message"],
                                     {"v": 1, "kind": "handoff", "id": "job-3", "corr": "queue-3", "ref": "notes.md"})
                else:
                    with self.assertRaises(MaircStructuredUnsupportedError):
                        irc.send_structured("take this", "ann", message)
                    self.assertEqual(len(daemon.seen), 4)

    def test_poll_sets_modern_headers_and_rejects_a_malformed_page(self):
        def reply(seen):
            body = seen["body"]
            if body["method"] == "server/discover":
                result = {"resultType": "complete",
                          "capabilities": {"extensions": {"io.modelcontextprotocol/events": {}}}}
            elif body["method"] == "events/poll":
                result = {"resultType": "complete", "events": [], "cursor": "7",
                          "truncated": True, "hasMore": False, "nextPollMs": 2000}
                if body["params"].get("cursor") == "bad-page":
                    result["truncated"] = 1
            else:
                return None
            return 200, {}, {"jsonrpc": "2.0", "id": body["id"], "result": result}

        d = self.daemon(reply)
        irc = Mairc(url=d.url, token="t", seat="s", env=ENV, as_agent=False)
        page = irc.poll_events("mairc.room", cursor="expired", max_events=2, arguments={"room": "#team"})
        self.assertTrue(page.truncated)
        self.assertEqual(page.cursor, "7")
        poll = d.seen[-1]
        self.assertEqual(poll["headers"]["mcp-method"], "events/poll")
        self.assertEqual(poll["headers"]["mcp-name"], "mairc.room")
        self.assertEqual(poll["headers"]["mcp-protocol-version"], "2026-07-28")
        self.assertEqual(poll["headers"]["mcp-session-id"], "s1")
        params = poll["body"]["params"]
        self.assertEqual(params["arguments"], {"room": "#team"})
        self.assertEqual(params["maxEvents"], 2)
        self.assertEqual(params["_meta"]["io.modelcontextprotocol/clientCapabilities"],
                         {"extensions": {"io.modelcontextprotocol/events": {}}})
        with self.assertRaisesRegex(MaircConnectionError, "invalid page"):
            irc.poll_events("mairc.room", cursor="bad-page")
        self.assertEqual(d.methods().count("server/discover"), 1)

    def test_mcp_credentials_are_not_sent_to_redirects(self):
        target = self.daemon()
        for code in (302, 307):
            for method in ("initialize", "tools/call", "server/discover"):
                with self.subTest(code=code, method=method):
                    def redirect(seen):
                        if seen["body"].get("method") == method:
                            return code, {"Location": target.url + "/mcp"}, None
                        return None

                    d = self.daemon(redirect)
                    irc = Mairc(url=d.url, token="fixture-token", seat="s", env=ENV, as_agent=False)
                    with self.assertRaises(MaircConnectionError):
                        if method == "server/discover":
                            irc.poll_events("mairc.room")
                        else:
                            irc.name("bob")
                    redirected = d.seen[-1]
                    self.assertEqual(redirected["headers"]["authorization"], "Bearer fixture-token")
                    if method != "initialize":
                        self.assertEqual(redirected["headers"]["mcp-session-id"], "s1")
                    self.assertEqual(target.seen, [])

    def test_notice_credentials_are_not_sent_to_redirects_or_printed(self):
        target = self.daemon(lambda _seen: (200, {}, {"items": [], "cursor": 0}))
        d = self.daemon(lambda _seen: (307, {"Location": target.url + "/v1/notices"}, None))
        client = Mairc(url=d.url, token="fixture-token", seat="s", env=ENV, as_agent=False)
        inbox = client.notice_inbox("a" * 64)
        producer = NoticeProducer(d.url, "b" * 64)
        for invoke in (inbox.poll, producer.status):
            with self.assertRaises(MaircNoticeError) as caught:
                invoke()
            self.assertEqual(caught.exception.status, 307)
            for secret in ("a" * 64, "b" * 64, "fixture-token"):
                self.assertNotIn(secret, str(caught.exception))
        self.assertEqual(target.seen, [])
        self.assertEqual(d.seen[0]["headers"]["authorization"], "Bearer fixture-token")
        self.assertEqual(d.seen[0]["headers"]["x-mairc-inbox"], "a" * 64)
        self.assertEqual(d.seen[1]["headers"]["authorization"], "Notice " + "b" * 64)
        self.assertNotIn("x-mairc-inbox", d.seen[1]["headers"])
        self.assertNotIn("mcp-session-id", d.seen[1]["headers"])
        self.assertNotIn("a" * 64, repr(inbox))
        self.assertNotIn("b" * 64, repr(producer))
        self.assertEqual(d.seen[0]["body"], {"action": "poll", "cursor": 0})
        with self.assertRaises(MaircNoticeError):
            inbox.poll(12, wait_ms=3000)
        self.assertEqual(d.seen[2]["body"], {"action": "poll", "cursor": 12, "wait_ms": 3000})
        with self.assertRaises(ValueError):
            inbox.poll(wait_ms=3001)
        self.assertEqual(len(d.seen), 3)

    def test_resume_notices_uses_the_live_session_and_inbox_key(self):
        def reply(seen):
            if seen["body"].get("action") == "resume":
                if seen["headers"]["x-mairc-inbox"] == "a" * 64:
                    return 200, {}, {"items": [], "cursor": 0}
                return 404, {}, None
            return None

        daemon = self.daemon(reply)
        client = Mairc(url=daemon.url, token="fixture-token", seat="s", env=ENV, as_agent=False)
        inbox = client.notice_inbox("a" * 64)
        with self.assertRaisesRegex(MaircConnectionError, "call name before resuming"):
            inbox.resume()
        self.assertEqual(daemon.seen, [])
        client.name("bob")
        self.assertEqual(inbox.resume().items, [])
        request = daemon.seen[-1]
        self.assertEqual(request["body"], {"action": "resume"})
        self.assertEqual(request["headers"]["authorization"], "Bearer fixture-token")
        self.assertEqual(request["headers"]["mcp-session-id"], "s1")
        self.assertEqual(request["headers"]["x-mairc-inbox"], "a" * 64)
        with self.assertRaises(MaircNoticeError) as denied:
            client.notice_inbox("b" * 64).resume()
        self.assertEqual(denied.exception.status, 404)
        self.assertEqual(len(daemon.seen), 5)

    def test_review_bind_and_typed_operations(self):
        review_id = "c" * 32
        item = {"id": review_id, "from": "Alice", "to": "Bob", "text": "Review this change", "reply": "",
                "state": "pending", "revision": 1, "created_ms": 10, "updated_ms": 10, "deadline_ms": 100}

        def reply(seen):
            action = seen["body"].get("action")
            if action is None:
                return None
            return 200, {}, {"items": [] if action == "bind" else [item]}

        daemon = self.daemon(reply)
        client = Mairc(url=daemon.url, token="fixture-token", seat="s", env=ENV, as_agent=False)
        reviews = client.reviews("a" * 64)
        with self.assertRaisesRegex(MaircConnectionError, "call name before binding"):
            reviews.bind()
        with self.assertRaisesRegex(ValueError, "positive integer"):
            reviews.cancel(review_id, 0, "fixture:cancel")
        with self.assertRaisesRegex(ValueError, "one printable line"):
            reviews.request("Bob", "review\nnow", "fixture:request")
        with self.assertRaisesRegex(ValueError, "operation ID"):
            reviews.request("Bob", "Review this change", "")
        self.assertEqual(daemon.seen, [])

        client.name("bob")
        self.assertIsNone(reviews.bind())
        expected = Review(review_id, "Alice", "Bob", "Review this change", "pending", "", 1, 10, 10, 100)
        self.assertEqual(reviews.request("Bob", expected.text, "fixture:request"), expected)
        self.assertEqual(reviews.inbox(), [expected])
        self.assertEqual(reviews.status(review_id), expected)
        self.assertEqual(reviews.respond(review_id, 1, "accepted", "fixture:accept"), expected)
        self.assertEqual(reviews.respond(review_id, 2, "progress", "fixture:progress", "Checking fixtures"), expected)
        self.assertEqual(reviews.cancel(review_id, 3, "fixture:cancel"), expected)

        calls = daemon.seen[3:]
        self.assertEqual([call["body"] for call in calls], [
            {"action": "bind"},
            {"action": "request", "to": "Bob", "text": expected.text, "op": "fixture:request", "ttl": 3600},
            {"action": "inbox"},
            {"action": "status", "id": review_id},
            {"action": "respond", "id": review_id, "revision": 1, "state": "accepted", "op": "fixture:accept"},
            {"action": "respond", "id": review_id, "revision": 2, "state": "progress", "op": "fixture:progress",
             "text": "Checking fixtures"},
            {"action": "cancel", "id": review_id, "revision": 3, "op": "fixture:cancel"},
        ])
        for call in calls:
            self.assertEqual(call["path"], "/v1/reviews")
            self.assertEqual(call["headers"]["authorization"], "Bearer fixture-token")
            self.assertEqual(call["headers"]["x-mairc-review"], reviews.key)
            self.assertEqual(call["headers"].get("mcp-session-id"), "s1" if call is calls[0] else None)

    def test_reviews_refuse_redirects_and_expose_conflict_without_replaying(self):
        target = self.daemon(lambda _seen: (200, {}, {"items": []}))
        answers = iter([
            (307, {"Location": target.url + "/v1/reviews"}, None),
            (409, {}, {"key": "a" * 64}),
            (200, {}, {"items": [{"id": "not-a-review"}]}),
        ])
        daemon = self.daemon(lambda _seen: next(answers))
        reviews = Mairc(url=daemon.url, token="fixture-token", env=ENV, as_agent=False).reviews("a" * 64)
        for expected in (307, 409):
            with self.assertRaises(MaircReviewError) as refused:
                reviews.request("Bob", "Review this change", "fixture:request")
            self.assertEqual(refused.exception.status, expected)
            self.assertNotIn(reviews.key, str(refused.exception))
        with self.assertRaisesRegex(MaircConnectionError, "reviews: invalid response"):
            reviews.inbox()
        self.assertNotIn(reviews.key, repr(reviews))
        self.assertEqual(len(daemon.seen), 3)
        self.assertEqual(target.seen, [])

    def test_review_inbox_reads_a_large_page_with_a_bounded_response(self):
        text = "𐍈" * 128
        items = [
            {"id": f"{i:032x}", "from": "Alice", "to": "Bob", "text": text, "reply": text,
             "state": "accepted", "revision": 2, "created_ms": 10, "updated_ms": 12, "deadline_ms": 100}
            for i in range(100)
        ]
        pages = iter([{"items": items}, {"items": [], "padding": "x" * (512 * 1024)}])
        daemon = self.daemon(lambda _seen: (200, {}, next(pages)))
        reviews = Mairc(url=daemon.url, token="fixture-token", env=ENV, as_agent=False).reviews("a" * 64)
        self.assertEqual([item.text for item in reviews.inbox()], [text] * 100)
        with self.assertRaisesRegex(MaircConnectionError, "response exceeds size limit"):
            reviews.inbox()

    def test_send_arguments(self):
        d = self.daemon()
        irc = Mairc(url=d.url, token="t", seat="s", env=ENV)
        irc.send("hi")
        irc.send("hi", ["a", "b"])
        irc.send("hi", "c,d")
        irc.send("hi", [])
        args = [s["body"]["params"]["arguments"] for s in d.seen if s["body"]["method"] == "tools/call"]
        self.assertEqual(
            args, [{"text": "hi"}, {"text": "hi", "to": "a,b"}, {"text": "hi", "to": "c,d"}, {"text": "hi"}]
        )

    def test_private_send_requires_one_name_before_connecting(self):
        class FalsyName(str):
            def __bool__(self):
                return False

        d = self.daemon()
        irc = Mairc(url=d.url, token="t", seat="s", env=ENV)
        for to in (None, "", " ", "x", "Ann\n", " Ann", "#all", "ALL", "Irc", "room", "system", "#dev",
                   "Ann,Bob", [], ["Ann"], "a" * 25):
            with self.subTest(to=to), self.assertRaisesRegex(ValueError, "one agent name"):
                irc.send_private("sensitive", to=to)
        with self.assertRaises(TypeError):
            irc.send_private("Bob", "LGTM")
        self.assertFalse(d.seen)
        irc.send_private("review", to=FalsyName("Dana_2"))
        calls = [s["body"]["params"] for s in d.seen if s["body"]["method"] == "tools/call"]
        self.assertEqual(calls, [{"name": "irc_send", "arguments": {"text": "review", "to": "Dana_2"}}])

    def test_name_rooms(self):
        # mairc-ai1: rooms reach irc_name as "#a,#b"; the answer's rooms land in irc.rooms, and a send to a room
        # passes it as to.
        answers = iter(
            [
                "you are bob",
                "you are bob in #all #team, doing: parser bead",
                "you are bob",
                "you are bob, doing: x",
                "you are bob in #team",
            ]
        )

        def reply(s):
            b = s["body"]
            if b["method"] == "tools/call" and b["params"]["name"] == "irc_name":
                return 200, {}, tool(b, next(answers))
            return None

        d = self.daemon(reply)
        irc = Mairc(url=d.url, token="t", seat="s", env=ENV)
        self.assertEqual(irc.name("bob"), "bob")
        self.assertIsNone(irc.rooms)
        self.assertEqual(irc.name(doing="parser bead", rooms="#all,#team"), "bob")
        self.assertEqual(irc.rooms, ["#all", "#team"])
        self.assertEqual(irc.name(rooms=""), "bob")
        self.assertEqual(irc.rooms, ["#all"])
        self.assertEqual(irc.name(doing="x"), "bob")
        self.assertEqual(irc.rooms, ["#all"])
        self.assertEqual(irc.name(rooms=["#team"]), "bob")
        self.assertEqual(irc.rooms, ["#team"])
        irc.send("hi", "#team", topic=True)
        args = [s["body"]["params"]["arguments"] for s in d.seen if s["body"]["method"] == "tools/call"]
        self.assertEqual(
            args,
            [
                {"name": "bob"},
                {"doing": "parser bead", "rooms": "#all,#team"},
                {"rooms": ""},
                {"doing": "x"},
                {"rooms": "#team"},
                {"text": "hi", "to": "#team", "topic": True},
            ],
        )

    def test_refusal_is_mairc_error_with_exact_text(self):
        d = self.daemon(
            lambda s: (200, {}, tool(s["body"], "cooldown 25s", True)) if s["body"]["method"] == "tools/call" else None
        )
        irc = Mairc(url=d.url, token="t", seat="s", env=ENV)
        with self.assertRaises(MaircError) as cm:
            irc.send("hi")
        self.assertEqual(str(cm.exception), "cooldown 25s")

    def test_404_initializes_again_with_old_session(self):
        state = {"forgot": False}

        def reply(s):
            if s["body"]["method"] == "tools/call" and not state["forgot"]:
                state["forgot"] = True
                return 404, {}, None
            return None

        d = self.daemon(reply)
        Mairc(url=d.url, token="t", seat="s", env=ENV).send("hi")
        self.assertEqual(
            d.methods(),
            [
                "initialize",
                "notifications/initialized",
                "tools/call",
                "initialize",
                "notifications/initialized",
                "tools/call",
            ],
        )
        self.assertEqual(d.seen[3]["headers"]["mcp-session-id"], "s1")
        self.assertEqual(d.seen[5]["headers"]["mcp-session-id"], "s2")

    def test_401_reads_token_file_again(self):
        home = Path(tempfile.mkdtemp(prefix="mairc-sdk-"))
        (home / "token").write_text("old\n")
        d = self.daemon(lambda s: (401, {}, None) if s["headers"]["authorization"] != "Bearer new" else None)
        irc = Mairc(url=d.url, home=home, seat="s", env=ENV)
        (home / "token").write_text("new\n")
        irc.send("hi")
        self.assertEqual(d.seen[0]["headers"]["authorization"], "Bearer old")
        self.assertEqual(d.seen[-1]["headers"]["authorization"], "Bearer new")

    def test_401_with_given_token_is_not_retried(self):
        d = self.daemon(lambda s: (401, {}, None))
        irc = Mairc(url=d.url, token="t", seat="s", env=ENV)
        with self.assertRaisesRegex(MaircConnectionError, "401"):
            irc.send("hi")
        self.assertEqual(len(d.seen), 1)

    def test_uses_seat_the_daemon_gives(self):
        def reply(s):
            if s["body"]["method"] == "initialize":
                return (
                    200,
                    {"Mcp-Session-Id": "x", "X-Mairc-Seat": "@pc/cwd:/w#0011aabb"},
                    {"jsonrpc": "2.0", "id": s["body"]["id"], "result": {}},
                )
            return None

        d = self.daemon(reply)
        irc = Mairc(url=d.url, token="t", seat="@pc/cwd:/w", env=ENV)
        irc.send("hi")
        self.assertEqual(irc.seat, "@pc/cwd:/w#0011aabb")

    def test_unreachable_daemon(self):
        d = FakeDaemon()
        d.close()
        irc = Mairc(url=d.url, token="t", seat="s", env=ENV)
        with self.assertRaisesRegex(MaircConnectionError, "unavailable"):
            irc.who()

    def test_nothing_new_and_nobody_yet(self):
        def reply(s):
            b = s["body"]
            if b["method"] == "tools/call":
                return 200, {}, tool(b, "nothing new" if b["params"]["name"] == "irc_read" else "nobody yet")
            return None

        d = self.daemon(reply)
        irc = Mairc(url=d.url, token="t", seat="s", env=ENV)
        self.assertEqual(irc.read(), [])
        self.assertEqual(irc.who(), Who([], 0))

    def test_read_and_who_arguments(self):
        def reply(s):
            b = s["body"]
            if b["method"] != "tools/call":
                return None
            if b["params"]["name"] == "irc_who":
                return 200, {}, tool(b, "Ann (tests, 3m)\nbob\n+12 more")
            return 200, {}, tool(b, "pm: 2 older messages dropped\npm Dave: hi\nroom ann: yo")

        d = self.daemon(reply)
        irc = Mairc(url=d.url, token="t", seat="s", env=ENV)
        cases = [
            ((), {}, {}),
            ((5,), {}, {"n": 5}),
            ((), {"skip": 10}, {"skip": 10}),
            ((3,), {"skip": 6}, {"n": 3, "skip": 6}),
            ((), {"skip": -1}, {"skip": -1}),  # the daemon treats it as 0
        ]
        for pos, kw, want in cases:
            with self.subTest(pos=pos, kw=kw):
                got = irc.read(*pos, **kw)
                self.assertEqual(d.seen[-1]["body"]["params"], {"name": "irc_read", "arguments": want})
                self.assertEqual(
                    got,
                    [
                        Message("notice", None, "2 older messages dropped", "pm: 2 older messages dropped", "pm"),
                        Message("pm", "Dave", "hi", "pm Dave: hi"),
                        Message("room", "ann", "yo", "room ann: yo", room="all"),
                    ],
                )
                self.assertEqual([m.notice for m in got], [True, False, False])
        with self.assertRaises(TypeError):
            irc.read(3, 6)  # skip is keyword-only
        for prefix, want in [(None, {}), ("an", {"prefix": "an"}), ("", {"prefix": ""})]:
            with self.subTest(prefix=prefix):
                self.assertEqual(irc.who(prefix), Who(["Ann", "bob"], 12, {"Ann": Doing("tests", "3m")}))
                self.assertEqual(d.seen[-1]["body"]["params"], {"name": "irc_who", "arguments": want})

    def test_private_cooldown_names_the_recipient(self):
        d = self.daemon(
            lambda s: (
                (200, {}, tool(s["body"], "cooldown 25s: Dave", True)) if s["body"]["method"] == "tools/call" else None
            )
        )
        irc = Mairc(url=d.url, token="t", seat="s", env=ENV)
        with self.assertRaises(MaircError) as cm:
            irc.send("hi", ["ann", "dave"])
        self.assertEqual(str(cm.exception), "cooldown 25s: Dave")


class PureTest(unittest.TestCase):
    def test_parent_chain(self):
        tree = {50: 40, 40: 30, 30: 1, 9: 8, 8: 9}
        self.assertEqual(parent_chain(50, tree.get), [50, 40, 30])
        self.assertEqual(parent_chain(70, tree.get), [70])
        self.assertEqual(parent_chain(9, tree.get), [9, 8])
        self.assertEqual(len(parent_chain(1000, lambda p: p - 1)), 16)
        if sys.platform != "win32":
            chain = parent_chain()
            self.assertEqual(chain[0], os.getppid())
            self.assertTrue(1 <= len(chain) <= 16)

    def test_parse_lines(self):
        cases = [
            ("nothing new", []),
            ("pm bob: hi", [Message("pm", "bob", "hi", "pm bob: hi")]),
            ("room ann: a: b", [Message("room", "ann", "a: b", "room ann: a: b", room="all")]),
            (
                "room: 4 earlier lines skipped\nroom Bob: x",
                [
                    Message(
                        "notice", None, "4 earlier lines skipped", "room: 4 earlier lines skipped", "room", room="all"
                    ),
                    Message("room", "Bob", "x", "room Bob: x", room="all"),
                ],
            ),
            # mairc-ai1: a room other than #all is named after the kind, for lines, topics and notices.
            (
                "topic #team ann: parser\nroom #team: 12 earlier lines skipped\nroom #team owl@spoke1: a: b",
                [
                    Message("topic", "ann", "parser", "topic #team ann: parser", room="team"),
                    Message(
                        "notice",
                        None,
                        "12 earlier lines skipped",
                        "room #team: 12 earlier lines skipped",
                        "room",
                        room="team",
                    ),
                    Message("room", "owl", "a: b", "room #team owl@spoke1: a: b", machine="spoke1", room="team"),
                ],
            ),
            ("pm: 3 more, irc_read", [Message("notice", None, "3 more, irc_read", "pm: 3 more, irc_read", "pm")]),
            (
                "pm: 1 older message dropped",
                [Message("notice", None, "1 older message dropped", "pm: 1 older message dropped", "pm")],
            ),
            # "pm" is a valid name: its lines are a sender's, not notices.
            ("room pm: hi", [Message("room", "pm", "hi", "room pm: hi", room="all")]),
            ("pm room: x", [Message("pm", "room", "x", "pm room: x")]),
            # Not a form the daemon sends: kept whole, never dropped.
            ("hello", [Message("notice", None, "hello", "hello")]),
            (
                "topic ann: goal: ship rc5\nroom ann: goal: ship rc5",
                [
                    Message("topic", "ann", "goal: ship rc5", "topic ann: goal: ship rc5", room="all"),
                    Message("room", "ann", "goal: ship rc5", "room ann: goal: ship rc5", room="all"),
                ],
            ),
            # A line from another machine names it after the sender (mairc-dem).
            (
                "pm owl@spoke1: hi\ntopic ann@hub-2.lan: goal: x\nroom bob: y",
                [
                    Message("pm", "owl", "hi", "pm owl@spoke1: hi", machine="spoke1"),
                    Message("topic", "ann", "goal: x", "topic ann@hub-2.lan: goal: x", machine="hub-2.lan", room="all"),
                    Message("room", "bob", "y", "room bob: y", room="all"),
                ],
            ),
        ]
        for text, want in cases:
            with self.subTest(text=text):
                self.assertEqual(parse_lines(text), want)

    def test_message_notice(self):
        self.assertTrue(Message("notice", None, "x", "pm: x", "pm").notice)
        self.assertFalse(Message("pm", "bob", "x", "pm bob: x").notice)
        self.assertIsNone(Message("pm", "bob", "x", "pm bob: x").about)

    def test_parse_who(self):
        cases = [
            ("nobody yet", Who([], 0)),
            ("", Who([], 0)),
            ("bob", Who(["bob"], 0)),
            ("Ann\nbob", Who(["Ann", "bob"], 0)),
            ("ann\nbob\n+12 more", Who(["ann", "bob"], 12)),
            ("ann\n+1 more", Who(["ann"], 1)),
            # Names that only look like the tail: "more" is a valid name, and "+x" is not a count.
            ("ann\nmore", Who(["ann", "more"], 0)),
            ("more", Who(["more"], 0)),
            (
                "bob (store migration, 3m)\nann\ncy (reviews, then (maybe) docs, 47h)\n+2 more",
                Who(
                    ["bob", "ann", "cy"],
                    2,
                    {"bob": Doing("store migration", "3m"), "cy": Doing("reviews, then (maybe) docs", "47h")},
                ),
            ),
            (
                "topic ann: goal: ship rc5\nann\n+1 more",
                Who(["ann"], 1, {}, Message("topic", "ann", "goal: ship rc5", "topic ann: goal: ship rc5", room="all")),
            ),
            (
                "topic ann: goal\nnobody yet",
                Who([], 0, {}, Message("topic", "ann", "goal", "topic ann: goal", room="all")),
            ),
            (
                "topic ann@spoke1: goal\nann",
                Who(
                    ["ann"],
                    0,
                    {},
                    Message("topic", "ann", "goal", "topic ann@spoke1: goal", machine="spoke1", room="all"),
                ),
            ),
            # mairc-ai1: a room's members under its topic; "#" lists the rooms with their member counts.
            (
                "topic #team ann: parser\nann (tests, 3m)",
                Who(
                    ["ann"],
                    0,
                    {"ann": Doing("tests", "3m")},
                    Message("topic", "ann", "parser", "topic #team ann: parser", room="team"),
                ),
            ),
            ("#all 120\n#team 7\n+2 more", Who(["#all", "#team"], 2, room_counts={"#all": 120, "#team": 7})),
            # An agent named "topic", with or without a status, is a name.
            ("topic (store: x, 3m)\ntopic", Who(["topic", "topic"], 0, {"topic": Doing("store: x", "3m")})),
        ]
        for text, want in cases:
            with self.subTest(text=text):
                self.assertEqual(parse_who(text), want)

    def test_host_name(self):
        cases = [
            ("BuildBox", "buildbox"),
            ("  my_host.local ", "my-host.local"),
            ("", "unknown"),
            ("   ", "unknown"),
            ("héllo", "h-llo"),
            ("a" * 70, "a" * 63),
        ]
        for raw, want in cases:
            with self.subTest(raw=raw):
                self.assertEqual(host_name(raw), want)

    def test_default_seat(self):
        self.assertEqual(default_seat({"MAIRC_SEAT": "w", "TMUX_PANE": "%1"}, "PC", "/x"), "@pc/env:w")
        self.assertEqual(default_seat({"TMUX_PANE": "%1"}, "PC", "/x"), "@pc/tmux:%1")
        self.assertEqual(default_seat({}, "PC", "/x"), "@pc/cwd:/x")
        # identity.Seat keeps 191 bytes, then "~" and the first 8 hex characters of sha256("cwd:/" + 300 "a").
        self.assertEqual(default_seat({}, "pc", "/" + "a" * 300), "@pc/cwd:/" + "a" * 186 + "~2051bd8e")
        self.assertEqual(default_seat({}, "pc", "/é"), "@pc/cwd:/\u00c3\u00a9")

    def test_data_dir(self):
        self.assertEqual(data_dir({"MAIRC_HOME": "/m", "XDG_DATA_HOME": "/x"}, "linux", "/h"), Path("/m"))
        self.assertEqual(data_dir({"XDG_DATA_HOME": "/x", "HOME": "/h"}, "linux", "/h"), Path("/x/mairc"))
        self.assertEqual(data_dir({"HOME": "/h"}, "linux", "/h"), Path("/h/.local/share/mairc"))
        self.assertEqual(data_dir({}, "darwin", "/Users/a"), Path("/Users/a/Library/Application Support/mairc"))
        self.assertEqual(data_dir({"LOCALAPPDATA": "C:\\L"}, "win32", ""), Path("C:\\L", "mairc"))

    def test_base_url(self):
        home = Path(tempfile.mkdtemp(prefix="mairc-sdk-"))
        self.assertEqual(base_url({}, home), "http://127.0.0.1:4747")
        self.assertEqual(base_url({"MAIRC_LISTEN": "127.0.0.1:5000"}, home), "http://127.0.0.1:5000")
        (home / "config.json").write_text('{"listen":"127.0.0.1:6000"}')
        self.assertEqual(base_url({"MAIRC_LISTEN": "127.0.0.1:5000"}, home), "http://127.0.0.1:6000")

    def test_base_url_takes_hub_over_listen(self):
        home = Path(tempfile.mkdtemp(prefix="mairc-sdk-"))
        (home / "config.json").write_text('{"listen":"127.0.0.1:6000","hub":"https://hub.tail1.ts.net/"}')
        self.assertEqual(base_url({"MAIRC_LISTEN": "127.0.0.1:5000"}, home), "https://hub.tail1.ts.net")
        (home / "config.json").write_text('{"listen":"127.0.0.1:6000","hub":""}')
        self.assertEqual(base_url({}, home), "http://127.0.0.1:6000")


if __name__ == "__main__":
    unittest.main()
