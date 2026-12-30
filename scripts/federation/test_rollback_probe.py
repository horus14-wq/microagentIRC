"""Check prior-engine probe fingerprints using synthetic SQLite files only."""

from pathlib import Path
from contextlib import closing
import sqlite3
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rehearse


class Probe(unittest.TestCase):
    """Detect changed migration records, credentials and federation state."""

    def setUp(self):
        """Create synthetic private metadata and a small federation database."""
        temp = tempfile.TemporaryDirectory(prefix="mairc-prior-probe-")
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name) / "home"
        self.home.mkdir()
        (self.home / "federation-net").mkdir()
        for name in ("token", "config.json", "federation-migration.json", "federation-net/identity.key"):
            path = self.home / name
            path.write_bytes(b"synthetic")
            path.chmod(0o600)
        with closing(sqlite3.connect(self.home / "mairc.db")) as db, db:
            db.execute("CREATE TABLE federation_migration(id INTEGER PRIMARY KEY, marker TEXT)")
            db.execute("INSERT INTO federation_migration VALUES (1, 'original')")
            db.execute("CREATE TABLE federation_receipt(id INTEGER PRIMARY KEY, state TEXT)")
            db.execute("INSERT INTO federation_receipt VALUES (1, 'accepted')")

    def test_federation_state_changes_are_detected(self):
        """A changed durable receipt or migration marker must fail compatibility."""
        before = rehearse.federation_fingerprint(self.home)
        with closing(sqlite3.connect(self.home / "mairc.db")) as db, db:
            db.execute("UPDATE federation_receipt SET state='changed'")
        self.assertNotEqual(before, rehearse.federation_fingerprint(self.home))
        with closing(sqlite3.connect(self.home / "mairc.db")) as db, db:
            db.execute("UPDATE federation_receipt SET state='accepted'")
        self.assertEqual(before, rehearse.federation_fingerprint(self.home))
        (self.home / "federation-migration.json").write_bytes(b"changed")
        self.assertNotEqual(before, rehearse.federation_fingerprint(self.home))

    def test_missing_network_identity_is_refused(self):
        """A deleted identity cannot be mistaken for a compatible rollback."""
        (self.home / "federation-net/identity.key").unlink()
        with self.assertRaises(rehearse.Refusal):
            rehearse.federation_fingerprint(self.home)


if __name__ == "__main__":
    unittest.main()
