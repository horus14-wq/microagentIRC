"""Compare a staged joined Tor spoke and HTTPS over a private SSH reverse forward."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import hashlib
import json
import math
import os
from pathlib import Path
import re
import select
import shlex
import signal
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import paired_proof

require = paired_proof._require
event = paired_proof._event


class BoundedChannel:
    """Exchange bounded private frames with explicit per-operation deadlines."""

    def __init__(self, process):
        self.process = process
        self.in_flight = False

    def call(self, operation, **fields):
        """Send one fixed operation and retain no untrusted endpoint diagnostics."""
        require(not self.in_flight, "overlapping operations")
        raw = json.dumps({"op":operation, **fields}, separators=(",", ":")).encode() + b"\n"
        require(len(raw) <= 8192, "oversized request")
        defaults = {"prepare":60, "check_offline":60, "tls_start":70, "hub_send":35}
        seconds = fields.get("timeout", defaults.get(operation, 20))
        require(type(seconds) is int and 1 <= seconds <= 240, "invalid deadline")
        deadline = time.monotonic() + seconds + 5
        self.in_flight = True
        offset = 0
        while offset < len(raw):
            ready = select.select([], [self.process.stdin], [], max(0, deadline - time.monotonic()))[1]
            require(bool(ready), "endpoint timed out")
            try:
                count = os.write(self.process.stdin.fileno(), raw[offset:])
            except BlockingIOError:
                continue
            require(count > 0, "endpoint failed")
            offset += count
        data = bytearray()
        while not data.endswith(b"\n"):
            ready = select.select([self.process.stdout], [], [], max(0, deadline - time.monotonic()))[0]
            require(bool(ready), "endpoint timed out")
            part = os.read(self.process.stdout.fileno(), 8193 - len(data))
            require(part and len(data) + len(part) <= 8192, "endpoint failed")
            data.extend(part)
        require(data.count(b"\n") == 1, "endpoint framing failed")
        value = json.loads(data)
        # A complete negative response also releases the request slot. The
        # teardown must still run, and only the local operation name is public.
        self.in_flight = False
        if (operation == "client_start" and isinstance(value, dict)
                and value.get("ok") is False and value.get("error") in
                ("client_initialize_failed", "client_name_failed")):
            raise paired_proof._Failure("endpoint operation failed for client_start: " + value["error"])
        require(isinstance(value, dict) and value.get("ok") is True,
                "endpoint operation failed for " + operation)
        return value


@contextmanager
def controller(command):
    """Own a controller child and fail if bounded teardown cannot be confirmed."""
    process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               stderr=subprocess.DEVNULL, bufsize=0, start_new_session=True)
    os.set_blocking(process.stdin.fileno(), False)
    channel = BoundedChannel(process)
    clean = False
    try:
        yield channel
    finally:
        if process.poll() is None and not channel.in_flight:
            try:
                channel.call("teardown")
                clean = True
            except (paired_proof._Failure, OSError, ValueError):
                pass
        try:
            process.stdin.close()
        except OSError:
            pass
        try:
            status = process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(process.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                status = process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                status = process.wait(timeout=3)
            clean = False
        process.stdout.close()
        if not clean or status != 0:
            if sys.exc_info()[0] is not None:
                event("endpoint cleanup unconfirmed")
            else:
                raise paired_proof._Failure("endpoint cleanup unconfirmed")


def sample_limit(samples, extended, online):
    """Allow larger cohorts only under explicitly selected online staging."""
    return (type(samples) is int and not (extended and not online)
            and 1 <= samples <= (1000 if extended else 30))


def command(directory, role, host=None, identity=None):
    """Build fixed staged endpoint arguments with strict SSH host verification."""
    require(directory.is_absolute() and ".." not in directory.parts, "unsafe staging path")
    require(role in ("hub", "spoke"), "invalid role")
    endpoint = ["python3", "-I", str(directory / "spoke_endpoint.py"),
                "--root", str(directory / "session"), "--net", str(directory / "mairc-net"),
                "--client", str(directory / "mairc"), "--daemon", str(directory / "maircd"),
                "--tor", str(directory / "app/usr/bin/tor"), "--role", role]
    if host is None:
        return endpoint
    require(re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9@_:.-]*", host) is not None, "invalid SSH host")
    return ["ssh", "-T", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
            "-o", "IdentitiesOnly=yes", "-o", "ForwardAgent=no", "-o", "ClearAllForwardings=yes",
            "-o", "ConnectTimeout=15", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3",
            "-i", str(identity), host, "exec " + shlex.join(endpoint)]


@contextmanager
def tunnel(host, identity, remote_port, local_port):
    """Forward only remote loopback to local loopback, with no inherited SSH config."""
    require(re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9@_:.-]*", host) is not None, "invalid SSH host")
    require(all(type(p) is int and 1024 <= p <= 65535 for p in (remote_port, local_port)), "invalid port")
    args = ["ssh", "-F", "/dev/null", "-N", "-T", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
            "-o", "IdentitiesOnly=yes", "-o", "ForwardAgent=no", "-o", "ExitOnForwardFailure=yes",
            "-o", "ConnectTimeout=15", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3",
            "-i", str(identity), "-R", f"127.0.0.1:{remote_port}:127.0.0.1:{local_port}", host]
    process = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        yield process
        require(process.poll() is None, "HTTPS forward ended")
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=3)
                raise paired_proof._Failure("HTTPS forward cleanup unconfirmed") from None


def summarize(samples, *, planned=None, attempted=None, finished=True):
    """Return nearest-rank descriptive percentiles and all-outcome counts."""
    require(all(isinstance(x, dict) and x.get("outcome") in ("ok", "error", "timeout", "missing", "unclassified")
                and type(x.get("elapsed_ms")) in (int, float) and 0 <= x["elapsed_ms"] <= 3600000
                for x in samples), "invalid timing")
    values = sorted(x["elapsed_ms"] for x in samples if x["outcome"] == "ok")
    percentile = lambda p: values[math.ceil(len(values) * p) - 1] if values else None
    if planned is None:
        planned = len(samples)
    if attempted is None:
        attempted = len(samples)
    require(type(planned) is int and type(attempted) is int and
            0 <= len(samples) <= attempted <= planned and type(finished) is bool,
            "invalid sample counts")
    return {"count":planned, "planned":planned, "attempted":attempted,
            "complete":finished and len(samples) == planned, "success":len(values),
            "errors":sum(x["outcome"] == "error" for x in samples),
            "timeouts":sum(x["outcome"] == "timeout" for x in samples),
            "missing":sum(x["outcome"] == "missing" for x in samples) + planned - len(samples),
            "unclassified":sum(x["outcome"] == "unclassified" for x in samples),
            "p50_ms":percentile(.50), "p95_ms":percentile(.95), "p99_ms":percentile(.99)}


def compare(tor, https, minimum=1000, *, matched=True):
    """Apply provisional warm deltas only when both cohorts have enough samples."""
    if not matched:
        return "unmatched_baseline"
    counters = ("count", "planned", "attempted", "success", "errors", "timeouts", "missing", "unclassified")
    if any(not isinstance(row, dict) or row.get("complete") is not True
           or any(type(row.get(key)) is not int or row[key] < 0 for key in counters)
           or row["count"] != row["planned"] or row["attempted"] != row["planned"]
           or row["count"] != sum(row[key] for key in ("success", "errors", "timeouts", "missing", "unclassified"))
           or row["unclassified"] for row in (tor, https)):
        return "incomplete_or_unclassified"
    if min(tor["count"], https["count"], tor["success"], https["success"]) < minimum:
        return "insufficient_samples"
    if any(type(row.get(key)) not in (int, float) or not 0 <= row[key] <= 3600000
           for row in (tor, https) for key in ("p50_ms", "p95_ms", "p99_ms")):
        return "incomplete_or_unclassified"
    if any(not row["p50_ms"] <= row["p95_ms"] <= row["p99_ms"] for row in (tor, https)):
        return "incomplete_or_unclassified"
    failed_tor = (tor["count"] - tor["success"]) / tor["count"]
    failed_https = (https["count"] - https["success"]) / https["count"]
    return "pass" if (tor["p95_ms"] <= https["p95_ms"] + 250
                      and tor["p99_ms"] <= https["p99_ms"] + 750
                      and failed_tor <= failed_https + .001) else "fail"


def _record_visibility(hub, spoke, visibility, visibility_samples, deadline):
    """Account for all requested visibility checks, including an interrupted send."""
    for number in range(visibility_samples):
        # The two endpoint calls include framing allowances of five seconds each.
        require(time.monotonic() + 35 <= deadline, "staging time limit reached")
        visibility["attempted"] += 1
        started = time.monotonic_ns()
        try:
            hub.call("visibility_send", number=number, timeout=10)
            result = spoke.call("visibility_hook", number=number, timeout=15)
            require(result.get("outcome") in ("ok", "error", "timeout"),
                    "invalid visibility response")
            outcome = result["outcome"]
        except (paired_proof._Failure, OSError, ValueError) as error:
            outcome = "timeout" if str(error) == "endpoint timed out" else "error"
            visibility["records"].append({"outcome":outcome, "elapsed_ms":round(
                (time.monotonic_ns() - started) / 1_000_000, 3)})
            raise
        visibility["records"].append({"outcome":outcome, "elapsed_ms":round(
            (time.monotonic_ns() - started) / 1_000_000, 3)})
        require(outcome == "ok", "visibility sample failed")
    visibility["finished"] = True


def _record_reconnect(hub, spoke, attempt, samples, budget, measured, aux_seen, recoveries):
    """Measure through first delivery and report each stage without endpoint details.

    Test the disconnected hook only on the first attempt. Its runtime and
    the deliberate disconnection stay outside the reconnect duration.
    """
    preparation = "disconnect"
    try:
        spoke.call("disconnect_tor")
        preparation = "disconnected_hook"
        if attempt == 0:
            disconnected = []
            disconnected_attempted = 0
            disconnected_finished = False
            try:
                for _ in range(samples):
                    budget()
                    disconnected_attempted += 1
                    disconnected.append(spoke.call("measure", kind="hook", mode="tor"))
                disconnected_finished = True
            finally:
                aux_seen.add(("tor_disconnected", "hook"))
                event("sample", transport="tor_disconnected", operation="hook", **summarize(
                    disconnected, planned=samples, attempted=disconnected_attempted,
                    finished=disconnected_finished))
    except BaseException as error:
        event("reconnect_diagnostic", attempt=attempt + 1, tor_start_ms=None,
              spoke_ready_ms=None, send_read_ms=None, failed_phase=preparation,
              outcome=("timeout" if isinstance(error, paired_proof._Failure)
                       and str(error) == "endpoint timed out" else "error"))
        raise
    started = time.monotonic()
    spans = {"tor_start_ms":None, "spoke_ready_ms":None, "send_read_ms":None}
    phase = "tor_start"
    phase_started = started
    diagnostic_outcome = "error"
    try:
        spoke.call("start", timeout=240)
        spans["tor_start_ms"] = round((time.monotonic() - phase_started) * 1000, 3)
        phase = "spoke_ready"
        phase_started = time.monotonic()
        spoke.call("spoke_ready", timeout=240)
        spans["spoke_ready_ms"] = round((time.monotonic() - phase_started) * 1000, 3)
        phase = "send_read"
        phase_started = time.monotonic()
        hub.call("hub_send", target="TorAgent")
        delivery, _ = measured(spoke, kind="read_delivery")
        spans["send_read_ms"] = round((time.monotonic() - phase_started) * 1000, 3)
        diagnostic_outcome = delivery["outcome"]
        recoveries.append({"outcome":delivery["outcome"],
                           "elapsed_ms":round((time.monotonic() - started) * 1000, 3)})
    except paired_proof._Failure as error:
        diagnostic_outcome = "timeout" if str(error) == "endpoint timed out" else "error"
        recoveries.append({"outcome":diagnostic_outcome,
                           "elapsed_ms":round((time.monotonic() - started) * 1000, 3)})
        raise
    finally:
        key = phase + "_ms"
        if spans[key] is None:
            spans[key] = round((time.monotonic() - phase_started) * 1000, 3)
        event("reconnect_diagnostic", attempt=attempt + 1, **spans,
              failed_phase=None if diagnostic_outcome == "ok" else phase,
              outcome=diagnostic_outcome)


def exercise(nodes, digests, online, samples, host, identity, remote_port, tunnel_factory=tunnel,
             *, max_seconds=600, pace_ms=0, reconnect_samples=1, visibility_samples=0):
    """Collect the comparison and separately account for optional visibility trials."""
    require(type(visibility_samples) is int and 0 <= visibility_samples <= 5
            and (online or visibility_samples == 0), "invalid visibility samples")
    visibility = {"records":[], "attempted":0, "finished":False}
    try:
        return _exercise(nodes, digests, online, samples, host, identity, remote_port, tunnel_factory,
                         max_seconds=max_seconds, pace_ms=pace_ms, reconnect_samples=reconnect_samples,
                         visibility_samples=visibility_samples, visibility=visibility)
    finally:
        if visibility_samples:
            event("hook_visibility", transport="tor", timing="controller_send_to_validated_hook",
                  poll_interval_ms=100, hook_deadline_ms=15000,
                  **summarize(visibility["records"], planned=visibility_samples,
                              attempted=visibility["attempted"], finished=visibility["finished"]))


def _exercise(nodes, digests, online, samples, host, identity, remote_port, tunnel_factory,
              *, max_seconds, pace_ms, reconnect_samples, visibility_samples, visibility):
    """Stage the exact joined key and collect bounded, matched, labeled samples."""
    deadline = time.monotonic() + max_seconds
    def budget():
        require(time.monotonic() < deadline, "staging time limit reached")

    prepared = paired_proof._both(nodes, "prepare")
    for data in prepared:
        require(all(data[k] == digest for k, digest in digests.items()), "staged executable mismatch")
    paired_proof._approve(nodes, [entry["facts"] for entry in prepared])
    if not online:
        return
    data = {}
    aux_seen = set()
    collection_complete = False
    try:
        budget()
        hub, spoke = nodes
        environment = [node.call("environment") for node in nodes]
        safe_os = lambda value: value if value in ("Linux", "Darwin", "Windows") else "other"
        safe_arch = lambda value: value if value in ("x86_64", "aarch64", "arm64", "AMD64") else "other"
        event("environment", hub_os=safe_os(environment[0]["os"]), hub_arch=safe_arch(environment[0]["arch"]),
              spoke_os=safe_os(environment[1]["os"]), spoke_arch=safe_arch(environment[1]["arch"]))
        paired_proof._start(nodes)
        budget()
        hub.call("guard")
        denial = spoke.call("probe_unapproved", timeout=240)
        require(denial.get("socks_reply") == 0xF4 and hub.call("guard_result").get("accepts") == 0,
                "Tor authorization control failed")
        event("missing_authorization_refused", socks_reply=0xF4, backend_connections=0)
        hub.call("app_start")
        req = spoke.call("enrollment_request")["request"]
        approval = hub.call("hub_grant", request=req)["approval"]
        spoke.call("install_grant", approval=approval)
        local = []
        local_attempted = 0
        local_finished = False
        spoke.call("baseline_start", timeout=30)
        try:
            for _ in range(samples):
                budget()
                local_attempted += 1
                local.append(spoke.call("measure", kind="hook", mode="local"))
            local_finished = True
        finally:
            aux_seen.add(("local", "hook"))
            event("sample", transport="local", operation="hook", **summarize(
                local, planned=samples, attempted=local_attempted, finished=local_finished))
            spoke.call("baseline_stop")
        cold_hooks = []
        cold_attempted = 0
        cold_finished = False
        try:
            for _ in range(samples):
                budget()
                cold_attempted += 1
                cold_hooks.append(spoke.call("measure", kind="hook", mode="tor"))
            cold_finished = True
        finally:
            aux_seen.add(("tor_service_not_started", "hook"))
            event("sample", transport="tor_service_not_started", operation="hook", **summarize(
                cold_hooks, planned=samples, attempted=cold_attempted, finished=cold_finished))
        start = time.monotonic()
        spoke.call("spoke_start", timeout=240)
        event("tor_initial_connection", elapsed_ms=round((time.monotonic() - start) * 1000, 3))
        hub.call("client_start", mode="hub")
        tls = hub.call("tls_start")
        require(type(tls["port"]) is int and isinstance(tls["ca"], str) and isinstance(tls["token"], str),
                "invalid HTTPS setup")
        spoke.call("https_configure", port=remote_port, ca=tls["ca"], token=tls["token"])
        next_number = 0

        def measured(node, **fields):
            budget()
            start = time.monotonic_ns()
            sample = node.call("measure", **fields)
            total = (time.monotonic_ns() - start) / 1_000_000
            summarize([sample])
            return sample, {"outcome":sample["outcome"], "elapsed_ms":max(0, round(total - sample["elapsed_ms"], 3))}

        with tunnel_factory(host, identity, remote_port, tls["port"]):
            spoke.call("https_probe", timeout=30)
            for mode, target in (("tor", "TorAgent"), ("https", "HttpsAgent")):
                budget()
                if mode == "https":
                    # A reconnect trial may have kept the reverse forward idle for
                    # several minutes. Confirm it still reaches the staged hub.
                    spoke.call("https_probe", timeout=15)
                spoke.call("client_start", mode=mode, timeout=90)
                cold, cold_overhead = measured(spoke, kind="send")
                event("first_send_after_setup", transport=mode, **{k:cold[k] for k in ("outcome", "elapsed_ms")})
                event("first_send_control_overhead", transport=mode, **cold_overhead)
                require(hub.call("measure", kind="read").get("outcome") == "ok", "hub drain failed")
                for operation in ("send", "read", "who", "read_buffered", "read_hub", "hook"):
                    records = []
                    attempted = 0
                    finished = False
                    overhead = []
                    barriers = []
                    classes = {key:0 for key in ("buffered", "hub_fetch", "mixed", "unclassified", "reference")}
                    if operation in ("read_buffered", "read_hub"):
                        event("read_workload", transport=mode, operation=operation,
                              schedule="send_then_read" if operation == "read_buffered" else "concurrent_send_read",
                              pacing_ms=pace_ms if operation == "read_buffered" else 0,
                              before_send="irc_who" if operation == "read_hub" else "none")
                    def primary(*, preparing=False, **fields):
                        started = time.monotonic_ns()
                        try:
                            return measured(spoke, **fields)
                        except (paired_proof._Failure, OSError, ValueError) as error:
                            outcome = {"endpoint timed out":"timeout", "staging time limit reached":"missing"}.get(str(error), "error")
                            sample = {"outcome":outcome, "elapsed_ms":round((time.monotonic_ns() - started) / 1_000_000, 3)}
                            if preparing:
                                barriers.append(sample)
                                sample = {"outcome":"missing", "elapsed_ms":0}
                            records.append(sample)
                            raise
                    try:
                        for _ in range(samples):
                            budget()
                            attempted += 1
                            if operation in ("read_buffered", "read_hub"):
                                next_number += 1
                                started = time.monotonic_ns()
                                if operation == "read_hub":
                                    # A display report wakes a refresh that holds the seat
                                    # across ACK and prefetch. Wait behind that work using
                                    # a normal call on the same seat, on both paths. Keep
                                    # this preparation out of the read and roster timings.
                                    barrier, _ = primary(preparing=True, kind="who")
                                    barriers.append(barrier)
                                    if barrier["outcome"] != "ok":
                                        records.append({"outcome":"missing", "elapsed_ms":0})
                                        raise paired_proof._Failure("read preparation failed")
                                    budget()
                                    started = time.monotonic_ns()
                                    # The endpoints are independent. Overlap the ordinary
                                    # send and read so background prefetch need not always
                                    # win the controller's cross-host round trip. A race
                                    # can miss or still be buffered; never relabel either.
                                    read_done = False
                                    with ThreadPoolExecutor(max_workers=1) as pool:
                                        sent = pool.submit(hub.call, "hub_send", target=target, number=next_number)
                                        try:
                                            record, cost = primary(kind="read_once", number=next_number)
                                            read_done = True
                                            sent.result()
                                        except (paired_proof._Failure, OSError, ValueError) as error:
                                            if read_done:
                                                outcome = "timeout" if str(error) == "endpoint timed out" else "error"
                                                records.append({"outcome":outcome, "elapsed_ms":round((time.monotonic_ns() - started) / 1_000_000, 3)})
                                            raise
                                else:
                                    try:
                                        hub.call("hub_send", target=target, number=next_number)
                                    except (paired_proof._Failure, OSError, ValueError) as error:
                                        outcome = "timeout" if str(error) == "endpoint timed out" else "error"
                                        records.append({"outcome":outcome, "elapsed_ms":round((time.monotonic_ns() - started) / 1_000_000, 3)})
                                        raise
                                    if pace_ms:
                                        require(time.monotonic() + pace_ms / 1000 < deadline, "staging time limit reached")
                                        select.select([], [], [], pace_ms / 1000)
                                    record, cost = primary(kind="read_once", number=next_number)
                                classification = record.get("classification")
                                require(classification in classes, "invalid read diagnostic")
                                classes[classification] += 1
                                wanted = "buffered" if operation == "read_buffered" else "hub_fetch"
                                if mode == "tor" and record["outcome"] == "ok" and classification != wanted:
                                    record = {**record, "outcome":"unclassified"}
                                if record["outcome"] == "missing":
                                    records.append({k:record[k] for k in ("outcome", "elapsed_ms")})
                                    overhead.append(cost)
                                    drained, _ = measured(spoke, kind="read_delivery", number=next_number)
                                    require(drained["outcome"] == "ok", "unconfirmed read cleanup")
                                    continue
                            else:
                                fields = {"kind":operation}
                                if operation == "hook":
                                    fields["mode"] = mode
                                record, cost = primary(**fields)
                            records.append({k:record[k] for k in ("outcome", "elapsed_ms")})
                            overhead.append(cost)
                            if operation == "send":
                                require(hub.call("measure", kind="read").get("outcome") == "ok", "hub drain failed")
                        finished = True
                    finally:
                        summary = summarize(records, planned=samples, attempted=attempted, finished=finished)
                        data[mode, operation] = summary
                        event("sample", transport=mode, operation=operation, **summary)
                        event("controller_overhead", transport=mode, operation=operation, **summarize(
                            overhead, planned=samples, attempted=attempted, finished=finished))
                        if operation == "read_hub":
                            event("read_preparation", transport=mode, operation="who", **summarize(
                                barriers, planned=samples, attempted=attempted, finished=finished))
                        if operation in ("read_buffered", "read_hub"):
                            event("read_classification", transport=mode, operation=operation, **classes,
                                  planned=samples, attempted=attempted,
                                  missing=samples - sum(classes.values()), complete=finished)
                if mode == "tor":
                    _record_visibility(hub, spoke, visibility, visibility_samples, deadline)
                    recoveries = []
                    recovery_attempted = 0
                    recovery_finished = False
                    try:
                        for attempt in range(reconnect_samples):
                            budget()
                            recovery_attempted += 1
                            _record_reconnect(hub, spoke, attempt, samples, budget, measured,
                                              aux_seen, recoveries)
                        recovery_finished = True
                    finally:
                        aux_seen.add(("tor", "reconnect_to_first_delivery"))
                        event("sample", transport="tor", operation="reconnect_to_first_delivery", **summarize(
                            recoveries, planned=reconnect_samples, attempted=recovery_attempted,
                            finished=recovery_finished))
                spoke.call("client_stop")
        for operation in ("send", "read", "who", "read_buffered", "read_hub", "hook"):
            event("provisional_comparison", operation=operation,
                  outcome=compare(data["tor", operation], data["https", operation],
                                  matched=operation not in ("read_buffered", "read_hub", "hook")))
        collection_complete = True
    finally:
        for mode, operation, planned in (("local", "hook", samples),
                                         ("tor_service_not_started", "hook", samples),
                                         ("tor_disconnected", "hook", samples),
                                         ("tor", "reconnect_to_first_delivery", reconnect_samples)):
            if (mode, operation) not in aux_seen:
                event("sample", transport=mode, operation=operation, **summarize(
                    [], planned=planned, attempted=0, finished=False))
        for mode in ("tor", "https"):
            for operation in ("send", "read", "who", "read_buffered", "read_hub", "hook"):
                if (mode, operation) not in data:
                    event("sample", transport=mode, operation=operation, **summarize(
                        [], planned=samples, attempted=0, finished=False))
        event("measurement_collection", complete=collection_complete, planned_per_operation=samples,
              planned_reconnects=reconnect_samples)


def main():
    """Verify offline by default; explicit online mode uses only staged profiles."""
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--local-dir", type=Path, required=True)
    parser.add_argument("--remote-dir", type=Path, required=True)
    parser.add_argument("--ssh-host", required=True)
    parser.add_argument("--identity", type=Path, required=True)
    parser.add_argument("--https-port", type=int, required=True)
    parser.add_argument("--samples", type=int, default=5)
    parser.add_argument("--online", action="store_true")
    parser.add_argument("--extended-staging", action="store_true",
                        help="explicitly authorize an online staged cohort above 30 samples")
    parser.add_argument("--max-seconds", type=int, default=600)
    parser.add_argument("--buffer-pace-ms", type=int, default=0)
    parser.add_argument("--reconnect-samples", type=int, default=1)
    parser.add_argument("--visibility-samples", type=int, default=0,
                        help="optional online Tor hook visibility trials (0–5)")
    args = parser.parse_args()
    parser.error("samples require --online --extended-staging above 30, with maximum 1000") if not sample_limit(args.samples, args.extended_staging, args.online) else None
    parser.error("max-seconds must be 30–7200") if not 30 <= args.max_seconds <= 7200 else None
    parser.error("buffer-pace-ms must be 0–5000") if not 0 <= args.buffer_pace_ms <= 5000 else None
    parser.error("reconnect-samples must be 1–3") if not 1 <= args.reconnect_samples <= 3 else None
    parser.error("visibility-samples require --online and must be 0–5") if not (0 <= args.visibility_samples <= 5 and (args.online or args.visibility_samples == 0)) else None
    parser.error("HTTPS port must be 1024–65535") if not 1024 <= args.https_port <= 65535 else None
    signal.signal(signal.SIGTERM, paired_proof._interrupted)
    try:
        digests = {}
        for key, name in (("net_sha256", "mairc-net"), ("tor_sha256", "app/usr/bin/tor"),
                          ("client_sha256", "mairc"), ("daemon_sha256", "maircd")):
            with (args.local_dir / name).open("rb") as file:
                digests[key] = hashlib.file_digest(file, "sha256").hexdigest()
        with ExitStack() as stack:
            hub = stack.enter_context(controller(command(args.local_dir, "hub")))
            spoke = stack.enter_context(controller(command(args.remote_dir, "spoke", args.ssh_host, args.identity)))
            exercise([hub, spoke], digests, args.online, args.samples, args.ssh_host, args.identity,
                     args.https_port, max_seconds=args.max_seconds, pace_ms=args.buffer_pace_ms,
                     reconnect_samples=args.reconnect_samples, visibility_samples=args.visibility_samples)
        event("both endpoints cleaned up")
    except paired_proof._Failure as error:
        event(str(error))
        return 1
    except (OSError, ValueError, KeyError, TypeError, RecursionError, KeyboardInterrupt, subprocess.SubprocessError):
        event("interrupted or invalid endpoint response")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
