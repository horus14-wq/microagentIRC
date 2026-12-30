"""Summarize private loopback measurement reports without disclosing raw samples.

Git revision is operator-supplied provenance; binary hashes are read from the
reports and cannot independently establish that revision. Input paths and unknown
fields are never printed. No workload or subprocess is started.
"""

import argparse
from collections import Counter
import json
import math
from pathlib import Path
import re
import sys

METRICS = (
    "local_hook", "room_write", "room_hook", "enqueue", "cold_queued_accepted",
    "repeat_queued_accepted", "healthy_beside_slow", "drain_accepted",
    "retry_accepted", "spoke_cold_ready", "spoke_warm_read", "buffered_hook",
    "empty_hook", "reconnect_first_delivery", "contention_write", "status_probe", "sampler", "timer",
)
STATES = ("ok", "refusal", "timeout", "missing", "failed")
PHASES = ("setup", "spokes", "reconnect", "quiet", "writer", "room", "contention", "contention_settle", "paired",
          "offline", "recovery", "loss", "shutdown")
ROLES = ("fixture", "maircd", "mairc", "net", "spoke")
HASH = re.compile(r"[0-9a-f]{64}\Z")
REVISION = re.compile(r"[0-9a-f]{40}\Z")
PYTHON_VERSION = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+\Z")
ARCHITECTURES = {"x86_64", "aarch64", "armv7l", "i686", "riscv64", "ppc64le", "s390x"}


def _number(value):
    if type(value) not in (int, float) or not math.isfinite(value) or value < 0:
        raise ValueError("invalid numeric field")
    return value


def summarize_samples(samples):
    """Recalculate nearest-rank successful percentiles and all outcome counts."""
    if not isinstance(samples, list) or len(samples) > 100000:
        raise ValueError("invalid samples")
    values = []
    counts = Counter()
    for sample in samples:
        if not isinstance(sample, list) or len(sample) != 2 or sample[0] not in STATES:
            raise ValueError("invalid sample")
        status, duration = sample
        counts[status] += 1
        if status == "missing":
            if duration is not None:
                raise ValueError("invalid missing sample")
        else:
            _number(duration)
        if status == "ok":
            values.append(duration)
    values.sort()
    return {
        "attempts": len(samples),
        **{state: counts[state] for state in STATES},
        **{f"p{p}_ms": values[math.ceil(p * len(values) / 100) - 1] if values else None
           for p in (50, 95, 99)},
    }


def summarize(data):
    """Return only fixed-label aggregate values from one bounded fixture report."""
    if not isinstance(data, dict) or data.get("model") is not False:
        raise ValueError("invalid report")
    if data.get("network") != "loopback SOCKS stand-in; real Noise":
        raise ValueError("unexpected network")
    workload = data["workload"]
    n = workload["agents"]
    samples = workload["samples"]
    if type(n) is not int or n not in (100, 1000, 10000):
        raise ValueError("invalid workload")
    if type(samples) is not int or not 1 <= samples <= 30:
        raise ValueError("invalid workload")
    if type(workload["faults"]) is not bool or type(workload["spokes"]) is not int or not 0 <= workload["spokes"] <= 8:
        raise ValueError("invalid workload")
    contention = workload.get("contention", False)
    if type(contention) is not bool:
        raise ValueError("invalid workload")
    for name in ("readers", "seed", "seconds", "memory_mib"):
        if type(workload[name]) is not int or workload[name] < 0:
            raise ValueError("invalid workload")
    _number(workload["load_per_cpu"])
    builds = data["binary_sha256"]
    hashes = {role: builds[role] for role in ("mairc", "maircd", "net")}
    if any(not isinstance(h, str) or not HASH.fullmatch(h) for h in hashes.values()):
        raise ValueError("invalid binary hash")
    raw = data.get("raw", {})
    if not isinstance(raw, dict):
        raise ValueError("invalid samples")
    metrics = {name: summarize_samples(raw.get(name, [])) for name in METRICS}
    recorded = data.get("metrics", {})
    if not isinstance(recorded, dict):
        raise ValueError("invalid summaries")
    for name in METRICS:
        if name in recorded and recorded[name] != metrics[name]:
            raise ValueError("summary disagrees with samples")
    expected = {"local_hook": samples, "room_write": samples * 4,
                "cold_queued_accepted": 1, "repeat_queued_accepted": samples,
                "contention_write": samples * 4 if contention else 0}
    if workload["faults"]:
        expected.update(healthy_beside_slow=1, drain_accepted=8, retry_accepted=1)
    if workload["spokes"]:
        expected.update(spoke_cold_ready=workload["spokes"],
                        spoke_warm_read=workload["spokes"] * samples,
                        buffered_hook=workload["spokes"] * 2,
                        reconnect_first_delivery=workload["spokes"])
    phases = data.get("phases", {})
    if not isinstance(phases, dict):
        raise ValueError("invalid phases")
    required = {"setup", "quiet", "writer", "room", "paired", "shutdown"}
    if workload["faults"]:
        required.update(("offline", "recovery", "loss"))
    if workload["spokes"]:
        required.update(("spokes", "reconnect"))
    if contention:
        required.update(("contention", "contention_settle"))
    phase_summary = {}
    for name in PHASES:
        phase = phases.get(name)
        if phase is None:
            continue
        if not isinstance(phase, dict):
            raise ValueError("invalid phase")
        entry = {}
        for key in ("duration_ms", "missed_snapshots", "socks_attempts", "refusals",
                    "committed_messages_per_s", "readers", "delivered", "deliveries_per_s",
                    "pacing_ms", "writers", "attempts", "successful_responses", "committed_messages",
                    "burst_ms", "observations", "observation_window_ms"):
            if key in phase:
                entry[key] = _number(phase[key])
        for key in ("wal_delta_bytes", "db_delta_bytes"):
            if key in phase:
                val = phase[key]
                if type(val) is not int:
                    raise ValueError("invalid file size delta")
                entry[key] = val
        for key in ("quota_ok", "settled"):
            if key in phase:
                if type(phase[key]) is not bool:
                    raise ValueError("invalid phase result")
                entry[key] = phase[key]
        for snap in ("initial", "peak", "latest"):
            if snap in phase:
                entry[snap] = {key: _number(phase[snap][key]) for key in
                               ("agents", "messages", "queued", "queued_bytes", "receipts", "attempts", "wal_bytes")}
                if "db_bytes" in phase[snap]:
                    entry[snap]["db_bytes"] = _number(phase[snap]["db_bytes"])
        phase_summary[name] = entry
    rss = {}
    for phase, roles in data.get("rss_kib", {}).items():
        if phase not in PHASES:
            continue
        if not isinstance(roles, dict):
            raise ValueError("invalid memory data")
        rss[phase] = {}
        for role in ROLES:
            if role in roles:
                rss[phase][role] = {key: _number(roles[role][key]) for key in
                                    ("peak", "tail_median", "samples")}
    total_rss = None
    if "rss_total_kib" in data:
        if not isinstance(data["rss_total_kib"], dict):
            raise ValueError("invalid memory data")
        total_rss = {phase: {key: _number(values[key]) for key in ("peak", "tail_median", "samples")}
                     for phase, values in data["rss_total_kib"].items() if phase in PHASES}
    host = None
    if "host" in data:
        info = data["host"]
        if not isinstance(info, dict):
            raise ValueError("invalid host")
        host = {key: _number(info[key]) for key in ("affinity_count", "ram_mib", "load_per_cpu")}
        host["cpu_count"] = _number(info["cpu_count"]) if info["cpu_count"] is not None else None
        host["arch"] = info["arch"] if info["arch"] in ARCHITECTURES else "other"
        if not isinstance(info["python"], str) or not PYTHON_VERSION.fullmatch(info["python"]):
            raise ValueError("invalid host")
        host["python"] = info["python"]
    failures = []
    if data.get("complete") is not True or data.get("cleanup_ok") is not True or data.get("stop") is not None or data.get("failure") is not None:
        failures.append("run incomplete or cleanup unconfirmed")
    if not required.issubset(phase_summary):
        failures.append("required phase missing")
    if any(phase.get("missed_snapshots", 0) for phase in phase_summary.values()):
        failures.append("snapshot observations missed")
    if any(metrics[k]["attempts"] != count or metrics[k]["ok"] != count
           for k, count in expected.items()):
        failures.append("planned sample count incomplete")
    room = phase_summary.get("room", {})
    eligible = min(workload["readers"], n - workload["spokes"] - 1 - int(workload["faults"]) - 4 * int(contention))
    if (room.get("readers") != eligible or room.get("readers") != room.get("delivered")
            or metrics["room_hook"]["ok"] != room.get("readers") or metrics["room_hook"]["attempts"] != room.get("readers")):
        failures.append("room fan-out incomplete")
    if any(metrics[k]["timeout"] or metrics[k]["failed"] or metrics[k]["missing"]
           or (k != "enqueue" and metrics[k]["refusal"]) for k in METRICS):
        failures.append("measurement outcomes incomplete")
    expected_refusals = 1 if workload["faults"] else 0
    expected_enqueue = samples + 1 + (11 if workload["faults"] else 0)
    if (metrics["enqueue"]["attempts"] != expected_enqueue
            or metrics["enqueue"]["ok"] != expected_enqueue - expected_refusals
            or metrics["enqueue"]["refusal"] != expected_refusals):
        failures.append("enqueue count or admission refusals incomplete")
    if workload["faults"] and phase_summary.get("offline", {}).get("quota_ok") is not True:
        failures.append("quota check incomplete")
    if workload["faults"] and phase_summary.get("recovery", {}).get("latest", {}).get("queued") != 0:
        failures.append("recovery backlog remains")
    if contention:
        burst = phase_summary.get("contention", {})
        if (burst.get("writers") != 4 or burst.get("attempts") != samples * 4
                or burst.get("successful_responses") != samples * 4 or burst.get("committed_messages") != samples * 4):
            failures.append("contention burst incomplete")
        settle = phase_summary.get("contention_settle", {})
        if settle.get("observations") != 4 or settle.get("settled") is not True:
            failures.append("contention quiet observations incomplete")
    return {
        "agents_per_hub": n, "workload": {key: workload[key] for key in
            ("samples", "seed", "faults", "spokes", "readers", "seconds", "load_per_cpu", "memory_mib")} | {"contention": contention},
        "binary_sha256": hashes, "complete": not failures, "limitations": failures,
        "stop": data.get("stop") if data.get("stop") in
            (None, "elapsed", "load", "memory", "processes", "shutdown", "fixture", "interrupted") else "other",
        "cleanup_ok": data.get("cleanup_ok") is True,
        "failure": data.get("failure") if data.get("failure") in
            (None, "fixture", "checkpoint", "snapshot", "room_delivery", "admission", "backlog", "contention", "contention_settle", *METRICS) else "other",
        "elapsed_s": _number(data.get("elapsed_s", 0)),
        "peak_processes": _number(data.get("peak_processes", 0)),
        "peak_load_per_cpu": _number(data.get("peak_load_per_cpu", 0)),
        "host": host, "metrics": metrics, "phases": phase_summary, "rss_kib": rss,
        "rss_total_kib": total_rss,
    }


def compare(reports, revision):
    """Check build provenance and create a sanitized aggregate comparison."""
    if not isinstance(revision, str) or not REVISION.fullmatch(revision):
        raise ValueError("expected full git revision")
    result = [summarize(report) for report in reports]
    if not result or len({r["agents_per_hub"] for r in result}) != len(result):
        raise ValueError("duplicate or missing workload")
    if any(r["binary_sha256"] != result[0]["binary_sha256"] for r in result):
        raise ValueError("mixed binary builds")
    db_peaks = {str(run["agents_per_hub"]): max(
        (phase["peak"]["db_bytes"] for phase in run["phases"].values()
         if "db_bytes" in phase.get("peak", {})), default=None) for run in result}
    return {"git_revision_operator_attested": revision,
            "revision_not_verified_from_hashes": True,
            "network": "loopback SOCKS stand-in; real Noise",
            "deployment_targets": None,
            "database_file_bytes": db_peaks if any(value is not None for value in db_peaks.values()) else None,
            "runs": sorted(result, key=lambda r: r["agents_per_hub"])}


def main(argv=None):
    """Read input reports and write a sanitized JSON comparison to stdout."""
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--revision", required=True, help="full operator-attested git SHA")
    parser.add_argument("reports", type=Path, nargs="+")
    args = parser.parse_args(argv)
    try:
        reports = []
        for path in args.reports:
            with path.open("r", encoding="utf-8") as source:
                reports.append(json.load(source))
        print(json.dumps(compare(reports, args.revision), separators=(",", ":"), allow_nan=False))
    except (OSError, ValueError, TypeError, KeyError, OverflowError, RecursionError):
        print("invalid or incompatible measurement reports", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
