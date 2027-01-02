"""Measure finite, disposable loopback directory trials with staged mairc-net."""

import argparse
import asyncio
import collections
import hashlib
import heapq
import json
import os
import platform
import tempfile
import time
from contextlib import AsyncExitStack
from pathlib import Path

import test_directory_v2 as v2
from directory_trial_metrics import ResourceSampler, lookup_summary, summarize
from directory_trial_nodes import (
    GROUP,
    check_coverage,
    check_loopback_roster,
    check_targets,
    clock_ms,
    is_digest,
    lookup_outcome,
    paused,
    publish_body,
    start_node,
)

RPC_BUDGET = 512


class TrialBudget(Exception):
    """Indicate a trial cutoff with potentially incomplete results."""


def placements(config):
    """Independently rank each subject by scanning the prehashed peer IDs."""
    scope = v2.scope_for(config).encode("ascii")
    peers = {
        member["hub_id"]: int.from_bytes(
            hashlib.sha256(v2._peer_bytes(member["peer_id"])).digest(), "big"
        )
        for member in config["members"]
    }
    targets = {}
    for hub in peers:
        key = b"mairc/directory/key/v2\0" + scope + hub.encode("ascii")
        subject = int.from_bytes(hashlib.sha256(key).digest(), "big")
        nearest = heapq.nsmallest(
            config["replicas"],
            ((subject ^ peer, other) for other, peer in peers.items() if other != hub),
        )
        targets[hub] = [other for _, other in nearest]
    return targets


class Cluster:
    """Own one disposable roster, process lifetimes and operation limits."""

    def __init__(self, binary, root, args, members, stack, sampler):
        """Prepare the roster and placement oracle before starting children."""
        self.binary, self.root, self.args = binary, root, args
        self.stack, self.sampler = stack, sampler
        self.members = {member["hub_id"]: member for member in members}
        self.hubs = list(self.members)
        self.legacy = args.mode == "v1"
        self.config = (
            {"group": GROUP, "members": members} if self.legacy else
            v2.config_for(members, group=GROUP, replicas=args.replicas,
                          confirmations=args.confirmations)
        )
        self.scope = None if self.legacy else v2.scope_for(self.config)
        # Reuse the independently encoded roster and expected scope. Preparing
        # both per process would allocate a full roster once for every hub.
        self.prepared = (v2._compact(self.config) + b"\n", self.scope)
        self.targets = (
            {hub: [other for other in self.hubs if other != hub] for hub in self.hubs}
            if self.legacy else placements(self.config)
        )
        self.nodes = {}
        self.contexts = {}
        self.retry_debt = {}

    async def start(self, hub, config=None):
        """Start an owned directory process and await its ready receipt."""
        if hub in self.nodes:
            raise AssertionError("duplicate directory child")
        context = await self.stack.enter_async_context(AsyncExitStack())
        node = await context.enter_async_context(
            start_node(self.binary, self.root, self.members[hub],
                       self.config if config is None else config, self.args.mode, self.sampler,
                       self.prepared if config is None else None)
        )
        self.contexts[hub], self.nodes[hub] = context, node
        return node

    async def stop(self, hub):
        """Retire a child, which also cancels its automatic retries."""
        await self.contexts.pop(hub).aclose()
        del self.nodes[hub]
        self.retry_debt.pop(hub, None)

    def charge(self, targets):
        """Stop scheduling before outstanding candidates plus retries exceed the trial budget."""
        if targets + sum(self.retry_debt.values()) > RPC_BUDGET:
            raise TrialBudget("replica operation budget exhausted by possible automatic retries")

    async def waves(self, items, operation, *, parallelism=None):
        """Run a bounded series of concurrent waves and cancel siblings on failure."""
        size = self.args.parallelism if parallelism is None else parallelism
        results = []
        for offset in range(0, len(items), size):
            batch = items[offset:offset + size]
            self.charge(len(batch) * self.args.replicas)
            async with asyncio.TaskGroup() as group:
                tasks = [group.create_task(operation(item)) for item in batch]
            results.extend(task.result() for task in tasks)
        return results

    def check_write(self, result, hub):
        """Validate a native v2 publication receipt's replica and scope claims."""
        if result["status"] not in {"published", "unconfirmed"}:
            raise AssertionError("unexpected publication outcome")
        if not self.legacy:
            targets = self.targets[hub]
            check_targets(result, targets, list_field="acked_hubs")
            if (result.get("scope") != self.scope
                    or type(result.get("confirmations")) is not int
                    or result.get("confirmations") != self.args.confirmations
                    or type(result.get("revision")) is not int
                    or result["revision"] <= 0 or not is_digest(result.get("digest"))
                    or (result["status"] == "published" and result["acked"] < self.args.confirmations)):
                raise AssertionError("invalid native publication receipt")

    async def publish(self, hub, sequence, *, lose_receipt=False):
        """Send a fresh endpoint, optionally discard the correlated operator reply."""
        self.charge(self.args.replicas)
        body = publish_body(sequence)
        earliest = clock_ms()
        start = time.monotonic()
        receipt = await self.nodes[hub].request(body)
        latest = clock_ms()
        finished = time.monotonic()
        observation = {**body, "scope": self.scope, "not_before_ms": earliest,
                       "not_after_ms": latest, "submitted": start, "latency": finished - start}
        if lose_receipt:
            # The line was drained and correlated only. Its outcome is unknown to the workload.
            self.retry_debt[hub] = self.args.replicas
            return observation
        self.check_write(receipt, hub)
        if not self.legacy:
            self.retry_debt[hub] = self.args.replicas - receipt["acked"]
        return {**receipt, **observation}

    async def readback(self, hub, publication):
        """Independently request exact v2 revision and digest from its replica set."""
        self.charge(self.args.replicas)
        result = await self.nodes[hub].request(v2._readback(self.members[hub], publication, 0))
        if result["status"] != "readback":
            raise AssertionError("unexpected readback status")
        targets = self.targets[hub]
        check_targets(result, targets, list_field="copy_hubs")
        check_coverage(result, targets)
        return result["copy_hubs"]

    async def lookup(self, reader, hub, publication=None):
        """Read one pinned contact, preserving all healthy and failed outcomes."""
        self.charge(self.args.replicas)
        start = time.monotonic()
        result = await self.nodes[reader].request(v2._lookup(self.members[hub], 0))
        latency = time.monotonic() - start
        if not self.legacy:
            targets = self.targets[hub]
            check_targets(result, targets)
            check_coverage(result, targets)
        if publication is None:
            return result, latency
        return lookup_outcome(result, publication, self.members[hub], self.legacy), latency


async def isolated_v1_copies(cluster, publications):
    """Count each subject's qualifying copies on distinct individually isolated readers."""
    observations = {hub: [] for hub in cluster.hubs}
    observed_after = {}
    count = cluster.args.readback_target
    # No participating replica has made an ordinary lookup since this refresh.
    # For each reader, only its own store can satisfy these checks.
    for index, reader in enumerate(cluster.hubs):
        async with paused([node for hub, node in cluster.nodes.items() if hub != reader]):
            for step in range(1, count + 1):
                subject = cluster.hubs[(index - step) % len(cluster.hubs)]
                outcome, _ = await cluster.lookup(reader, subject, publications[subject])
                if outcome == "fresh":
                    observations[subject].append(reader)
                    if len(observations[subject]) == count:
                        observed_after[subject] = time.monotonic()
    return observations, observed_after


def replica_distribution(members, copies):
    """Count distinct remote copies for every roster member, including idle replicas."""
    counts = dict.fromkeys(members, 0)
    if copies.keys() != counts.keys():
        raise AssertionError("incomplete readback roster")
    for subject, holders in copies.items():
        if len(set(holders)) != len(holders) or subject in holders:
            raise AssertionError("invalid remote copy count")
        for holder in holders:
            if holder not in counts:
                raise AssertionError("unexpected replica outside roster")
            counts[holder] += 1
    return counts


async def refresh(cluster, sequence, report, samples):
    """Measure one publish/readback/lookup round and preserve its native outcomes."""
    started = time.monotonic()
    bytes_before = cluster.sampler.bytes()
    receipts = await cluster.waves(cluster.hubs, lambda hub: cluster.publish(hub, sequence))
    published_at = time.monotonic()
    elapsed = published_at - started
    publications = dict(zip(cluster.hubs, receipts, strict=True))
    native = [(receipt["status"] == "published", receipt["latency"]) for receipt in receipts]
    statuses = collections.Counter(receipt["status"] for receipt in receipts)
    samples["publication_native"].extend(native)
    report.update({
        "round": sequence,
        "publication_native": summarize(native, elapsed),
        "publication_statuses": dict(statuses),
        "unconfirmed_fraction": statuses["unconfirmed"] / len(receipts),
    })
    if sequence > 1 and not cluster.legacy and any(row["revision"] != sequence for row in receipts):
        raise AssertionError("publisher did not advance revision exactly once per refresh")

    if cluster.legacy:
        copies, observed_after = await isolated_v1_copies(cluster, publications)
    else:
        async def prove(hub):
            copies = await cluster.readback(hub, publications[hub])
            return copies, time.monotonic()

        verified = await cluster.waves(cluster.hubs, prove)
        copies = {hub: row[0] for hub, row in zip(cluster.hubs, verified, strict=True)}
        observed_after = {
            hub: row[1] for hub, row in zip(cluster.hubs, verified, strict=True)
            if len(row[0]) >= cluster.args.readback_target
        }
    validated_at = time.monotonic()
    observed = [
        (hub in observed_after, observed_after[hub] - publications[hub]["submitted"]
         if hub in observed_after else 0)
        for hub in cluster.hubs
    ]
    validated = sum(ok for ok, _ in observed)
    confirmed = [
        (ok and receipt["status"] == "published", duration)
        for (ok, duration), receipt in zip(observed, receipts, strict=True)
    ]
    samples["readback_validation"].extend(observed)
    samples["native_and_readback_validation"].extend(confirmed)
    report.update({
        "readback_validation": summarize(observed, validated_at - started),
        "readback_elapsed_seconds": validated_at - published_at,
        "validated_per_publication_phase_second": validated / elapsed,
        "native_and_readback_validation": summarize(confirmed, validated_at - started),
        "replica_copies": [len(copies[hub]) for hub in cluster.hubs],
        "replica_distribution": replica_distribution(cluster.hubs, copies),
        "copy_observation": "v1 isolated sampled replicas" if cluster.legacy else "v2 exact fixed-set readback",
    })

    # Multiple idle pipes issue reads simultaneously for one hot subject. Do not
    # overlap commands on a pipe or compare v2 coalescing to v1 serialization.
    subject = cluster.hubs[0]
    reader_order = sorted(cluster.hubs[1:], key=lambda hub: hub in cluster.targets[subject])
    read_parallelism = min(len(reader_order), cluster.args.parallelism)
    queries = [reader_order[i % read_parallelism] for i in range(cluster.args.reads)]
    read_start = time.monotonic()
    reads = await cluster.waves(
        queries, lambda reader: cluster.lookup(reader, subject, publications[subject]),
        parallelism=read_parallelism,
    )
    report["hot_reads"] = lookup_summary(reads, time.monotonic() - read_start)
    samples["hot_reads"].extend(reads)
    end_bytes = cluster.sampler.bytes()
    report["network_rx_bytes"] = None if end_bytes is None else end_bytes - bytes_before
    return publications[subject]


async def baseline(cluster, report):
    """Run identical clustered refresh/lookup waves, then restart an empty reader."""
    batch = cluster.args.start_parallelism
    start = time.monotonic()
    for offset in range(0, len(cluster.hubs), batch):
        async with asyncio.TaskGroup() as group:
            for hub in cluster.hubs[offset:offset + batch]:
                group.create_task(cluster.start(hub))
    report["startup"] = {
        "seconds": round(time.monotonic() - start, 4),
        "parallelism": batch, "ready": len(cluster.nodes),
        "sum_anonymous_bytes": cluster.sampler.anonymous_bytes(),
    }
    cluster.sampler.sample()
    samples = collections.defaultdict(list)
    started = time.monotonic()
    for sequence in range(1, cluster.args.rounds + 1):
        row = {}
        report["rounds"].append(row)
        latest = await refresh(cluster, sequence, row, samples)

    # Pool individual observations. Averaging per-round percentiles or rates
    # would give a short, fast round the same influence as a long, slow one.
    elapsed = time.monotonic() - started
    pooled = {
        key: (lookup_summary if key == "hot_reads" else summarize)(
            values, sum(row[key]["elapsed_seconds"] for row in report["rounds"])
        )
        for key, values in samples.items()
    }
    report["refresh_workload"] = {
        "phases": pooled, "elapsed_seconds": elapsed,
        "validated_per_second": pooled["native_and_readback_validation"]["successes"] / elapsed,
        "fresh_per_second": pooled["hot_reads"]["successes"] / elapsed,
    }

    subject = cluster.hubs[0]
    if not cluster.legacy:
        wrong_digest = "0" * 64 if latest["digest"] != "0" * 64 else "1" * 64
        if await cluster.readback(subject, dict(latest, digest=wrong_digest)):
            raise AssertionError("readback accepted a different publication digest")
        report["wrong_digest_readback_copies"] = 0
    reader = next((hub for hub in cluster.hubs[1:] if hub not in cluster.targets[subject]), cluster.hubs[-1])
    await cluster.stop(subject)
    await cluster.stop(reader)
    await cluster.start(reader)
    started = time.monotonic()
    result, latency = await cluster.lookup(reader, subject, latest)
    report["publisher_offline"] = {
        "reader_is_replica": reader in cluster.targets[subject],
        "other_online_targets": sum(hub != reader for hub in cluster.targets[subject]),
        "fresh_reader_outcome": result,
        "fresh_reader_latency_ms": latency * 1000,
    }
    warm_started = time.monotonic()
    warm = [await cluster.lookup(reader, subject, latest) for _ in range(cluster.args.reads - 1)]
    report["publisher_offline"]["subsequent_reads"] = lookup_summary(warm, time.monotonic() - warm_started)
    report["publisher_offline"]["elapsed_seconds"] = time.monotonic() - started


async def trial(binary, root, args):
    """Run an isolated trial and return measurements, including any bounded cutoff."""
    members = await v2.make_roster(binary, root, args.members)
    check_loopback_roster(members, args.members)
    sampler = ResourceSampler((member["address"] for member in members), args.isolated_loopback_counters)
    start_bytes = sampler.bytes()
    report = {
        "mode": args.mode, "scenario": args.scenario, "members": args.members,
        "replicas": args.replicas, "confirmations": args.confirmations,
        "readback_target": args.readback_target,
        "parallelism": args.parallelism if args.scenario == "baseline" else 1,
        "requested_rounds": args.rounds if args.scenario == "baseline" else None,
        "reads_per_round": args.reads if args.scenario == "baseline" else None,
        "convergence_window_seconds": args.convergence_window,
        "deadline_seconds": args.deadline, "candidate_rpc_budget": RPC_BUDGET,
        "rounds": [], "complete": False,
    }
    started = time.monotonic()
    monitor = asyncio.create_task(sampler.run())
    try:
        async with AsyncExitStack() as stack:
            cluster = Cluster(binary, root, args, members, stack, sampler)
            try:
                async with asyncio.timeout(args.deadline):
                    if args.scenario == "baseline":
                        await baseline(cluster, report)
                        report["complete"] = True
                    else:
                        from directory_trial_faults import faults
                        report["complete"] = await faults(cluster, report)
            except (TimeoutError, TrialBudget) as error:
                report["cutoff"] = str(error) or "trial or operator receipt deadline exceeded"
            except ExceptionGroup as errors:
                cutoffs, other = errors.split((TimeoutError, TrialBudget))
                if other is not None:
                    raise other
                report["cutoff"] = str(cutoffs.exceptions[0]) or "operator receipt deadline exceeded"
            if "cutoff" in report:
                report["possible_automatic_retry_candidates_at_cutoff"] = sum(cluster.retry_debt.values())
    finally:
        monitor.cancel()
        (sampler_result,) = await asyncio.gather(monitor, return_exceptions=True)
    if isinstance(sampler_result, Exception):
        raise sampler_result
    report["resources"] = sampler.report(start_bytes)
    report["trial_elapsed_seconds"] = time.monotonic() - started
    return report


def parse_args(argv=None):
    """Validate finite workload and profile limits before touching any binary."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--mode", choices=("v1", "v2", "v2-full-control"), required=True)
    parser.add_argument("--members", type=int, required=True)
    parser.add_argument("--replicas", type=int)
    parser.add_argument("--confirmations", type=int)
    parser.add_argument("--readback-target", type=int, default=1)
    parser.add_argument("--reads", type=int, default=10)
    parser.add_argument("--rounds", type=int, default=2)
    parser.add_argument("--parallelism", type=int, default=2)
    parser.add_argument("--start-parallelism", type=int, default=1)
    parser.add_argument("--scenario", choices=("baseline", "faults"), default="baseline")
    parser.add_argument("--convergence-window", type=float, default=12)
    parser.add_argument("--deadline", type=float, default=900)
    parser.add_argument("--isolated-loopback-counters", action="store_true")
    args = parser.parse_args(argv)
    legacy = args.mode == "v1"
    control = args.mode == "v2-full-control"
    if not 2 <= args.members <= (16 if legacy else 128 if control else 4096):
        parser.error("member count outside mode bounds")
    if legacy and (args.replicas is not None or args.confirmations is not None):
        parser.error("v1 always uses all remote members and all acknowledgments")
    if control and args.replicas is not None and args.replicas != args.members - 1:
        parser.error("full control requires replicas equal to members minus one")
    if args.replicas is None:
        args.replicas = args.members - 1 if legacy or control else min(5, args.members - 1)
    if args.confirmations is None:
        args.confirmations = args.replicas if legacy else min(3, args.replicas)
    if not 1 <= args.confirmations <= args.replicas <= min(127 if legacy or control else 7, args.members - 1):
        parser.error("invalid replica/confirmation policy")
    if not 1 <= args.readback_target <= args.replicas or not 1 <= args.reads <= 128:
        parser.error("invalid readback target, read count or round count")
    if not 1 <= args.rounds <= (4 if legacy else 64):
        parser.error("invalid round count")
    if not 1 <= args.start_parallelism <= 8 or (args.scenario == "faults" and args.start_parallelism != 1):
        parser.error("startup parallelism must be 1..8 for a baseline, 1 for fault trials")
    if not 1 <= args.parallelism <= 16 or args.parallelism * args.replicas > RPC_BUDGET:
        parser.error("parallelism outside the finite wave budget")
    if not 1 <= args.convergence_window <= 30 or not 30 <= args.deadline <= 1500:
        parser.error("invalid convergence window or trial deadline")
    if args.scenario == "faults" and (legacy or args.replicas < 3 or args.members < 4):
        parser.error("faults requires v2 or v2-full-control with at least three replicas")
    if (legacy or args.scenario == "faults") and not Path("/proc/self/stat").exists():
        parser.error("isolated v1 readback and the v2 fault trial require Linux process suspension")
    if args.isolated_loopback_counters:
        try:
            ResourceSampler.read_bytes()
        except (OSError, ValueError) as error:
            parser.error(str(error))
    return args


def main():
    """Run the finite trial and write a versioned JSON report to stdout."""
    args = parse_args()
    binary = args.binary.resolve(strict=True)
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise SystemExit("stage an executable mairc-net binary")
    with binary.open("rb") as staged:
        digest = hashlib.file_digest(staged, "sha256").hexdigest()
    with tempfile.TemporaryDirectory(prefix="mairc-directory-capacity-") as directory:
        report = asyncio.run(trial(str(binary), Path(directory).resolve(), args))
    report.update({
        "schema": 2, "binary_sha256": digest, "platform": platform.platform(),
        "logical_cpus": os.cpu_count(),
        "measurement": "finite loopback trial",
    })
    print(json.dumps(report, indent=2, sort_keys=True))
    return 0 if report["complete"] and report.get("faults", {}).get("checks_passed", True) else 1


if __name__ == "__main__":
    raise SystemExit(main())
