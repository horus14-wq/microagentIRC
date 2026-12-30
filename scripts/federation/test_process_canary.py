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


def _interruption_receipts(hub):
    # Save message IDs as well as consumption times before the binding change.
    delivered = [("Fern", canary._CONSUMED), ("Fern", "after-restart")]
    delivered.extend((name, canary._PENDING[seat]) for seat, name in canary._SEATS.items())
    pending = [(canary._WITNESS, canary._WRITE)]
    pending.extend((name, canary._NEW[seat]) for seat, name in canary._SEATS.items())
    receipts = {}
    for key in delivered + pending:
        row, = canary._delivery(hub, *key)
        canary._check((row[1] is None) == (key in pending))
        receipts[key] = row
    return receipts


async def _verify_legacy_return(hub, legacy, forward, old, rooms, receipts):
    canary._check(forward.server is not None and forward.server.is_serving() and forward.port == legacy.port)
    canary._check(_interruption_receipts(hub) == receipts)
    for seat, name in canary._SEATS.items():
        canary._check(canary._state(hub, name) == old[seat] and canary._room(hub, name) == rooms[seat])

    # Exercise fresh shims over the original forward before teardown. Each
    # returned seat must receive its own write via its hook, then no replay.
    expected = dict(receipts)
    for seat, name in {"witness": canary._WITNESS, **canary._SEATS}.items():
        accepted = forward.accepted
        client = await canary._agent(legacy, seat, name)
        if seat == "witness":
            message = canary._WRITE
            canary._verify_line(await canary._tool(client, "irc_read"), message)
        else:
            message = canary._NEW[seat]
            canary._verify_line(await canary._hook(legacy, seat), message)
        canary._verify_line(await canary._tool(client, "irc_read"))
        canary._check(forward.accepted > accepted)
        receipt = await canary._consumed(hub, name, message)
        canary._check(receipt[0] == receipts[name, message][0])
        expected[name, message] = receipt
    for key, receipt in expected.items():
        canary._check(canary._delivery(hub, *key) == [receipt])


def check_interruption(binary):
    """Interrupt after three accepted writes and verify delivery on the restored route.

    Pass the absolute mairc path of an isolated three-binary Linux package.
    This check is opt-in and never runs during ordinary unittest discovery.
    """
    class InterruptedCutover(Exception):
        """An expected failure immediately after the final accepted send."""

    send, cutover = canary._send, canary._cutover

    async def interrupted(hub, spoke, legacy, proxy, forward, guard, grant, old, rooms, restore_seats, metrics):
        receipts = {}

        async def interrupt(client, recipient, body):
            await send(client, recipient, body)
            if body == canary._NEW["pine"]:
                canary._check(forward.server is None and not forward.pending)
                receipts.update(_interruption_receipts(hub))
                raise InterruptedCutover()

        try:
            with patch.object(canary, "_send", interrupt):
                await cutover(hub, spoke, legacy, proxy, forward, guard, grant, old, rooms, restore_seats, metrics)
        except InterruptedCutover:
            await _verify_legacy_return(hub, legacy, forward, old, rooms, receipts)
            await guard()
            raise

    with patch.object(canary, "_cutover", interrupted):
        try:
            canary.exercise(Path(binary), restore_seats=True)
        except InterruptedCutover:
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

    async def test_interruption_requires_legacy_delivery_and_stable_receipts(self):
        """Detect replay, changed or lost receipts and clients bypassing the old route."""
        for fault in (None, "bypass", "replay", "lost", "changed", "replaced"):
            with self.subTest(fault=fault):
                legacy, forward, hub = Mock(port=1), Mock(port=1, accepted=0), Mock()
                state = {"fern": "old1", "pine": "old2"}
                rooms = {"fern": [("canary", 3)], "pine": [("canary", 4)]}
                prior = [("Fern", "already-consumed"), ("Fern", "before-fern"),
                         ("Pine", "before-pine"), ("Fern", "after-restart")]
                pending = [("Maple", "during-cutover"), ("Fern", "return-fern"), ("Pine", "return-pine")]
                rows = {key: (i, 10 if key in prior else None) for i, key in enumerate(prior + pending)}

                async def open_client(world, seat, name):
                    self.assertIs(world, legacy)
                    if fault != "bypass":
                        forward.accepted += 1
                    return name

                async def consume(_, name, message):
                    key = (name, message)
                    rows[key] = (99 if fault == "replaced" else rows[key][0], 20)
                    if fault == "changed":
                        rows[prior[0]] = (0, 11)
                    return rows[key]

                reads = ["during-cutover", "", "before-fern" if fault == "replay" else "", ""]
                with patch.object(canary, "_delivery", side_effect=lambda _, n, m: [rows[n, m]]), \
                        patch.object(canary, "_state", side_effect=["old1", "old2"]), \
                        patch.object(canary, "_room", side_effect=list(rooms.values())), \
                        patch.object(canary, "_agent", open_client), \
                        patch.object(canary, "_tool", side_effect=reads), \
                        patch.object(canary, "_hook", side_effect=["return-fern", "return-pine"]), \
                        patch.object(canary, "_consumed", consume):
                    receipts = _interruption_receipts(hub)
                    if fault == "lost":
                        rows[prior[0]] = (0, None)
                    check = _verify_legacy_return(hub, legacy, forward, state, rooms, receipts)
                    if fault:
                        with self.assertRaises(ValueError):
                            await check
                    else:
                        await check
                        self.assertEqual(forward.accepted, 3)
                        self.assertTrue(all(rows[key][1] == 20 for key in pending))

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
