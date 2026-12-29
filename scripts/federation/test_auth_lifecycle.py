"""Check lifecycle isolation and proof requirements with synthetic replies only."""

import io
import json
import os
import tempfile
import time
import unittest
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

from scripts.federation import auth_lifecycle as fixture


class AuthLifecycleTests(unittest.TestCase):
    """Use disposable files and fake Tor control data without launching any process."""

    def setUp(self):
        """Create one dedicated instance directory and a bounded mock deadline."""
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.run_dir = fixture._profile(self.root, "hub")
        self.deadline = time.monotonic() + 60

    def test_guard_precedes_all_tor_processes(self):
        """Refuse a missing or altered guard even before verifying torrc."""
        record = b"descriptor:x25519:" + fixture.stage._b32(bytes(range(32))).encode() + b"\n"
        clients = self.run_dir / "service" / "authorized_clients"
        with patch.object(fixture.subprocess, "run") as check, \
                patch.object(fixture.subprocess, "Popen") as launch:
            for alteration in (None, b"malformed", record):
                if alteration is not None:
                    (self.run_dir / "service").mkdir(mode=0o700, exist_ok=True)
                    clients.mkdir(mode=0o700, exist_ok=True)
                    path = clients / "mairc-guard.auth"
                    path.unlink(missing_ok=True)
                    fixture.stage._write(path, alteration)
                with self.assertRaises((ValueError, OSError, fixture.stage._StageError)):
                    with fixture._instance("/unused", self.run_dir, self.deadline,
                                           backend=1111, guard=b"other"):
                        self.fail("unsafe startup")
            self.assertEqual(fixture._guard(self.run_dir), record)
            check.assert_not_called()
            launch.assert_not_called()

    def test_network_off_and_scope(self):
        """Never allow a foreign service or an already published initial configuration."""
        config = fixture._config(self.run_dir, 2121, None)
        for line in (b"DisableNetwork 1", b"PublishHidServDescriptors 0", b"ControlPort 0",
                     b"SocksPort 0", b"CookieAuthentication 1", b"RunAsDaemon 0"):
            self.assertIn(line, config.splitlines())
        fields = {b"DataDirectory": os.fsencode(self.run_dir / "data"),
                  b"ClientOnionAuthDir": os.fsencode(self.run_dir / "auth"),
                  b"HiddenServiceDir": os.fsencode(self.run_dir / "service"),
                  b"DisableNetwork": b"1", b"PublishHidServDescriptors": b"0"}
        control = Mock()
        control.command.return_value = fields
        fixture._scope(control, self.run_dir, self.deadline, True)
        for name in fields:
            control.command.return_value = {**fields, name: b"foreign"}
            with self.assertRaises(ValueError):
                fixture._scope(control, self.run_dir, self.deadline, True)

    def test_client_view_requires_exact_stem(self):
        """Accept exactly one scoped key record and discard its private contents."""
        stem = b"a" * 56
        record = b"250-CLIENT " + stem + b" x25519:secret\r\n"
        for lines, expect in ((record, True), (record * 2, False), (b"", False)):
            reader = io.BytesIO(b"250-ONION_CLIENT_AUTH_VIEW\r\n" + lines + b"250 OK\r\n")
            control = fixture.stage._Control(Mock(), reader)
            self.assertIs(fixture._loaded(control, stem, self.deadline), expect)
        with self.assertRaises(ValueError):
            fixture._loaded(fixture.stage._Control(Mock(), io.BytesIO(record)),
                            b"b" * 56, self.deadline)

    def test_denial_requires_specific_extended_status(self):
        """Refuse generic failures, unexpected access and a wrong extended status."""
        with patch.object(fixture.stage, "_bootstrap"), patch.object(fixture.time, "sleep"), \
                patch.object(fixture.stage, "_probe_socks") as probe:
            for revoked, replies in ((False, [4, 0xF5, 0xF4]), (True, [0xF4, 0xF5])):
                probe.reset_mock()
                probe.side_effect = replies
                fixture._probe(Mock(), 1111, "synthetic", self.deadline, denied=True, revoked=revoked)
                self.assertEqual(probe.call_count, len(replies))
            probe.side_effect = [0]
            with self.assertRaises(ValueError):
                fixture._probe(Mock(), 1111, "synthetic", self.deadline, denied=True)

    def test_reap_in_reverse_order(self):
        """Unwind the nested instances when a lifecycle check raises."""
        order = []

        @contextmanager
        def channel(_family):
            sock = Mock()
            sock.makefile.return_value = io.BytesIO()
            yield sock

        client = fixture._profile(self.root, "client")
        children = [Mock(), Mock()]
        for child in children:
            child.poll.return_value = 0
        with patch.object(fixture.subprocess, "run", return_value=Mock(returncode=0)), \
                patch.object(fixture.subprocess, "Popen", side_effect=children), \
                patch.object(fixture.stage, "_wait_for_control", return_value=("socket", "cookie")), \
                patch.object(fixture.stage, "_read", return_value=b"c" * 32), \
                patch.object(fixture.socket, "socket", side_effect=channel), \
                patch.object(fixture.stage._Control, "command"), patch.object(fixture, "_scope"), \
                patch.object(fixture.stage, "_terminate", side_effect=order.append):
            with self.assertRaisesRegex(RuntimeError, "interrupted"):
                with fixture._instance("/unused", self.run_dir, self.deadline), \
                        fixture._instance("/unused", client, self.deadline):
                    raise RuntimeError("interrupted")
        self.assertEqual(order, children[::-1])

    def test_failure_redaction(self):
        """A child failure cannot expose paths or exception text in the result."""
        args = SimpleNamespace(net=Path("/not-real"), tor=Path("/not-real"), online=False, seconds=60)
        with patch.object(Path, "is_file", return_value=True), patch.object(os, "access", return_value=True), \
                patch.object(Path, "resolve", return_value=self.root), \
                patch.object(fixture.socket, "socket"), \
                patch.object(fixture, "_exercise", side_effect=ValueError("secret")) as exercise:
            report = fixture._run(args)
            exercise.assert_called_once()
        self.assertFalse(report["passed"])
        self.assertNotIn("secret", json.dumps(report))
        self.assertNotIn(str(self.root), json.dumps(report))
