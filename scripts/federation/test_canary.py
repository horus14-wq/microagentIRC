"""Test synthetic canary continuity without starting applications or network services."""

from copy import deepcopy
from contextlib import redirect_stdout
import io
import json
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import canary
from test_cohort import NOW, SHA, document


class Canary(unittest.TestCase):
    """Require eligible evidence and simulate only isolated in-memory state."""

    def test_eligible_simulation_is_not_rollout_approval(self):
        """Even a complete synthetic rehearsal cannot authorize a live transition."""
        with patch("subprocess.Popen", side_effect=AssertionError("process started")), \
                patch("socket.socket", side_effect=AssertionError("network opened")):
            result = canary.exercise(document(), "group1", SHA, NOW)
        self.assertEqual(result["result"], "synthetic_pass")
        self.assertFalse(result["operator_approval"])
        self.assertFalse(result["live_transition"])
        self.assertEqual(result["measurements"], "previously_assessed_only")

    def test_malformed_neighbor_does_not_shadow_the_selected_group(self):
        """Use the eligible record even when its name is the literal word invalid."""
        data = document()
        data["groups"][0]["group"] = "invalid"
        data["groups"].append({"group":"bad/path"})
        self.assertEqual(canary.exercise(data, "invalid", SHA, NOW)["result"], "synthetic_pass")
        data["groups"].append({"group":"invalid"})
        with self.assertRaises(canary.Refusal):
            canary.exercise(data, "invalid", SHA, NOW)

    def test_unknown_failed_or_stale_groups_never_enter(self):
        """Reject a missing group, stale SHA and failed receipt recovery."""
        for data, group, sha in ((document(), "missing", SHA), (document(), "group1", "b" * 40)):
            with self.assertRaises(canary.Refusal):
                canary.exercise(data, group, sha, NOW)
        data = document()
        data["groups"][0]["rehearsal"]["receipt_recovery"] = False
        with self.assertRaises(canary.Refusal):
            canary.exercise(data, "group1", SHA, NOW)

    def test_failed_transition_keeps_receipts_writes_and_unrelated_spoke(self):
        """Keep newer accepted work instead of restoring a stale snapshot."""
        fixture = canary.SyntheticCanary()
        unrelated = deepcopy(fixture.unrelated)
        fixture.backup()
        fixture.join("peer", "peer")
        self.assertEqual(fixture.deliver(), ["before"])
        fixture.restart()
        self.assertEqual(fixture.deliver(), [])
        fixture.selected["accepted"].append("new-work")
        fixture.selected["pending"].append("new-pending")
        fixture.fail_back()
        self.assertTrue(fixture.selected["legacy_running"])
        self.assertEqual(fixture.selected["pending"], ["new-pending"])
        self.assertEqual(fixture.selected["accepted"], ["new-work"])
        self.assertIn("before", fixture.selected["consumed"])
        self.assertEqual(fixture.unrelated, unrelated)

    def test_wrong_peer_and_missing_backup_leave_state_unchanged(self):
        """Refuse unapproved or unbacked requests before touching synthetic state."""
        fixture = canary.SyntheticCanary()
        original = deepcopy(fixture.selected)
        with self.assertRaises(canary.Refusal):
            fixture.join("peer", "peer")
        fixture.backup()
        with self.assertRaises(canary.Refusal):
            fixture.join("wrong", "peer")
        self.assertEqual(fixture.selected, original)

    def test_cli_refuses_duplicate_evidence_fields(self):
        """A duplicate field cannot erase an unsuccessful cohort observation."""
        raw = json.dumps(document()).replace('"supported": true', '"supported": false, "supported": true')
        with TemporaryDirectory() as directory:
            source = Path(directory) / "evidence.json"
            source.write_text(raw)
            with redirect_stdout(io.StringIO()) as output, patch.object(sys, "argv", ["canary", str(source),
                    "--group", "group1", "--candidate-sha", SHA, "--now-ms", str(NOW)]):
                self.assertEqual(canary.main(), 1)
            self.assertEqual(json.loads(output.getvalue())["result"], "ineligible_or_invalid")


if __name__ == "__main__":
    unittest.main()
