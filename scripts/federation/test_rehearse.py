"""Exercise upgrade rehearsal guards using synthetic files and no processes."""

from contextlib import redirect_stdout
import hashlib
import io
import json
from pathlib import Path
from contextlib import closing
import sqlite3
import sys
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rehearse


class FailureSiteTest(unittest.TestCase):
    """Check that a refusal identifies a helper without echoing its inputs."""

    def test_refusal_site_omits_private_details(self):
        """Keep absolute paths, child output and errors out of the report."""
        try:
            rehearse.require(False, "/private/profile: synthetic child text")
        except rehearse.Refusal as exc:
            self.assertRegex(rehearse.failure_site(exc), r"^rehearse\.py:require:\d+$")
        else:
            self.fail("expected a refusal")


def receipt(sha, tree):
    """Construct synthetic RCH receipt lines for a fixed candidate tree."""
    content = {"schema":"rch.source_content_receipt.v1", "command_exit_code":0,
               "command_sha256":"c" * 64, "root_count":1,
               "roots":[{"is_primary":True, "project_id":"microagentIRC", "mode":"full", "file_count":1,
                          "files":[{}], "content_root":"d" * 64}]}
    return (f"[RCH] clean-overlay receipt: base={sha} overlay-fingerprint={'b' * 64} tree={tree}\n"
            "[RCH] source content receipt: " + json.dumps(content) + "\n")


def archive(path, names, symlink=False):
    """Create only synthetic archive entries in the test directory."""
    with tarfile.open(path, "w:gz") as file:
        for name in names:
            info = tarfile.TarInfo(name)
            if symlink:
                info.type = tarfile.SYMTYPE
                info.linkname = "/outside"
                file.addfile(info)
            else:
                value = ("fixture " + name).encode()
                info.size = len(value)
                file.addfile(info, io.BytesIO(value))


class RehearsalGuards(unittest.TestCase):
    """Check receipt binding, archive confinement and state verification."""

    def setUp(self):
        """Make an automatically removed synthetic test directory."""
        temp = tempfile.TemporaryDirectory(prefix="mairc-rehearsal-unit-")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()

    def test_receipts_require_matching_sha_tree_and_success(self):
        """Missing, duplicate, mismatched and failed receipts cannot authorize a run."""
        sha, tree = "a" * 40, "c" * 40
        valid = receipt(sha, tree)
        rehearse.check_receipt(valid, sha, tree)
        for value in ("", valid + valid, valid.replace(sha, "f" * 40),
                      valid.replace('"command_exit_code": 0', '"command_exit_code": 1'),
                      valid.replace('"command_exit_code": 0', '"command_exit_code": 1, "command_exit_code": 0')):
            with self.subTest(value=value[:20]), self.assertRaises(rehearse.Refusal):
                rehearse.check_receipt(value, sha, tree)

    def test_archive_extracts_exactly_once_and_never_escapes(self):
        """Reject traversal, links, duplicate binaries and missing required entries."""
        candidate = self.root / "candidate.tar.gz"
        archive(candidate, ["release/mairc", "release/maircd", "release/mairc-net"])
        result = rehearse.unpack(candidate, self.root / "good", {"mairc", "maircd", "mairc-net"})
        self.assertEqual(set(result), {"mairc", "maircd", "mairc-net"})
        self.assertEqual(result["mairc"].stat().st_mode & 0o777, 0o700)
        for index, names in enumerate((["../mairc"], ["one/mairc", "two/mairc"], ["safe/not-mairc"])):
            bad = self.root / f"bad-{index}.tar.gz"
            archive(bad, names)
            with self.subTest(names=names), self.assertRaises(rehearse.Refusal):
                rehearse.unpack(bad, self.root / f"out-{index}", {"mairc"})
        link = self.root / "link.tar.gz"
        archive(link, ["mairc"], symlink=True)
        with self.assertRaises(rehearse.Refusal):
            rehearse.unpack(link, self.root / "link-out", {"mairc"})
        self.assertFalse((self.root.parent / "mairc").exists())

    def test_prior_archive_refuses_wrong_or_missing_pin_before_starting_children(self):
        """A differently packaged version-equivalent fixture must fail before extraction or Git."""
        expected = self.root / "expected.tar.gz"
        substitute = self.root / "substitute.tar.gz"
        archive(expected, ["release/mairc"])
        archive(substitute, ["release/mairc"])
        pin = rehearse.digest(expected)
        self.assertNotEqual(pin, rehearse.digest(substitute))
        args = ["rehearse.py", "--candidate-archive", str(expected), "--prior-archive", str(substitute),
                "--source", str(self.root), "--sha", "a" * 40, "--rch-stderr", str(self.root / "receipt")]
        output = io.StringIO()
        with patch.object(rehearse.subprocess, "run", side_effect=AssertionError("child")) as child, \
                patch.object(rehearse.tarfile, "open", side_effect=AssertionError("extract")) as extract:
            with patch.object(sys, "argv", args + ["--prior-archive-sha256", pin]), redirect_stdout(output):
                self.assertEqual(rehearse.main(), 1)
            with patch.object(sys, "argv", args), patch.object(sys, "stderr", io.StringIO()), \
                    self.assertRaises(SystemExit) as missing:
                rehearse.main()
            self.assertEqual(missing.exception.code, 2)
            child.assert_not_called()
            extract.assert_not_called()
        self.assertEqual(json.loads(output.getvalue())["result"], "failed")
        self.assertNotIn(str(self.root), output.getvalue())

    def test_prior_archive_uses_only_the_verified_copy(self):
        """Changing the source pathname after checksum validation cannot change extraction."""
        original = self.root / "original.tar.gz"
        replacement = self.root / "replacement.tar.gz"
        archive(original, ["stable/mairc"])
        archive(replacement, ["other/mairc"])
        pin = rehearse.digest(original)
        open_tar = tarfile.open

        def replace_and_open(*args, **kwargs):
            replacement.replace(original)
            return open_tar(*args, **kwargs)

        with patch.object(rehearse.tarfile, "open", side_effect=replace_and_open):
            binary = rehearse.unpack_prior(original, self.root / "prior", pin)
        self.assertEqual(binary.read_bytes(), b"fixture stable/mairc")
        self.assertNotEqual(rehearse.digest(original), pin)

    def test_success_reports_the_verified_prior_archive_and_its_executable(self):
        """Keep the candidate digests and attach precise prior release provenance."""
        prior = self.root / "prior.tar.gz"
        candidate = self.root / "candidate.tar.gz"
        log = self.root / "receipt.log"
        sha, tree = "a" * 40, "b" * 40
        archive(prior, ["stable/mairc"])
        archive(candidate, ["release/mairc", "release/maircd", "release/mairc-net"])
        log.write_text(receipt(sha, tree))
        pin = rehearse.digest(prior)
        args = ["rehearse.py", "--candidate-archive", str(candidate), "--prior-archive", str(prior),
                "--prior-archive-sha256", pin, "--source", str(self.root), "--sha", sha,
                "--rch-stderr", str(log)]
        output = io.StringIO()
        with patch.object(sys, "argv", args), redirect_stdout(output), \
                patch.object(rehearse, "source_tree", return_value=tree), \
                patch.object(rehearse, "verify_content"), patch.object(rehearse, "run_profiles") as exercise:
            self.assertEqual(rehearse.main(), 0)
            exercise.assert_awaited_once()
        report = json.loads(output.getvalue())
        self.assertEqual(report, {
            "result": "passed", "candidate_sha": sha,
            "binary_sha256": {name: hashlib.sha256(f"fixture release/{name}".encode()).hexdigest()
                              for name in ("mairc", "maircd", "mairc-net")},
            "prior": {"archive_sha256": pin,
                      "binary_sha256": hashlib.sha256(b"fixture stable/mairc").hexdigest()},
        })

    def test_source_blobs_detect_added_changed_and_executable_files(self):
        """Compare complete receipt contents against one synthetic batched Git response."""
        raw = b"abc"
        oid = b"a" * 40
        listing = b"100644 blob " + oid + b"\tfile.txt\0"
        batch = oid + b" blob 3\n" + raw + b"\n"
        primary = {"files":[{"path":"file.txt", "sha256":hashlib.sha256(raw).hexdigest(),
                             "byte_count":3, "executable":False}]}
        def run(_args, **_kwargs):
            output = listing if "ls-tree" in _args else batch
            return SimpleNamespace(returncode=0, stdout=output)
        with patch.object(rehearse.subprocess, "run", side_effect=run) as mocked:
            rehearse.verify_content(self.root, "f" * 40, primary)
            self.assertEqual(mocked.call_count, 2)
        for changed in ({"files":[]}, {"files":[{**primary["files"][0], "executable":True}]},
                        {"files":[{**primary["files"][0], "sha256":"0" * 64}]}):
            with patch.object(rehearse.subprocess, "run", side_effect=run), self.assertRaises(rehearse.Refusal):
                rehearse.verify_content(self.root, "f" * 40, changed)

    def test_profile_fingerprint_detects_state_and_mode_changes(self):
        """A failed migration must not alter private profile files or permissions."""
        profile = self.root / "profile"
        profile.mkdir()
        token = profile / "token"
        token.write_bytes(b"synthetic")
        token.chmod(0o600)
        before = rehearse.tree_digest(profile)
        token.write_bytes(b"changed")
        self.assertNotEqual(before, rehearse.tree_digest(profile))
        token.write_bytes(b"synthetic")
        token.chmod(0o644)
        self.assertNotEqual(before, rehearse.tree_digest(profile))
        (profile / "link").symlink_to(token)
        with self.assertRaises(rehearse.Refusal):
            rehearse.tree_digest(profile)

    def test_database_integrity_is_required(self):
        """A valid SQLite profile is accepted and corrupt or missing data is refused."""
        home = self.root / "home"
        home.mkdir()
        with closing(sqlite3.connect(home / "mairc.db")) as db, db:
            db.execute("CREATE TABLE sample(id INTEGER PRIMARY KEY, value TEXT)")
            db.execute("INSERT INTO sample(value) VALUES ('synthetic')")
        rehearse.inspect_db(home)
        (home / "mairc.db").write_bytes(b"not a database")
        with self.assertRaises(sqlite3.DatabaseError):
            rehearse.inspect_db(home)

    def test_inspection_refuses_linked_database_and_sidecars(self):
        """Never copy another profile's database or journal through a link."""
        home = self.root / "home"
        home.mkdir()
        other = self.root / "neighbor.db"
        with closing(sqlite3.connect(other)) as db, db:
            db.execute("CREATE TABLE sample(id INTEGER PRIMARY KEY)")
        for suffix in ("", "-wal", "-shm", "-journal"):
            if suffix and not (home / "mairc.db").exists():
                (home / "mairc.db").write_bytes(other.read_bytes())
            source = home / ("mairc.db" + suffix)
            for link in (source.symlink_to, source.hardlink_to):
                link(other)
                with self.subTest(suffix=suffix, link=link.__name__), self.assertRaises(rehearse.Refusal):
                    rehearse.inspect_db(home)
                source.unlink()

    def test_startup_probe_checks_the_source_before_copying(self):
        """A linked source must not be followed into the startup-failure fixture."""
        root = self.root / "rehearsal"
        profile = root / "home"
        profile.mkdir(parents=True)
        neighbor = self.root / "neighbor"
        neighbor.write_bytes(b"fixture")
        (profile / "linked").symlink_to(neighbor)
        hub = SimpleNamespace(name="a", world=SimpleNamespace(home=profile))
        candidate = {"maircd":root / "maircd", "mairc-net":root / "mairc-net"}
        with patch.object(rehearse.shutil, "copytree", side_effect=AssertionError("copy")), \
                self.assertRaises(rehearse.Refusal):
            rehearse.fail_startup(root, hub, candidate)

    def test_migration_helpers_refuse_paths_outside_the_rehearsal(self):
        """Reject external inputs and redirected destinations before launching any helper."""
        root = self.root / "rehearsal"
        profile, snapshot = root / "home", root / "snapshot"
        profile.mkdir(parents=True)
        snapshot.mkdir()
        neighbor = self.root / "neighbor"
        neighbor.mkdir()
        outside = neighbor / "net"
        outside.write_bytes(b"fixture")
        link = root / "link"
        link.symlink_to(neighbor, target_is_directory=True)
        (root / "snapshot-restored").symlink_to(neighbor, target_is_directory=True)
        with patch.object(rehearse.subprocess, "run", side_effect=AssertionError("child")):
            for path in (neighbor, link, root):
                with self.assertRaises(rehearse.Refusal):
                    rehearse.verify_snapshot(root, path)
                with self.assertRaises(rehearse.Refusal):
                    rehearse.reject_unsafe_restore(root, path, snapshot)
                with self.assertRaises(rehearse.Refusal):
                    rehearse.reject_unsafe_restore(root, profile, path)
            with self.assertRaises(rehearse.Refusal):
                rehearse.verify_snapshot(root, snapshot)
            for path in (outside, link / "net"):
                with self.assertRaises(rehearse.Refusal):
                    rehearse.migrate(root, "verify", profile, snapshot, str(path))

    def test_continuity_is_pinned_before_candidate_processes_run(self):
        """A replacement before the prior-engine probe must not become the baseline."""
        home = self.root / "profile"
        (home / "federation-net").mkdir(parents=True)
        files = ("token", "config.json", "federation-migration.json", "federation-net/identity.key")
        for name in files:
            (home / name).write_bytes(b"synthetic")
            (home / name).chmod(0o600)
        with closing(sqlite3.connect(home / "mairc.db")) as db, db:
            db.executescript("""
                CREATE TABLE agent(name, seat);
                CREATE TABLE hook_session(session, name);
                INSERT INTO agent VALUES('Bob', 'fixture');
                INSERT INTO hook_session VALUES('rehearsal-bob', 'Bob');
            """)
        legacy = rehearse._legacy(home)
        identity = rehearse._identity(home)
        rehearse._continuity(home, legacy, identity)
        for name in files:
            file = home / name
            file.write_bytes(b"changed")
            with self.subTest(name=name), self.assertRaises(rehearse.Refusal):
                rehearse._continuity(home, legacy, identity)
            file.write_bytes(b"synthetic")
            file.chmod(0o644)
            with self.subTest(name=name), self.assertRaises(rehearse.Refusal):
                rehearse._continuity(home, legacy, identity)
            file.chmod(0o600)
        with closing(sqlite3.connect(home / "mairc.db")) as db, db:
            db.execute("UPDATE agent SET seat='other'")
        with self.assertRaises(rehearse.Refusal):
            rehearse._continuity(home, legacy, identity)
        with closing(sqlite3.connect(home / "mairc.db")) as db, db:
            db.execute("UPDATE agent SET seat='fixture'")
            db.execute("DELETE FROM hook_session")
        with self.assertRaises(rehearse.Refusal):
            rehearse._continuity(home, legacy, identity)

    def test_all_candidate_checks_must_report_success(self):
        """Missing outcomes and non-boolean flags cannot pass candidate validation."""
        valid = dict(prior_pending_checked=True, paired_replay_checked=True,
                     spoke_recovery_checked=True, newer_write_pending=True)
        rehearse._require_validation(valid)
        for invalid in ({}, None, {"prior_pending_checked": True},
                        dict(valid, paired_replay_checked=1), dict(valid, newer_write_pending=False)):
            with self.subTest(result=invalid), self.assertRaises(rehearse.Refusal):
                rehearse._require_validation(invalid)

    def test_refusal_requires_the_reconciliation_decision(self):
        """A crashing migration tool or unrelated refusal cannot prove newer-write protection."""
        def verify(code, message):
            result = SimpleNamespace(returncode=code, stderr=message)
            with patch.object(rehearse.subprocess, "run", return_value=result):
                rehearse.reject_unsafe_restore(self.root, self.root / "profile", self.root / "snapshot")

        later = b"profile has later writes and requires reconciliation\n"
        verify(1, later)
        for code, message in ((0, later), (2, later), (-9, b""), (1, b"invalid schema")):
            with self.subTest(code=code), self.assertRaises(rehearse.Refusal):
                verify(code, message)
        (self.root / "snapshot-unsafe-restore").mkdir()
        with self.assertRaises(rehearse.Refusal):
            verify(1, later)


if __name__ == "__main__":
    unittest.main()
