"""Run a disposable application hub behind one protected proof endpoint."""

import http.client
import json
import os
from pathlib import Path
import re
import secrets
import select
import socket
import subprocess
import sys
import time
from functools import partial

sys.path.insert(0, str(Path(__file__).resolve().parent))
import proof_endpoint
import tor_stage

_require = tor_stage._require
_deadline = tor_stage._deadline
_remaining = tor_stage._remaining


class _Application(proof_endpoint._Endpoint):
    """Own a staged daemon, one agent, its approved Tor profile and all children."""

    def __init__(self, root, binary, *, net, client, daemon):
        super().__init__(root, binary, net=net)
        for path in (client, daemon):
            _require(
                path.is_absolute() and path.is_file() and os.access(path, os.X_OK),
                "application_binary_unavailable",
            )
        self.client = client
        self.daemon_binary = daemon
        self.hub_home = root / "hub"
        self.operator = root / "operator"
        self.operator_socket = self.operator / "admin.sock"
        self.operator_secret = None
        self.daemon = None
        self.agent = None
        self.agent_name = None
        self.hub = None
        self.message = None
        self.sequence = 0
        self.http_port = None

    def prepare(self, request):
        """Prepare Tor facts and identify every staged application binary."""
        data = super().prepare(request)
        return {
            **data,
            "client_sha256": proof_endpoint._digest(self.client),
            "daemon_sha256": proof_endpoint._digest(self.daemon_binary),
        }

    def _admin(self, op, **fields):
        payload = (
            json.dumps(
                {"op": op, "credential": self.operator_secret, **fields},
                separators=(",", ":"),
            ).encode()
            + b"\n"
        )
        _require(len(payload) <= 24576, "application_protocol_failed")
        with socket.socket(socket.AF_UNIX) as sock:
            sock.settimeout(10)
            sock.connect(str(self.operator_socket))
            sock.sendall(payload)
            data = bytearray()
            while not data.endswith(b"\n"):
                part = sock.recv(24577 - len(data))
                _require(
                    part and len(data) + len(part) <= 24576,
                    "application_protocol_failed",
                )
                data.extend(part)
        response = json.loads(data)
        _require(
            isinstance(response, dict) and "error" not in response,
            "application_protocol_failed",
        )
        return response

    def _healthy(self):
        connection = http.client.HTTPConnection(
            "127.0.0.1", self.http_port, timeout=0.5
        )
        try:
            connection.request("GET", "/healthz")
            result = connection.getresponse()
            return result.status == 200 and result.read() == b"ok"
        except (OSError, http.client.HTTPException):
            return False
        finally:
            connection.close()

    def app_start(self, request):
        """Start the hub behind the already approved and bootstrapped Tor instance."""
        _require(
            self.running is not None
            and self.remote is not None
            and self.daemon is None,
            "application_state_invalid",
        )
        deadline = _deadline(request, 30)
        if self.http_port is None:
            with socket.socket() as reserve:
                reserve.bind(("127.0.0.1", 0))
                self.http_port = reserve.getsockname()[1]
            self.hub_home.mkdir(mode=0o700)
            self.operator.mkdir(mode=0o700)
            self.operator_secret = secrets.token_hex(32)
            tor_stage._write(
                self.operator / "credential", self.operator_secret.encode()
            )
            config = {
                "listen": f"127.0.0.1:{self.http_port}",
                "private_cooldown_s": 0,
                "public_cooldown_s": 0,
            }
            tor_stage._write(self.hub_home / "config.json", json.dumps(config).encode())
        env = tor_stage._private_environment(self.scratch, self.scratch)
        env["MAIRC_HOME"] = str(self.hub_home)
        self.daemon = subprocess.Popen(
            [
                str(self.daemon_binary),
                "--admin-socket",
                str(self.operator_socket),
                "--admin-credential-file",
                str(self.operator / "credential"),
                "--net-executable",
                str(self.net),
                "--net-profile",
                str(self.profile),
                "--net-listen",
                f"127.0.0.1:{self.ports['backend_port']}",
                "--net-socks",
                f"127.0.0.1:{self.ports['socks_port']}",
            ],
            cwd=self.scratch,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        while not self.operator_socket.exists() or not self._healthy():
            _require(self.daemon.poll() is None, "application_start_failed")
            select.select([], [], [], min(0.1, _remaining(deadline)))
        if self.hub is None:
            self.hub = self._admin("initialize", display="StageHub")
        else:
            persisted = self._admin("status").get("hub")
            _require(persisted == self.hub, "application_state_invalid")
        return {"hub": self.hub}

    def app_pair(self, request):
        """Approve only the peer facts already bound by the protected Tor exchange."""
        remote_hub = request.get("hub")
        _require(
            self.daemon is not None
            and self.remote is not None
            and isinstance(remote_hub, dict),
            "application_state_invalid",
        )
        hub_id, handle = remote_hub.get("hub_id"), remote_hub.get("handle")
        _require(
            isinstance(hub_id, str) and re.fullmatch(r"[0-9a-f]{32}", hub_id),
            "application_protocol_failed",
        )
        _require(
            isinstance(handle, str)
            and re.fullmatch(r"[A-Za-z][A-Za-z0-9_-]{1,47}", handle),
            "application_protocol_failed",
        )
        self._admin(
            "approve",
            hub_id=hub_id,
            alias="peer",
            handle=handle,
            peer_id=self.remote["peer_id"],
            auth_public_key=self.remote["auth_public_key"],
            onion=f"{self.remote['onion']}:{self.remote['onion_port']}",
            recipients=["Alice", "Bob"],
        )

    def _read_agent(self, deadline):
        data = bytearray()
        while not data.endswith(b"\n"):
            ready, _, _ = select.select(
                [self.agent.stdout], [], [], _remaining(deadline)
            )
            _require(bool(ready), "deadline_expired")
            part = os.read(self.agent.stdout.fileno(), 16385 - len(data))
            _require(
                part and len(data) + len(part) <= 16384, "application_protocol_failed"
            )
            data.extend(part)
        value = json.loads(data)
        _require(isinstance(value, dict), "application_protocol_failed")
        return value

    def _rpc(self, method, params, deadline, *, notification=False):
        self.sequence += 1
        request = {"jsonrpc": "2.0", "method": method, "params": params}
        if not notification:
            request["id"] = self.sequence
        self.agent.stdin.write(
            json.dumps(request, separators=(",", ":")).encode() + b"\n"
        )
        self.agent.stdin.flush()
        if notification:
            return None
        response = self._read_agent(deadline)
        _require(
            response.get("id") == self.sequence and "result" in response,
            "application_protocol_failed",
        )
        return response["result"]

    def _tool(self, name, args, deadline):
        result = self._rpc("tools/call", {"name": name, "arguments": args}, deadline)
        _require(
            not result.get("isError")
            and isinstance(result.get("content"), list)
            and len(result["content"]) == 1,
            "application_tool_failed",
        )
        text = result["content"][0].get("text")
        _require(isinstance(text, str), "application_protocol_failed")
        return text

    def app_agent(self, request):
        """Open one local agent session with a fixed seat and approved proof name."""
        name = request.get("name")
        _require(
            name in ("Alice", "Bob") and self.daemon is not None and self.agent is None,
            "application_state_invalid",
        )
        deadline = _deadline(request, 30)
        env = tor_stage._private_environment(self.scratch, self.scratch)
        env.update(MAIRC_HOME=str(self.hub_home), MAIRC_SEAT="federation-proof")
        self.agent = subprocess.Popen(
            [str(self.client), "stdio"],
            cwd=self.scratch,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        self._rpc(
            "initialize",
            {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "proof", "version": "1"},
            },
            deadline,
        )
        self._rpc("notifications/initialized", {}, deadline, notification=True)
        _require(
            self._tool("irc_name", {"name": name}, deadline) == f"you are {name}",
            "application_tool_failed",
        )
        self.agent_name = name

    def app_measure(self, request):
        """Measure the two sender events without an intervening SSH round trip."""
        queued = self.app_queue(request)
        return {**queued, **self.app_accepted(request)}

    def app_queue(self, request):
        """Queue a fixed test message without disclosing its identifier or contents."""
        target = request.get("target")
        _require(
            target in ("Alice", "Bob") and self.agent is not None,
            "application_state_invalid",
        )
        self.queue_start_ns = time.monotonic_ns()
        text = self._tool(
            "irc_send",
            {"to": f"{target}@peer", "text": "federation proof"},
            _deadline(request, 30),
        )
        _require(re.fullmatch(r"queued [0-9a-f]{32}", text), "application_tool_failed")
        self.message = text.removeprefix("queued ")
        return {"queued_us": (time.monotonic_ns() - self.queue_start_ns) // 1000}

    def app_accepted(self, request):
        """Wait for the durable acceptance result, returning no message identifier."""
        _require(
            self.message is not None and self.agent is not None,
            "application_state_invalid",
        )
        deadline = _deadline(request, 240)
        while True:
            status = self._tool("irc_dm_status", {"id": self.message}, deadline)
            if status == "accepted":
                return {"accepted_us": (time.monotonic_ns() - self.queue_start_ns) // 1000}
            _require(status == "queued", "application_delivery_failed")
            select.select([], [], [], min(0.2, _remaining(deadline)))

    def app_receive(self, request):
        """Check the one attributed proof message and consume it through irc_read."""
        sender = request.get("sender")
        handle = request.get("handle")
        _require(
            sender in ("Alice", "Bob")
            and isinstance(handle, str)
            and re.fullmatch(r"[A-Za-z][A-Za-z0-9_-]{1,47}", handle)
            and self.agent is not None,
            "application_state_invalid",
        )
        expected = f"pm {sender} [hub {handle}]: federation proof"
        deadline = _deadline(request, 240)
        while True:
            text = self._tool("irc_read", {}, deadline)
            if expected in text:
                _require(text.count(expected) == 1, "application_delivery_failed")
                return
            select.select([], [], [], min(0.2, _remaining(deadline)))

    def app_empty(self, request):
        """Verify the already consumed message did not reappear after restart."""
        _require(self.agent is not None, "application_state_invalid")
        text = self._tool("irc_read", {}, _deadline(request, 30))
        _require("federation proof" not in text, "application_delivery_failed")

    def app_stop(self, _request):
        """Reap agent and daemon, leaving the protected Tor session running."""
        if self.agent is not None:
            tor_stage._terminate(self.agent)
            self.agent = None
        if self.daemon is not None:
            tor_stage._terminate(self.daemon)
            self.daemon = None

    def stop(self):
        """Reap application children before closing the Tor process."""
        try:
            self.app_stop({})
        finally:
            super().stop()


_OPERATIONS = {
    **proof_endpoint._OPERATIONS,
    "app_start": (set(), {"timeout"}),
    "app_pair": ({"hub"}, set()),
    "app_agent": ({"name"}, {"timeout"}),
    "app_measure": ({"target"}, {"timeout"}),
    "app_queue": ({"target"}, {"timeout"}),
    "app_accepted": (set(), {"timeout"}),
    "app_receive": ({"sender", "handle"}, {"timeout"}),
    "app_empty": (set(), {"timeout"}),
    "app_stop": (set(), set()),
}


def main():
    """Run the protected endpoint protocol until teardown, EOF or signal."""
    parser = tor_stage._Arguments(description=__doc__, allow_abbrev=False)
    for name in ("root", "tor", "net", "client", "daemon"):
        parser.add_argument("--" + name, required=True, type=Path)
    args = parser.parse_args()
    return tor_stage._run_controller(
        args,
        stage_factory=partial(
            _Application, net=args.net, client=args.client, daemon=args.daemon
        ),
        dispatch=partial(tor_stage._dispatch, operations=_OPERATIONS),
    )


if __name__ == "__main__":
    raise SystemExit(main())
