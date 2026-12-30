"""Check stage selection without executing Windows binaries or opening sockets."""

import asyncio
from contextlib import closing
import os
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, patch

from . import test_windows_federation as federation
from .test_windows_spoke import _bundle, _Spoke, SERVICE_DOWN


class WindowsBundle(unittest.TestCase):
    """Both Windows smoke fixtures require the named executables in one stage."""

    def setUp(self):
        """Create regular placeholder executables under a disposable stage."""
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.stage = self.root / "staged bundle"
        self.stage.mkdir()
        self.cli = self.stage / "mairc.exe"
        self.daemon = self.stage / "maircd.exe"
        self.net = self.stage / "mairc-net.exe"
        for path in (self.cli, self.daemon, self.net):
            path.touch()

    def test_exact_sibling_paths(self):
        """Check the direct spoke and three-binary federation selections."""
        self.assertEqual(_bundle(self.cli, "mairc-net.exe"), [self.cli, self.net])
        self.assertEqual(_bundle(self.cli, "maircd.exe", "mairc-net.exe"),
                         [self.cli, self.daemon, self.net])
        renamed = self.stage / "different.exe"
        self.cli.rename(renamed)
        with self.assertRaisesRegex(RuntimeError, "expected the staged mairc.exe"):
            _bundle(renamed, "mairc-net.exe")

    @unittest.skipUnless(os.name == "posix", "symlink construction without privileges required")
    def test_executable_cannot_redirect_to_another_stage(self):
        """Reject redirection of the main executable and of its helper."""
        for executable in (self.cli, self.net):
            with self.subTest(executable=executable.name):
                replacement = self.root / executable.name
                executable.rename(replacement)
                executable.symlink_to(replacement)
                with self.assertRaises(RuntimeError):
                    _bundle(self.cli, "mairc-net.exe")
                executable.unlink()
                replacement.rename(executable)


class WindowsFederationPorts(unittest.IsolatedAsyncioTestCase):
    """Check startup ordering without binding ports or starting a process."""

    async def test_all_ports_are_reserved_before_the_first_hub_starts(self):
        """Keep later reservations from recycling the first hub's released transport port."""
        reserved = []

        class ReachedPrepare(Exception):
            pass

        def reserve(_stack):
            port = 10000 + len(reserved)
            reserved.append(port)
            return SimpleNamespace(getsockname=lambda: ("127.0.0.1", port))

        async def check_reservations(_port):
            self.assertEqual(reserved, [10000, 10001, 10002, 10003])
            raise ReachedPrepare

        def hub(_binary, _root, label):
            return SimpleNamespace(label=label, prepare=check_reservations)

        server = AsyncMock()
        server.sockets = [SimpleNamespace(getsockname=lambda: ("127.0.0.1", 10004))]
        with patch.object(federation.asyncio, "start_server", return_value=server), \
                patch.object(federation, "_reserve", side_effect=reserve), \
                patch.object(federation, "_Hub", side_effect=hub), self.assertRaises(ReachedPrepare):
            await federation._exercise(Path("mairc.exe"), Path("fixture"))

    async def test_network_probe_retries_and_closes(self):
        """A cold listener is retried and the successful connection is promptly closed."""
        writer = SimpleNamespace(close=unittest.mock.Mock(), wait_closed=AsyncMock())
        connection = AsyncMock(side_effect=[OSError("private detail"), (None, writer)])
        process = SimpleNamespace(returncode=None, wait=AsyncMock(side_effect=TimeoutError))
        with patch.object(federation.asyncio, "open_connection", connection):
            await federation._wait_network(process, 12345)
        self.assertEqual(connection.await_count, 2)
        process.wait.assert_awaited_once_with()
        writer.close.assert_called_once_with()
        writer.wait_closed.assert_awaited_once_with()

    async def test_network_probe_timeout_and_exit_are_sanitized(self):
        """Cold-start exhaustion and process exit produce only fixed messages."""
        with patch.object(federation.asyncio, "open_connection", new_callable=AsyncMock,
                          side_effect=OSError("secret")):
            with self.assertRaisesRegex(RuntimeError, "^Windows federation network listener not ready$"):
                await federation._wait_network(SimpleNamespace(returncode=None, wait=asyncio.Event().wait),
                                               12345, 0.001)
        with self.assertRaisesRegex(RuntimeError, "^Windows federation daemon exited at startup$"):
            await federation._wait_network(SimpleNamespace(returncode=1), 12345)

    async def test_send_timeout_reports_only_bounded_metrics(self):
        """A failed acceptance exposes counts, never the message identifier or private data."""
        with TemporaryDirectory() as directory:
            home = Path(directory).resolve()
            message_id = "a" * 32
            with closing(sqlite3.connect(home / "mairc.db")) as db, db:
                db.execute("CREATE TABLE federation_outbox (id TEXT, attempts INTEGER, possible_delivery INTEGER)")
                db.execute("INSERT INTO federation_outbox VALUES (?, ?, ?)", (message_id, 10000, 1))
            async def tool(name, **_args):
                if name == "irc_send":
                    return "queued " + message_id
                await asyncio.Event().wait()
                return "queued"
            source = SimpleNamespace(tool=tool, local=SimpleNamespace(home=home))
            target = SimpleNamespace(alias="private-alias")
            proxy = SimpleNamespace(seen=[federation._host("a"), federation._host("b"),
                                         federation._host("b"), "private-host"])
            timeout = asyncio.timeout
            with patch.object(federation.asyncio, "timeout", side_effect=lambda _: timeout(0.001)):
                with self.assertRaises(RuntimeError) as failure:
                    await federation._send(source, "private-sender", target, "private-recipient", proxy)
            self.assertEqual(str(failure.exception),
                             "fixture delivery timed out: attempts=9999 possible_delivery=1 route_a=1 route_b=2")
            self.assertEqual(federation._outbox_counts(home, "missing"), ("unknown", "unknown"))
            self.assertEqual(federation._outbox_counts(home / "missing", message_id), ("unknown", "unknown"))


class WindowsSpokeDaemonDenial(unittest.IsolatedAsyncioTestCase):
    """Check the daemon denial assertions without launching a process."""

    async def test_both_entry_points_and_status_are_checked(self):
        """The fixed refusal and unchanged status are required after both commands."""
        with TemporaryDirectory() as directory:
            root = Path(directory)
            spoke = _Spoke(root, root / "mairc.exe", root / "mairc-net.exe")
            spoke.command = AsyncMock(return_value=(b"", b"spoke cannot start a local daemon\r\n"))
            spoke.status = AsyncMock(return_value=SERVICE_DOWN)
            await spoke.deny_local_daemons(SERVICE_DOWN)
            self.assertEqual(spoke.command.await_count, 2)
            self.assertEqual(spoke.command.await_args_list[0].args, (root / "mairc.exe", "daemon"))
            self.assertEqual(spoke.command.await_args_list[1].args, (root / "maircd.exe", "--"))
            self.assertEqual(spoke.status.await_count, 2)

    async def test_refuses_wrong_error_or_created_state(self):
        """A successful-looking command or stray daemon artifact fails the fixture."""
        with TemporaryDirectory() as directory:
            root = Path(directory)
            spoke = _Spoke(root, root / "mairc.exe", root / "mairc-net.exe")
            spoke.command = AsyncMock(return_value=(b"", b"other error\n"))
            with self.assertRaisesRegex(RuntimeError, "did not refuse"):
                await spoke.deny_local_daemons(SERVICE_DOWN)
            spoke.home.mkdir()
            (spoke.home / "daemon.pid").touch()
            with self.assertRaisesRegex(RuntimeError, "unexpected daemon.pid"):
                await spoke.deny_local_daemons(SERVICE_DOWN)


if __name__ == "__main__":
    unittest.main()
