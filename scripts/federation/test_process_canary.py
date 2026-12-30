"""Test disposable canary gates and relays, without launching a staged package."""

import asyncio
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import AsyncMock, Mock, patch

from scripts.federation import process_canary as canary


class ProcessCanary(unittest.TestCase):
    """Keep evidence scoped to synthetic process checks."""

    def test_fixed_sibling_package_only(self):
        """Refuse relative, incomplete or linked executable sets."""
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            staged = root / "staged"
            staged.mkdir()
            out = root / "out"
            out.mkdir()
            for name in ("mairc", "maircd"):
                path = staged / name
                path.write_text("synthetic")
                path.chmod(0o700)
            (staged / "mairc-net").symlink_to(staged / "mairc")
            with self.assertRaises(ValueError):
                canary._package(Path("mairc"), out)
            with self.assertRaises(ValueError):
                canary._package(staged / "mairc", out)

    def test_reject_duplicate_or_cross_seat_deliveries(self):
        """A single private line cannot cover two seats or a replay."""
        canary._verify_line("pm Cedar: before-fern", "before-fern")
        for value in ("", "before-pine", "before-fern before-pine", "before-fern before-fern",
                      "already-consumed before-fern"):
            with self.assertRaises(ValueError):
                canary._verify_line(value, "before-fern")

    def test_redact_child_failures_and_deny_authority(self):
        """A staged exception cannot convey credentials, approval or eligibility."""
        stream = StringIO()
        with patch.object(sys, "argv", ["canary", "--mairc", "/stage/mairc", "--restore-seats"]), \
                patch.object(canary, "exercise", side_effect=ValueError("private details")), \
                redirect_stdout(stream):
            self.assertEqual(canary.main(), 1)
        self.assertNotIn("private", stream.getvalue())
        report = json.loads(stream.getvalue())
        self.assertEqual(report["result"], "process_fixture_failed")
        for key in ("operator_approval", "live_transition", "eligible"):
            self.assertIs(report[key], False)


class AsyncProcessCanary(unittest.IsolatedAsyncioTestCase):
    """Exercise the selected loopback relay and reverse-binding protocol."""

    async def test_one_forward_restarts_without_dropping_the_other(self):
        """Keep a persistent independent stream through a full transport failback."""
        async def echo(reader, writer):
            try:
                while data := await reader.read(32):
                    writer.write(data)
                    await writer.drain()
            finally:
                writer.close()

        async def exchange(pair):
            reader, writer = pair
            writer.write(b"fixture")
            await writer.drain()
            self.assertEqual(await reader.readexactly(7), b"fixture")

        async with asyncio.timeout(5):
            server = await asyncio.start_server(echo, "127.0.0.1", 0)
            target = server.sockets[0].getsockname()[1]
            selected = canary._Forward(target)
            unrelated = canary._Forward(target)
            sockets = []
            try:
                for relay in (selected, unrelated):
                    await relay.start()
                    sockets.append(await asyncio.open_connection("127.0.0.1", relay.port))
                    await exchange(sockets[-1])
                original = selected.port
                await selected.stop()
                self.assertEqual(await sockets[0][0].read(), b"")
                await exchange(sockets[1])
                await selected.start()
                self.assertEqual(selected.port, original)
                sockets.append(await asyncio.open_connection("127.0.0.1", original))
                await exchange(sockets[2])
                await exchange(sockets[1])
                self.assertEqual(unrelated.accepted, 1)
            finally:
                for _, writer in sockets:
                    writer.close()
                    await writer.wait_closed()
                await selected.stop()
                await unrelated.stop()
                server.close()
                await server.wait_closed()
            self.assertFalse(selected.pending or unrelated.pending)

    async def test_restoration_requires_proof_and_exact_retry(self):
        """Use the original audit ID and require a stable reverse receipt."""
        record = {"peer": "fixture", "generation": 1, "name": "Fern", "oldSeat": "legacy",
                  "seat": "env:fern", "auditId": "proof"}
        result = {"name": "Fern", "auditId": "proof", "replayed": False}
        for success in (True, False):
            hub = Mock()
            hub.admin = AsyncMock(side_effect=[result, result | {"replayed": success}])
            with patch.object(canary, "rejected_admin", new_callable=AsyncMock) as refused, \
                    patch.object(canary, "_state", return_value="legacy"):
                if success:
                    await canary._restore(hub, {"fern": record})
                else:
                    with self.assertRaises(ValueError):
                        await canary._restore(hub, {"fern": record})
                self.assertEqual(refused.await_count, 2)
                for invalid in ({"oldSeat": "invalid"}, {"auditId": "0" * 32}):
                    refused.assert_any_await(hub, "restore_legacy_seat", **(record | invalid))
                for call in hub.admin.await_args_list:
                    self.assertEqual(call.args, ("restore_legacy_seat",))
                    self.assertEqual(call.kwargs, record)


if __name__ == "__main__":
    unittest.main()
