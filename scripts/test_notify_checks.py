"""Fake-only tests for scripts/notify_checks.py: no daemon, no network, no real homes."""

import argparse
import contextlib
import importlib.util
import io
import json
import os
import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
SPEC = importlib.util.spec_from_file_location("notify_checks", Path(__file__).with_name("notify_checks.py"))
nc = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = nc
SPEC.loader.exec_module(nc)

from mairc import Mairc, MaircError  # noqa: E402

TEST_LOG = """\
   Compiling mairc v0.1.0
    Finished `test` profile [unoptimized] target(s) in 1m 36s
running 5 tests
test chat::tests::cooldown_names_the_longest ... FAILED
test chat::tests::policy_ok ... ok
test store::tests::bindings_move ... FAILED
test store::tests::agents_rebind ... ok
test coord::tests::notice_ok ... ignored

failures:

---- chat::tests::cooldown_names_the_longest stdout ----
thread 'chat::tests::cooldown_names_the_longest' panicked at src/chat.rs:9:9:
assertion `left == right` failed

---- store::tests::bindings_move stdout ----
thread 'store::tests::bindings_move' panicked at src/store.rs:1:1:
assertion failed

test result: FAILED. 2 passed; 2 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.10s
"""

CLIPPY_LOG = """\
error: function `keys` is never used
  --> src/chat/mod.rs:10:5
   |
10 | fn keys() {}
   | ^^^^^^^^^^^

error: this function has too many arguments (9/7)
   --> src/install/clis.rs:42:1
    |
error: could not compile `mairc` (lib) due to 2 previous errors
"""

GREEN_LOG = """\
test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s
"""

MALICIOUS_LOG = """\
test ../../etc::passwd ... FAILED
test chat::tests::ok_path ... FAILED
test evil\x1b[31m::name ... FAILED
test a::b::c<script> ... FAILED
\x00\x01 binary junk
test result: FAILED. 1 passed; 99 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
"""

EVIL_CLIPPY_LOG = """\
error: bad
  --> src/../../etc/passwd.rs:1:1
error: bad
  --> /abs/path/evil.rs:2:3
error: bad
   --> src/\xff\xfe/bad name.rs:4:5
error: could not compile `mairc` due to 3 previous errors
"""


def write_log(tmp: Path, text: str, name: str = "check.log") -> Path:
    """Create a disposable log fixture in the supplied test directory."""
    path = tmp / name
    path.write_text(text, encoding="utf-8")
    return path


def run_main(argv, send=None):
    """Capture both streams and return the status without a shell."""
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = nc.main(argv, send=send)
    return code, out.getvalue(), err.getvalue()


class ParseTest(unittest.TestCase):
    """Exercise log formats including truncated, successful and hostile input."""

    def test_test_log_counts_and_modules(self):
        """Count distinct failed tests even when Cargo repeats them."""
        report = nc.parse_test_log(TEST_LOG)
        self.assertEqual(report.kind, "test")
        self.assertEqual((report.passed, report.failed, report.ignored), (2, 2, 1))
        self.assertEqual(report.modules, ["chat::tests", "store::tests"])

    def test_test_log_ignores_ok_and_ignored(self):
        """A clean report has no eligible owner."""
        report = nc.parse_test_log(GREEN_LOG)
        self.assertEqual((report.failed, report.modules), (0, []))

    def test_clippy_log_modules_and_error_count(self):
        """Collapse a directory module to its Rust import path."""
        report = nc.parse_clippy_log(CLIPPY_LOG)
        self.assertEqual(report.kind, "clippy")
        self.assertEqual(report.errors, 2)
        self.assertEqual(report.modules, ["chat", "install::clis"])

    def test_clippy_error_count_falls_back_to_error_lines(self):
        """Handle truncated output without the final Cargo summary."""
        report = nc.parse_clippy_log("error: one\n  --> src/a.rs:1:1\nerror[E0308]: two\n")
        self.assertEqual(report.errors, 2)
        self.assertEqual(report.modules, ["a"])

    def test_detect_kind_and_unknown(self):
        """Reject an unrelated build log before choosing a parser."""
        self.assertEqual(nc.detect_kind(TEST_LOG), "test")
        self.assertEqual(nc.detect_kind(CLIPPY_LOG), "clippy")
        self.assertIsNone(nc.detect_kind("just some build output\n"))
        self.assertIsNone(nc.parse_log("no markers", "auto"))

    def test_malicious_test_log_yields_only_valid_modules(self):
        """Drop paths with invalid characters even in the last segment."""
        report = nc.parse_test_log(MALICIOUS_LOG)
        self.assertEqual(report.modules, ["chat::tests"])
        self.assertEqual(report.failed, 99)  # counts are reported, modules are not trusted

    def test_malicious_clippy_log_yields_no_modules(self):
        """Ignore absolute paths and traversals outside the source tree."""
        report = nc.parse_clippy_log(EVIL_CLIPPY_LOG)
        self.assertEqual(report.modules, [])
        self.assertEqual(report.errors, 3)


class Routing(unittest.TestCase):
    """Check the mapping from validated module prefixes to private recipients."""

    def test_run_id_is_opaque_stable_and_validated(self):
        """Keep the public identifier short and independent of the file path."""
        rid = nc.run_id(b"log bytes")
        self.assertRegex(rid, r"^run-[0-9a-f]{12}$")
        self.assertEqual(rid, nc.run_id(b"log bytes"))
        self.assertNotEqual(rid, nc.run_id(b"other bytes"))
        self.assertNotIn("log", rid.split("-", 1)[1])

    def test_route_and_agent_validation(self):
        """Reject invalid names, reserved words and room destinations."""
        self.assertEqual(nc.route_arg("chat=Chatty"), ("chat", "Chatty"))
        for bad in [
            "noequals",
            "=Agent",
            "chat=",
            "chat=all",
            "chat=room",
            "9bad=Agent",
            "chat=bad name",
            "chat=a" * 30 + "=Agent",
        ]:
            with self.assertRaises(argparse.ArgumentTypeError, msg=bad):
                nc.route_arg(bad)
        with self.assertRaises(argparse.ArgumentTypeError):
            nc.check_module("../etc")
        with self.assertRaises(argparse.ArgumentTypeError):
            nc.check_agent("#room")

    def test_routes_file_both_shapes_and_opt_out(self):
        """Accept flat or nested routes and validate each configured name."""
        with TemporaryDirectory() as tmp:
            flat = Path(tmp) / "flat.json"
            flat.write_text(json.dumps({"chat": "Chatty", "store": "Storey"}))
            routes, opt = nc.load_routes_file(flat)
            self.assertEqual(routes, [("chat", "Chatty"), ("store", "Storey")])
            self.assertEqual(opt, set())
            bad = Path(tmp) / "bad.json"
            bad.write_text(json.dumps({"bad module": "Agent"}))
            with self.assertRaises(SystemExit):
                nc.load_routes_file(bad)
            nested = Path(tmp) / "nested.json"
            nested.write_text(json.dumps({"routes": {"store": "Storey"}, "opt_out": ["Quiet"]}))
            routes, opt = nc.load_routes_file(nested)
            self.assertEqual(routes, [("store", "Storey")])
            self.assertEqual(opt, {"Quiet"})
            bad = Path(tmp) / "bad.json"
            bad.write_text("[1,2]")
            with self.assertRaises(SystemExit):
                nc.load_routes_file(bad)

    def test_longest_prefix_wins_and_unrouted_counted(self):
        """Give a specific owner precedence over a broader route."""
        report = nc.Report(kind="test", modules=["install::clis", "install::json", "store::x", "other::y"])
        grouped, unrouted = nc.group_failures(
            report, [("install", "A"), ("install::clis", "B"), ("store", "C")]
        )
        self.assertEqual(grouped, {"A": ["install"], "B": ["install::clis"], "C": ["store"]})
        self.assertEqual(unrouted, 1)

    def test_notice_is_fixed_shape_and_bounded(self):
        """Mark truncated lists without exceeding the message limit."""
        report = nc.Report(kind="test", passed=290, failed=26, ignored=1)
        many = [f"mod{i:02d}::sub::tests" for i in range(40)]
        text = nc.notice_text(report, "run-0123456789ab", 101, many)
        self.assertLessEqual(len(text), 256)
        self.assertTrue(text.startswith("check test run-0123456789ab: exit 101, 26 failed of 317 tests: "))
        self.assertIn("+", text)  # overflow marked, never silently dropped
        short = nc.notice_text(nc.Report(kind="clippy", errors=64), "run-0123456789ab", 1, ["chat"])
        self.assertEqual(short, "check clippy run-0123456789ab: exit 1, 64 errors: chat")


class Main(unittest.TestCase):
    """Exercise the command with a private state file and captured deliveries."""

    def setUp(self):
        """Give each test its own check result and empty delivery ledger."""
        self.tmp = TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.log = write_log(self.dir, TEST_LOG)
        self.state = self.dir / "sent.json"
        self.sent = []

    def tearDown(self):
        """Remove temporary logs and state even after failed assertions."""
        self.tmp.cleanup()

    def send(self, text, to):
        """Record the intended recipient and body without making a request."""
        self.sent.append((to, text))

    def args(self, *extra):
        """Keep the failed check status and spool location fixed across retries."""
        return ["--log", str(self.log), "--exit-code", "101", "--state-file", str(self.state), *extra]

    def test_dry_run_sends_nothing_and_preserves_exit(self):
        """Leave no delivery record during preview."""
        code, out, _ = run_main(
            self.args("--route", "chat=Chatty", "--route", "store=Storey"), send=self.send
        )
        self.assertEqual(code, 101)
        self.assertEqual(self.sent, [])
        self.assertIn("dry-run", out)
        self.assertIn("run-", out)
        self.assertFalse(self.state.exists())

    def test_send_one_notice_per_owner_and_suppress_repeat(self):
        """Record successful owners and skip them on the next invocation."""
        argv = self.args("--send", "--route", "chat=Chatty", "--route", "store=Storey")
        code, out, _ = run_main(argv, send=self.send)
        self.assertEqual(code, 101)
        self.assertEqual([to for to, _ in self.sent], ["Chatty", "Storey"])
        for _, text in self.sent:
            self.assertLessEqual(len(text), 256)
            self.assertIn("check test run-", text)
            self.assertNotIn("panicked", text)
            self.assertNotIn("/", text)
        code, out, _ = run_main(argv, send=self.send)
        self.assertEqual(code, 101)
        self.assertEqual(len(self.sent), 2)  # same run id: suppressed, no resend
        self.assertIn("suppressed", out)

    def test_different_log_is_a_different_run(self):
        """Treat a changed report as independently deliverable."""
        argv = self.args("--send", "--route", "chat=Chatty")
        run_main(argv, send=self.send)
        other = write_log(self.dir, TEST_LOG + "\n# rerun\n", "check2.log")
        argv[argv.index(str(self.log))] = str(other)
        run_main(argv, send=self.send)
        self.assertEqual(len(self.sent), 2)

    def test_opt_out_and_env_off(self):
        """Honor global and per-recipient switches even when sending is requested."""
        argv = self.args("--send", "--route", "chat=Chatty", "--route", "store=Storey", "--opt-out", "Storey")
        run_main(argv, send=self.send)
        self.assertEqual([to for to, _ in self.sent], ["Chatty"])
        self.sent.clear()
        fresh = self.dir / "sent2.json"
        argv[argv.index(str(self.state))] = str(fresh)
        with patch.dict(os.environ, {"NOTIFY_CHECKS_OFF": "1"}):
            code, out, _ = run_main(argv, send=self.send)
        self.assertEqual(code, 101)
        self.assertEqual(self.sent, [])
        self.assertIn("off", out)

    def test_send_failure_preserves_check_exit(self):
        """Keep failed deliveries eligible for retry without quoting daemon responses."""

        def boom(text, to):
            raise MaircError("cooldown 42s")

        argv = self.args("--send", "--route", "chat=Chatty")
        code, out, err = run_main(argv, send=boom)
        self.assertEqual(code, 101)
        self.assertIn("MaircError", err)
        self.assertNotIn("cooldown", err)
        self.assertFalse(self.state.exists())  # failed sends are not recorded

    def test_messages_contain_only_configured_prefixes(self):
        """Never disclose a log-derived module suffix that resembles a valid identifier."""
        self.log.write_text(TEST_LOG.replace("chat::tests", "chat::private_identifier"))
        argv = self.args("--send", "--route", "chat=Chatty", "--route", "store=chATTy")
        _, out, _ = run_main(argv, send=self.send)
        self.assertEqual(len(self.sent), 1)
        self.assertTrue(self.sent[0][1].endswith("chat, store"))
        self.assertNotIn("private_identifier", self.sent[0][1] + out)
        run_main(self.args("--send", "--route", "chat=chatty"), send=self.send)
        self.assertEqual(len(self.sent), 1)

    def test_success_opt_out_and_missing_log(self):
        """Check case-insensitive exclusions and preserve exit codes for unusable logs."""
        argv = self.args("--send", "--route", "chat=Chatty", "--opt-out", "chatty")
        self.assertEqual(run_main(argv, send=self.send)[0], 101)
        green = self.args("--send", "--route", "chat=Chatty")
        green[green.index("101")] = "0"
        self.assertEqual(run_main(green, send=self.send)[0], 0)
        self.log.unlink()
        self.assertEqual(run_main(argv, send=self.send)[0], 101)
        self.assertEqual(self.sent, [])

    def test_warnings_do_not_notify_an_unrelated_owner(self):
        """Use source locations attached to errors alone."""
        self.log.write_text("warning: old\n  --> src/store.rs:1:1\n" + CLIPPY_LOG)
        run_main(self.args("--send", "--route", "store=Storey", "--route", "chat=Chatty"), send=self.send)
        self.assertEqual([to for to, _ in self.sent], ["Chatty"])

    def test_unrecognized_log_and_no_failures(self):
        """Skip unrelated output and clean test runs."""
        junk = write_log(self.dir, "total garbage\n", "junk.log")
        argv = self.args("--route", "chat=Chatty")
        argv[argv.index(str(self.log))] = str(junk)
        code, _, err = run_main(argv, send=self.send)
        self.assertEqual(code, 101)
        self.assertIn("unrecognized", err)
        green = write_log(self.dir, GREEN_LOG, "green.log")
        argv[argv.index(str(junk))] = str(green)
        code, out, _ = run_main(argv, send=self.send)
        self.assertEqual(code, 101)
        self.assertIn("no failing modules", out)
        self.assertEqual(self.sent, [])

    def test_routes_file_and_unrouted_reported(self):
        """Count unmatched failures without inventing a destination."""
        routes = self.dir / "routes.json"
        routes.write_text(json.dumps({"routes": {"chat": "Chatty"}, "opt_out": []}))
        argv = self.args("--send", "--routes", str(routes))
        code, out, _ = run_main(argv, send=self.send)
        self.assertEqual(code, 101)
        self.assertEqual([to for to, _ in self.sent], ["Chatty"])
        self.assertIn("unrouted", out)


class FakeTransport:
    """A scripted MCP endpoint: initialize, initialized notice, tools/call."""

    def __init__(self, fail_tool: str | None = None):
        """Optionally reject one tool to simulate a daemon refusal."""
        self.calls = []
        self.fail_tool = fail_tool

    def __call__(self, url, headers, body, timeout):
        """Record SDK requests and return the next protocol response."""
        req = json.loads(body)
        self.calls.append((dict(headers), req))
        method = req.get("method")
        rid = req.get("id")
        if method == "initialize":
            return SimpleNamespace(
                status=200,
                headers={"mcp-session-id": "s1"},
                body=json.dumps({"jsonrpc": "2.0", "id": rid, "result": {}}).encode(),
            )
        if method == "notifications/initialized":
            return SimpleNamespace(status=202, headers={}, body=b"")
        if method == "tools/call":
            name = req["params"]["name"]
            if name == self.fail_tool:
                return SimpleNamespace(
                    status=200,
                    headers={},
                    body=json.dumps(
                        {
                            "jsonrpc": "2.0",
                            "id": rid,
                            "result": {
                                "content": [{"type": "text", "text": "cooldown 42s"}],
                                "isError": True,
                            },
                        }
                    ).encode(),
                )
            return SimpleNamespace(
                status=200,
                headers={},
                body=json.dumps(
                    {"jsonrpc": "2.0", "id": rid, "result": {"content": [{"type": "text", "text": "sent"}]}}
                ).encode(),
            )
        return SimpleNamespace(status=200, headers={}, body=b"{}")


class SdkPath(unittest.TestCase):
    """The real SDK in code mode with a fake transport: pids go out, no name() call."""

    def test_code_mode_send_private_without_name(self):
        """Use process ancestry without renaming the sender or fetching mail."""
        transport = FakeTransport()
        client = Mairc(
            url="http://fake.invalid",
            token="t",
            seat="@test/env:x",
            home="/nonexistent",
            as_agent=True,
            pids=[4321, 1],
            env={},
            transport=transport,
        )
        client.send_private("check test run-x: exit 1", to="Chatty")
        init_headers, _ = transport.calls[0]
        self.assertEqual(
            {k.lower() for k in init_headers},
            {"authorization", "content-type", "accept", "x-mairc-seat", "x-mairc-pids"},
        )
        self.assertEqual(init_headers["X-Mairc-Pids"], "4321,1")
        tool_calls = [req for _, req in transport.calls if req.get("method") == "tools/call"]
        self.assertEqual(len(tool_calls), 1)
        self.assertEqual(tool_calls[0]["params"]["name"], "irc_send")
        self.assertEqual(
            tool_calls[0]["params"]["arguments"], {"text": "check test run-x: exit 1", "to": "Chatty"}
        )
        self.assertFalse(any(req.get("params", {}).get("name") == "irc_name" for _, req in transport.calls))

    def test_deliver_is_fail_open(self):
        """Convert an SDK refusal to an unsuccessful delivery."""
        transport = FakeTransport(fail_tool="irc_send")
        client = Mairc(
            url="http://fake.invalid",
            token="t",
            seat="@test/env:x",
            home="/nonexistent",
            as_agent=True,
            pids=[1],
            env={},
            transport=transport,
        )
        with contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertFalse(nc.deliver("Chatty", "hi", lambda text, to: client.send_private(text, to=to)))
        self.assertIn("MaircError", err.getvalue())


if __name__ == "__main__":
    unittest.main()
