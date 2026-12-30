"""Test canary gates offline and provide an explicit staged interruption check."""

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


def check_interruption(binary):
    """Interrupt a staged fixture after three accepted writes and verify return.

    Pass the absolute mairc path of an isolated three-binary Linux package.
    This check is opt-in and never runs during ordinary unittest discovery.
    """
    class InterruptedCutover(Exception):
        """An expected failure immediately after the final accepted send."""

    send, restore, start = canary._send, canary._restore, canary._Forward.start
    events = []

    async def interrupt(client, recipient, body):
        await send(client, recipient, body)
        if body == canary._NEW["pine"]:
            events.append("interrupted")
            raise InterruptedCutover()

    async def observe_forward(relay):
        await start(relay)
        if events == ["interrupted"] and relay.server.is_serving():
            events.append("forward")

    async def verify_return(hub, records):
        await restore(hub, records)
        canary._check(set(records) == set(canary._SEATS))
        pending = [(canary._WITNESS, canary._WRITE)]
        for seat, name in canary._SEATS.items():
            canary._check(canary._state(hub, name) == records[seat]["oldSeat"])
            pending.append((name, canary._NEW[seat]))
        for name, message in pending:
            row, = canary._delivery(hub, name, message)
            canary._check(row[1] is None)
        events.append("returned")

    with patch.object(canary, "_send", interrupt), patch.object(canary, "_restore", verify_return), \
            patch.object(canary._Forward, "start", observe_forward):
        try:
            canary.exercise(Path(binary), restore_seats=True)
        except InterruptedCutover:
            canary._check(events == ["interrupted", "forward", "returned"])
            return
        except (Exception, SystemExit):
            raise RuntimeError("staged interruption check failed") from None
    raise RuntimeError("fixture masked the interruption")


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

    async def test_failure_during_recovery_keeps_the_first_receipt(self):
        """Return a moved seat even if its replay check fails before the next move."""
        hub, spoke, forward = Mock(), Mock(), Mock()
        hub.admin = AsyncMock(side_effect=[{"name": "Fern", "auditId": "one"},
                                          ValueError("replay failed")])
        spoke.stop, forward.start = AsyncMock(), AsyncMock()
        grant = {"peer": "fixture", "generation": 1}
        with patch.object(canary, "rejected_admin", new_callable=AsyncMock), \
                patch.object(canary, "_state", return_value="old"), \
                patch.object(canary, "_restore", new_callable=AsyncMock) as restore:
            with self.assertRaisesRegex(ValueError, "replay failed"):
                async with canary._handover(hub, spoke, forward, True) as records:
                    await canary._recover(hub, grant, {"fern": "old"}, {}, records)
            spoke.stop.assert_awaited_once()
            forward.start.assert_not_awaited()
            restore.assert_awaited_once_with(hub, {"fern": grant | {
                "oldSeat": "old", "seat": "env:fern", "name": "Fern", "auditId": "one"}})

    async def test_failed_cutover_resumes_transport_before_returning_seats(self):
        """Expose the original failure and never restore bindings without the flag."""
        for enabled in (True, False):
            hub, spoke, forward = Mock(), Mock(), Mock(server=None)
            events = []
            spoke.stop = AsyncMock(side_effect=lambda: events.append("stop"))
            forward.start = AsyncMock(side_effect=lambda: events.append("forward"))
            with patch.object(canary, "_restore", new_callable=AsyncMock) as restore:
                restore.side_effect = lambda *_: events.append("restore")
                with self.assertRaisesRegex(ValueError, "guard failed"):
                    async with canary._handover(hub, spoke, forward, enabled) as records:
                        records["fern"] = {"auditId": "one"}
                        raise ValueError("guard failed")
                self.assertEqual(events, ["stop", "forward"] + (["restore"] if enabled else []))

    async def test_stop_failure_blocks_seat_transfer(self):
        """Do not transfer a binding while the spoke may still own an offer."""
        hub, spoke, forward = Mock(), Mock(), Mock(server=None)
        spoke.stop = AsyncMock(side_effect=ValueError("stop failed"))
        forward.start = AsyncMock()
        with patch.object(canary, "_restore", new_callable=AsyncMock) as restore:
            with self.assertRaisesRegex(ValueError, "stop failed"):
                async with canary._handover(hub, spoke, forward, True) as records:
                    records["fern"] = {"auditId": "one"}
            forward.start.assert_awaited_once()
            restore.assert_not_awaited()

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
