"""Drive staged directory subprocesses on a generated IPv4 loopback roster."""

import asyncio
import json
import signal
import time
from contextlib import asynccontextmanager
from pathlib import Path
from subprocess import PIPE

import test_directory_v2 as v2

TIMEOUT = 15
LIFETIME = 1800
GROUP = "0123456789abcdef" * 2


class Node:
    """Serialize operator commands on a disposable child and check framing."""

    def __init__(self, child, *, legacy, control):
        """Bind the subprocess and its operator protocol version."""
        self.child = child
        self.legacy = legacy
        self.limit = 16384 if control else 8192
        self.command_id = 0
        self.pending = False

    async def exchange(self, body):
        """Return one bounded receipt from the idle command pipe."""
        if self.pending:
            raise AssertionError("directory pipe already has a pending command")
        self.pending = True
        self.child.stdin.write(body if isinstance(body, bytes) else v2._compact(body) + b"\n")
        await asyncio.wait_for(self.child.stdin.drain(), TIMEOUT)
        raw = await asyncio.wait_for(self.child.stdout.readline(), TIMEOUT)
        if not raw.endswith(b"\n") or len(raw) > self.limit:
            raise AssertionError("missing or oversized directory receipt")
        receipt = json.loads(raw)
        if not isinstance(receipt, dict) or not isinstance(receipt.get("status"), str):
            raise TypeError("malformed directory receipt")
        self.pending = False
        return receipt

    async def request(self, body):
        """Exchange one command, enforcing the v2 correlation ID."""
        body = dict(body)
        if self.legacy:
            body.pop("id", None)
        else:
            self.command_id += 1
            body["id"] = self.command_id
        receipt = await self.exchange(body)
        if not self.legacy and (type(receipt.get("id")) is not int or receipt["id"] != self.command_id):
            raise AssertionError("unexpected directory receipt ID")
        return receipt


@asynccontextmanager
async def start_node(binary, root, member, config, mode, sampler, prepared=None):
    """Start one directory child with disposable environment paths and reap it."""
    legacy = mode == "v1"
    process = await asyncio.create_subprocess_exec(
        binary, "directory" if legacy else "directory-v2", root / member["hub_id"],
        stdin=PIPE, stdout=PIPE, stderr=PIPE, cwd=root, env=v2._environment(root),
    )
    sampler.pids.add(process.pid)
    try:
        node = Node(process, legacy=legacy, control=mode == "v2-full-control")
        expected = {"status": "ready"}
        if prepared is None:
            frame, scope = config, None if legacy else v2.scope_for(config)
        else:
            frame, scope = prepared
        if not legacy:
            expected["scope"] = scope
        if await node.exchange(frame) != expected:
            raise AssertionError("unexpected directory readiness receipt")
        yield node
        sampler.sample_child(process.pid)
        if not node.pending:
            process.stdin.close()
            out, err = await asyncio.wait_for(process.communicate(), TIMEOUT)
            if process.returncode or out or err:
                raise AssertionError("unclean directory shutdown")
    finally:
        if process.returncode is None:
            process.kill()
            await process.wait()
        sampler.pids.discard(process.pid)


def check_loopback_roster(members, count):
    """Reject unexpected profile identifiers or any non-loopback listener."""
    addresses = set()
    for index, member in enumerate(members, 1):
        address, port = member["address"].rsplit(":", 1)
        if (address != "127.0.0.1" or not 0 < int(port) <= 65535
                or member["hub_id"] != f"{index:032x}" or member["address"] in addresses):
            raise AssertionError("invalid disposable loopback roster")
        addresses.add(member["address"])
    if len(addresses) != count:
        raise AssertionError("unexpected disposable roster size")


@asynccontextmanager
async def paused(nodes):
    """On Linux, suspend owned children until the observation finishes."""
    stopped = []
    try:
        for node in nodes:
            node.child.send_signal(signal.SIGSTOP)
            stopped.append(node.child)
        async with asyncio.timeout(2):
            for child in stopped:
                stat = Path(f"/proc/{child.pid}/stat")
                while stat.read_text().rsplit(")", 1)[1].split()[0] != "T":
                    await asyncio.sleep(.005)
        yield
    finally:
        for child in stopped:
            try:
                child.send_signal(signal.SIGCONT)
            except ProcessLookupError:
                pass


def clock_ms():
    """Return the wall clock in the protocol's units."""
    return time.time_ns() // 1_000_000


def publish_body(sequence, lifetime=LIFETIME):
    """Use a unique synthetic endpoint to distinguish refreshes in either protocol."""
    return {"op": "publish", "onion": f"{'a' * 56}.onion:{9400 + sequence}", "lifetime_secs": lifetime}


def is_digest(value):
    """Check the format of a v2 digest without interpreting it as proof."""
    return isinstance(value, str) and len(value) == 64 and all(c in "0123456789abcdef" for c in value)


def check_targets(receipt, expected, *, list_field=None):
    """Require ordered placement and validate any claimed replica IDs and counts."""
    if receipt.get("targets") != expected:
        raise AssertionError("unexpected target set")
    allowed = set(expected)
    for field, count in (("copy_hubs", "copies"), ("acked_hubs", "acked")):
        if field in receipt or count in receipt or field == list_field:
            hubs = receipt.get(field)
            if not isinstance(hubs, list) or any(not isinstance(hub, str) or hub not in allowed for hub in hubs):
                raise AssertionError("invalid replica receipt")
            distinct = set(hubs)
            if hubs != [hub for hub in expected if hub in distinct]:
                raise AssertionError("invalid replica order or duplicate replica")
            if type(receipt.get(count)) is not int or receipt[count] != len(hubs):
                raise AssertionError("replica count mismatch")


def check_coverage(receipt, targets):
    """Cross-check response counts and the claimed coverage."""
    responses = receipt.get("responses")
    if type(responses) is not int or not 0 <= responses <= len(targets):
        raise AssertionError("invalid response count")
    if receipt.get("coverage") != ("complete" if responses == len(targets) else "partial"):
        raise AssertionError("invalid response coverage")
    if receipt.get("copies", 0) > responses:
        raise AssertionError("more copies than responses")


def lookup_outcome(receipt, publication, member, legacy):
    """Verify contact provenance, freshness window and exact expected publication."""
    status = receipt["status"]
    if status not in {"found", "cached_only"}:
        if "contact" in receipt:
            raise AssertionError("contact leaked in unsuccessful lookup")
        if status not in {"missing", "insufficient", "conflict", "busy", "refused"}:
            raise AssertionError("unknown lookup outcome")
        return status
    contact = receipt.get("contact")
    if not isinstance(contact, dict):
        raise TypeError("missing lookup contact")
    issued, expiry = contact.get("issued_ms"), contact.get("expires_ms")
    if (contact.get("hub_id") != member["hub_id"] or contact.get("peer_id") != member["peer_id"]
            or type(issued) is not int or type(expiry) is not int or not issued <= clock_ms() < expiry):
        raise AssertionError("invalid, unpinned or expired lookup contact")
    if not legacy and contact.get("scope") != publication["scope"]:
        raise AssertionError("lookup returned a different directory scope")
    if not legacy and (
        type(receipt.get("revision")) is not int or receipt["revision"] <= 0
        or contact.get("revision") != receipt["revision"] or not is_digest(receipt.get("digest"))
    ):
        raise AssertionError("invalid v2 lookup revision or digest")
    if (publication["not_before_ms"] <= issued <= publication["not_after_ms"]
            and expiry - issued == publication["lifetime_secs"] * 1000
            and contact.get("onion") == publication["onion"]
            and (legacy or (contact.get("revision") == receipt.get("revision") == publication["revision"]
                            and receipt.get("digest") == publication["digest"]))):
        return "fresh" if status == "found" else "current_cached"
    older = issued < publication["not_before_ms"] if legacy else receipt["revision"] < publication["revision"]
    mismatch = "stale" if older else "wrong_publication"
    return mismatch if status == "found" else mismatch + "_cached"
