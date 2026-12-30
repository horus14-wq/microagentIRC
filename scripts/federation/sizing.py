"""Seeded synthetic sizing examples and queue sensitivity experiments."""

import argparse
import json
import math
import random
import sys
from collections import Counter, deque
from dataclasses import asdict, dataclass, fields, replace
from heapq import heappop, heappush


def distribution(samples):
    """Return nearest-rank quantiles, using null for empty samples."""
    values = sorted(samples)
    return dict(n=len(values), **{
        f"p{p}": values[math.ceil(len(values) * p / 100) - 1] if values else None
        for p in (50, 95, 99, 100)
    })


def reconnect(window, seed=42, machines=100_000, hubs=10_000, memberships=1, skew=1):
    """Assign each machine's memberships one independently drawn reconnect slot."""
    if min(window, machines, hubs, memberships, skew) < 1 or memberships > hubs:
        raise ValueError("invalid reconnect shape")
    if machines * memberships > 2_000_000 or window > 3600:
        raise ValueError("reconnect work bound exceeded")
    rng = random.Random(seed)
    slots, arrivals = Counter(), Counter()
    for machine in range(machines):
        primary = max(0, machine % (hubs + skew - 1) - skew + 1)
        for offset in range(memberships):
            second = rng.randrange(window)
            slots[second] += 1
            arrivals[second, (primary + offset) % hubs] += 1
    return {
        "model": True, "window_s": window, "attempts": sum(slots.values()),
        "peak_tor_per_s": max(slots.values()),
        "peak_hub_per_s": max(arrivals.values()),
        "tor_per_s": distribution(slots[t] for t in range(window)),
    }


def examples(seed=42, memberships=1, skew=1):
    """Keep the outage calculation, fleet average and room hotspot independent."""
    agents, hubs, machines = 1_000_000, 10_000, 100_000
    sends = agents / 300
    attempts, cap = 120 * 5, 512
    return {
        "model": True, "seed": seed,
        "outage": dict(duration_s=120, rate=5, slots=cap, attempts=attempts,
                       queued=min(cap, attempts), refused=max(0, attempts - cap)),
        "fleet": dict(agents=agents, hubs=hubs, machines=machines, agents_per_hub_mean=100,
                      agents_per_machine=10, send_interval_s=300, cross_fraction=0.1,
                      hook_interval_s=10, degree=10, sends_per_s=sends,
                      cross_origins_per_s=sends / 10, cross_per_hub_s=sends / 10 / hubs,
                      local_checks_per_s=agents // 10, sparse_pairs=hubs * 10 // 2,
                      mesh_pairs=hubs * (hubs - 1) // 2),
        "hotspot": dict(room_members=1000, posts_per_s=1, deliveries_per_s=1000),
        "reconnect_shape": dict(memberships=memberships, skew=skew),
        "reconnect": [reconnect(w, seed, machines, hubs, memberships, skew) for w in (1, 60, 300)],
    }


@dataclass(frozen=True)
class Workload:
    """Synthetic per-peer controls in whole seconds, entries and UTF-8 bytes."""

    seed: int = 42
    duration: int = 420
    outage: int = 360
    correlated: int = 2
    rate: int = 3
    quiet_interval: int = 10
    slots: int = 512
    ttl: int = 300
    payload: int = 512
    byte_cap: int = 0
    agents: int = 8
    agent_cap: int = 0
    send_delay: int = 0
    drain: int = 12
    ingress: int = 8
    burst: int = 24
    deadline: int = 10
    warm: int = 1
    cold: int = 4
    jitter_cap: int = 30
    loss_pct: int = 10
    hook_interval: int = 10
    hook_lines: int = 5
    hook_bytes: int = 8192
    stop: int = 0

    def check(self):
        """Reject impossible workloads and accidental unbounded model runs."""
        if min(asdict(self).values()) < 0 or min(
            self.duration, self.quiet_interval, self.slots, self.ttl, self.payload,
            self.agents, self.drain, self.ingress, self.burst, self.deadline, self.warm,
            self.cold, self.jitter_cap, self.hook_interval, self.hook_lines, self.hook_bytes,
        ) < 1:
            raise ValueError("invalid model controls")
        if self.correlated > 2 or self.loss_pct > 100 or not 1 <= self.rate <= 5:
            raise ValueError("invalid outage, loss or stress rate")
        if max(self.duration, self.ttl, self.stop) > 3600:
            raise ValueError("model time bound exceeded")


@dataclass
class _Send:
    born: int
    expires: int
    agent: int
    attempts: int = 0
    committed: bool = False


class _Peer:
    def __init__(self, w, index, reconnect_first_s):
        self.w = w
        self.down = w.outage if index < w.correlated else 0
        self.reconnect_first_s = reconnect_first_s if self.down else None
        self.queue = {}
        self.agent = Counter()
        self.ready = []
        self.arrivals = []
        self.expiry = deque()
        self.inbox = deque()
        self.count = Counter()
        self.tokens = w.burst
        self.warm = False
        self.drain_end = self.down
        self.samples = {k: [] for k in ("depth", "overflow", "latency_s", "retries",
                                        "hook_bytes", "hook_delay_s", "attempts_per_s", "incoming_per_s")}
        self.jitter = random.Random(w.seed + 3 * index)
        self.loss = random.Random(w.seed + 3 * index + 1)
        self.delay = random.Random(w.seed + 3 * index + 2)

    def offer(self, now):
        """Assign immutable IDs and expiry before any simulated network wait."""
        w = self.w
        ident = self.count["offered"]
        self.count["offered"] += 1
        agent = ident % w.agents
        if len(self.queue) >= w.slots:
            self.count["refused_slots"] += 1
        elif w.byte_cap and (len(self.queue) + 1) * w.payload > w.byte_cap:
            self.count["refused_bytes"] += 1
        elif w.agent_cap and self.agent[agent] >= w.agent_cap:
            self.count["refused_agent"] += 1
        else:
            self.queue[ident] = _Send(now, now + w.ttl, agent)
            self.agent[agent] += 1
            self.expiry.append((now + w.ttl, ident))
            heappush(self.ready, (now + self.delay.randrange(w.send_delay + 1), ident))
            return 0
        return 1

    def settle(self, now, ident, status):
        """Remove exactly one outstanding send, preserving its first deadline."""
        item = self.queue.pop(ident)
        self.agent[item.agent] -= 1
        self.count[status] += 1
        self.samples["retries"].append(max(0, item.attempts - 1))
        if item.born < self.down:
            self.drain_end = max(now, self.drain_end)

    def retry(self, now, ident):
        """Schedule a capped random retry without extending lifetime."""
        item = self.queue[ident]
        ceiling = min(self.w.jitter_cap, 2 ** min(item.attempts - 1, 16))
        due = now + self.jitter.randint(1, ceiling)
        if due < item.expires:
            heappush(self.ready, (due, ident))

    def receive(self, now):
        """Deduplicate accepted IDs before rate limits and ACK loss."""
        w = self.w
        self.tokens = min(self.tokens + w.ingress, w.burst)
        incoming = 0
        while self.arrivals and self.arrivals[0][0] <= now:
            _, ident, reached = heappop(self.arrivals)
            if ident not in self.queue:
                continue
            item = self.queue[ident]
            if not reached:
                self.retry(now, ident)
                continue
            incoming += 1
            self.warm = True
            if not item.committed:
                if self.tokens == 0:
                    self.count["throttled"] += 1
                    self.retry(now, ident)
                    continue
                self.tokens -= 1
                self.count["deliveries"] += 1
                self.samples["latency_s"].append(now - item.born)
                self.inbox.append((item.born, item.expires))
                item.committed = True
            else:
                self.count["replays"] += 1
            if self.loss.randrange(100) < w.loss_pct:
                self.count["lost_acks"] += 1
                self.retry(now, ident)
            else:
                self.settle(now, ident, "acknowledged")

        self.samples["incoming_per_s"].append(incoming)

    def check_hook(self, now):
        """Run a local check, with no network attempt charged to this step."""
        lines = size = 0
        while self.inbox:
            born, expires = self.inbox[0]
            if expires <= now:
                self.inbox.popleft()
                continue
            extra = self.w.payload + 32 + int(lines > 0)
            if lines >= self.w.hook_lines or size + extra > self.w.hook_bytes:
                break
            self.inbox.popleft()
            self.samples["hook_delay_s"].append(now - born)
            lines += 1
            size += extra
        self.samples["hook_bytes"].append(size)
        self.count["shown"] += lines

    def tick(self, now, rate):
        """Expire first, then receive, offer, dispatch and check the local buffer."""
        w = self.w
        while self.expiry and self.expiry[0][0] <= now:
            _, ident = self.expiry.popleft()
            if ident in self.queue:
                state = "unconfirmed" if self.queue[ident].committed else "expired"
                self.settle(now, ident, state)
        self.receive(now)
        self.samples["overflow"].append(sum(self.offer(now) for _ in range(rate)))
        self.samples["depth"].append(len(self.queue))
        attempts = 0
        while self.ready and self.ready[0][0] <= now and attempts < w.drain:
            _, ident = heappop(self.ready)
            if ident not in self.queue:
                continue
            attempts += 1
            self.queue[ident].attempts += 1
            delay = w.warm if self.warm else w.cold
            if self.reconnect_first_s is not None and not self.warm:
                # Recovery already includes setup. Gate arrivals relative to
                # restoration once, without adding startup to each retry.
                delay = max(w.warm, self.down + self.reconnect_first_s - now)
            reached = now >= self.down and delay <= w.deadline
            due = now + (delay if reached else w.deadline)
            heappush(self.arrivals, (due, ident, reached))
        self.samples["attempts_per_s"].append(attempts)
        if now % w.hook_interval == 0:
            self.check_hook(now)
        return attempts

    def summary(self):
        """Check conservation across all mutually exclusive origin states."""
        c = self.count
        refused = sum(c[k] for k in ("refused_slots", "refused_agent", "refused_bytes"))
        totals = {k: c[k] for k in ("acknowledged", "expired", "unconfirmed")}
        totals.update(queued=len(self.queue), refused=refused)
        assert sum(totals.values()) == c["offered"]
        assert c["deliveries"] == c["acknowledged"] + c["unconfirmed"] + sum(
            item.committed for item in self.queue.values()
        )
        assert all(item.expires == item.born + self.w.ttl for item in self.queue.values())
        backlog = any(item.born < self.down for item in self.queue.values())
        return {
            "model": True, "states": totals, "offered": c["offered"],
            "counts": dict(c), "drain_s": None if backlog else self.drain_end - self.down,
            "local_checks": len(self.samples["hook_bytes"]),
            "distributions": {k: distribution(values) for k, values in self.samples.items()},
        }


def simulate(workload, *, reconnect_first_s=None):
    """Run two stress origins and an independent quiet peer with no shared queue."""
    w = workload
    w.check()
    if reconnect_first_s is not None and (
        type(reconnect_first_s) is not int or not 1 <= reconnect_first_s <= 3600
    ):
        raise ValueError("invalid recovery delay")
    peers = [_Peer(w, i, reconnect_first_s) for i in range(3)]
    total = []
    for now in range(w.stop or w.duration + w.ttl):
        rates = [w.rate, w.rate, int(now % w.quiet_interval == 0)] if now < w.duration else [0] * 3
        total.append(sum(peer.tick(now, rate) for peer, rate in zip(peers, rates)))
    inputs = asdict(w)
    if reconnect_first_s is not None:
        inputs["reconnect_first_s"] = reconnect_first_s
    return {
        "model": True, "profile": "stress 1–5 DMs/s per busy peer; one quiet peer",
        "inputs": inputs, "peers": [peer.summary() for peer in peers],
        "tor_attempts_per_s": distribution(total),
        "peak_hub_per_s": max(max(peer.samples["incoming_per_s"]) for peer in peers),
    }


def sweep(base):
    """Cross slots and lifetime, then isolate each additional control from baseline."""
    for slots in (128, 512, 1024):
        for ttl in (300, 900):
            yield "slots_ttl", replace(base, slots=slots, ttl=ttl)
    for name, choices in {
        "byte_cap": (32768, 131072), "agent_cap": (2, 8), "ingress": (1, 4),
        "burst": (1, 8), "deadline": (2, 20), "jitter_cap": (1, 60),
        "hook_lines": (1, 10), "hook_bytes": (1024, 16384), "correlated": (0, 1),
        "rate": (1, 5), "loss_pct": (0, 100), "send_delay": (5, 30),
        "warm": (2, 6), "cold": (1, 12), "drain": (1, 30)
    }.items():
        for value in choices:
            yield name, replace(base, **{name: value})


_PROFILES = {
    "tor_paired": ("first_acceptance", "subsequent_acceptance"),
    "tor_spoke": ("initial_ready", "empty_read", "reconnect_delivery"),
    "loopback_spoke": ("initial_ready", "established_read", "reconnect_delivery"),
}
_UNSUCCESSFUL = ("failed", "timeout", "refusal", "missing", "unclassified")
_COUNTS = ("planned", "attempts", "ok", *_UNSUCCESSFUL)


def _unique_object(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate field")
    return result


def _timings(stream):
    data = stream.read(4097)
    if len(data) > 4096:
        raise ValueError("oversized timing input")
    doc = json.loads(data.decode("utf-8"), object_pairs_hook=_unique_object)
    if not isinstance(doc, dict) or not isinstance(doc.get("profile"), str):
        raise ValueError("missing timing profile")
    names = _PROFILES.get(doc["profile"])
    if not names or set(doc) != {"profile", *names}:
        raise ValueError("invalid timing profile")
    for name in names:
        metric = doc[name]
        if not isinstance(metric, dict) or set(metric) != {*_COUNTS, "p95_ms"}:
            raise ValueError("invalid timing fields")
        if any(type(metric[k]) is not int or not 0 <= metric[k] <= 1_000_000 for k in _COUNTS):
            raise ValueError("invalid timing counts")
        if not (metric["planned"] == metric["attempts"] == metric["ok"] > 0
                and all(metric[k] == 0 for k in _UNSUCCESSFUL)):
            raise ValueError("incomplete measurements")
        value = metric["p95_ms"]
        if type(value) not in (float, int) or not 0.000001 <= value <= 3_600_000:
            raise ValueError("invalid timing")
    return doc


def calibrate(base, stream):
    """Compare a baseline with isolated and combined p95 delay proxies from bounded JSON."""
    doc = _timings(stream)
    names = _PROFILES[doc["profile"]]
    delays = {axis: math.ceil(doc[name]["p95_ms"] / 1000)
              for axis, name in zip(("cold", "warm", "reconnect"), names)}
    cases = [(axis, {axis: value}) for axis, value in delays.items()]
    for axis, changes in [("baseline", {}), *cases, ("combined", delays)]:
        shape = replace(base, cold=changes.get("cold", base.cold), warm=changes.get("warm", base.warm))
        result = simulate(shape, reconnect_first_s=changes.get("reconnect"))
        yield dict(axis=axis, simulation=True, timing_proxies=doc,
                   reconnect_observed="reconnect" in delays, **result)


def main():
    """Emit one compact model record per scenario as newline-delimited JSON."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["examples", "run", "sweep", "calibrate"],
                        help="calibrate reads one sanitized timing summary from stdin")
    parser.add_argument("--memberships", type=int, default=1)
    parser.add_argument("--skew", type=int, default=1)
    for field in fields(Workload):
        parser.add_argument("--" + field.name.replace("_", "-"), type=int, default=field.default)
    args = parser.parse_args()
    w = Workload(**{field.name: getattr(args, field.name) for field in fields(Workload)})
    if args.mode == "examples":
        print(json.dumps(examples(w.seed, args.memberships, args.skew), separators=(",", ":")))
        return
    if args.mode == "calibrate":
        try:
            for row in calibrate(w, sys.stdin.buffer):
                print(json.dumps(row, separators=(",", ":")))
        except (OSError, ValueError, RecursionError):
            parser.error("invalid or incomplete calibration input or workload")
        return
    for axis, shape in ([("baseline", w)] if args.mode == "run" else sweep(w)):
        print(json.dumps(dict(axis=axis, **simulate(shape)), separators=(",", ":")))


if __name__ == "__main__":
    main()
