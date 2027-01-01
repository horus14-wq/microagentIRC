"""Exercise offline migration and recovery with synthetic SQLite profiles."""

from contextlib import closing
import os
from pathlib import Path
import shutil
import sqlite3
import tempfile
import unittest
from unittest import mock

from scripts.federation import migrate


class Interrupted(Exception):
    """Represent a process interruption at a named migration boundary."""


class Migration(unittest.TestCase):
    """Verify crash recovery, full snapshots, identity continuity and rollback guards."""

    def setUp(self):
        """Create an isolated operator workspace with an injected networking command."""
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.profile = self.root / "profile"
        self.snapshot = self.root / "snapshot"
        self.net = self.root / "mairc-net"
        self.net.write_bytes(b"synthetic executable")
        self.calls = []
        self._profile()

    def _db(self, profile=None):
        return closing(sqlite3.connect((profile or self.profile) / migrate.DB))

    def _profile(self):
        self.profile.mkdir(mode=0o700)
        with self._db() as db:
            db.executescript((migrate.SQL / "schema.sql").read_text())
            db.execute("INSERT INTO agent(name,seat,last_seen_ms) VALUES('Owl','synthetic-seat',10)")
            db.execute("INSERT INTO agent_room VALUES('Owl','all',8)")
            db.execute("INSERT INTO hook_session VALUES('synthetic-hook','Owl',11)")
            db.execute("INSERT INTO message(at_ms,sender,kind,body) VALUES(10,'Fox','pm','synthetic body')")
            db.execute("INSERT INTO delivery VALUES(1,'Owl',NULL)")
            db.commit()
        for name, value in (("token", b"fixture-token\n"), ("config.json", b"{}\n")):
            item = self.profile / name
            item.write_bytes(value)
            item.chmod(0o600)
        extra = self.profile / "old-config"
        extra.mkdir(mode=0o700)
        (extra / "backup").write_bytes(b"preserve arbitrary existing files")

    def _identity(self, executable, operation, profile):
        self.assertEqual(executable, self.net)
        self.assertEqual(profile, self.profile / migrate.NET)
        self.calls.append(operation)
        key = profile / "identity.key"
        if operation == "init":
            self.assertFalse(key.exists())
            profile.mkdir(mode=0o700, exist_ok=True)
            key.write_bytes(b"fixture-only private identity")
            key.chmod(0o600)
        self.assertIn(operation, {"init", "peer"})
        return "HubPeer99" if key.read_bytes() == b"fixture-only private identity" else "ChangedPeer99"

    def _migrate(self, checkpoint=lambda _: None):
        migrate.migrate(self.profile, self.snapshot, self.net, "ExampleHub",
                        run=self._identity, checkpoint=checkpoint)

    def _work(self, profile):
        with self._db(profile) as db:
            return (
                db.execute("SELECT name,seat FROM agent").fetchall(),
                db.execute("SELECT * FROM agent_room").fetchall(),
                db.execute("SELECT * FROM hook_session").fetchall(),
                db.execute("SELECT sender,kind,body FROM message ORDER BY id").fetchall(),
                db.execute("SELECT * FROM delivery").fetchall(),
            )

    def test_migrates_twice_and_restores_an_exact_independent_copy(self):
        """Migration preserves every legacy row and credential and initializes once."""
        original = migrate._inventory(self.profile)
        work = self._work(self.profile)
        migrate.backup(self.profile, self.snapshot)
        self._migrate()
        completed = self.profile / migrate.MARKER
        marker = completed.read_bytes()
        self._migrate()
        migrate.verify(self.profile, self.snapshot, self.net, run=self._identity)
        self.assertEqual(self.calls.count("init"), 1)
        self.assertEqual(completed.read_bytes(), marker)
        self.assertEqual(self._work(self.profile), work)
        self.assertEqual(migrate._inventory(self.profile)["token"], original["token"])
        self.assertEqual(migrate._inventory(self.profile)["config.json"], original["config.json"])
        with self._db() as db:
            hub_id = db.execute("SELECT hub_id FROM federation_hub").fetchone()[0]
            self.assertEqual(db.execute("SELECT hub_id FROM federation_migration").fetchall(), [(hub_id,)])
            self.assertFalse(any(name.startswith(("conversation_", "protected_", "fed_protected_"))
                                 for _, name in migrate._schema_objects(db)))
        migrate.rollback(self.profile, self.snapshot)
        restored = self.root / "restored"
        migrate.rollback(self.profile, self.snapshot, restored)
        self.assertEqual(migrate._inventory(restored), original)
        self.assertEqual(self._work(restored), work)
        self.assertTrue(completed.exists())

    def test_retains_managed_ownership_and_pending_mail(self):
        """Carry a protected queue through migration and refuse a stale rollback after an ack."""
        agent, hub, public = "a" * 32, "b" * 32, "c" * 64
        with self._db() as db:
            db.executescript((migrate.SQL / "identity-v1.sql").read_text())
            db.executescript((migrate.SQL / "protected-v1.sql").read_text())
            db.execute("PRAGMA foreign_keys=ON")
            db.execute("INSERT INTO conversation_hub_v1 VALUES(1,?)", (hub,))
            db.execute("INSERT INTO conversation_v1 VALUES(?,?,'host',1,0,'synthetic-seat',0)", (agent, public))
            db.execute("UPDATE conversation_identity_v1 SET id=? WHERE name='Owl'", (agent,))
            db.execute("INSERT INTO protected_mail_v1(src_hub,sender,id,recipient,digest,envelope,accepted_ms,expires)"
                       " VALUES(?, 'fixture', 'one', ?, 'digest', ?, 10, 1000)", (hub, agent, b"opaque"))
            db.commit()
        migrate.backup(self.profile, self.snapshot)
        self._migrate()
        migrate.verify(self.profile, self.snapshot, self.net, run=self._identity)
        destination = self.root / "copy"
        migrate.rollback(self.profile, self.snapshot, destination)
        for path in (self.profile, destination):
            with self._db(path) as db:
                self.assertEqual(db.execute("SELECT owner FROM conversation_mail_v1").fetchall(), [(agent,)])
                self.assertEqual(db.execute("SELECT recipient,envelope FROM protected_mail_v1").fetchall(),
                                 [(agent, b"opaque")])
                with self.assertRaisesRegex(sqlite3.IntegrityError, "managed conversation"):
                    db.execute("UPDATE agent SET seat=NULL WHERE name='Owl'")
        with self._db() as db:
            db.execute("UPDATE protected_mail_v1 SET state='delivered',envelope=NULL")
            db.commit()
        with self.assertRaisesRegex(migrate.MigrationError, "reconciliation"):
            migrate.rollback(self.profile, self.snapshot, self.root / "stale")

    def test_rejects_mail_schema_without_its_parent(self):
        """An empty queue can pass the row checks even when its owner table is absent."""
        with self._db() as db:
            db.executescript((migrate.SQL / "protected-v1.sql").read_text())
        with self.assertRaisesRegex(migrate.MigrationError, "unsupported hub schema"):
            migrate.backup(self.profile, self.snapshot)
        self.assertFalse(self.snapshot.exists())

    def test_rejects_incomplete_owner_schema_and_database_switch(self):
        """Never certify an incomplete conversion or a profile missing an ownership trigger."""
        for suffix in (".switch", ".cipher"):
            marker = self.profile / (migrate.DB + suffix)
            marker.touch(mode=0o600)
            with self.assertRaisesRegex(migrate.MigrationError, "database maintenance"):
                migrate.backup(self.profile, self.snapshot)
            self.assertFalse(self.snapshot.exists())
            marker.unlink()
        with self._db() as db:
            db.executescript((migrate.SQL / "identity-v1.sql").read_text())
            db.execute("DROP TRIGGER conversation_hold")
            db.commit()
        with self.assertRaisesRegex(migrate.MigrationError, "unsupported hub schema"):
            migrate.backup(self.profile, self.snapshot)
        self.assertFalse(self.snapshot.exists())

    def test_restart_reuses_key_and_stable_hub_id_at_each_commit_boundary(self):
        """Interrupt identity file creation, SQLite writes and marker publication in order."""
        migrate.backup(self.profile, self.snapshot)
        marker = self.profile / migrate.MARKER
        key = self.profile / migrate.KEY
        intent = self.profile / migrate.INTENT

        def stop_at(wanted):
            def stop(stage):
                if stage == wanted:
                    raise Interrupted(stage)
            return stop

        before = self._work(self.profile)
        for stage in ("identity-file-written", "identity-ready", "before-commit", "after-commit"):
            with self.subTest(stage=stage):
                with self.assertRaises(Interrupted):
                    self._migrate(stop_at(stage))
                self.assertFalse(marker.exists())
                self.assertTrue(key.exists())
                self.assertTrue(intent.exists())
                self.assertEqual(self._work(self.profile), before)
                with self._db() as db:
                    has_table = db.execute("SELECT 1 FROM sqlite_schema WHERE name='federation_hub'").fetchone()
                self.assertEqual(bool(has_table), stage == "after-commit")
                if stage == "before-commit":
                    restored = self.root / "interruption-recovery"
                    migrate.rollback(self.profile, self.snapshot, restored)
                    self.assertEqual(migrate._inventory(restored), migrate._inventory(self.snapshot / "profile"))
        prepared = migrate._json_read(intent)
        fingerprint = migrate._file_digest(key)
        self._migrate()
        self.assertEqual(migrate._json_read(marker)["hubId"], prepared["hubId"])
        self.assertEqual(migrate._file_digest(key), fingerprint)
        self.assertEqual(self.calls.count("init"), 1)
        self.assertFalse(intent.exists())

    def test_snapshot_includes_wal_and_recovers_committed_uncheckpointed_work(self):
        """Copy WAL and shared-memory sidecars before opening a verification database."""
        source = self.root / "wal-source"
        shutil.copytree(self.profile, source)
        with self._db(source) as db:
            db.execute("PRAGMA journal_mode=WAL")
            db.execute("PRAGMA wal_autocheckpoint=0")
            db.execute("INSERT INTO message(at_ms,sender,kind,body) VALUES(11,'Fox','pm','WAL fixture')")
            db.execute("INSERT INTO delivery VALUES(2,'Owl',NULL)")
            db.commit()
            for filename in migrate.SQLITE_FILES:
                if (source / filename).exists():
                    shutil.copy2(source / filename, self.profile / filename)
        migrate.backup(self.profile, self.snapshot)
        copied = self.snapshot / "profile"
        self.assertTrue((copied / (migrate.DB + "-wal")).is_file())
        self.assertTrue((copied / (migrate.DB + "-shm")).is_file())
        restored = self.root / "restored"
        migrate.restore(self.snapshot, restored)
        self.assertEqual(migrate._inventory(restored), migrate._inventory(copied))
        self._migrate()
        self.assertEqual(len(self._work(self.profile)[3]), 2)

    def test_refuses_missing_or_incomplete_backup_without_mutating_profile(self):
        """A missing snapshot or missing archived credential cannot authorize a write."""
        original = migrate._inventory(self.profile)
        with self.assertRaises(migrate.MigrationError):
            self._migrate()
        migrate.backup(self.profile, self.snapshot)
        (self.snapshot / "profile/token").unlink()
        with self.assertRaisesRegex(migrate.MigrationError, "incomplete"):
            self._migrate()
        self.assertEqual(migrate._inventory(self.profile), original)
        self.assertEqual(self.calls, [])

    def test_refuses_corruption_unknown_schema_and_active_profile(self):
        """Reject unusable databases and daemon state before publishing a snapshot."""
        cases = ("unknown-table", "bad-user-version", "corrupt-database", "running")
        original = self.root / "original"
        shutil.copytree(self.profile, original)
        for case in cases:
            with self.subTest(case=case):
                if case == "running":
                    (self.profile / "daemon.pid").write_text("1234\n")
                elif case == "corrupt-database":
                    (self.profile / migrate.DB).write_bytes(b"not a database")
                else:
                    with self._db() as db:
                        statement = ("CREATE TABLE unexpected(value)" if case == "unknown-table"
                                     else "PRAGMA user_version=37")
                        db.execute(statement)
                        db.commit()
                unchanged = migrate._inventory(self.profile)
                with self.assertRaises((migrate.MigrationError, sqlite3.DatabaseError)):
                    migrate.backup(self.profile, self.snapshot)
                self.assertFalse(self.snapshot.exists())
                self.assertFalse((self.profile / migrate.MARKER).exists())
                self.assertEqual(migrate._inventory(self.profile), unchanged)
                shutil.rmtree(self.profile)
                shutil.copytree(original, self.profile)

    def test_active_writer_blocks_before_pid_publication(self):
        """Take the kernel lock used by a starting daemon without creating a PID or running it."""
        if os.name == "nt":
            lock = self.profile / "daemon.lock"
            lock.touch()
            descriptor = os.open(lock, os.O_RDWR)
        else:
            descriptor = os.open(self.profile, os.O_RDONLY | os.O_DIRECTORY)
        self.addCleanup(os.close, descriptor)
        migrate.backup(self.profile, self.snapshot)
        before = migrate._inventory(self.profile)
        with self.subTest("writer without PID"):
            if os.name == "nt":
                import msvcrt
                msvcrt.locking(descriptor, msvcrt.LK_NBLCK, 1)
            else:
                import fcntl
                fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.assertFalse((self.profile / "daemon.pid").exists())
            for operation in (
                lambda: migrate.backup(self.profile, self.root / "new-snapshot"),
                self._migrate,
                lambda: migrate.verify(self.profile, self.snapshot, self.net, run=self._identity),
                lambda: migrate.rollback(self.profile, self.snapshot),
            ):
                with self.assertRaisesRegex(migrate.MigrationError, "profile writer is active"):
                    operation()
            self.assertFalse((self.root / "new-snapshot").exists())
            self.assertEqual(migrate._inventory(self.profile), before)
            self.assertEqual(self.calls, [])

    def test_restore_and_rollback_share_the_destination_gate(self):
        """Refuse a competing publication at an absent path and leave legacy bytes unchanged."""
        migrate.backup(self.profile, self.snapshot)
        before = migrate._inventory(self.profile)
        destination = self.root / "restore"
        with migrate._lock(destination):
            for operation in (
                lambda: migrate.restore(self.snapshot, destination),
                lambda: migrate.rollback(self.profile, self.snapshot, destination),
            ):
                with self.assertRaisesRegex(migrate.MigrationError, "another profile operation"):
                    operation()
            self.assertFalse(destination.exists())
        migrate.restore(self.snapshot, destination)
        self.assertEqual(migrate._inventory(destination), before)
        self.assertEqual(migrate._inventory(self.profile), before)

    def test_restore_preserves_a_destination_created_during_verification(self):
        """Refuse publication when the destination appears while the staged copy is validated."""
        migrate.backup(self.profile, self.snapshot)
        destination = self.root / "restore"
        original_sync = migrate._sync_tree

        def sync_then_create(path, entries):
            original_sync(path, entries)
            destination.mkdir()

        with mock.patch.object(migrate, "_sync_tree", side_effect=sync_then_create):
            with self.assertRaisesRegex(migrate.MigrationError, "already exists"):
                migrate.restore(self.snapshot, destination)
        self.assertTrue(destination.is_dir())
        self.assertEqual(list(destination.iterdir()), [])

    def test_runtime_hub_budget_preserves_reconciliation_and_old_preparations(self):
        """Recognize a populated hub budget created by the older daemon's inline SQL."""
        migrate.backup(self.profile, self.snapshot)
        self._migrate()
        with self._db() as db:
            db.execute("SELECT singleton, credit, updated_ms FROM federation_hub_budget")
            db.execute("DROP TABLE federation_hub_budget")
            db.commit()
        self._migrate()
        migrate.verify(self.profile, self.snapshot, self.net, run=self._identity)
        with self._db() as db:
            db.execute("""CREATE TABLE federation_hub_budget (
                singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                credit INTEGER NOT NULL CHECK(credit>=0), updated_ms INTEGER NOT NULL
            )""")
            db.execute("INSERT INTO federation_hub_budget VALUES (1, 4, 10)")
            db.execute("UPDATE agent SET doing='post-upgrade fixture'")
            db.commit()
        before = migrate._inventory(self.profile)
        migrate.verify(self.profile, self.snapshot, self.net, run=self._identity)
        migrate.rollback(self.profile, self.snapshot)
        destination = self.root / "restore"
        with self.assertRaisesRegex(migrate.MigrationError, "later writes.*reconciliation"):
            migrate.rollback(self.profile, self.snapshot, destination)
        self.assertFalse(destination.exists())
        self.assertEqual(migrate._inventory(self.profile), before)
        with self._db() as db:
            db.execute("ALTER TABLE federation_hub_budget ADD COLUMN unexpected TEXT")
            db.commit()
        with self.assertRaisesRegex(migrate.MigrationError, "unsupported hub schema"):
            migrate.verify(self.profile, self.snapshot, self.net, run=self._identity)

    def test_rollback_preserves_later_writes_and_refuses_changed_keys(self):
        """Prefer a healthy current profile and block a destructive rollback."""
        migrate.backup(self.profile, self.snapshot)
        self._migrate()
        with self._db() as db:
            db.execute("UPDATE agent SET doing='post-migration fixture'")
            db.commit()
        before = migrate._inventory(self.profile)
        migrate.rollback(self.profile, self.snapshot)
        destination = self.root / "restore"
        with self.assertRaisesRegex(migrate.MigrationError, "reconciliation"):
            migrate.rollback(self.profile, self.snapshot, destination)
        self.assertFalse(destination.exists())
        self.assertEqual(migrate._inventory(self.profile), before)
        key = self.profile / migrate.KEY
        key.write_bytes(b"replacement")
        with self.assertRaisesRegex(migrate.MigrationError, "identity"):
            migrate.verify(self.profile, self.snapshot, self.net, run=self._identity)
        with self.assertRaisesRegex(migrate.MigrationError, "identity"):
            self._migrate()
        self.assertEqual(self.calls.count("init"), 1)
        self.assertEqual(key.read_bytes(), b"replacement")

    @unittest.skipIf(os.name == "nt", "symlink setup requires additional Windows privileges")
    def test_snapshot_rejects_links_and_noncanonical_paths(self):
        """Do not follow profile aliases out of the explicitly supplied workspace."""
        alias = self.root / "alias"
        alias.symlink_to(self.profile, target_is_directory=True)
        with self.assertRaisesRegex(migrate.MigrationError, "symbolic"):
            migrate.backup(alias, self.snapshot)
        (self.profile / "suspicious").symlink_to(self.net)
        with self.assertRaisesRegex(migrate.MigrationError, "link"):
            migrate.backup(self.profile, self.snapshot)
        (self.profile / "suspicious").unlink()
        migrate.backup(self.profile, self.snapshot)
        (self.profile / migrate.DB).unlink()
        (self.profile / migrate.DB).symlink_to(self.snapshot / "profile" / migrate.DB)
        with self.assertRaisesRegex(migrate.MigrationError, "link"):
            self._migrate()
        self.assertEqual(self.calls, [])


if __name__ == "__main__":
    unittest.main()
