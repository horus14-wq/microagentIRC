"""Exercise a synthetic canary state machine after a read-only cohort assessment."""

import argparse
from copy import deepcopy
import hashlib
import json
from pathlib import Path
import time

import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cohort


class Refusal(Exception):
    """Reject a simulated transition without changing external systems."""


def _digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).digest()


class SyntheticCanary:
    """Keep synthetic accounts, receipts and transports in memory only."""

    def __init__(self):
        """Seed two seats, one pending item and an unrelated independent spoke."""
        self.selected = {"legacy_running":True, "spoke_running":False, "credential":"synthetic-credential",
                         "seats":{"seat-a":"AgentA", "seat-b":"AgentB"},
                         "room":"#synthetic", "hook":"seat-b", "pending":["before"],
                         "consumed":["consumed-before"], "accepted":[]}
        self.unrelated = {"tunnel_running":True, "spoke_running":True, "seat":"unrelated"}
        self.saved = None

    def backup(self):
        """Verify an immutable synthetic backup before any simulated transition."""
        self.saved = deepcopy(self.selected)
        before = _digest(self.saved)
        if before != _digest(self.selected):
            raise Refusal("backup verification failed")
        return before

    def join(self, request_peer, approved_peer):
        """Accept only the exact synthetic peer bound by simulated approval."""
        if self.saved is None or request_peer != approved_peer:
            raise Refusal("approval refused")
        self.selected["legacy_running"] = False
        self.selected["spoke_running"] = True

    def deliver(self):
        """Deliver pending synthetic items once and retain durable receipts."""
        if not self.selected["spoke_running"]:
            raise Refusal("spoke unavailable")
        values = []
        for item in self.selected["pending"]:
            if item not in self.selected["consumed"]:
                values.append(item)
                self.selected["consumed"].append(item)
        self.selected["pending"] = []
        return values

    def restart(self):
        """Restart only the selected synthetic spoke, preserving its receipts."""
        if not self.selected["spoke_running"]:
            raise Refusal("spoke unavailable")
        self.selected["spoke_running"] = False
        self.selected["spoke_running"] = True

    def fail_back(self):
        """Restore the working synthetic path while retaining newer accepted work."""
        if self.saved is None:
            raise Refusal("backup unavailable")
        self.selected["spoke_running"] = False
        self.selected["legacy_running"] = True


def exercise(document, group, candidate_sha, now_ms):
    """Simulate continuity after eligibility, never granting rollout authority."""
    assessment = cohort.evaluate(document, now_ms, candidate_sha)
    matches = [item for item in assessment["decisions"] if item["group"] == group]
    if len(matches) != 1 or not matches[0]["eligible"]:
        raise Refusal("cohort is ineligible")
    fixture = SyntheticCanary()
    unrelated = deepcopy(fixture.unrelated)
    original = deepcopy(fixture.selected)
    fixture.backup()
    try:
        fixture.join("wrong", "approved")
    except Refusal:
        pass
    else:
        raise Refusal("wrong peer accepted")
    if fixture.selected != original:
        raise Refusal("refusal changed state")
    fixture.join("approved", "approved")
    if fixture.selected["legacy_running"] or fixture.selected["seats"] != original["seats"]:
        raise Refusal("identity continuity failed")
    if fixture.selected["credential"] != original["credential"] or fixture.deliver() != ["before"]:
        raise Refusal("pending delivery failed")
    fixture.restart()
    if fixture.deliver() or fixture.selected["hook"] != original["hook"]:
        raise Refusal("receipt recovery failed")
    fixture.selected["accepted"].append("new-work")
    fixture.selected["pending"].append("after")
    fixture.fail_back()
    if (fixture.selected["accepted"] != ["new-work"] or fixture.selected["pending"] != ["after"]
            or "before" not in fixture.selected["consumed"] or fixture.unrelated != unrelated):
        raise Refusal("rollback continuity failed")
    return {"group":group, "candidate_sha":candidate_sha, "result":"synthetic_pass",
            "operator_approval":False, "live_transition":False,
            "measurements":"previously_assessed_only"}


def main():
    """Print a synthetic result without modifying a profile, tunnel or service."""
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("evidence", type=Path)
    parser.add_argument("--group", required=True)
    parser.add_argument("--candidate-sha", required=True)
    parser.add_argument("--now-ms", type=int)
    args = parser.parse_args()
    try:
        evidence = json.loads(args.evidence.read_text(), object_pairs_hook=cohort._unique_object,
                              parse_constant=cohort._reject_constant)
        report = exercise(evidence, args.group, args.candidate_sha,
                          args.now_ms if args.now_ms is not None else time.time_ns() // 1_000_000)
    except (OSError, ValueError, RecursionError, Refusal):
        print(json.dumps({"result":"ineligible_or_invalid", "live_transition":False}))
        return 1
    print(json.dumps(report, separators=(",", ":")))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
