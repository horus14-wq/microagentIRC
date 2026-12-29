"""Exercise the one-shot PM example without sleeping or opening an inbox."""

import contextlib
import importlib.util
import io
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, call, patch

from mairc import Mairc, MaircConnectionError

if __package__:
    from .test_e2e import BIN, start_daemon, stop_daemon
else:
    from test_e2e import BIN, start_daemon, stop_daemon

PATH = Path(__file__).resolve().parents[1] / "examples" / "wait_for_pm.py"
SPEC = importlib.util.spec_from_file_location("wait_for_pm", PATH)
example = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(example)


def page(cursor, events=(), more=False, gap=False):
    return SimpleNamespace(cursor=cursor, events=events, has_more=more, truncated=gap, next_poll_ms=2000)


class WaitForPMTest(unittest.TestCase):
    def run_wait(self, *pages):
        client = Mock(spec=Mairc)
        client.poll_events.side_effect = pages
        with patch.object(example, "time") as clock, contextlib.redirect_stdout(io.StringIO()) as output:
            elapsed = [0.0]
            clock.monotonic.side_effect = lambda: elapsed[0]
            clock.sleep.side_effect = lambda seconds: elapsed.__setitem__(0, elapsed[0] + seconds)
            result = example.wait_for_pm(client, "alice", 3)
        client.read.assert_not_called()
        client.name.assert_not_called()
        return result, output.getvalue(), client.poll_events.call_args_list, elapsed[0]

    def test_advances_across_empty_filtered_pages_without_exposing_content(self):
        result, output, calls, elapsed = self.run_wait(page("2"), page("3", more=True), page("4", ["private"]))
        self.assertEqual((result, output, elapsed), (0, "MAIRC_WAIT_ARMED\nMAIRC_PM_AVAILABLE\n", 2))
        self.assertEqual(calls, [
            call("mairc.pm", arguments={"sender": "alice"}),
            call("mairc.pm", arguments={"sender": "alice"}, cursor="2"),
            call("mairc.pm", arguments={"sender": "alice"}, cursor="3"),
        ])

    def test_timeout_and_incomplete_results_are_not_messages(self):
        result, output, _, elapsed = self.run_wait(page("2"), page("2"))
        self.assertEqual((result, output, elapsed), (1, "MAIRC_WAIT_ARMED\nMAIRC_WAIT_TIMEOUT\n", 3))
        for incomplete in [page("5", gap=True), page(None), MaircConnectionError("private")]:
            result, output, _, _ = self.run_wait(incomplete)
            self.assertEqual(result, 2)
            self.assertNotIn("MAIRC_PM_AVAILABLE", output)
            self.assertNotIn("private", output)

    @unittest.skipUnless(Path(BIN).is_file(), "set MAIRC_BIN to exercise a real daemon")
    def test_only_selected_sender_wakes_and_both_pms_remain_unread(self):
        with TemporaryDirectory() as home:
            daemon, url = start_daemon(home)
            try:
                reader, other, alice = [
                    Mairc(home=home, url=url, seat=f"@test/env:{who}", as_agent=False)
                    for who in ("reader", "other", "alice")
                ]
                reader.name("reader")
                other.name("other")
                alice.name("Alice")
                with patch.object(example, "time") as clock, contextlib.redirect_stdout(io.StringIO()) as output:
                    clock.monotonic.return_value = 0
                    senders = iter((other, alice))
                    clock.sleep.side_effect = lambda _: next(senders).send("private", to="reader")
                    result = example.wait_for_pm(reader, "alice", 10)
                self.assertEqual(clock.sleep.call_count, 2)
                self.assertEqual((result, output.getvalue()), (0, "MAIRC_WAIT_ARMED\nMAIRC_PM_AVAILABLE\n"))
                self.assertEqual([m.sender for m in reader.read() if m.kind == "pm"], ["other", "Alice"])
                self.assertFalse(reader.read())
            finally:
                stop_daemon(daemon)
