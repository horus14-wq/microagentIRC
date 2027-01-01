"""Verify child supervision and rejection before HTTP transport."""

import os
import shutil
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

from mairc import Mairc, MaircConnectionError, MaircError, MessageEnvelope, NoticeProducer, ProtectedClient


class ProtectedTest(unittest.TestCase):
    def setUp(self):
        env = patch.dict(os.environ, MAIRC_MANAGED_CLI="bot", MAIRC_CONVERSATION_ID="stable", MAIRC_PRIVATE="required")
        env.start()
        self.addCleanup(env.stop)
        home = tempfile.TemporaryDirectory()
        self.addCleanup(home.cleanup)
        self.binary = Path(home.name) / "mairc"
        shutil.copyfile(Path(__file__).with_name("protected_child.py"), self.binary)
        self.binary.chmod(0o700)

    def test_http_disabled_even_with_env_override_or_late_policy(self):
        transport = Mock()
        with patch.dict(os.environ, {}, clear=True):
            old = Mairc(env={}, token="fixture", transport=transport)
            producer = NoticeProducer("http://127.0.0.1:1", "0" * 64)
            for key in ("MAIRC_PRIVATE", "MAIRC_CONVERSATION_ID", "MAIRC_MANAGED_CLI", "MAIRC_DELEGATE"):
                with self.assertRaises(MaircConnectionError):
                    Mairc(env={key: ""}, token="fixture")
        with self.assertRaises(MaircConnectionError):
            Mairc(env={}, token="fixture")
        with self.assertRaises(MaircConnectionError):
            old.send("hello", "Brook")
        with patch("urllib.request.build_opener") as opener, self.assertRaises(MaircConnectionError):
            producer.report("one", "progress", "hello")
        transport.assert_not_called()
        opener.assert_not_called()

    def test_invalid_profile(self):
        with patch("subprocess.Popen") as spawn:
            with self.assertRaises(MaircConnectionError):
                ProtectedClient("mairc")
            for key in ("MAIRC_PRIVATE", "MAIRC_CONVERSATION_ID", "MAIRC_MANAGED_CLI"):
                with patch.dict(os.environ, {key: ""}), self.assertRaises(MaircConnectionError):
                    ProtectedClient(self.binary)
            spawn.assert_not_called()

    @unittest.skipIf(os.name == "nt", "POSIX fixture executable")
    def test_remote_display_labels_are_not_local_addresses(self):
        """Keep a local namesake distinct when a protected sender is remote."""
        with patch.dict(os.environ, MAIRC_CONVERSATION_ID="paired"), ProtectedClient(self.binary) as client:
            paired, local, remote = client.read()
            self.assertEqual([paired.sender, local.sender, remote.sender], [
                "Brook [pair west]", "Brook", "Brook [remote 11111111111111111111111111111111]",
            ])
            for item in (paired, remote):
                self.assertEqual((item.kind, item.text, item.machine), ("pm", "hello", None))
                assert item.sender is not None
                with self.assertRaises(ValueError):
                    client.send_private("hello", to=item.sender)
            client.send_private("hello", to="Brook")

    @unittest.skipIf(os.name == "nt", "POSIX fixture executable")
    def test_protected_calls(self):
        for delegate in (True, False):
            with ProtectedClient(self.binary, delegate=delegate) as client:
                if delegate:
                    with self.assertRaises(MaircError):
                        client.name("Other")
                self.assertEqual(client.name(None if delegate else "Ember"), "Ember")
                for dest in ("", "#all", "Brook,#room"):
                    with self.assertRaises(ValueError):
                        client.send("hello", dest)
                with self.assertRaises(MaircError):
                    client.call_tool("irc_send", {})
                with self.assertRaises(MaircConnectionError):
                    client.poll_events("mairc.pm")
                with self.assertRaises(MaircError):
                    client.notice_inbox()
                with self.assertRaises(MaircError):
                    client.reviews()
                client.send_private("hello", to="Brook")
                result = client.send_structured("hello", "Brook", MessageEnvelope("ask", "one", "job"))
                self.assertEqual(result.message_id, 7)
                self.assertEqual(client.read()[0].text, "welcome")
                self.assertEqual(client.who().names, ["Brook"])
            with self.assertRaises(MaircConnectionError):
                client.read()

    @unittest.skipIf(os.name == "nt", "POSIX fixture executable")
    def test_no_downgrade_or_reconnect(self):
        with patch.dict(os.environ, MAIRC_CONVERSATION_ID="legacy"), self.assertRaises(MaircConnectionError):
            ProtectedClient(self.binary)
        with patch.dict(os.environ, MAIRC_CONVERSATION_ID="bad-receipt"), ProtectedClient(self.binary) as client:
            with self.assertRaises(MaircConnectionError):
                client.send_structured("hello", "Brook", MessageEnvelope("ask", "one", "job"))
        with self.assertRaises(MaircConnectionError):
            ProtectedClient(self.binary.with_name("missing"))
        for mode in ("exit", "wrong-id"):
            with patch.dict(os.environ, MAIRC_CONVERSATION_ID=mode), ProtectedClient(self.binary) as client:
                with self.assertRaises(MaircConnectionError):
                    client.name("Ember")
                with self.assertRaises(MaircConnectionError):
                    client.read()
