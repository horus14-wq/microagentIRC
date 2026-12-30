"""Check one operator-approved mairc retirement offline, without performing it."""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import re
import stat
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cohort

_LIMIT = 2 * 1024 * 1024
_LABEL = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,79}\Z")
_RESOURCES = {
    "ssh_forward": ("ssh", "stopped"),
    "https_hub": ("https", "disabled"),
    "spoke_token": ("token", "superseded"),
}
_COMMON = {"source", "group", "candidate_sha", "captured_ms"}
_OBSERVED = _COMMON | {
    "binary_sha256", "config_sha256", "kind", "result", "operator_approval",
    "approval_source", "live_transition", "conditions", "checks",
}
_CONTINUITY = {
    "migration", "receipt_recovery", "tools", "hook_delivery", "identities", "bindings", "restart",
    "pending_delivery", "credentials_retained", "old_transport_stopped",
    "accepted_writes_preserved", "unrelated_tunnel_untouched", "other_spoke_untouched",
}
_STAGING = _CONTINUITY | {
    "verified_backup", "request_approved", "colocated_agents",
    "runner_integrations", "buffered_delivery", "old_transport_restored",
    "warm", "cold", "empty_hook", "reconnect",
}
_RECOVERY = {
    "restore_verified", "integrity", "credentials", "identities", "receipt_recovery",
    "accepted_writes_preserved", "no_replay", "prior_path_verified",
}


class _Refusal(Exception):
    """Carry only a fixed reason, never data from evidence."""


def _require(condition, reason="invalid_evidence"):
    if not condition:
        raise _Refusal(reason)


def _object(pairs):
    value = dict(pairs)
    _require(len(value) == len(pairs))
    return value


def _finite(text):
    number = float(text)
    _require(math.isfinite(number))
    return number


def _parse(raw, digest):
    _require(isinstance(raw, bytes) and 0 < len(raw) <= _LIMIT)
    _require(hashlib.sha256(raw).hexdigest() == digest, "review_digest_mismatch")
    return json.loads(raw.decode("utf-8"), object_pairs_hook=_object,
                      parse_float=_finite, parse_constant=_finite)


def _fields(value, expected):
    _require(type(value) is dict and value.keys() == expected)


def _label(value):
    _require(isinstance(value, str) and _LABEL.fullmatch(value))


def _digest(value):
    _require(isinstance(value, str) and cohort.HASH.fullmatch(value))


def _timestamp(value):
    _require(type(value) is int and 0 < value < 2**63)
    return value


def _all_passed(checks, keys):
    _fields(checks, keys)
    _require(all(value is True for value in checks.values()), "checks_failed")


def _labels(values):
    _require(isinstance(values, list))
    for value in values:
        _label(value)
    _require(len(values) == len(set(values)))
    return set(values)


def _approval(record, group, sha, now):
    _fields(record, {"action", "approved", "operator", "source", "group", "candidate_sha",
                     "evidence_sha256", "approved_ms", "expires_ms", "max_backup_age_ms", "targets"})
    _label(group)
    _label(record["source"])
    _label(record["operator"])
    _require(isinstance(sha, str) and cohort.SHA.fullmatch(sha))
    _require(record["action"] == "retire_mairc_group" and record["approved"] is True
             and record["group"] == group and record["candidate_sha"] == sha, "approval_required")
    _require(_timestamp(record["approved_ms"]) <= now < _timestamp(record["expires_ms"]),
             "approval_expired_or_future")
    _timestamp(record["max_backup_age_ms"])
    _fields(record["targets"], _RESOURCES.keys())
    _digest(record["evidence_sha256"])


def _cohort_shape(policy, selected):
    # cohort.evaluate validates the values. Require the documented shape too so
    # that ignored overrides or contradictory extra fields cannot grant access.
    keys = {"source", "minimum_samples", "max_age_ms", *cohort.ORIGINAL, "hook_p95_delta_ms",
            "hook_p99_delta_ms", "reconnect_p95_ms", "recovery_p95_ms"}
    if "revision" in policy:
        keys.add("revision")
        _fields(policy["revision"], {"source", "reason"})
        _label(policy["revision"]["source"])
        reason = policy["revision"]["reason"]
        _require(isinstance(reason, str) and reason.strip() and len(reason) <= 500)
    _fields(policy, keys)
    context = {"platform", "runner", "hub", "spoke", "network"}
    _fields(selected, _COMMON | context | {"valid_until_ms", "candidate_binary_sha256",
                                           "supported", "rehearsal", "old", "tor"})
    _fields(selected["rehearsal"], {"source", "candidate_sha", "captured_ms",
                                     "migration", "rollback", "receipt_recovery"})
    for key in ("old", "tor"):
        row = selected[key]
        fields = {"conditions", "metrics", "source", "captured_ms"}
        metrics = set(cohort.MATCHED)
        if key == "tor":
            fields.update(("binary_sha256", "config_sha256"))
            metrics.update(cohort.HOOKS, cohort.RECOVERY)
        else:
            metrics.add("hook_local")
        _fields(row, fields)
        _fields(row["conditions"], context | {"payload", "load"})
        _fields(row["metrics"], metrics)
        for metric in row["metrics"].values():
            _fields(metric, {"attempts", "ok", "timeout", "refusal", "missing", "failed",
                             "p50_ms", "p95_ms", "p99_ms"})


def _eligible(data, group, sha, now):
    _fields(data, {"candidate_sha", "supported_platforms", "policy", "groups"})
    _require(isinstance(data["groups"], list))
    rows = [row for row in data["groups"] if isinstance(row, dict) and row.get("group") == group]
    _require(len(rows) == 1, "group_not_unique")
    # Only the selected group is assessed. Other groups never supply missing evidence.
    decision = cohort.evaluate({**data, "groups": rows}, now, sha)["decisions"][0]
    _require(decision["eligible"] is True, "ineligible_group")
    selected = rows[0]
    _cohort_shape(data["policy"], selected)
    for row in (selected, selected["old"], selected["tor"], selected["rehearsal"]):
        _timestamp(row["captured_ms"])
    return selected


def _rehearsal(record, selected):
    _fields(record, {"source", "captured_ms", "report", "checks"})
    _require(record["source"] == selected["rehearsal"]["source"]
             and _timestamp(record["captured_ms"]) == selected["rehearsal"]["captured_ms"],
             "rehearsal_mismatch")
    report = record["report"]
    expected = {
        "candidate_sha": selected["candidate_sha"],
        "binary_sha256": selected["candidate_binary_sha256"], "result": "passed",
    }
    _require(type(report) is dict and "prior" in report, "rehearsal_mismatch")
    prior = report["prior"]
    _fields(prior, {"archive_sha256", "binary_sha256"})
    _digest(prior["archive_sha256"])
    _digest(prior["binary_sha256"])
    expected["prior"] = prior
    _require(report == expected, "rehearsal_mismatch")
    _all_passed(record["checks"], {"clean_tree", "clean_overlay", "no_overlay", "provenance_verified"})


def _observed(record, selected, live):
    extra = {"manifest_sha256", "stopped_ms", "resources", "continuity"} if live else set()
    _fields(record, _OBSERVED | extra)
    _label(record["approval_source"])
    _digest(record["config_sha256"])
    _require(record["operator_approval"] is True and record["live_transition"] is live
             and record["kind"] == ("observed_transition" if live else "observed_staging")
             and record["result"] == "passed"
             and record["conditions"] == selected["tor"]["conditions"]
             and record["binary_sha256"] == selected["candidate_binary_sha256"],
             "actual_group_result_required")
    _all_passed(record["checks"], _CONTINUITY if live else _STAGING)


def _continuity(values):
    _fields(values, {"seats_before", "seats_after", "pending", "delivered", "consumed", "replayed"})
    before = values["seats_before"]
    _require(isinstance(before, dict) and before and before == values["seats_after"],
             "identity_mismatch")
    for seat, binding in before.items():
        _label(seat)
        _label(binding)
    _require(len(set(before.values())) == len(before), "identity_mismatch")
    pending = _labels(values["pending"])
    consumed = _labels(values["consumed"])
    _require(pending and consumed and pending.isdisjoint(consumed)
             and _labels(values["delivered"]) == pending and values["replayed"] == [],
             "receipt_mismatch")


def _targets(resources, approved, selected):
    _require(isinstance(resources, list) and resources)
    inventory = {kind: set() for kind in _RESOURCES}
    for row in resources:
        _fields(row, {"kind", "id", "group", "hub", "spoke", "state", "mairc_only", "in_use"})
        kind = row["kind"]
        _require(kind in _RESOURCES, "unsafe_target")
        tag, state = _RESOURCES[kind]
        identifier = row["id"]
        prefix = f"mairc-{selected['group']}-{tag}-"
        _require(isinstance(identifier, str) and identifier.startswith(prefix)
                 and _LABEL.fullmatch(identifier[len(prefix):]) and identifier not in inventory[kind]
                 and row["state"] == state and row["mairc_only"] is True and row["in_use"] is False
                 and all(row[key] == selected[key] for key in ("group", "hub", "spoke")),
                 "unsafe_target")
        inventory[kind].add(identifier)
    _require(inventory["ssh_forward"] or inventory["https_hub"], "no_transport")
    for kind, ids in inventory.items():
        allowlist = approved[kind]
        _require(isinstance(allowlist, list) and len(allowlist) == len(ids)
                 and set(allowlist) == ids, "target_mismatch")
    return {kind: sorted(ids) for kind, ids in inventory.items()}


def _check(data, approval, group, sha, now):
    _fields(data, {"cohort", "rehearsal", "canary", "backup", "recovery", "transition"})
    selected = _eligible(data["cohort"], group, sha, now)
    _rehearsal(data["rehearsal"], selected)
    canary, backup, recovery, transition = (data[key] for key in
                                          ("canary", "backup", "recovery", "transition"))
    _observed(canary, selected, False)
    _observed(transition, selected, True)
    _fields(backup, _COMMON | {"manifest_sha256", "verified_ms", "verified"})
    _fields(recovery, _COMMON | {"manifest_sha256", "checks"})
    _digest(backup["manifest_sha256"])
    _require(backup["verified"] is True and backup["manifest_sha256"] ==
             recovery["manifest_sha256"] == transition["manifest_sha256"], "backup_unverified")
    _all_passed(recovery["checks"], _RECOVERY)
    _require(selected["tor"]["config_sha256"] == canary["config_sha256"] == transition["config_sha256"],
             "configuration_mismatch")
    for record in (canary, backup, recovery, transition):
        _label(record["source"])
        _require(record["group"] == group and record["candidate_sha"] == sha, "group_mismatch")
    # Approval must postdate the actual transition, including its stopped-path checks.
    ready = max(selected["captured_ms"], selected["old"]["captured_ms"],
                selected["tor"]["captured_ms"], selected["rehearsal"]["captured_ms"])
    _require(ready <= _timestamp(canary["captured_ms"]) <= _timestamp(backup["captured_ms"])
             <= _timestamp(backup["verified_ms"]) <= _timestamp(recovery["captured_ms"])
             <= _timestamp(transition["stopped_ms"]) <= _timestamp(transition["captured_ms"])
             <= approval["approved_ms"], "evidence_out_of_order")
    _require(now - backup["captured_ms"] <= approval["max_backup_age_ms"], "backup_stale")
    _continuity(transition["continuity"])
    return _targets(transition["resources"], approval["targets"], selected)


def _retain(reason):
    return {"result": "retain", "reason": reason, "old_path": "retain", "token": "retain",
            "targets": {}, "actions_performed": False}


def assess(evidence, approval, approval_sha256, group, candidate_sha, now_ms):
    """Verify pinned JSON bytes against a trusted clock in Unix milliseconds.

    Return a report for one group. The independent approval digest must come
    from the operator. No file, service, credential or connection is changed.
    """
    try:
        _timestamp(now_ms)
        record = _parse(approval, approval_sha256)
        _approval(record, group, candidate_sha, now_ms)
        data = _parse(evidence, record["evidence_sha256"])
        targets = _check(data, record, group, candidate_sha, now_ms)
    except _Refusal as error:
        return _retain(str(error))
    except (ValueError, KeyError, TypeError, ArithmeticError, RecursionError):
        return _retain("invalid_evidence")
    return {"result": "permitted_for_operator", "group": group, "candidate_sha": candidate_sha,
            "targets": targets, "actions_performed": False}


def _read(path):
    # Reject pipes, devices and symlinks before opening. Bound the read even
    # when the file is replaced or grows after the first metadata check.
    _require(path.is_absolute() and not path.drive.startswith("\\\\"))
    before = path.lstat()
    _require(stat.S_ISREG(before.st_mode) and before.st_size <= _LIMIT)
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    with os.fdopen(os.open(path, flags | getattr(os, "O_BINARY", 0)), "rb") as stream:
        after = os.fstat(stream.fileno())
        _require(stat.S_ISREG(after.st_mode) and os.path.samestat(before, after))
        return stream.read(_LIMIT + 1)


class _Arguments(argparse.ArgumentParser):
    def error(self, message):
        """Refuse incomplete invocations without echoing unrecognized arguments."""
        raise _Refusal("invalid_input")


def main(argv=None):
    """Report a single decision using the system clock, returning one on refusal."""
    parser = _Arguments(description=__doc__, allow_abbrev=False)
    parser.add_argument("evidence", type=Path)
    parser.add_argument("--approval", type=Path, required=True)
    parser.add_argument("--approval-sha256", required=True)
    parser.add_argument("--group", required=True)
    parser.add_argument("--candidate-sha", required=True)
    try:
        args = parser.parse_args(argv)
        report = assess(_read(args.evidence), _read(args.approval), args.approval_sha256,
                        args.group, args.candidate_sha, time.time_ns() // 1_000_000)
    except (OSError, ValueError, _Refusal):
        report = _retain("invalid_input")
    print(json.dumps(report, separators=(",", ":")))
    return int(report["result"] != "permitted_for_operator")


if __name__ == "__main__":
    raise SystemExit(main())
