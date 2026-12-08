import json
import os
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from mairc import (
    Mairc,
    MaircConnectionError,
    MaircError,
    Message,
    base_url,
    data_dir,
    default_seat,
    host_name,
    parent_chain,
    parse_lines,
)

ENV = {"HOME": "/nonexistent"}


class FakeDaemon:
    """Records every request and answers with ``reply`` (status, headers, body) or the happy path."""

    def __init__(self, reply=None):
        self.seen = []
        self.sessions = 0
        fake = self

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                seen = {"headers": {k.lower(): v for k, v in self.headers.items()}, "body": body}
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
        self.assertEqual(init["body"]["params"]["clientInfo"], {"name": "mairc-sdk-py", "version": "0.1.0"})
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
        self.assertEqual(irc.who(), [])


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
            ("room ann: a: b", [Message("room", "ann", "a: b", "room ann: a: b")]),
            (
                "room: 4 earlier lines skipped\nroom Bob: x",
                [
                    Message("notice", "", "room: 4 earlier lines skipped", "room: 4 earlier lines skipped"),
                    Message("room", "Bob", "x", "room Bob: x"),
                ],
            ),
            ("pm: 3 more, irc_read", [Message("notice", "", "pm: 3 more, irc_read", "pm: 3 more, irc_read")]),
        ]
        for text, want in cases:
            with self.subTest(text=text):
                self.assertEqual(parse_lines(text), want)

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
