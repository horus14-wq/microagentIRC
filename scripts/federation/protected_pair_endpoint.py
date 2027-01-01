"""Own one disposable Linux endpoint for the protected paired-hub trial."""

import hashlib
import ipaddress
import json
import os
import re
import secrets
import select
import selectors
import shlex
import socket
import sqlite3
import stat
import subprocess
import sys
import threading
from contextlib import closing
from functools import partial
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import application_endpoint
import proof_endpoint
import tor_stage

_require = tor_stage._require
_deadline = tor_stage._deadline
_remaining = tor_stage._remaining
_NAMES = {"A": "TrialAlice", "B": "TrialBob"}
_LEGACY = {"A": "TrialLegacyA", "B": "TrialLegacyB"}
_BINARIES = {
    "net_sha256": "mairc-net",
    "tor_sha256": "app/usr/bin/tor",
    "client_sha256": "mairc",
    "daemon_sha256": "maircd",
}
_STAGES = ("baseline-a", "baseline-b", "upgrade", "upgrade-check", "retry", "refusal")
_MARKERS = {stage: f"mairc-stage5-synthetic-{stage}-body " + '🟩"' * 120 for stage in _STAGES}
_MARKER_PREFIXES = tuple(body.split()[0] for body in _MARKERS.values())
_LEGACY_BODY = "mairc-stage5-synthetic-dm1"
_MODERN = {
    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
    "io.modelcontextprotocol/clientCapabilities": {},
}
_PRIVATE_NETS = tuple(map(ipaddress.ip_network, ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")))
_SHARED_NET = ipaddress.ip_network("100.64.0.0/10")
_HEX_ID = re.compile(r"[0-9a-f]{32}")
_HEX_DIGEST = re.compile(r"[0-9a-f]{64}")
_BAD_STATE = "application_state_invalid"
_BAD_PROTOCOL = "application_protocol_failed"
_BAD_DELIVERY = "application_delivery_failed"


def _tailscale_path(address):
    # Shared address space alone says nothing about which network owns it.
    if address not in _SHARED_NET:
        return False

    def ip(*args):
        result = subprocess.run(
            ["/usr/sbin/ip", "-j", "-4", *args], check=True, timeout=3,
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        )
        return json.loads(result.stdout)

    try:
        [interface] = ip("address", "show", "dev", "tailscale0")
        if interface["ifname"] != "tailscale0" or "UP" not in interface["flags"]:
            return False
        local = {entry["local"] for entry in interface["addr_info"] if entry["family"] == "inet"}
        [route] = ip("route", "get", str(address))
        if route["dst"] != str(address):
            return False
        if route.get("type") == "local":
            return str(address) in local
        return route["dev"] == "tailscale0" and route["prefsrc"] in local
    except (OSError, subprocess.SubprocessError, ValueError, TypeError, KeyError):
        return False


def private_address(value):
    """Require RFC 1918 or a verified Tailscale route, and a numeric port."""
    host, sep, port = value.partition(":") if isinstance(value, str) else ("", "", "")
    try:
        address = ipaddress.IPv4Address(host)
    except ValueError:
        raise tor_stage._StageError("invalid private path address") from None
    _require(
        sep and re.fullmatch(r"[1-9][0-9]{0,4}", port) and int(port) <= 65535
        and (any(address in net for net in _PRIVATE_NETS) or _tailscale_path(address)),
        "invalid private path address",
    )
    return value


def _stage_digests(directory):
    _require(directory.is_absolute() and directory.resolve() == directory, "unsafe_path")
    tor_stage._private(directory, stat.S_ISDIR, 0o700)
    digests = {}
    for key, filename in _BINARIES.items():
        binary = directory / filename
        _require(
            binary.resolve() == binary and binary.is_file() and os.access(binary, os.X_OK),
            "application_binary_unavailable",
        )
        digests[key] = proof_endpoint._digest(binary)
    return digests


def _id(value):
    _require(isinstance(value, str) and _HEX_ID.fullmatch(value), _BAD_PROTOCOL)
    return value


def _digest(value):
    _require(isinstance(value, str) and _HEX_DIGEST.fullmatch(value), _BAD_PROTOCOL)
    return value


def _card(document, name, conversation):
    _require(isinstance(document, dict) and set(document) == {"card", "fingerprint"}, _BAD_PROTOCOL)
    binding = document["card"]["binding"]
    _require(
        binding["name"] == name and _id(binding["hub"]) == conversation, _BAD_PROTOCOL
    )
    _digest(document["fingerprint"])
    return _id(binding["agent"])


def _payload(value):
    return json.dumps(value, separators=(",", ":")).encode() + b"\n"


def _poll(read, ready, deadline):
    while True:
        value = read()
        if ready(value):
            return value
        select.select([], [], [], min(0.2, _remaining(deadline)))


def _opaque(blob):
    _require(isinstance(blob, bytes) and bool(blob), _BAD_DELIVERY)
    _require(all(prefix.encode() not in blob for prefix in _MARKER_PREFIXES), _BAD_DELIVERY)
    return hashlib.sha256(blob).hexdigest()


def _direct_traffic(local, peer):
    # Ask the kernel only about this trial's explicit IPv4 pair. Do not
    # retain the socket table, unrelated peers or any payload bytes.
    stats = subprocess.run(
        ["/usr/bin/ss", "-Htni", "state", "established", f"( src {local} and dst {peer} )"],
        check=True, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        text=True, timeout=3,
    ).stdout
    fields = re.findall(r"\b(bytes_acked|bytes_received):([0-9]+)\b", stats)
    if len(fields) != 2 or len(dict(fields)) != 2:
        return None
    counters = {name: int(value) for name, value in fields}
    return counters if all(counters.values()) else None


def _scan(home):
    needles = [prefix.encode() for prefix in _MARKER_PREFIXES]
    overlap = max(map(len, needles)) - 1
    for name in ("mairc.db", "mairc.db-wal", "mairc.db-shm", "daemon.log"):
        path = home / name
        try:
            file = path.open("rb")
        except FileNotFoundError:
            _require(name != "mairc.db", _BAD_DELIVERY)
            continue
        with file:
            tail = b""
            while chunk := file.read(64 * 1024):
                window = tail + chunk
                _require(all(needle not in window for needle in needles), _BAD_DELIVERY)
                tail = window[-overlap:]


def _withhold(line):
    event = json.loads(line)
    return event.get("op") == "result" and event.get("result") == "reply"


def _fault_proxy(net, marker, args):
    # Suppress reply frames after a real exchange. Forward all other IPC
    # unchanged, including route snapshots, open results and transport failures.
    with subprocess.Popen([net, *args], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        def send_commands():
            try:
                with child.stdin:
                    while line := sys.stdin.buffer.readline(24577):
                        if len(line) > 24576 or not line.endswith(b"\n"):
                            return
                        child.stdin.write(line)
                        child.stdin.flush()
            except (BrokenPipeError, OSError):
                pass

        forward = threading.Thread(target=send_commands, daemon=True)
        forward.start()
        try:
            while line := child.stdout.readline(24577):
                _require(len(line) <= 24576 and line.endswith(b"\n"), _BAD_PROTOCOL)
                if _withhold(line):
                    Path(marker).touch(mode=0o600)
                    continue
                sys.stdout.buffer.write(line)
                sys.stdout.buffer.flush()
        finally:
            tor_stage._terminate(child)
        return child.wait()


class _ProtectedEndpoint(application_endpoint._Application):
    """Manage a local HTTP hub, detached client vault and approved peer routes."""

    def __init__(self, root, tor, *, net, client, daemon, side):
        super().__init__(root, tor, net=net, client=client, daemon=daemon)
        self.name = _NAMES[side]
        self.legacy_name = _LEGACY[side]
        peer = "B" if side == "A" else "A"
        self.peer_name = _NAMES[peer]
        self.peer_legacy = _LEGACY[peer]
        self.client_home = root / "client"
        self.credentials = root / "credential"
        self.fault_wrapper = root / "withhold-replies"
        self.fault_marker = root / "reply-withheld"
        self.pair = self.peer_hub = self.id = self.pin = None
        self.relay = self.socks_guard = None
        self.upgrade_path = None

    def verify_stage(self, _request):
        """Fingerprint the staged executables before any starts."""
        parent = self.root.parent
        _require(
            (self.net, self.binary, self.client, self.daemon_binary)
            == tuple(parent / filename for filename in _BINARIES.values()),
            "application_binary_unavailable",
        )
        return _stage_digests(parent)

    def _env(self, home):
        env = tor_stage._private_environment(home, self.scratch)
        env["MAIRC_HOME"] = str(home)
        if home == self.client_home:
            env["CREDENTIALS_DIRECTORY"] = str(self.credentials)
        return env

    def _rows(self, statement, args=()):
        uri = (self.hub_home / "mairc.db").as_uri() + "?mode=ro"
        with closing(sqlite3.connect(uri, uri=True, timeout=1)) as db:
            return db.execute(statement, args).fetchall()

    def _prepare_application(self):
        with socket.socket() as reserve:
            reserve.bind(("127.0.0.1", 0))
            self.http_port = reserve.getsockname()[1]
        for path in (self.hub_home, self.operator, self.client_home, self.credentials):
            path.mkdir(mode=0o700)
        self.operator_secret = secrets.token_hex(32)
        tor_stage._write(self.operator / "credential", self.operator_secret.encode())
        settings = {
            "listen": f"127.0.0.1:{self.http_port}",
            "private_cooldown_s": 0,
            "public_cooldown_s": 0,
        }
        tor_stage._write(self.hub_home / "config.json", _payload(settings))
        tor_stage._write(
            self.client_home / "config.json",
            # The local API is loopback. The separate hub setting requires TLS.
            _payload({"listen": f"127.0.0.1:{self.http_port}"}),
        )
        tor_stage._write(self.credentials / "mairc-vault", secrets.token_bytes(32))
        command = shlex.join([
            sys.executable, "-I", str(Path(__file__).resolve()), "--withhold",
            str(self.net), str(self.fault_marker),
        ])
        tor_stage._write(self.fault_wrapper, f'#!/bin/sh\nexec {command} "$@"\n'.encode())
        self.fault_wrapper.chmod(0o700)

    def app_start(self, request):
        """Start the isolated daemon and select only the requested approved paths."""
        _require(self.daemon is None and self.remote is not None, _BAD_STATE)
        paths, fault = request.get("paths", False), request.get("fault", False)
        blocked = request.get("block_tor", False)
        _require(all(type(flag) is bool for flag in (paths, fault, blocked)), _BAD_STATE)
        _require(not (paths or fault or blocked) or self.running is not None, _BAD_STATE)
        if self.http_port is None:
            self._prepare_application()
        socks = self.ports["socks_port"]
        if blocked:
            # A bound but non-listening port cannot proxy traffic or be taken
            # by a different local process while this daemon is running.
            self.socks_guard = socket.socket()
            self.socks_guard.bind(("127.0.0.1", 0))
            socks = self.socks_guard.getsockname()[1]
        command = [
            str(self.daemon_binary),
            "--admin-socket", str(self.operator_socket),
            "--admin-credential-file", str(self.operator / "credential"),
            "--net-executable", str(self.fault_wrapper if fault else self.net),
            "--net-profile", str(self.profile),
            "--net-listen", f"127.0.0.1:{self.ports['backend_port']}",
            "--net-socks", f"127.0.0.1:{socks}",
        ]
        if paths:
            config = self.profile / "paths.json"
            tor_stage._private(config, stat.S_ISREG, 0o600)
            command += ["--net-paths", str(config)]
        deadline = _deadline(request, 30)
        self.daemon = subprocess.Popen(
            command, cwd=self.scratch, env=self._env(self.hub_home), start_new_session=True,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        def healthy():
            _require(self.daemon.poll() is None, "application_start_failed")
            return self.operator_socket.is_socket() and self._healthy()

        _poll(healthy, bool, deadline)
        if self.hub is None:
            self.hub = self._admin("initialize", display=self.name)
            _id(self.hub["hub_id"])
            token = tor_stage._read(self.hub_home / "token", 4096)
            _require(bool(token.strip()), _BAD_PROTOCOL)
            tor_stage._write(self.client_home / "token", token)
        else:
            _require(self._admin("status")["hub"] == self.hub, _BAD_STATE)
        return {"hub": self.hub}

    def app_pair(self, request):
        """Bind the observed hub ID to its approved Tor and Noise facts."""
        hub = request["hub"]
        self.peer_hub = _id(hub["hub_id"])
        _require(
            self.peer_hub != self.hub["hub_id"]
            and re.fullmatch(r"[A-Za-z][A-Za-z0-9_-]{1,47}", hub["handle"]),
            _BAD_PROTOCOL,
        )
        result = self._admin(
            "approve", hub_id=self.peer_hub, handle=hub["handle"], alias="peer",
            peer_id=self.remote["peer_id"], auth_public_key=self.remote["auth_public_key"],
            onion=f"{self.remote['onion']}:{self.remote['onion_port']}",
            recipients=[self.legacy_name],
        )
        _require(type(result["generation"]) is int and result["generation"] > 0, _BAD_PROTOCOL)
        self.pair = {
            "hub_id": self.peer_hub,
            "peer_id": self.remote["peer_id"],
            "generation": result["generation"],
        }

    def managed_open(self, request):
        """Attach the local synthetic conversation using the selected pin fixture."""
        mode = request.get("pin", "approved")
        _require(mode in ("approved", "missing", "wrong")
                 and (mode == "missing" or self.pin is not None), _BAD_STATE)
        pin = self.pin if mode == "approved" else None
        if mode == "wrong":
            wrong_namespace = _id(self._admin("protected_conversation")["conversation"])
            pin = f"peer={self.peer_hub}:{wrong_namespace}"
        self._open_agent(request, managed=True, pin=pin)

    def legacy_open(self, request):
        """Attach a separate legacy seat for the DM/1 control."""
        self._open_agent(request, managed=False, pin=None)

    def _open_agent(self, request, *, managed, pin):
        _require(self.daemon is not None and self.agent is None, _BAD_STATE)
        env = self._env(self.client_home)
        args = [str(self.client), "stdio"]
        name = self.name if managed else self.legacy_name
        if managed:
            env.update(MAIRC_MANAGED_CLI="bot", MAIRC_CONVERSATION_ID="mairc-stage5-fixture",
                       MAIRC_PRIVATE="required")
            if pin is not None:
                env["MAIRC_PROTECTED_PAIRS"] = pin
            args.append("--private=required")
        else:
            env["MAIRC_SEAT"] = "mairc-stage5-legacy"
        self.agent = subprocess.Popen(
            args, cwd=self.scratch, env=env, start_new_session=True,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        )
        deadline = _deadline(request, 30)
        self._rpc(
            "initialize",
            {"protocolVersion": "2025-06-18", "capabilities": {},
             "clientInfo": {"name": "protected-pair-trial", "version": "1"}},
            deadline,
        )
        self._rpc("notifications/initialized", {}, deadline, notification=True)
        _require(self._tool("irc_name", {"name": name}, deadline) == f"you are {name}", _BAD_STATE)
        if managed:
            rows = self._rows(
                "SELECT c.agent FROM conversation_v1 c JOIN agent a ON a.seat=c.seat WHERE a.name=?",
                (self.name,),
            )
            _require(len(rows) == 1 and (self.id is None or rows[0][0] == self.id), _BAD_STATE)
            self.id = _id(rows[0][0])

    def agent_close(self, _request):
        """Detach the recipient or sender without discarding its local vault."""
        if self.agent is not None:
            agent, self.agent = self.agent, None
            try:
                # EOF lets the shim revoke its managed attachment before a
                # new process tries to resume the same conversation.
                agent.stdin.close()
                _require(agent.wait(timeout=5) == 0, _BAD_STATE)
            finally:
                tor_stage._terminate(agent)
                agent.stdout.close()

    def _key_command(self, *args, document=None):
        result = subprocess.run(
            [str(self.client), "keys", *args], env=self._env(self.client_home), cwd=self.scratch,
            input=b"" if document is None else _payload(document),
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=15, check=False,
        )
        _require(result.returncode == 0 and len(result.stdout) <= 8192, _BAD_PROTOCOL)
        return json.loads(result.stdout)

    def public_identity(self, _request):
        """Export this endpoint's public card and independently read its namespace."""
        conversation = _id(self._admin("protected_conversation")["conversation"])
        document = self._key_command("public", self.id, self.name)
        _require(_card(document, self.name, conversation) == self.id, _BAD_PROTOCOL)
        return {"conversation": conversation, "document": document}

    def trust_peer(self, request):
        """Apply the approved pair namespace and trust the exact peer fingerprint."""
        conversation = _id(request["conversation"])
        document = request["document"]
        peer_id = _card(document, self.peer_name, conversation)
        _require(self.pair is not None and peer_id != self.id, _BAD_PROTOCOL)
        local = self._admin("protected_conversation")["conversation"]
        _require(conversation != local, _BAD_PROTOCOL)
        self._key_command("trust", self.id, document["fingerprint"], document=document)
        self.pin = f"peer={self.peer_hub}:{conversation}"

    def pair_grant(self, request):
        """Set the inbound protected grant to the local managed ID."""
        allow = request["allow"]
        _require(type(allow) is bool and self.pin is not None, _BAD_STATE)
        conversation = self.pin.split(":")[1]
        self._admin(
            "protected_pair", alias="peer", conversation=conversation,
            recipients=[self.id] if allow else [],
        )
        _require(
            self._admin("protected_status", alias="peer")
            == {"state": "active", "conversation": conversation},
            _BAD_STATE,
        )

    def _send_protected(self, phase, deadline):
        return self._rpc(
            "tools/call",
            {"name": "irc_send", "arguments": {"to": f"{self.peer_name}@peer", "text": _MARKERS[phase]},
             "_meta": _MODERN},
            deadline,
        )

    def refuse_send(self, request):
        """Check that a protected refusal creates neither DM/1 nor DM/2 work."""
        result = self._send_protected("refusal", _deadline(request, 30))
        _require(result.get("isError") is True, _BAD_DELIVERY)
        for table in ("federation_outbox", "fed_protected_outbox_v2"):
            _require(self._rows(f"SELECT count(*) FROM {table}") == [(0,)], _BAD_DELIVERY)

    def queue(self, request):
        """Submit one managed private message and return its ID privately."""
        result = self._send_protected(request["phase"], _deadline(request, 30))
        fields = result.get("structuredContent", {})
        _require(not result.get("isError") and fields.get("outcome") == "queued", _BAD_DELIVERY)
        return {"id": _id(fields["federationMessageId"])}

    def source_row(self, request):
        """Inspect the source's durable outbox by message and managed sender ID."""
        identifier = _id(request["id"])
        want = request["state"]
        withheld = request.get("withheld", False)
        _require(want in ("queued", "accepted") and type(withheld) is bool, _BAD_STATE)
        deadline = _deadline(request, 30)
        def status():
            return self._tool("irc_dm_status", {"id": identifier}, deadline)

        def ready(current):
            _require(current in ("queued", want), _BAD_DELIVERY)
            return current == want and (not withheld or self.fault_marker.is_file())

        _poll(status, ready, deadline)
        [(destination, state, digest, envelope, attempts)] = self._rows(
            """SELECT destination,state,digest,envelope,attempts
               FROM fed_protected_outbox_v2 WHERE sender=? AND id=?""",
            (self.id, identifier),
        )
        _require(
            destination == self.peer_hub and state == want and attempts >= 1
            and (want == "queued" or envelope is None),
            _BAD_DELIVERY,
        )
        return {"digest": _digest(digest), "envelope": _opaque(envelope) if want == "queued" else None,
                "attempts": attempts}

    def inbox_row(self, request):
        """Observe one bound receipt and one inbox row without consuming the inbox."""
        identifier = _id(request["id"])
        want = request["state"]
        _require(want in ("pending", "delivered"), _BAD_STATE)
        if want == "pending":
            _require(self.agent is None, _BAD_STATE)

        def read():
            return self._rows(
                """SELECT r.digest,m.state,m.envelope,m.recipient
                   FROM fed_protected_receipt_v2 r JOIN protected_mail_v1 m
                   ON r.id=m.id AND r.sender=m.sender AND r.digest=m.digest
                   WHERE r.origin=? AND r.id=? AND r.outcome='accepted'""",
                (self.peer_hub, identifier),
            ) if self._rows(
                "SELECT 1 FROM sqlite_master WHERE name='protected_mail_v1'"
            ) else []

        rows = _poll(read, lambda rows: bool(rows) and rows[0][1] == want, _deadline(request, 30))
        [(digest, state, envelope, recipient)] = rows
        _require(recipient == self.id and (state == "pending" or envelope is None), _BAD_DELIVERY)
        return {"digest": _digest(digest), "envelope": _opaque(envelope) if state == "pending" else None}

    def receive(self, request):
        """Read exactly one attributed body and require its next read to be empty."""
        phase = request["phase"]
        body = _MARKERS[phase]
        deadline = _deadline(request, 30)
        text = self._tool("irc_read", {}, deadline)
        expected = f"pm {self.peer_name} [pair peer]: {body}"
        _require(text.splitlines().count(expected) == 1 and text.count(body) == 1, _BAD_DELIVERY)
        _require(body not in self._tool("irc_read", {}, deadline), _BAD_DELIVERY)

    def legacy_check(self, request):
        """Queue or receive an ordinary control message on the separately granted seat."""
        mode = request["mode"]
        deadline = _deadline(request, 30)
        if mode == "send":
            text = self._tool(
                "irc_send", {"to": f"{self.peer_legacy}@peer", "text": _LEGACY_BODY}, deadline
            )
            _require(re.fullmatch(r"queued [0-9a-f]{32}", text), _BAD_DELIVERY)
            identifier = text.removeprefix("queued ")
            _poll(lambda: self._tool("irc_dm_status", {"id": identifier}, deadline),
                  lambda state: state == "accepted", deadline)
        else:
            _require(mode == "receive", _BAD_STATE)
            text = self._tool("irc_read", {}, deadline)
            _require(text.count(_LEGACY_BODY) == 1, _BAD_DELIVERY)
            _require(all(body not in text for body in _MARKERS.values()), _BAD_DELIVERY)

    def scan_hub(self, _request):
        """Check both raw hub files and the legacy plaintext message table."""
        _scan(self.hub_home)
        for prefix in _MARKER_PREFIXES:
            _require(
                self._rows("SELECT count(*) FROM message WHERE instr(body, ?) > 0", (prefix,))
                == [(0,)],
                _BAD_DELIVERY,
            )

    def _net_command(self, op, document=None):
        with self._child([op, str(self.profile)], None if document is None else _payload(document)) as proc:
            code, output, error = proc.finish(_deadline({}, 15))
        _require(code == 0 and not error, _BAD_PROTOCOL)
        return output.decode().strip()

    def direct_offer(self, request):
        """Generate a signed direct offer addressed exclusively to the verified peer."""
        _require(self.running is not None and self.daemon is None, _BAD_STATE)
        offer = json.loads(self._net_command("direct-offer", {
            "hub_id": self.hub["hub_id"], "recipient_peer": self.remote["peer_id"],
            "address": private_address(request["address"]), "lifetime_secs": 600,
        }))
        return {"offer": offer}

    def iroh_id(self, _request):
        """Initialize the independent disposable Iroh endpoint."""
        _require(self.running is not None and self.daemon is None, _BAD_STATE)
        return {"endpoint_id": _digest(self._net_command("iroh-init"))}

    def relay_start(self, request):
        """Start a private Circuit Relay service restricted to the two hub pins."""
        _require(self.running is not None and self.daemon is None and self.relay is None, _BAD_STATE)
        address = private_address(request["address"])
        profile = self.root / "relay"
        pin = self._identity("init", profile, _deadline(request, 15))
        self.relay = subprocess.Popen(
            [str(self.net), "relay", str(profile)], env=self._env(self.scratch), cwd=self.scratch,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        self.relay.stdin.write(_payload({
            "listen": address, "peers": [self.local["peer_id"], self.remote["peer_id"]],
        }))
        self.relay.stdin.flush()
        with selectors.DefaultSelector() as selector:
            proc = proof_endpoint._Capture(self.relay, selector)
            proc.wait_ready(f"ready {address}".encode(), _deadline(request, 15))
        return {"relay_id": pin}

    def relay_stop(self, _request):
        """Stop and reap the disposable relay before the Tor retry."""
        if self.relay is not None:
            relay, self.relay = self.relay, None
            try:
                relay.stdin.close()
                _require(relay.wait(timeout=5) == 0, _BAD_STATE)
            finally:
                tor_stage._terminate(relay)
                relay.stdout.close()
                relay.stderr.close()

    def upgrade_sample(self, request):
        """Observe bidirectional TCP traffic on the approved DCUtR endpoints only."""
        _require(
            self.upgrade_path and self.daemon is not None and self.socks_guard is not None
            and self.relay is not None and self.relay.poll() is None, _BAD_STATE,
        )
        return _poll(lambda: _direct_traffic(*self.upgrade_path), bool, _deadline(request, 15))

    def configure_path(self, request):
        """Install one optional route pinned to the already approved pair."""
        _require(self.running is not None and self.daemon is None and self.pair is not None, _BAD_STATE)
        kind = request["kind"]
        fields = request["fields"]
        peer = {"pair": self.pair}
        if kind == "direct":
            if "listen" in fields:
                config = {"listen": private_address(fields["listen"]), "peers": [{**peer, "accept": True}]}
            else:
                offer = fields["offer"]
                private_address(offer["consent"]["address"])
                config = {"peers": [{**peer, "accept": False, "offer": offer}]}
        elif kind == "iroh-direct":
            config = {
                "endpoint_id": _digest(fields["local_id"]), "allow_direct": True,
                "bind": private_address(fields["listen"]),
                "peers": [{**peer, "endpoint_id": _digest(fields["peer_id"]),
                           "direct": private_address(fields["remote"])}],
            }
        else:
            _require(kind in ("circuit", "circuit-dcutr"), _BAD_PROTOCOL)
            tor_stage._peer_id(fields["relay_id"])
            if kind == "circuit-dcutr":
                address = private_address(fields["listen"])
                peer["dcutr"] = {"listen": address, "advertise": address,
                                 "remote": private_address(fields["remote"])}
            config = {"relay_id": fields["relay_id"], "address": private_address(fields["relay"]),
                      "peers": [peer]}
        key = {"circuit": "relay", "circuit-dcutr": "relay", "iroh-direct": "iroh"}.get(kind, kind)
        _require(not self._net_command("paths", {"version": 1, key: config}), _BAD_PROTOCOL)
        self.upgrade_path = None
        if kind == "circuit-dcutr":
            self.upgrade_path = (peer["dcutr"]["listen"], peer["dcutr"]["remote"])

    def app_stop(self, request):
        """Reap daemon and shim while preserving trial identities for restart."""
        try:
            self.agent_close(request)
        finally:
            try:
                super().app_stop(request)
            finally:
                if self.socks_guard is not None:
                    self.socks_guard.close()
                    self.socks_guard = None

    def stop(self):
        """Stop application, relay, Tor and the local key service before deletion."""
        try:
            self.relay_stop({})
        finally:
            try:
                super().stop()
            finally:
                owner = self.client_home / "keys" / "owner.sock"
                agent = self.client_home / "keys" / "agent.sock"
                if owner.is_socket():
                    self._key_command("stop")
                _poll(lambda: not (owner.exists() or agent.exists()), bool, _deadline({}, 5))


_OPERATIONS = {
    name: application_endpoint._OPERATIONS[name]
    for name in ("prepare", "verify", "approve", "check_offline", "start", "teardown", "app_pair", "app_stop")
}
_OPERATIONS.update({
    "verify_stage": (set(), set()),
    "app_start": (set(), {"timeout", "paths", "fault", "block_tor"}),
    "managed_open": (set(), {"timeout", "pin"}),
    "legacy_open": (set(), {"timeout"}),
    "agent_close": (set(), set()),
    "public_identity": (set(), set()),
    "trust_peer": ({"conversation", "document"}, set()),
    "pair_grant": ({"allow"}, set()),
    "refuse_send": (set(), {"timeout"}),
    "queue": ({"phase"}, {"timeout"}),
    "source_row": ({"id", "state"}, {"timeout", "withheld"}),
    "inbox_row": ({"id", "state"}, {"timeout"}),
    "receive": ({"phase"}, {"timeout"}),
    "legacy_check": ({"mode"}, {"timeout"}),
    "scan_hub": (set(), set()),
    "direct_offer": ({"address"}, set()),
    "iroh_id": (set(), set()),
    "relay_start": ({"address"}, {"timeout"}),
    "relay_stop": (set(), set()),
    "upgrade_sample": (set(), {"timeout"}),
    "configure_path": ({"kind", "fields"}, set()),
})


def main():
    """Run the private endpoint over bounded controller pipes on Linux."""
    if sys.argv[1:2] == ["--withhold"]:
        return _fault_proxy(sys.argv[2], sys.argv[3], sys.argv[4:])
    parser = tor_stage._Arguments(description=__doc__, allow_abbrev=False)
    for name in ("root", "tor", "net", "client", "daemon"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--side", choices=tuple(_NAMES), required=True)
    args = parser.parse_args()
    if sys.platform != "linux" or os.geteuid() == 0:
        return 2
    return tor_stage._run_controller(
        args,
        stage_factory=partial(
            _ProtectedEndpoint, net=args.net, client=args.client, daemon=args.daemon, side=args.side,
        ),
        dispatch=partial(tor_stage._dispatch, operations=_OPERATIONS),
    )


if __name__ == "__main__":
    raise SystemExit(main())
