"""Measure one v2 publication across controlled loopback failures."""

import asyncio
import time
from contextlib import AsyncExitStack

import test_directory_v2 as v2
from directory_trial_nodes import (
    check_coverage,
    check_targets,
    is_digest,
    lookup_outcome,
    paused,
    publish_body,
)


async def wait_for_convergence(cluster, subject, publication, started):
    """Poll exact copies until all targets respond or the observation window ends."""
    end = started + cluster.args.convergence_window
    probes = []
    # Finish at most one in-flight probe after the observation window. A late
    # result remains visible and cannot count as convergence within the window.
    while time.monotonic() < end:
        copies = await cluster.readback(subject, publication)
        elapsed = time.monotonic() - started
        probes.append({"seconds": elapsed, "copies": len(copies)})
        if len(copies) == len(cluster.targets[subject]):
            break
        await asyncio.sleep(min(.2, max(0, end - time.monotonic())))
    observed = {
        "target": cluster.args.readback_target, "copy_probes": probes,
        "observed_to_common_target_seconds": next(
            (row["seconds"] for row in probes if row["copies"] >= cluster.args.readback_target), None
        ),
        "observed_to_full_target_seconds": next(
            (row["seconds"] for row in probes if row["copies"] == len(cluster.targets[subject])), None
        ),
        "window_seconds": cluster.args.convergence_window,
    }
    observed["full_within_window"] = (
        observed["observed_to_full_target_seconds"] is not None
        and observed["observed_to_full_target_seconds"] <= cluster.args.convergence_window
    )
    return observed


def check_retired_reader(old, removed_pin, targets, removed):
    """Reject contacts and any response beyond the reader's own empty replica."""
    check_targets(old, targets)
    check_coverage(old, targets)
    # Full fanout makes the retired reader a target in its original roster.
    # On restart its volatile contact is gone. The local empty read counts as
    # one observation without making a connection into the new epoch.
    local = int(removed in targets)
    if "contact" in old or "contact" in removed_pin or old["responses"] != local:
        raise AssertionError("retired membership crossed directory epochs")
    return local


async def rotate(cluster, subject, removed):
    """Measure isolation between the retired roster and a fresh reduced epoch."""
    for hub in list(cluster.nodes):
        await cluster.stop(hub)
    retired = await cluster.start(removed)
    members = [member for hub, member in cluster.members.items() if hub != removed]
    replicas = min(cluster.args.replicas, len(members) - 1)
    confirmations = min(cluster.args.confirmations, replicas)
    config = v2.config_for(members, group="b" * 32, replicas=replicas, confirmations=confirmations)
    targets = v2.replica_targets(config, subject)
    for hub in targets:
        await cluster.start(hub, config)
    origin = await cluster.start(subject, config)
    start = time.monotonic()
    publication = await origin.request(publish_body(3))
    check_targets(publication, targets, list_field="acked_hubs")
    member = cluster.members[subject]
    old = await retired.request(v2._lookup(member, 0))
    removed_pin = await origin.request(v2._lookup(cluster.members[removed], 0))
    local = check_retired_reader(old, removed_pin, cluster.targets[subject], removed)
    exact = await origin.request(v2._readback(member, publication, 0))
    check_targets(exact, targets, list_field="copy_hubs")
    check_coverage(exact, targets)
    return {
        "native_publication": publication["status"], "new_scope_revision": publication["revision"],
        "validated_copies": exact["copies"], "removed_reader_status": old["status"],
        "removed_reader_local_responses": local,
        "removed_reader_remote_responses": old["responses"] - local,
        "lookup_of_removed_pin": removed_pin["status"],
        "passed": (
            publication["status"] == "published" and publication["revision"] == 1
            and exact["copies"] >= min(cluster.args.readback_target, replicas)
            and removed_pin["status"] == "refused" and old["status"] == "insufficient"
        ),
        "elapsed_seconds": time.monotonic() - start,
    }


async def faults(cluster, report):
    """Exercise slow TCP, stale data, uncertain receipt, repair, and roster change."""
    subject = cluster.hubs[0]
    targets = cluster.targets[subject]
    stale, slow, *healthy = targets
    for hub in [subject, *targets]:
        await cluster.start(hub)
    initial = await cluster.publish(subject, 1)
    initial_copies = await cluster.readback(subject, initial)
    report["faults"] = result = {
        "initial_copies": len(initial_copies), "planned_targets": len(targets),
        "slow_target_kind": "TCP accepted without an authenticated reply",
    }
    if len(initial_copies) != len(targets):
        result["seeded_all_targets"] = False
        report["cutoff"] = "could not seed all targets for the fault scenario"
        return False
    result["seeded_all_targets"] = True

    await cluster.stop(slow)
    outside_hubs = [hub for hub in cluster.hubs if hub not in [subject, *targets]]
    async with AsyncExitStack() as sentinels:
        outside = [
            await sentinels.enter_async_context(v2._stall(cluster.members[hub]))
            for hub in outside_hubs
        ]
        async with AsyncExitStack() as hold_newer:
            async with paused([cluster.nodes[stale]]):
                async with v2._stall(cluster.members[slow]) as accepted:
                    newer = await cluster.publish(subject, 2, lose_receipt=True)
                    result["lost_operator_receipt"] = {
                        "native_outcome": "unknown", "elapsed_seconds": newer["latency"],
                    }
                    result["slow_target_received_tcp"] = not accepted.empty()
                # Prevent repair and keep all possible fresh copies unavailable.
                # The slow target restarts with the old floor and no contact body.
                await hold_newer.enter_async_context(paused([cluster.nodes[hub] for hub in [subject, *healthy]]))
            await cluster.start(slow)
            old, latency = await cluster.lookup(slow, subject, initial)
            result["stale_during_partition"] = {
                "matched_previous_publication": old == "fresh", "outcome_against_old": old,
                "latency_ms": latency * 1000,
            }
            rejoined_at = time.monotonic()
        recovered, latency = await cluster.lookup(slow, subject)
        digest = recovered.get("digest")
        if recovered["status"] == "found" and is_digest(digest):
            newer.update(revision=initial["revision"] + 1, digest=digest)
            outcome = lookup_outcome(recovered, newer, cluster.members[subject], legacy=False)
        else:
            outcome = recovered["status"]
        result["lost_operator_receipt"].update({
            "read_recovery": outcome, "recovery_latency_ms": latency * 1000,
        })
        if outcome == "fresh":
            result["convergence"] = await wait_for_convergence(cluster, subject, newer, rejoined_at)
        if any(not sentinel.empty() for sentinel in outside):
            raise AssertionError("outage operations dialed outside the fixed target set")
        result["outside_sentinel_endpoints"] = len(outside)
        result["outside_sentinel_connections"] = 0 if outside else None

    if result.get("convergence", {}).get("observed_to_full_target_seconds") is not None:
        # A successful exact retry clears any older queued repair before we restart.
        settled = await cluster.nodes[subject].request(v2._repair(newer, 0))
        cluster.check_write(settled, subject)
        if settled["acked"] == len(targets):
            cluster.retry_debt.pop(subject, None)
            await cluster.stop(stale)
            await cluster.start(stale)
            remaining = await cluster.readback(subject, newer)
            started = time.monotonic()
            repaired = await cluster.nodes[subject].request(v2._repair(newer, 0))
            cluster.check_write(repaired, subject)
            exact = await cluster.readback(subject, newer)
            result["replica_restart"] = {
                "copies_before_repair": len(remaining), "copies_after_repair": len(exact),
                "same_publication": (repaired["revision"], repaired["digest"]) == (newer["revision"], newer["digest"]),
                "elapsed_seconds": time.monotonic() - started,
            }
    result["membership_change"] = await rotate(cluster, subject, outside_hubs[0] if outside_hubs else slow)
    restart = result.get("replica_restart", {})
    result["checks_passed"] = all((
        result["slow_target_received_tcp"],
        result["stale_during_partition"]["matched_previous_publication"],
        result["lost_operator_receipt"]["read_recovery"] == "fresh",
        result.get("convergence", {}).get("full_within_window", False),
        restart.get("same_publication", False),
        restart.get("copies_before_repair") == len(targets) - 1,
        restart.get("copies_after_repair") == len(targets),
        result["membership_change"]["passed"],
    ))
    return True
