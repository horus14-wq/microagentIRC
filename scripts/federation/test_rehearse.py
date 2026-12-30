"""Exercise upgrade rehearsal guards using synthetic files and no processes."""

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
        self.root = Path(temp.name)

    def test_receipts_require_matching_sha_tree_and_success(self):
        """Missing, duplicate, mismatched and failed receipts cannot authorize a run."""
        sha, tree = "a" * 40, "c" * 40
        valid = receipt(sha, tree)
        rehearse.check_receipt(valid, sha, tree)
        for value in ("", valid + valid, valid.replace(sha, "f" * 40),
                      valid.replace('"command_exit_code": 0', '"command_exit_code": 1')):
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

    def test_source_blobs_detect_added_changed_and_executable_files(self):
        """Compare complete receipt contents against one synthetic batched Git response."""
        import hashlib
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


if __name__ == "__main__":
    unittest.main()
