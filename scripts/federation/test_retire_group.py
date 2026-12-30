"""Offline retirement tests using only invented labels, evidence and operator records."""

from contextlib import redirect_stdout
from copy import deepcopy
import hashlib
import io
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import canary
import retire_group as gate
from test_cohort import NOW, SHA, document


def _encode(value):
    return json.dumps(value, separators=(",", ":")).encode()


def _hash(raw):
    return hashlib.sha256(raw).hexdigest()


def _flags(names):
    return dict.fromkeys(names, True)


def _fixture():
    cohort = document()
    group = cohort["groups"][0]
    binaries = group["candidate_binary_sha256"]
    common = {"group": "group1", "candidate_sha": SHA}
    observed = {**common, "conditions": group["tor"]["conditions"], "binary_sha256": binaries,
                "config_sha256": group["tor"]["config_sha256"],
                "operator_approval": True, "result": "passed"}
    snapshot = {**common, "manifest_sha256": "e" * 64}
    targets = {"ssh_forward": ["mairc-group1-ssh-legacy"],
               "https_hub": ["mairc-group1-https-ref"], "spoke_token": ["mairc-group1-token-old"]}
    resources = [
        {"group": "group1", "hub": "hub1", "spoke": "spoke1", "kind": kind, "id": name,
         "state": state, "mairc_only": True, "in_use": False}
        for (kind, [name]), state in zip(targets.items(), ("stopped", "disabled", "superseded"))
    ]
    data = {
        "cohort": cohort,
        "rehearsal": {"source": "rehearsal1", "captured_ms": 9000,
                      "report": {"candidate_sha": SHA, "binary_sha256": binaries, "result": "passed",
                                 "prior": {"archive_sha256": "a" * 64, "binary_sha256": "b" * 64}},
                      "checks": _flags(["clean_tree", "clean_overlay", "no_overlay", "provenance_verified"])},
        "canary": {**observed, "source": "staging1", "captured_ms": 9100, "kind": "observed_staging",
                   "live_transition": False, "approval_source": "canary-ok", "checks": _flags(gate._STAGING)},
        "backup": {**snapshot, "source": "snapshot1", "captured_ms": 9200, "verified_ms": 9300, "verified": True},
        "recovery": {**snapshot, "source": "restore1", "captured_ms": 9400, "checks": _flags(gate._RECOVERY)},
        "transition": {
            **observed, **snapshot, "source": "transition1", "kind": "observed_transition",
            "live_transition": True, "approval_source": "transition-ok", "stopped_ms": 9500,
            "captured_ms": 9600, "checks": _flags(gate._CONTINUITY), "resources": resources,
            "continuity": {"seats_before": {"seat1": "a", "seat2": "b"}, "seats_after": {"seat1": "a", "seat2": "b"},
                           "pending": ["r1", "r2"], "delivered": ["r2", "r1"], "consumed": ["r0"], "replayed": []},
        },
    }
    approval = {**common, "operator": "fixture", "source": "review1", "action": "retire_mairc_group",
                "approved": True, "approved_ms": 9700, "expires_ms": 10500, "max_backup_age_ms": 800,
                "targets": targets}
    # Simulate distinct input documents without shared object references.
    return json.loads(_encode(data)), approval


def _inputs(data, approval):
    raw = data if isinstance(data, bytes) else _encode(data)
    record = _encode({**approval, "evidence_sha256": _hash(raw)})
    return raw, record, _hash(record)


def _assess(data, approval, group="group1", sha=SHA, now=NOW):
    return gate.assess(*_inputs(data, approval), group, sha, now)


class Retirement(unittest.TestCase):
    """Prove that failure always preserves the prior path and token."""

    def assertRetained(self, report):
        """Check every refusal for retention and absence of authorizable targets."""
        self.assertEqual(report["result"], "retain")
        self.assertEqual(report["old_path"], "retain")
        self.assertEqual(report["token"], "retain")
        self.assertEqual(report["targets"], {})
        self.assertIs(report["actions_performed"], False)

    def test_rehearsal_prior_provenance_is_validated_and_covered_by_the_review(self):
        """Accept a pinned rehearsal while retaining the old path after any unreviewed change."""
        data, approval = _fixture()
        report = data["rehearsal"]["report"]
        report["prior"] = {"archive_sha256": "a" * 64, "binary_sha256": "b" * 64}
        _, approval_raw, approval_pin = _inputs(data, approval)
        self.assertEqual(_assess(data, approval)["result"], "permitted_for_operator")
        legacy = deepcopy(data)
        del legacy["rehearsal"]["report"]["prior"]
        self.assertRetained(_assess(legacy, approval))
        for wrong in ({"archive_sha256": "c" * 64}, {"binary_sha256": "d" * 64}):
            changed = deepcopy(data)
            changed["rehearsal"]["report"]["prior"].update(wrong)
            result = gate.assess(_encode(changed), approval_raw, approval_pin, "group1", SHA, NOW)
            self.assertRetained(result)
            self.assertEqual(result["reason"], "review_digest_mismatch")
        for wrong in ({"archive_sha256": "a" * 64}, {"binary_sha256": "b" * 64},
                      {"archive_sha256": "wrong", "binary_sha256": "b" * 64}):
            report["prior"] = wrong
            self.assertRetained(_assess(data, approval))

    def test_failed_measurements_keep_old_path_even_with_review(self):
        """A newly reviewed failed measurement cannot qualify the group for retirement."""
        for metric, mutation in (("send", {"p95_ms": 100000, "p99_ms": 100000}),
                                 ("hook_cold", {"p95_ms": 100000, "p99_ms": 100000}),
                                 ("reconnect_first_delivery", {"p95_ms": 100000, "p99_ms": 100000}),
                                 ("recovery", {"attempts": 1001, "timeout": 1})):
            with self.subTest(metric=metric):
                data, approval = _fixture()
                data["cohort"]["groups"][0]["tor"]["metrics"][metric].update(mutation)
                self.assertRetained(_assess(data, approval))

    def test_empty_read_must_qualify_before_canary_and_retirement(self):
        """A fresh approval cannot replace a missing or failed empty-read comparison."""
        for path in ("old", "tor", "slow"):
            with self.subTest(case=path):
                data, approval = _fixture()
                group = data["cohort"]["groups"][0]
                if path == "slow":
                    baseline = group["old"]["metrics"]["read"]["p99_ms"]
                    budget = data["cohort"]["policy"]["warm_p99_delta_ms"]
                    group["tor"]["metrics"]["read"]["p99_ms"] = baseline + budget + 1
                else:
                    del group[path]["metrics"]["read"]
                with self.assertRaises(canary.Refusal):
                    canary.exercise(data["cohort"], "group1", SHA, NOW)
                self.assertRetained(_assess(data, approval))

    def test_only_selected_group_and_named_resources_can_pass(self):
        """A failed unrelated group remains separate even when this group passes."""
        data, approval = _fixture()
        other = deepcopy(data["cohort"]["groups"][0])
        other.update(group="group2", supported=False)
        data["cohort"]["groups"].append(other)
        original = deepcopy((data, approval))
        with patch("socket.socket", side_effect=AssertionError("socket")), \
                patch("subprocess.Popen", side_effect=AssertionError("child")):
            report = _assess(data, approval)
        self.assertEqual(report, {"result": "permitted_for_operator", "group": "group1",
                                  "candidate_sha": SHA, "targets": approval["targets"], "actions_performed": False})
        self.assertEqual((data, approval), original)
        self.assertRetained(_assess(data, approval, group="group2"))
        self.assertRetained(_assess(data, approval, sha="b" * 40))
        self.assertRetained(_assess(data, approval, now=NOW + 1))

    def test_approval_and_exact_bytes_are_pinned(self):
        """Reject stale, missing, pre-transition and altered approvals or evidence."""
        data, approval = _fixture()
        evidence, record, pin = _inputs(data, approval)
        for inputs in ((evidence + b" ", record, pin), (evidence, record + b" ", pin),
                       (evidence, record, "f" * 64), (evidence, b"", pin)):
            self.assertRetained(gate.assess(*inputs, "group1", SHA, NOW))
        for key, bad in (("approved", 1), ("approved", False), ("operator", ""), ("action", "stop"),
                         ("group", "other"), ("candidate_sha", "b" * 40), ("approved_ms", 9599),
                         ("expires_ms", NOW), ("approved_ms", NOW + 1), ("max_backup_age_ms", True)):
            with self.subTest(key=key, bad=bad):
                self.assertRetained(_assess(data, {**approval, key: bad}))
        for key in approval:
            self.assertRetained(_assess(data, {k: v for k, v in approval.items() if k != key}))

    def test_synthetic_rehearsal_never_substitutes_for_observations(self):
        """The real output of the model cannot be passed as an actual group record."""
        data, approval = _fixture()
        simulation = canary.exercise(data["cohort"], "group1", SHA, NOW)
        for key in ("canary", "transition"):
            self.assertRetained(_assess({**data, key: simulation}, approval))
            for field, value in (("result", "synthetic_pass"), ("kind", "simulation"),
                                 ("operator_approval", False), ("live_transition", key != "transition"),
                                 ("binary_sha256", {}), ("config_sha256", "f" * 64), ("conditions", {})):
                changed = deepcopy(data)
                changed[key][field] = value
                self.assertRetained(_assess(changed, approval))
        for key in data:
            self.assertRetained(_assess({k: v for k, v in data.items() if k != key}, approval))

    def test_recompute_eligibility_and_bind_clean_candidate(self):
        """Failed samples, duplicate groups and mismatched binary receipts cannot pass."""
        data, approval = _fixture()
        row = data["cohort"]["groups"][0]
        for patch_group in ({"supported": False}, {"captured_ms": 1000}, {"valid_until_ms": NOW - 1},
                            {"candidate_sha": "b" * 40}, {"rehearsal": {}}, {"tor": {}},
                            {"old": {"metrics": {}}}, {"result": "synthetic_pass"}):
            changed = deepcopy(data)
            changed["cohort"]["groups"][0].update(patch_group)
            self.assertRetained(_assess(changed, approval))
        for key, value in (("source", "wrong"), ("captured_ms", 8999), ("report", {"result": "failed"})):
            changed = deepcopy(data)
            changed["rehearsal"][key] = value
            self.assertRetained(_assess(changed, approval))
        changed = deepcopy(data)
        changed["rehearsal"]["report"]["binary_sha256"]["mairc-net"] = "f" * 64
        self.assertRetained(_assess(changed, approval))
        data["cohort"]["groups"].append(row)
        self.assertRetained(_assess(data, approval))

    def test_both_trials_must_match_the_measured_configuration(self):
        """Even agreement between approved trials cannot qualify an unmeasured configuration."""
        data, approval = _fixture()
        data["canary"]["config_sha256"] = data["transition"]["config_sha256"] = "f" * 64
        report = _assess(data, approval)
        self.assertRetained(report)
        self.assertEqual(report["reason"], "configuration_mismatch")
        del data["cohort"]["groups"][0]["tor"]["config_sha256"]
        self.assertRetained(_assess(data, approval))

    def test_binding_and_restart_observations_required_in_each_trial(self):
        """Require fresh proof during transition even after a successful staging check."""
        for stage in ("canary", "transition"):
            for check in ("bindings", "restart"):
                with self.subTest(stage=stage, check=check):
                    data, approval = _fixture()
                    checks = data[stage]["checks"]
                    self.assertIs(checks[check], True)
                    checks[check] = False
                    self.assertRetained(_assess(data, approval))
                    del checks[check]
                    self.assertRetained(_assess(data, approval))

    def test_every_check_and_evidence_binding_is_mandatory(self):
        """Reject every single failed or missing flag, even with repinned evidence."""
        data, approval = _fixture()
        for stage in ("rehearsal", "canary", "recovery", "transition"):
            for key in data[stage]["checks"]:
                with self.subTest(stage=stage, key=key):
                    changed = deepcopy(data)
                    changed[stage]["checks"][key] = False
                    self.assertRetained(_assess(changed, approval))
                    del changed[stage]["checks"][key]
                    self.assertRetained(_assess(changed, approval))
        for stage in ("canary", "backup", "recovery", "transition"):
            for key, value in (("group", "other"), ("candidate_sha", "a" * 64), ("captured_ms", True)):
                changed = deepcopy(data)
                changed[stage][key] = value
                self.assertRetained(_assess(changed, approval))
        for stage, key, value in (("backup", "verified", 1), ("backup", "captured_ms", 9199),
                                  ("backup", "verified_ms", 9199), ("recovery", "captured_ms", 9501),
                                  ("recovery", "manifest_sha256", "f" * 64),
                                  ("transition", "manifest_sha256", "f" * 64), ("transition", "stopped_ms", 9601)):
            changed = deepcopy(data)
            changed[stage][key] = value
            self.assertRetained(_assess(changed, approval))

    def test_receipts_and_identities_must_reconcile(self):
        """Reject missing, replayed or duplicated receipt IDs and swapped seat bindings."""
        for key, value in (("seats_after", {"seat1": "b", "seat2": "a"}), ("pending", []),
                           ("consumed", ["r1"]), ("delivered", ["r2"]), ("delivered", ["r1", "r2", "r1"]),
                           ("replayed", ["r0"]), ("pending", ["r1", "r1"])):
            data, approval = _fixture()
            data["transition"]["continuity"][key] = value
            self.assertRetained(_assess(data, approval))

    def test_shared_live_and_unrelated_resources_are_rejected(self):
        """Even a pinned list cannot select running, cross-group or arbitrary services."""
        for key, value in (("kind", "service"), ("kind", "ssh"), ("in_use", True), ("in_use", 0),
                           ("mairc_only", False), ("group", "group2"), ("spoke", "other"), ("hub", "other"),
                           ("state", "running"), ("id", "sshd"), ("id", "mairc-group2-ssh-net"),
                           ("id", "mairc-group1-ssh-*"), ("id", "mairc-group1-ssh-../outside")):
            data, approval = _fixture()
            data["transition"]["resources"][0][key] = value
            if key == "id":
                approval["targets"]["ssh_forward"] = [value]
            self.assertRetained(_assess(data, approval))
        for kind in gate._RESOURCES:
            data, approval = _fixture()
            approval["targets"][kind] *= 2
            self.assertRetained(_assess(data, approval))
            approval["targets"][kind].clear()
            self.assertRetained(_assess(data, approval))
        data, approval = _fixture()
        data["transition"]["resources"] = data["transition"]["resources"][2:]
        approval["targets"].update(ssh_forward=[], https_hub=[])
        self.assertRetained(_assess(data, approval))

    def test_malformed_untrusted_json_is_refused_without_echo(self):
        """Reject duplicate keys, unknown fields, nonfinite values and malformed types."""
        data, approval = _fixture()
        raw = _encode(data)
        for value in (raw.replace(b'"verified":true', b'"verified":false,"verified":true'),
                      raw.replace(b'"ok":1000', b'"ok":1e999'), raw.replace(b'"ok":1000', b'"ok":NaN'),
                      b'{"x":' + b'[' * 1500, b'\xff', b' ' * (gate._LIMIT + 1),
                      {**data, "unreviewed": "private-value"}, {**data, "backup": []}):
            result = _assess(value, approval)
            self.assertRetained(result)
            self.assertNotIn("private-value", str(result))

    def test_cli_only_reads_evidence_and_uses_current_time(self):
        """Exercise the CLI without touching profiles, opening sockets or starting children."""
        with TemporaryDirectory() as root:
            directory = Path(root).resolve()
            evidence, record, pin = _inputs(*_fixture())
            source = directory / "evidence.json"
            approval = directory / "approval.json"
            source.write_bytes(evidence)
            approval.write_bytes(record)
            args = [str(source), "--approval", str(approval), "--approval-sha256", pin,
                    "--group", "group1", "--candidate-sha", SHA]
            for now, status in ((NOW, 0), (NOW + 1, 1)):
                out = io.StringIO()
                with redirect_stdout(out), patch("time.time_ns", return_value=now * 1_000_000), \
                        patch("socket.socket", side_effect=AssertionError("socket")), \
                        patch("subprocess.Popen", side_effect=AssertionError("child")):
                    self.assertEqual(gate.main(args), status)
                self.assertIs(json.loads(out.getvalue())["actions_performed"], False)
            self.assertEqual({p: p.read_bytes() for p in directory.iterdir()}, {source: evidence, approval: record})
            with redirect_stdout(io.StringIO()):
                self.assertEqual(gate.main([root, *args[1:]]), 1)
                self.assertEqual(gate.main([]), 1)
                self.assertEqual(gate.main(args + ["--now-ms", str(NOW)]), 1)


if __name__ == "__main__":
    unittest.main()
