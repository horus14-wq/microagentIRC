"""Pin the exact additions accepted in comparisons with the last Go release."""

import json
from pathlib import Path
import tempfile
import unittest

from scripts import parity


PAIR = ("0.1.0-rc11", "0.1.0-rc13")
GO, RUST = ({"kind": "http", "path": "/v1/status", "body": f'{{"version":"{v}","uptime_s":1}}'} for v in PAIR)
GO_CLI, RUST_CLI = ({"kind": "proc", "role": "cli", "args": ["version"], "stdout": v + "\n"} for v in PAIR)
DB = {"kind": "db", "schema": [["table", "message", "legacy"]], "tables": {"message": [[1, "body"]]}}
FILES = {"kind": "files", "files": []}
CLI = {"kind": "proc", "role": "cli", "args": ["config"], "stdout": "hub = \n"}


def _compare(*events, pair=PAIR):
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "events.jsonl"
        original = "".join(json.dumps(event) + "\n" for event in events)
        path.write_text(original, encoding="utf-8")
        result = [json.loads(row) for row in parity._release_lines(path, pair)]
        if path.read_text(encoding="utf-8") != original:
            raise AssertionError("comparison changed the transcript")
        return result


class ReleaseParity(unittest.TestCase):
    """Extend the Go expectation once and preserve every byte of new output."""

    def test_additions_apply_only_to_the_selected_pair(self):
        """Other releases and raw comparisons keep the original schema and CLI output."""
        for pair in (None, (PAIR[0], "0.1.0-rc12"), (PAIR[1], PAIR[1])):
            with self.subTest(pair=pair):
                self.assertEqual(_compare(GO, DB, FILES, CLI, pair=pair)[1:], [DB, FILES, CLI])
        _, _, db, files, cli = _compare(GO, GO_CLI, DB, FILES, CLI)
        self.assertEqual(len(db["schema"]), 11)
        self.assertEqual(len(db["tables"]), 7)
        self.assertEqual(db["tables"]["message"], [[1, "body"]])
        self.assertEqual(files["files"], [{"path": "daemon.lock", "size": 0, "text": "", "sha256": "<SHA>"}])
        self.assertEqual(len(cli["stdout"].splitlines()), 13)
        self.assertTrue(cli["stdout"].endswith("spoke_buffer_ms = 30000\n"))
        self.assertEqual(_compare(RUST, db, files, cli)[1:], [db, files, cli])

    def test_config_defaults_follow_the_cli_build(self):
        """Keep mixed CLI and daemon comparisons independent in both directions."""
        _, _, full = _compare(GO, GO_CLI, CLI)
        self.assertEqual(_compare(RUST, GO_CLI, CLI)[-1], full)
        self.assertEqual(_compare(GO, RUST_CLI, full)[-1], full)
        self.assertNotEqual(_compare(GO, RUST_CLI, CLI)[-1], full)
        self.assertEqual(_compare(GO, CLI)[-1], CLI)

    def test_candidate_damage_is_not_normalized(self):
        """Missing additions, modified SQL, new data or a nonempty lock must differ."""
        _, _, db, files, cli = _compare(GO, GO_CLI, DB, FILES, CLI)
        for expected, actual in ((db, DB), (files, FILES), (cli, CLI)):
            self.assertNotEqual(_compare(RUST, actual)[1], expected)
        for key in ("message", "protected_workflow_v1", "federation_message"):
            changed = {"tables": {**db["tables"], key: [[1, "unexpected"]]}}
            self.assertNotEqual(_compare(RUST, {**db, **changed})[1], db)
        for schema in (db["schema"][1:], [db["schema"][0][:2] + ["changed SQL"], *db["schema"][1:]]):
            self.assertNotEqual(_compare(RUST, {**db, "schema": schema})[1], db)
        dirty = {"files": [{**files["files"][0], "size": 3, "text": "bad"}]}
        self.assertNotEqual(_compare(RUST, {**files, **dirty})[1], files)
        wrong = {"stdout": cli["stdout"].replace("30000", "12345")}
        self.assertNotEqual(_compare(RUST, {**cli, **wrong})[1], cli)

    def test_downgrade_still_requires_the_added_tables_and_lock(self):
        """A rollback must preserve the physical state written by Rust."""
        _, before, _, _, db, files = _compare(GO, DB, RUST, GO, DB, FILES)
        self.assertEqual((db, files), (DB, FILES))
        self.assertNotEqual(db, before)
        self.assertEqual(_compare(RUST, GO, before)[2], before)
