#!/usr/bin/env python3
"""Rehearse replacing and restoring a hub while private work is still pending."""

import argparse
import hashlib
from contextlib import closing
from pathlib import Path
import shutil
import sqlite3
import sys
import tempfile
import unittest

from parity import Bins, Run, check_binary

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "sdk/python/src"))
from mairc import Mairc, MaircError, MaircNoticeError, MaircReviewError, MessageEnvelope  # noqa: E402


class Recovery(unittest.TestCase):
    """Use one temporary home for the entire lifetime of each three-process rehearsal."""

    reference = None
    candidate = None

    def test_connected_shims_recover_after_upgrade_and_rollback(self):
        """Keep real stdio pipes open through two clean hub replacements."""
        if not self.reference or not self.candidate:
            self.skipTest("specify both binaries")
        scratch = tempfile.TemporaryDirectory(prefix="mairc-connected-")
        self.addCleanup(scratch.cleanup)
        original = Bins(*(self.reference,) * 4)
        replacement = Bins(*(self.candidate,) * 4)
        world = Run(original, "connected", scratch.name)
        self.addCleanup(shutil.rmtree, world.dir)
        self.addCleanup(world.stop_daemon)

        def start(seat, name):
            client = world.stdio(seat)
            self.addCleanup(client.close)
            client.initialize()
            self.assertEqual(client.join({"name": name, "rooms": "#work"}), f"you are {name} in #work")
            return client

        def replace(bins, label):
            world.stop_daemon()
            self.assertEqual(world.events[-2]["code"], 0)
            self.assertFalse(world.healthy())
            world.use(bins, label)
            world.start_daemon()
            self.assertTrue(world.token() == bearer, "the hub token changed")

        def read_once(client, line):
            self.assertEqual(client.ok("irc_read"), line)
            self.assertEqual(client.ok("irc_read"), "nothing new")

        world.start_daemon()
        bearer = world.token()
        old = start("one", "Finch")
        peer = start("two", "Lark")
        self.assertEqual(peer.ok("irc_send", {"to": "Finch", "text": "queued"}), "sent")
        replace(replacement, "upgrade")
        self.assertEqual(old.join(), "you are Finch in #work")
        self.assertEqual(peer.join(), "you are Lark in #work")
        read_once(old, "pm Lark: queued")
        new = start("three", "Owl")
        self.assertEqual(old.ok("irc_send", {"to": "Owl", "text": "forward"}), "sent")
        read_once(new, "pm Finch: forward")
        self.assertEqual(new.ok("irc_send", {"to": "Lark", "text": "return"}), "sent")
        replace(original, "rollback")
        self.assertEqual(new.join(), "you are Owl in #work")
        self.assertEqual(peer.join(), "you are Lark in #work")
        read_once(peer, "pm Owl: return")
        self.assertEqual(old.join(), "you are Finch in #work")
        self.assertEqual(old.ok("irc_read"), "nothing new")
        self.assertEqual(new.ok("irc_read"), "nothing new")

    def test_upgrade_and_rollback(self):
        """Make a new write on the candidate, then read it under the reference."""
        self._cycle(self.reference, self.candidate)

    def test_reverse(self):
        """Ensure the reference can open a database originally created by the candidate."""
        self._cycle(self.candidate, self.reference)

    def test_committed_wal(self):
        """Reopen committed writes that exist only in each generation's SQLite write-ahead log."""
        for first, middle in ((self.reference, self.candidate), (self.candidate, self.reference)):
            with self.subTest(writer=middle, reader=first):
                self._cycle(first, middle, interrupt=True)

    def _cycle(self, first, middle, interrupt=False):
        if not first or not middle:
            self.skipTest("specify both binaries")
        scratch = tempfile.TemporaryDirectory(prefix="mairc-recovery-")
        self.addCleanup(scratch.cleanup)
        original = Bins(*(first,) * 4)
        w = Run(original, "recovery", scratch.name)
        self.addCleanup(shutil.rmtree, w.dir)
        self.addCleanup(w.stop_daemon)

        def stop():
            w.stop_daemon()
            self.assertEqual(w.events[-2]["code"], 0)
            self.assertFalse(w.healthy())

        def inspect(home):
            with closing(sqlite3.connect((home / "mairc.db").as_uri() + "?mode=ro", uri=True)) as db:
                self.assertEqual(db.execute("PRAGMA integrity_check").fetchall(), [("ok",)])
                self.assertEqual(db.execute("PRAGMA foreign_key_check").fetchall(), [])
                return hashlib.sha256("\n".join(db.iterdump()).encode()).digest()

        def named(name, token=None, fresh=False):
            host = "observer" if token else "hub"
            client = Mairc(url=w.base, home=w.home, seat=f"@{host}/env:{name}", as_agent=False, token=token)
            self.assertEqual(client.name(name if fresh else None), name)
            return client

        def private(client):
            return [m.text for m in client.read(n=80) if m.kind == "pm"]

        def access(token):
            limited = named("watcher", token, fresh=True)
            with self.assertRaisesRegex(MaircError, "read only"):
                limited.send_private("forbidden", to="author")
            self.assertEqual(private(limited), [])
            with self.assertRaises(MaircReviewError) as refused:
                limited.reviews().inbox()
            self.assertEqual(refused.exception.status, 403)

        w.start_daemon()
        bearer = w.token()
        machine = w.proc("cli", ["token", "add", "observer", "--read-only"])["stdout"].splitlines()[1]
        access(machine)
        author = named("author", fresh=True)
        peer = named("reviewer", fresh=True)
        peer.name(rooms=["#all", "#team"])
        author.send("one", to="#team", topic=True)
        event = MessageEnvelope("handoff", "task-1", "review-1")
        receipt = author.send_structured("read once", "reviewer", event)
        self.assertEqual(author.send_structured("read once", "reviewer", event), receipt)
        writer, reader = author.reviews(), peer.reviews()
        writer.bind()
        reader.bind()
        prompt = 'check "<update>" & résumé'
        reply = 'read <update> & "notes"'
        invite = writer.request("reviewer", prompt, "op-1")
        inbox = peer.notice_inbox()
        producer = inbox.register("unit")
        initial = producer.report("one", "progress", "checking")
        stop()
        # Copy only the quiesced synthetic home. Rollback must preserve the newer database.
        snapshot = shutil.copytree(w.home, w.dir / "before")
        baseline = inspect(snapshot)
        self.assertEqual(inspect(w.home), baseline)
        for filename in ("token", "config.json", "machines.json"):
            self.assertTrue((w.home / filename).read_bytes() == (snapshot / filename).read_bytes(), filename)

        w.use(Bins(*(middle,) * 4), "replacement")
        w.start_daemon()
        self.assertTrue(w.token() == bearer, "the hub token changed")
        access(machine)
        peer = named("reviewer")
        author = named("author")
        self.assertIn("#team", peer.rooms or [])
        self.assertEqual(peer.who("#team").topic.text, "one")
        self.assertEqual(private(peer), ["v=1 kind=handoff id=task-1 corr=review-1 | read once"])
        self.assertEqual(private(peer), [])
        self.assertEqual(reader.inbox(), [invite])
        with self.assertRaises(MaircReviewError) as denied:
            peer.reviews().status(invite.id)
        self.assertEqual(denied.exception.status, 404)
        accepted = reader.respond(invite.id, invite.revision, "accepted", "take-1", reply)
        self.assertEqual(writer.request("reviewer", prompt, "op-1"), invite)
        self.assertEqual(writer.status(invite.id), accepted)
        resumed = peer.notice_inbox(inbox.key)
        resumed.resume()
        self.assertEqual(producer.report("one", "progress", "checking").cursor, initial.cursor)
        self.assertEqual(resumed.hook().items, initial.items)
        self.assertEqual(peer.notice_inbox().poll().items, [])
        self.assertTrue(resumed.ack(initial.cursor).acknowledged)
        final = producer.report("two", "completed", "passed")
        self.assertGreater(final.cursor, initial.cursor)
        author.send_private("after replacement", to="reviewer")
        author.send("two", to="#team", topic=True)
        if interrupt:
            # Stop only the disposable child, after its send succeeded but before a clean checkpoint.
            w.daemon.kill()
            self.assertNotEqual(w.daemon.wait(timeout=10), 0)
            w.stop_daemon()
            # Do not open the original database with Python before the other daemon recovers it.
            after = shutil.copytree(w.home, w.dir / "interrupted")
            marker = b"after replacement"
            self.assertTrue(marker in (after / "mairc.db-wal").read_bytes())
            self.assertFalse(marker in (after / "mairc.db").read_bytes())
        else:
            stop()
            after = w.home
        self.assertNotEqual(inspect(after), baseline)
        self.assertEqual(inspect(snapshot), baseline)

        w.use(original, "rollback")
        w.start_daemon()
        self.assertTrue(w.token() == bearer, "the hub token changed")
        access(machine)
        peer = named("reviewer")
        self.assertIn("#team", peer.rooms or [])
        self.assertEqual(peer.who("#team").topic.text, "two")
        self.assertEqual(private(peer), ["after replacement"])
        self.assertEqual(private(peer), [])
        self.assertEqual(writer.status(invite.id), accepted)
        completed = reader.respond(accepted.id, accepted.revision, "completed", "done-1", "verified")
        self.assertEqual(reader.respond(invite.id, invite.revision, "accepted", "take-1", reply), accepted)
        self.assertEqual(writer.status(invite.id), completed)
        restored = peer.notice_inbox(inbox.key)
        restored.resume()
        self.assertEqual(producer.report("two", "completed", "passed").cursor, final.cursor)
        self.assertEqual(restored.hook().items, final.items)
        self.assertEqual(restored.hook().items, [])
        self.assertTrue(restored.ack(final.cursor).acknowledged)
        self.assertTrue(producer.status().acknowledged)
        restored.revoke("unit")
        with self.assertRaises(MaircNoticeError) as revoked:
            producer.status()
        self.assertEqual(revoked.exception.status, 404)
        stop()
        inspect(w.home)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reference", required=True, help="absolute path to the reference build")
    parser.add_argument("--candidate", required=True, help="absolute path to the candidate build")
    args, remaining = parser.parse_known_args()
    Recovery.reference = check_binary(args.reference, "--reference")
    Recovery.candidate = check_binary(args.candidate, "--candidate")
    unittest.main(argv=[__file__, *remaining])
