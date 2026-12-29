#!/usr/bin/env python3
"""Measure hook launches, warm HTTP round trips and idle RSS in a private loopback daemon."""

import argparse
import http.client
import json
import os
import platform
import shutil
import sqlite3
import subprocess
import tempfile
import time
from contextlib import ExitStack, closing
from pathlib import Path

from parity import Bins, Run, binary_digest, check_binary, child_env, expect


def percentiles(samples):
    """Use the same integer ranks as the original performance test, in milliseconds."""
    samples.sort()
    return {f"p{p}_ms": round(samples[len(samples) * p // 100] / 1e6, 4) for p in (50, 99)}


def rss_kib(pid):
    """Return process RSS on Linux or null when the kernel does not expose it."""
    proc = Path(f"/proc/{pid}/status")
    if proc.exists():
        for line in proc.read_text().splitlines():
            if line.startswith("VmRSS:"):
                return int(line.split()[1])
    return None


def measure(binary):
    """Collect timings and check each response, discarding all credentials afterwards."""
    with ExitStack() as stack:
        out = stack.enter_context(tempfile.TemporaryDirectory(prefix="mairc-measure-"))
        world = Run(Bins(*(binary,) * 4), "bench", out)
        stack.callback(shutil.rmtree, world.dir)
        stack.callback(world.stop_daemon)
        world.start_daemon()
        env = child_env(world.home, world.work, {"MAIRC_SEAT": "reader"})
        report = {
            "version": world.proc("cli", ["version"])["stdout"].strip(),
            "binary_bytes": Path(binary).stat().st_size,
            "sha256": binary_digest(binary),
            "system": [platform.system(), platform.machine()],
            "load_start": os.getloadavg() if hasattr(os, "getloadavg") else None,
        }
        shim = world.stdio("reader")
        stack.callback(shim.close)
        shim.initialize()
        shim.join({"name": "reader"})
        tools = shim.request("tools/list")["result"]
        report["catalogue_bytes"] = len(json.dumps(tools, separators=(",", ":"), ensure_ascii=False).encode())
        timings = {"hook": [], "version": []}
        for i in range(500):
            for label in (("hook", "version") if i % 2 == 0 else ("version", "hook")):
                command = [binary, "hook", "--client", "plain"] if label == "hook" else [binary, "version"]
                start = time.perf_counter_ns()
                result = subprocess.run(command, env=env, cwd=world.work, input=b"", capture_output=True,
                                        timeout=10, check=True)
                timings[label].append(time.perf_counter_ns() - start)
                expected = b"" if label == "hook" else (report["version"] + "\n").encode()
                expect(result.stdout == expected and not result.stderr, f"unexpected output of {label}")
        for label, samples in timings.items():
            report[f"{label}_process"] = {**percentiles(samples), "runs": len(samples)}

        conn = stack.enter_context(closing(http.client.HTTPConnection("127.0.0.1", world.port, timeout=10)))
        headers = {"Authorization": f"Bearer {world.token()}", "Content-Type": "application/json"}
        hook = json.dumps({"name": "reader"})
        samples = []
        for _ in range(2000):
            start = time.perf_counter_ns()
            conn.request("POST", "/v1/hook", hook, headers)
            response = conn.getresponse()
            body = response.read()
            samples.append(time.perf_counter_ns() - start)
            expect(response.status == 204 and not body, "warm hook produced output")
        report["hook_http"] = {**percentiles(samples), "runs": len(samples)}

        status, sid, _ = world.mcp_initialize(seat="perf")
        expect(status == 200 and sid, "no session")
        expect(world.http_tool(sid, "irc_name", {"name": "perf"}) == ("you are perf", False), "name refused")
        headers["Mcp-Session-Id"] = sid
        samples = []
        for i in range(2000):
            args = {"text": f"a typical line of chat, about fifty characters long {i}"}
            req = json.dumps({"jsonrpc": "2.0", "id": i + 3, "method": "tools/call",
                              "params": {"name": "irc_send", "arguments": args}}, separators=(",", ":"))
            start = time.perf_counter_ns()
            conn.request("POST", "/mcp", req, headers)
            response = conn.getresponse()
            body = response.read()
            samples.append(time.perf_counter_ns() - start)
            expect(response.status == 200 and b'"text":"sent"' in body, f"send {i} refused")
        report["send_http"] = {**percentiles(samples), "runs": len(samples)}
        conn.close()
        report["rss_kib_immediate"] = rss_kib(world.daemon.pid)
        try:
            world.daemon.wait(timeout=60)
        except subprocess.TimeoutExpired:
            report["rss_kib_idle_60s"] = rss_kib(world.daemon.pid)
        else:
            raise RuntimeError("daemon exited during the idle minute")
        uri = (world.home / "mairc.db").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(uri, uri=True)) as db:
            report["retained"] = db.execute("SELECT count(*) FROM message WHERE kind='room'").fetchone()[0]
        expect(report["retained"] == 1000, "wrong message retention after 60 seconds")
        report["load_end"] = os.getloadavg() if hasattr(os, "getloadavg") else None
        return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, help="absolute path to an optimized mairc build")
    args = parser.parse_args()
    print(json.dumps(measure(check_binary(args.binary, "--binary")), indent=2))
