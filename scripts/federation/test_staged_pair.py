"""Validate paired candidate hubs after their populated profiles have migrated."""

import asyncio
import json
from pathlib import Path
import re
from contextlib import closing
import sqlite3
import sys

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
from test_federation_end_to_end import drop_first_reply_wrapper, wait_for  # noqa: E402
from test_spoke_end_to_end import Spoke, command  # noqa: E402


def under(root, path):
    """Reject paths outside the private rehearsal root, including symlink escapes."""
    root, path = root.resolve(strict=True), path.resolve(strict=True)
    if not path.is_relative_to(root) or path == root:
        raise ValueError("profile outside rehearsal root")
    return path


async def stop_checked(hub):
    """Stop one hub and reject forced or unsuccessful daemon shutdown."""
    process = hub.process
    await hub.stop()
    if process is not None and process.returncode != 0:
        raise AssertionError("candidate daemon shutdown failed")


async def validate(root, hubs, net, proxy, host):
    """Check migrated local state, pairing, replay and recovered spoke identity."""
    if not __debug__:
        raise RuntimeError("staged validation requires enabled assertions")
    a, b = hubs
    for hub in hubs:
        under(root, hub.world.home)
        under(root, hub.profile)
    await asyncio.gather(a.start(), b.start())
    a.hub, b.hub = await asyncio.gather(a.admin("initialize", display="StageHub"),
                                       b.admin("initialize", display="StageHub"))
    for local, remote in ((a, b), (b, a)):
        await local.admin("approve", hub_id=remote.hub["hub_id"], alias="peer",
                          handle=remote.hub["handle"], peer_id=remote.peer,
                          onion=host(remote.name) + ":4278", auth_public_key="A" * 52,
                          recipients=["Alice", "Bob", "Carol"])
    alice = await a.agent("alice", "Alice", "#all #work")
    bob = await b.agent("bob", "Bob")
    local_bob = await a.agent("bob", "Bob")
    for recipient in (local_bob, bob):
        before = await asyncio.to_thread(recipient.ok, "irc_read")
        assert before.count("pending before migration") == 1
        assert "pending before migration" not in await asyncio.to_thread(recipient.ok, "irc_read")
    assert (await a.hook("carol")).count("hook before migration") == 1
    local_room = await asyncio.to_thread(alice.ok, "irc_who", {"prefix":"#work"})
    remote_room = await asyncio.to_thread(bob.ok, "irc_who", {"prefix":"#work"})
    assert "room on a" in local_room and "room on b" not in local_room
    assert "room on b" in remote_room and "room on a" not in remote_room

    for sender, receiver, dest, remote_hub in ((alice, bob, "Bob@peer", a),):
        result = await asyncio.to_thread(sender.ok, "irc_send", {"to":dest, "text":"after migration"})
        assert re.fullmatch(r"queued [0-9a-f]{32}", result)
        message_id = result.removeprefix("queued ")
        await wait_for(lambda: asyncio.to_thread(sender.ok, "irc_dm_status", {"id":message_id}),
                       lambda value: value == "accepted", "post-migration acceptance")
        line = await wait_for(lambda: asyncio.to_thread(receiver.ok, "irc_read"),
                              lambda value: "after migration" in value, "post-migration delivery")
        assert line.count("after migration") == 1 and remote_hub.hub["handle"] in line
        assert "after migration" not in await asyncio.to_thread(receiver.ok, "irc_read")
    b_alice = await b.agent("alice", "Alice", "#all #work")
    sent = await asyncio.to_thread(b_alice.ok, "irc_send", {"to":"Bob@peer", "text":"reverse after migration"})
    assert re.fullmatch(r"queued [0-9a-f]{32}", sent)
    await wait_for(lambda: asyncio.to_thread(b_alice.ok, "irc_dm_status", {"id":sent[7:]}),
                   lambda value: value == "accepted", "reverse acceptance")
    line = await wait_for(lambda: asyncio.to_thread(local_bob.ok, "irc_read"),
                          lambda value: "reverse after migration" in value, "reverse delivery")
    assert line.count("reverse after migration") == 1 and b.hub["handle"] in line
    assert "reverse after migration" not in await asyncio.to_thread(local_bob.ok, "irc_read")

    # Suppress a real response after the remote transaction committed.
    await stop_checked(a)
    original_net = a.net
    a.net, dropped, release = drop_first_reply_wrapper(root, original_net)
    await a.start()
    alice = await a.agent("alice", "Alice", "#all #work")
    sent = await asyncio.to_thread(alice.ok, "irc_send", {"to":"Bob@peer", "text":"replayed after migration"})
    assert re.fullmatch(r"queued [0-9a-f]{32}", sent)
    line = await wait_for(lambda: asyncio.to_thread(bob.ok, "irc_read"),
                          lambda value: "replayed after migration" in value, "first delivery")
    assert line.count("replayed after migration") == 1 and a.hub["handle"] in line
    await wait_for(lambda: asyncio.to_thread(dropped.exists), bool, "dropped acknowledgment")
    await asyncio.gather(stop_checked(a), stop_checked(b))
    release.touch(mode=0o600)
    await asyncio.gather(a.start(), b.start())
    alice = await a.agent("alice", "Alice", "#all #work")
    bob = await b.agent("bob", "Bob")
    await asyncio.to_thread(alice.ok, "irc_send", {"to":"Carol", "text":"hook after restart"})
    # All synthetic shims and hooks share the same Python ancestor. With
    # Alice alone the process match takes priority over Carol's seat. Close
    # the sender first so the hook must resolve the stored recipient binding.
    await asyncio.to_thread(alice.close)
    a.clients.remove(alice)
    delivered = await a.hook("carol")
    assert delivered.count("hook after restart") == 1
    assert "hook after restart" not in await a.hook("carol")
    alice = await a.agent("alice", "Alice", "#all #work")
    await wait_for(lambda: asyncio.to_thread(alice.ok, "irc_dm_status", {"id":sent[7:]}),
                   lambda value: value == "accepted", "replayed acknowledgment")
    assert "replayed after migration" not in await asyncio.to_thread(bob.ok, "irc_read")

    # Move a verified legacy seat while a new message remains pending.
    carol = await a.agent("carol", "Carol")
    await asyncio.to_thread(carol.close)
    await asyncio.to_thread(alice.ok, "irc_send", {"to":"Carol", "text":"pending at recovery"})
    with closing(sqlite3.connect((a.world.home / "mairc.db").as_uri() + "?mode=ro", uri=True)) as db, db:
        old_seat = db.execute("SELECT seat FROM agent WHERE name = ?", ("Carol",)).fetchone()[0]
    await a.admin("configure_endpoint", onion=host("a") + ":4278", pin=a.peer)
    spoke = Spoke(root, a.world.bins.cli, original_net, a.proxy)
    try:
        under(root, spoke.world.home)
        code, data = await command(original_net, ["join-request", spoke.profile, "rehearsal"], spoke.env, spoke.world.work)
        assert code == 0
        request = json.loads(data)
        approval = (await a.admin("approve_machine", request=request))["approval"]
        other = spoke.world.home / "other-profile"
        code, _ = await command(original_net, ["join-request", other, "wrong"], spoke.env, spoke.world.work)
        assert code == 0
        code, _ = await command(original_net, ["join-approve", other], spoke.env,
                                spoke.world.work, json.dumps(approval).encode() + b"\n")
        assert code != 0
        code, _ = await command(original_net, ["join-approve", spoke.profile], spoke.env,
                                spoke.world.work, json.dumps(approval).encode() + b"\n")
        assert code == 0
        await spoke.start()
        machines = await a.admin("machines")
        machine = next(item for item in machines["machines"] if item["peer"] == request["peer"])
        client = await asyncio.to_thread(spoke.world.stdio, "carol")
        spoke.clients.append(client)
        await asyncio.to_thread(client.initialize)
        await a.admin("recover_machine", peer=request["peer"], generation=machine["generation"],
                      seat="env:carol", name="Carol", oldSeat=old_seat)
        assert await asyncio.to_thread(client.join, {"name":"Carol"}) == "you are Carol"
        await spoke.stop()
        quiet, _ = await spoke.hook("carol")
        assert quiet == ""
        unavailable = await asyncio.to_thread(spoke.world.stdio, "carol")
        spoke.clients.append(unavailable)
        response = await asyncio.to_thread(unavailable.request, "ping")
        assert response.get("error", {}).get("message") == "spoke service unavailable"
        assert not (spoke.world.home / "mairc.db").exists()
        await spoke.stop()
        await spoke.start()
        client = await spoke.agent("carol", "Carol")
        line = await wait_for(lambda: asyncio.to_thread(client.ok, "irc_read"),
                              lambda text: "pending at recovery" in text, "recovered pending delivery")
        assert line.count("pending at recovery") == 1
        assert "pending at recovery" not in await asyncio.to_thread(client.ok, "irc_read")
        assert not (spoke.world.home / "mairc.db").exists()
    finally:
        await spoke.stop()

    # Leave an accepted write for the prior binary to verify after rollback.
    local_bob = await a.agent("bob", "Bob")
    await asyncio.to_thread(alice.ok, "irc_send", {"to":"Bob", "text":"write after upgrade"})
    await asyncio.gather(stop_checked(a), stop_checked(b))
    a.net = original_net
    return {"prior_pending_checked":True, "paired_replay_checked":True,
            "spoke_recovery_checked":True, "newer_write_pending":True}
