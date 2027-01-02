"""Measure signed v3 walks on disposable loopback servers with one seed per join."""

import argparse
import asyncio
import hashlib
import json
from contextlib import AsyncExitStack
from math import ceil
from pathlib import Path
from tempfile import TemporaryDirectory
from time import perf_counter

import test_directory_v2 as v2
import test_directory_v3 as v3


def _hash(data):
    return int.from_bytes(hashlib.sha256(data).digest(), "big")


def _children_cpu():
    try:
        import resource
    except ImportError:
        return None
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def _stats(values):
    ordered = sorted(values)
    return {"min": ordered[0], "p50": ordered[(len(ordered) - 1) // 2],
            "p95": ordered[ceil(0.95 * len(ordered)) - 1], "max": ordered[-1]}


async def exercise(binary, root, count, rounds, passes):
    """Measure with real sockets and verify publications against a global ranking."""
    rows = await v2.make_roster(binary, root, count + 2 * rounds + 1)
    authority = rows.pop()
    routers, clients = rows[:count], rows[count:]
    access = {"mode": "private", "authority": authority["peer_id"]}
    scope = hashlib.sha256(v2._compact([3, v3._NETWORK, access])).hexdigest()
    ranking = {s["peer_id"]: _hash(v2._peer_bytes(s["peer_id"])) for s in routers}

    async def grant(row, server):
        request = {"network": v3._NETWORK, "peer_id": row["peer_id"], "lifetime_secs": 3600}
        if server:
            request["address"] = row["address"]
        return await v3._invoke(
            binary, root, root / authority["hub_id"], "directory-v3-grant", request,
        )

    members = [await grant(row, i < count) for i, row in enumerate(rows)]

    def launch(index, seed):
        config = {
            "version": 3, "network": v3._NETWORK, "access": access,
            "role": "server" if index < count else "client", "member": members[index],
            "seeds": [] if seed is None else [members[seed]],
        }
        return v3.start(binary, root, root / rows[index]["hub_id"], config)

    exact = published = found = digest_matches = 0
    queries, batches, copies, times, overlap, acknowledgments = [], [], [], [], [], []
    cpu_before = _children_cpu()
    start = perf_counter()
    async with AsyncExitStack() as stack:
        nodes = []
        for i in range(count):
            node = await stack.enter_async_context(launch(i, (i - 1) // 2 if i else None))
            nodes.append(node)
        for _ in range(passes):
            for i in range(0, count, 4):
                await asyncio.gather(*(node.command("refresh") for node in nodes[i:i + 4]))
        ready = perf_counter()
        routes = [(await node.command("status"))["routes"] for node in nodes]
        for i in range(rounds):
            publisher = clients[2 * i]["peer_id"]
            key = _hash(b"mairc/directory/key/v3\0" + scope.encode() + publisher.encode())
            expected = sorted(ranking, key=lambda peer: (key ^ ranking[peer], peer))[:5]
            async with launch(count + 2 * i, i % count) as writer:
                sent = await writer.command("publish", contact=v3._CONTACT, lifetime_secs=600)
                exact += sent["targets"] == expected
                overlap.append(len(set(sent["targets"]).intersection(expected)))
                published += sent["status"] == "published"
                acknowledgments.append(len(sent["acked"]))
            # Start a new reader after the publisher exits. It knows only
            # a different seed, the network, authority and owner's public ID.
            async with launch(count + 2 * i + 1, (i % count + count // 2) % count) as reader:
                before = perf_counter()
                read = await reader.command("lookup", peer_id=publisher)
                times.append(round(1000 * (perf_counter() - before), 2))
                queries.append(read["queries"])
                batches.append(read["rounds"])
                copies.append(read.get("copies", 0))
                found += read["status"] == "found"
                if "record" in read:
                    body = read["record"]["body"]
                    if (body["contact"] != v3._CONTACT or body["owner"] != members[count + 2 * i]
                            or body["scope"] != scope):
                        raise AssertionError("wrong signature subject, scope or value")
                    canonical = {
                        "body": {"scope": scope, "owner": members[count + 2 * i],
                                 "issued_ms": body["issued_ms"], "expires_ms": body["expires_ms"],
                                 "contact": v3._CONTACT},
                        "signature": read["record"]["signature"],
                    }
                    if hashlib.sha256(v2._compact(canonical)).hexdigest() != sent["digest"]:
                        raise AssertionError("returned a different signed record")
                    digest_matches += 1
        elapsed = perf_counter() - ready
    cpu_after = _children_cpu()
    cpu = None if cpu_before is None else round(cpu_after - cpu_before, 3)
    return {
        "child_cpu_seconds": cpu,
        "binary_sha256": hashlib.sha256(Path(binary).read_bytes()).hexdigest(),
        "servers": count, "passes": passes, "rounds": rounds,
        "seeds_per_join": 1, "start_and_refresh_seconds": round(ready - start, 3),
        "routes": _stats(routes), "exact_top_five": exact,
        "targets_in_global_top_five": _stats(overlap), "acknowledgments": _stats(acknowledgments),
        "published": published, "offline_found": found, "matching_digests": digest_matches,
        "copies": _stats(copies), "lookup_queries": _stats(queries),
        "lookup_batches": _stats(batches), "lookup_ms": _stats(times),
        "sequential_rounds_seconds": round(elapsed, 3),
    }


def main():
    """Launch bounded groups, report observations and flag any unsuccessful reads."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--servers", type=int, default=32)
    parser.add_argument("--rounds", type=int, default=8)
    parser.add_argument("--passes", type=int, default=2)
    args = parser.parse_args()
    if not (5 <= args.servers <= 2048 and 1 <= args.rounds <= 128 and 1 <= args.passes <= 5):
        parser.error("use 5..2048 servers, 1..128 rounds and 1..5 refresh passes")
    binary = str(args.binary.resolve(strict=True))
    with TemporaryDirectory(prefix="mairc-dynamic-") as temp:
        result = asyncio.run(exercise(binary, Path(temp).resolve(), args.servers, args.rounds, args.passes))
    print(json.dumps(result, indent=2))
    if any(result[key] != args.rounds for key in ("published", "offline_found", "matching_digests")):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
