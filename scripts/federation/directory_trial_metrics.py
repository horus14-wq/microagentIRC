"""Measure trial outcomes and Linux process/loopback resource use."""

import asyncio
import collections
import math
import os
from pathlib import Path


def percentiles(values):
    """Return nearest-rank percentiles, with nulls for an empty sample."""
    ordered = sorted(values)
    return {
        str(p): ordered[math.ceil(p * len(ordered) / 100) - 1] if ordered else None
        for p in (50, 95, 99)
    }


def summarize(samples, elapsed):
    """Count successes and failures and measure successful latency in milliseconds."""
    successes = [seconds * 1000 for ok, seconds in samples if ok]
    return {
        "attempts": len(samples),
        "successes": len(successes),
        "failures": len(samples) - len(successes),
        "success_per_second": len(successes) / elapsed if elapsed else None,
        "latency_ms": percentiles(successes),
        "elapsed_seconds": elapsed,
    }


def lookup_summary(samples, elapsed):
    """Separate current answers, stale results, cached answers and misses."""
    outcomes = collections.Counter(kind for kind, _ in samples)
    hits = len(samples)
    return {
        **summarize([(kind == "fresh", latency) for kind, latency in samples], elapsed),
        "outcomes": dict(outcomes),
        "stale_result_fraction": (outcomes["stale"] + outcomes["stale_cached"]) / hits if hits else None,
    }


def established_connections(lines, endpoints):
    """Count unique IPv4 TCP pairs touching the trial ports in ESTABLISHED state."""
    pairs = set()
    for line in lines:
        _, local, remote, state, *_ = line.split()
        if state == "01" and (local in endpoints or remote in endpoints):
            pairs.add(tuple(sorted((local, remote))))
    return len(pairs)


class ResourceSampler:
    """Sample only owned processes and TCP pairs, with optional namespace bytes."""

    interval = 0.1

    def __init__(self, addresses, isolated_bytes=False):
        """Use only trial listeners for connection attribution and check byte prerequisites."""
        self.pids = set()
        self.cpu = {}
        self.samples = 0
        self.peak_rss = 0
        self.peak_connections = None
        self.proc = Path("/proc/self/stat").exists()
        self.tcp = Path("/proc/net/tcp")
        self.endpoints = {
            f"0100007F:{int(address.rsplit(':', 1)[1]):04X}" for address in addresses
        }
        if isolated_bytes:
            self.read_bytes()
        self.isolated_bytes = isolated_bytes

    @staticmethod
    def read_bytes():
        """Read the loopback RX byte counter only when it is the sole interface."""
        lines = Path("/proc/net/dev").read_text().splitlines()[2:]
        devices = {device.strip(): fields.split() for device, fields in (line.split(":") for line in lines)}
        if set(devices) != {"lo"}:
            raise ValueError("byte counters require a dedicated network namespace with only lo")
        return int(devices["lo"][0])

    def bytes(self):
        """Return cumulative loopback RX bytes when explicitly enabled."""
        return self.read_bytes() if self.isolated_bytes else None

    def sample(self):
        """Sample process CPU and RSS alongside established TCP pairs."""
        if self.proc:
            rss = sum(self.sample_child(pid) for pid in self.pids)
            self.peak_rss = max(self.peak_rss, rss)
        try:
            with self.tcp.open() as table:
                next(table)
                connections = established_connections(table, self.endpoints)
        except (FileNotFoundError, PermissionError):
            pass
        else:
            self.peak_connections = max(self.peak_connections or 0, connections)
        self.samples += 1

    def anonymous_bytes(self):
        """Measure resident anonymous memory of owned children at one point on Linux."""
        if not self.proc or not self.pids:
            return None
        try:
            total = 0
            for pid in self.pids:
                status = Path(f"/proc/{pid}/status").read_text().splitlines()
                line = next(row for row in status if row.startswith("RssAnon:"))
                total += int(line.split()[1]) * 1024
            return total
        except (OSError, StopIteration, ValueError):
            return None

    def sample_child(self, pid):
        """Record an owned child's accumulated CPU time and return its RSS."""
        if not self.proc:
            return 0
        try:
            stat = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
        except FileNotFoundError:
            return 0
        self.cpu[pid] = (int(stat[11]) + int(stat[12])) / os.sysconf("SC_CLK_TCK")
        return int(stat[21]) * os.sysconf("SC_PAGE_SIZE")

    async def run(self):
        """Sample until cancelled; the interval does not synchronize the trial."""
        while True:
            self.sample()
            await asyncio.sleep(self.interval)

    def report(self, start_bytes):
        """Report measured totals and represent unavailable data by null."""
        end_bytes = self.bytes()
        return {
            "sample_interval_ms": round(self.interval * 1000),
            "samples": self.samples,
            "peak_sampled_sum_rss_bytes": self.peak_rss if self.proc else None,
            "peak_sampled_established_tcp_connections": self.peak_connections,
            "sampled_directory_cpu_seconds": sum(self.cpu.values()) if self.proc else None,
            "network_rx_bytes": None if end_bytes is None else end_bytes - start_bytes,
        }
