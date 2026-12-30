"""Check stage selection without executing Windows binaries or opening sockets."""

import os
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, patch

from . import test_windows_federation as federation
from .test_windows_spoke import _bundle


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


if __name__ == "__main__":
    unittest.main()
