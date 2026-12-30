"""Assess independent staged cohorts without changing profiles or services."""

import argparse
from collections import Counter
import json
import math
from pathlib import Path
import re
import time

NAME = re.compile(r"[A-Za-z0-9_.-]{1,80}\Z")
SHA = re.compile(r"(?:[0-9a-f]{40}|[0-9a-f]{64})\Z")
HASH = re.compile(r"[0-9a-f]{64}\Z")
# An ordinary empty read and a forced delivery take distinct paths. Keep
# the controller's three read series separate through retirement review.
MATCHED = ("send", "read", "read_buffered", "read_hub", "who", "queue_commit", "remote_acceptance")
HOOKS = ("hook_warm", "hook_cold", "hook_disconnected")
RECOVERY = ("reconnect_first_delivery", "recovery")
ORIGINAL = {"warm_p95_delta_ms":250.0, "warm_p99_delta_ms":750.0, "extra_error_fraction":0.001}


def _name(value):
    return isinstance(value, str) and NAME.fullmatch(value) is not None


def _number(value):
    try:
        return type(value) in (int, float) and math.isfinite(value) and value >= 0
    except OverflowError:
        return False


def _fields(value, expected):
    return type(value) is dict and value.keys() == set(expected)


def _unique_object(pairs):
    value = dict(pairs)
    if len(value) != len(pairs):
        raise ValueError("duplicate field")
    return value


def _reject_constant(_value):
    raise ValueError("nonfinite number")


def _metric(value, minimum):
    """Validate the measurement summary including all failed attempts."""
    if not _fields(value, {"attempts", "ok", "timeout", "refusal", "missing", "failed",
                           "p50_ms", "p95_ms", "p99_ms"}):
        return False
    counters = ("attempts", "ok", "timeout", "refusal", "missing", "failed")
    if not all(type(value.get(key)) is int and value[key] >= 0 for key in counters):
        return False
    if value["attempts"] != sum(value[key] for key in counters[1:]) or value["ok"] < minimum:
        return False
    quantiles = [value.get(f"p{p}_ms") for p in (50, 95, 99)]
    return all(_number(x) for x in quantiles) and quantiles == sorted(quantiles)


def comparison_metric(sample, *, collection=None, cleanup=None):
    """Normalize one complete paired-spoke row from a finished, cleaned-up run.

    Use the original three events from one run. A controller overhead row,
    a mixed-cache reference or a shortened series cannot supply a metric.
    This adapter has no authority to qualify the group or verify provenance.
    """
    counts = ("count", "planned", "attempted", "success", "timeouts", "errors", "missing", "unclassified")
    labels = ("stage", "operation", "transport", "complete", "p50_ms", "p95_ms", "p99_ms")
    if (not _fields(sample, counts + labels) or sample["stage"] != "sample"
            or sample["complete"] is not True
            or not _fields(collection, {"stage", "complete", "planned_per_operation", "planned_reconnects"})
            or collection["stage"] != "measurement_collection" or collection["complete"] is not True
            or cleanup != {"stage":"both endpoints cleaned up"}):
        raise ValueError("invalid sample")
    transport, operation = sample["transport"], sample["operation"]
    reference = ("local", "tor_service_not_started", "tor_disconnected")
    if not ((transport in ("tor", "https") and operation in ("send", "read", "who"))
            or (transport in (*reference, "tor") and operation == "hook")
            or (transport == "tor" and operation in ("read_buffered", "read_hub", "reconnect_to_first_delivery"))):
        raise ValueError("unmatched sample")
    normal, reconnect = collection["planned_per_operation"], collection["planned_reconnects"]
    expected = reconnect if operation == "reconnect_to_first_delivery" else normal
    if (type(normal) is not int or not 1 <= normal <= 1000
            or type(reconnect) is not int or not 1 <= reconnect <= 3
            or not all(type(sample[key]) is int and sample[key] >= 0 for key in counts)
            or not sample["count"] == sample["planned"] == sample["attempted"] == expected
            or sample["unclassified"]):
        raise ValueError("invalid sample")
    result = {"attempts":sample["count"], "ok":sample["success"], "timeout":sample["timeouts"],
              "failed":sample["errors"], "missing":sample["missing"], "refusal":0,
              **{f"p{p}_ms":sample[f"p{p}_ms"] for p in (50, 95, 99)}}
    if not _metric(result, 1):
        raise ValueError("invalid sample")
    return result


def _policy(policy):
    """Require explicit recovery and hook limits and documented revisions."""
    fields = {"source", "minimum_samples", "max_age_ms", *ORIGINAL, "hook_p95_delta_ms",
              "hook_p99_delta_ms", "reconnect_p95_ms", "recovery_p95_ms"}
    if isinstance(policy, dict) and "revision" in policy:
        fields.add("revision")
    if not _fields(policy, fields) or not _name(policy.get("source")):
        return False
    if "revision" in policy:
        revision = policy["revision"]
        if (not _fields(revision, {"source", "reason"}) or not _name(revision["source"])
                or not isinstance(revision["reason"], str) or not revision["reason"].strip()
                or len(revision["reason"]) > 500):
            return False
    minimum = policy.get("minimum_samples")
    if type(minimum) is not int or minimum < 1000 or type(policy.get("max_age_ms")) is not int or policy["max_age_ms"] < 1:
        return False
    required = (*ORIGINAL, "hook_p95_delta_ms", "hook_p99_delta_ms", "reconnect_p95_ms", "recovery_p95_ms")
    if not all(_number(policy.get(key)) for key in required) or policy["extra_error_fraction"] > 1:
        return False
    if any(policy[key] != value for key, value in ORIGINAL.items()):
        revision = policy.get("revision")
        if not isinstance(revision, dict) or not _name(revision.get("source")):
            return False
        if not isinstance(revision.get("reason"), str) or not 1 <= len(revision["reason"]) <= 500:
            return False
    return True


def assess(group, candidate_sha, now_ms, supported_platforms, policy):
    """Return a per-group decision and fixed-label reasons without side effects."""
    identifier = group.get("group") if isinstance(group, dict) else None
    source = group.get("source") if isinstance(group, dict) else None
    # An unnamed refusal must not collide with any selectable group, including "invalid".
    result = {"group":identifier if _name(identifier) else "", "eligible":False,
              "old_path":"retain", "source":source if _name(source) else "invalid", "reasons":[]}
    reasons = result["reasons"]
    group_fields = {"group", "source", "candidate_sha", "platform", "runner", "hub", "spoke", "network",
                    "supported", "captured_ms", "valid_until_ms", "rehearsal", "old", "tor", "candidate_binary_sha256"}
    if not _fields(group, group_fields) or not _name(identifier) or not _name(source):
        reasons.append("invalid_group")
        return result
    if not _policy(policy):
        reasons.append("budget_missing_or_unrecorded")
        return result
    result["budget_source"] = policy["source"]
    if not isinstance(candidate_sha, str) or not SHA.fullmatch(candidate_sha) or group.get("candidate_sha") != candidate_sha:
        reasons.append("candidate_mismatch")
    if group.get("platform") not in supported_platforms or group.get("supported") is not True:
        reasons.append("unsupported_platform")
    if not all(_name(group.get(key)) for key in ("runner", "hub", "spoke", "network")):
        reasons.append("group_identity_missing")
    start, end = group.get("captured_ms"), group.get("valid_until_ms")
    if (type(start) is not int or type(end) is not int or type(now_ms) is not int or start <= 0 or now_ms <= 0
            or start > now_ms or now_ms > end or end < start or now_ms - start > policy["max_age_ms"]):
        reasons.append("evidence_stale")
    rehearsal = group.get("rehearsal")
    if isinstance(rehearsal, dict) and _name(rehearsal.get("source")):
        result["rehearsal_source"] = rehearsal["source"]
    if (not _fields(rehearsal, {"candidate_sha", "source", "captured_ms", "migration", "rollback", "receipt_recovery"})
            or rehearsal.get("candidate_sha") != candidate_sha
            or not _name(rehearsal.get("source"))
            or type(rehearsal.get("captured_ms")) is not int or rehearsal["captured_ms"] <= 0 or rehearsal["captured_ms"] > now_ms
            or now_ms - rehearsal["captured_ms"] > policy["max_age_ms"]
            or any(rehearsal.get(key) is not True for key in ("migration", "rollback", "receipt_recovery"))):
        reasons.append("rehearsal_missing_or_failed")
    old, tor = group.get("old"), group.get("tor")
    if (not _fields(old, {"source", "captured_ms", "conditions", "metrics"})
            or not _fields(tor, {"source", "captured_ms", "conditions", "metrics", "binary_sha256", "config_sha256"})):
        reasons.append("matched_measurements_missing")
        return result
    if not isinstance(tor["config_sha256"], str) or not HASH.fullmatch(tor["config_sha256"]):
        reasons.append("tor_configuration_invalid")
    for label, path in (("old", old), ("tor", tor)):
        path_source = path.get("source")
        captured = path.get("captured_ms")
        if not _name(path_source) or type(captured) is not int or captured <= 0 or captured > now_ms or now_ms - captured > policy["max_age_ms"]:
            reasons.append(label + "_source_missing_or_stale")
        else:
            result[label + "_source"] = path_source
    binaries = group.get("candidate_binary_sha256")
    if (not isinstance(binaries, dict) or set(binaries) != {"mairc", "maircd", "mairc-net"}
            or not all(isinstance(value, str) and HASH.fullmatch(value) for value in binaries.values())
            or tor.get("binary_sha256") != binaries):
        reasons.append("candidate_binaries_missing_or_mismatched")
    old_conditions, tor_conditions = old.get("conditions"), tor.get("conditions")
    keys = ("platform", "runner", "hub", "spoke", "network", "payload", "load")
    if (not _fields(old_conditions, keys) or not _fields(tor_conditions, keys)
            or old_conditions != tor_conditions or any(not _name(old_conditions.get(key)) for key in keys)
            or any(old_conditions.get(key) != group.get(key) for key in ("platform", "runner", "hub", "spoke", "network"))):
        reasons.append("conditions_mismatch")
    old_metrics, tor_metrics = old.get("metrics"), tor.get("metrics")
    if (type(old_metrics) is not dict or not old_metrics.keys() <= {*MATCHED, "hook_local"}
            or type(tor_metrics) is not dict or not tor_metrics.keys() <= {*MATCHED, *HOOKS, *RECOVERY}):
        reasons.append("matched_measurements_missing")
        return result
    minimum = policy["minimum_samples"]
    for key in MATCHED:
        baseline, candidate = old_metrics.get(key), tor_metrics.get(key)
        if not _metric(baseline, minimum) or not _metric(candidate, minimum):
            reasons.append(key + "_missing")
            continue
        if (candidate["p95_ms"] > baseline["p95_ms"] + policy["warm_p95_delta_ms"]
                or candidate["p99_ms"] > baseline["p99_ms"] + policy["warm_p99_delta_ms"]):
            reasons.append(key + "_latency")
        errors = (candidate["attempts"] - candidate["ok"]) / candidate["attempts"]
        baseline_errors = (baseline["attempts"] - baseline["ok"]) / baseline["attempts"]
        if errors > baseline_errors + policy["extra_error_fraction"] + 1e-12:
            reasons.append(key + "_errors")
    baseline_hook = old_metrics.get("hook_local")
    for key in HOOKS:
        candidate = tor_metrics.get(key)
        if not _metric(baseline_hook, minimum) or not _metric(candidate, minimum):
            reasons.append(key + "_missing")
            continue
        if (candidate["p95_ms"] > baseline_hook["p95_ms"] + policy["hook_p95_delta_ms"]
                or candidate["p99_ms"] > baseline_hook["p99_ms"] + policy["hook_p99_delta_ms"]):
            reasons.append(key + "_latency")
        if ((candidate["attempts"] - candidate["ok"]) / candidate["attempts"]
                > (baseline_hook["attempts"] - baseline_hook["ok"]) / baseline_hook["attempts"]
                + policy["extra_error_fraction"] + 1e-12):
            reasons.append(key + "_errors")
    for key in RECOVERY:
        candidate = tor_metrics.get(key)
        if not _metric(candidate, minimum):
            reasons.append(key + "_missing")
        elif candidate["p95_ms"] > policy["reconnect_p95_ms" if key.startswith("reconnect") else "recovery_p95_ms"]:
            reasons.append(key + "_latency")
        elif candidate["attempts"] != candidate["ok"]:
            reasons.append(key + "_errors")
    result["eligible"] = not reasons
    result["old_path"] = "retain_until_operator_approval" if not reasons else "retain"
    return result


def evaluate(document, now_ms, expected_sha):
    """Assess each supplied group independently with no deployment authority."""
    if (not _fields(document, {"groups", "candidate_sha", "supported_platforms", "policy"}) or not isinstance(document.get("groups"), list)
            or not isinstance(expected_sha, str) or not SHA.fullmatch(expected_sha)):
        raise ValueError("invalid assessment document")
    supported = document.get("supported_platforms")
    if not isinstance(supported, list) or not supported or not all(_name(item) for item in supported):
        supported = []
    decisions = [assess(group, expected_sha, now_ms, supported, document.get("policy"))
                 for group in document["groups"]]
    counts = Counter(row["group"] for row in document["groups"]
                     if isinstance(row, dict) and _name(row.get("group")))
    for item in decisions:
        if counts[item["group"]] > 1:
            item["eligible"] = False
            item["old_path"] = "retain"
            item["reasons"].append("duplicate_group")
        if document.get("candidate_sha") != expected_sha:
            item["eligible"] = False
            item["old_path"] = "retain"
            item["reasons"].append("candidate_mismatch")
    return {"candidate_sha":expected_sha,
            "decisions":decisions, "operator_approval":False}


def main():
    """Read a single assessment file and print sanitized decisions only."""
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("evidence", type=Path)
    parser.add_argument("--candidate-sha", required=True)
    parser.add_argument("--now-ms", type=int, help="explicit assessment time for reproducibility")
    args = parser.parse_args()
    try:
        document = json.loads(args.evidence.read_text(), object_pairs_hook=_unique_object,
                              parse_constant=_reject_constant)
        result = evaluate(document, args.now_ms if args.now_ms is not None else time.time_ns() // 1_000_000,
                          args.candidate_sha)
    except (OSError, ValueError, RecursionError):
        print(json.dumps({"error":"invalid assessment document"}))
        return 1
    print(json.dumps(result, separators=(",", ":")))
    return int(not result["decisions"] or any(not item["eligible"] for item in result["decisions"]))


if __name__ == "__main__":
    raise SystemExit(main())
