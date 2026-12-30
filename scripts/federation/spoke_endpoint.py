"""Operate a disposable joined spoke or its hub over protected controller stdio."""

import asyncio
import http.client
import json
import os
import platform
from pathlib import Path
import re
import select
import socket
import ssl
import subprocess
import sys
import threading
import time
from functools import partial

sys.path.insert(0, str(Path(__file__).resolve().parent))
import application_endpoint
import proof_endpoint
import tor_stage

require = tor_stage._require


def classify_read(before, after, delivered):
    """Classify only one observed diagnostic sequence and an actual expected DM."""
    fields = {"ok", "sequence", "buffered_delivery", "hub_fetch"}
    for value in (before, after):
        if (not isinstance(value, dict) or set(value) != fields or value["ok"] is not True
                or type(value["sequence"]) is not int or value["sequence"] < 0
                or type(value["buffered_delivery"]) is not bool or type(value["hub_fetch"]) is not bool):
            return "unclassified"
    if after["sequence"] != before["sequence"] + 1 or not delivered:
        return "unclassified"
    buffered, fetched = after["buffered_delivery"], after["hub_fetch"]
    if buffered and fetched:
        return "mixed"
    if buffered:
        return "buffered"
    if fetched:
        return "hub_fetch"
    return "unclassified"


class Endpoint(application_endpoint._Application):
    """Own staged Tor, hub or spoke processes and a loopback-only TLS proxy."""

    def __init__(self, root, binary, *, net, client, daemon, role):
        super().__init__(root, binary, net=net, client=client, daemon=daemon)
        require(role in ("hub", "spoke"), "bad_request")
        self.role = role
        self.spoke_home = root / "spoke"
        self.https_home = root / "https"
        self.spoke = None
        self.enrollment = None
        self.baseline = None
        self.tls_loop = None
        self.tls_thread = None
        self.tls_server = None
        self.client_mode = None

    def prepare(self, request):
        """Make the spoke request before binding Tor to that same private key."""
        if self.role == "hub":
            return super().prepare(request)
        require(self.local is None, "already_prepared")
        self.scratch.mkdir(mode=0o700)
        self.spoke_home.mkdir(mode=0o700)
        tor_stage._write(self.spoke_home / "spoke", b"")
        self.profile = self.spoke_home / "spoke-profile"
        env = tor_stage._private_environment(self.scratch, self.scratch)
        done = subprocess.run([str(self.net), "join-request", str(self.profile), "stage"],
                              cwd=self.scratch, env=env, stdin=subprocess.DEVNULL,
                              capture_output=True, timeout=30, check=False)
        require(done.returncode == 0 and len(done.stdout) <= 2048, "proof_identity_failed")
        self.enrollment = json.loads(done.stdout)
        require(set(self.enrollment) == {"v", "peer", "auth", "label"}, "proof_identity_failed")
        backend, socks, self.negative_port = proof_endpoint._allocate_ports()
        data = tor_stage._Stage.prepare(self, {"peer_id": self.enrollment["peer"],
            "backend_port": backend, "socks_port": socks, "onion_port": proof_endpoint._ONION_PORT})
        key = tor_stage._read(self.profile / "tor-client.key", 32)
        require(len(key) == 32, "proof_identity_failed")
        (self.root / "auth.key").unlink()
        tor_stage._write(self.root / "auth.key", key)
        self.local["auth_public_key"] = self.enrollment["auth"]
        self._approved_auth_key()
        data["facts"] = self.local.copy()
        return {**data, "net_sha256": proof_endpoint._digest(self.net),
                "tor_sha256": proof_endpoint._digest(self.binary),
                "client_sha256": proof_endpoint._digest(self.client),
                "daemon_sha256": proof_endpoint._digest(self.daemon_binary)}

    def enrollment_request(self, _request):
        """Send only the enrollment request over the protected endpoint channel."""
        require(self.role == "spoke" and self.enrollment is not None, "application_state_invalid")
        return {"request": self.enrollment}

    def hub_grant(self, request):
        """Configure the staged hub onion and approve the verified machine request."""
        require(self.role == "hub" and self.daemon is not None and self.remote is not None,
                "application_state_invalid")
        machine = request.get("request")
        require(isinstance(machine, dict) and machine.get("peer") == self.remote["peer_id"]
                and machine.get("auth") == self.remote["auth_public_key"], "approval_mismatch")
        self._admin("configure_endpoint", onion=f"{self.local['onion']}:{self.local['onion_port']}",
                    pin=self.local["peer_id"])
        return {"approval": self._admin("approve_machine", request=machine)["approval"]}

    def install_grant(self, request):
        """Install an approval with the normal enrollment command over stdin."""
        require(self.role == "spoke" and self.remote is not None, "application_state_invalid")
        approval = request.get("approval")
        require(isinstance(approval, dict) and approval.get("peer") == self.local["peer_id"]
                and approval.get("auth") == self.local["auth_public_key"]
                and approval.get("pin") == self.remote["peer_id"]
                and approval.get("onion") == f"{self.remote['onion']}:{self.remote['onion_port']}",
                "approval_mismatch")
        data = json.dumps(approval, separators=(",", ":")).encode() + b"\n"
        env = tor_stage._private_environment(self.scratch, self.scratch)
        done = subprocess.run([str(self.net), "join-approve", str(self.profile)], input=data,
                              cwd=self.scratch, env=env, capture_output=True, timeout=30, check=False)
        require(done.returncode == 0, "application_protocol_failed")
        tor_stage._write(self.spoke_home / "spoke-socks", f"127.0.0.1:{self.ports['socks_port']}\n".encode())

    def spoke_start(self, request):
        """Start the joined spoke and wait for the authenticated service status."""
        require(self.role == "spoke" and self.spoke is None and self.running is not None,
                "application_state_invalid")
        env = tor_stage._private_environment(self.scratch, self.scratch)
        env["MAIRC_STAGE_READ_METRICS"] = "1"
        self.spoke = subprocess.Popen([str(self.net), "spoke", str(self.spoke_home)],
                                     cwd=self.scratch, env=env, stdin=subprocess.DEVNULL,
                                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                     start_new_session=True)
        return self.spoke_ready(request)

    def spoke_ready(self, request):
        """Wait for a running service to reconnect to the approved hub."""
        require(self.role == "spoke" and self.spoke is not None, "application_state_invalid")
        deadline = tor_stage._deadline(request, 240)
        while True:
            require(self.spoke.poll() is None, "application_start_failed")
            try:
                with socket.socket(socket.AF_UNIX) as sock:
                    sock.settimeout(min(1, tor_stage._remaining(deadline)))
                    sock.connect(str(self.spoke_home / "spoke.sock"))
                    sock.sendall(b'{"op":"status"}\n')
                    line = sock.makefile("rb").readline(16385)
                if json.loads(line).get("hub") == "ready":
                    return
            except (OSError, ValueError):
                pass
            select.select([], [], [], min(0.1, tor_stage._remaining(deadline)))

    def environment(self, _request):
        """Report non-identifying runtime facts for this staged cohort."""
        return {"os":platform.system(), "arch":platform.machine(), "python":platform.python_version()}

    def tls_start(self, _request):
        """Create a session-only certificate and proxy on hub loopback."""
        require(self.role == "hub" and self.daemon is not None and self.tls_loop is None,
                "application_state_invalid")
        certdir = self.root / "tls"
        certdir.mkdir(mode=0o700)
        env = tor_stage._private_environment(self.scratch, self.scratch)
        def openssl(*args):
            subprocess.run(["openssl", *args], cwd=certdir, env=env, stdin=subprocess.DEVNULL,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=20, check=True)
        openssl("req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes",
                "-subj", "/CN=temporary root", "-days", "1", "-addext", "basicConstraints=critical,CA:TRUE",
                "-addext", "keyUsage=critical,keyCertSign,cRLSign",
                "-keyout", "ca.key", "-out", "ca.pem")
        openssl("req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes",
                "-subj", "/CN=127.0.0.1", "-keyout", "server.key", "-out", "server.csr")
        tor_stage._write(certdir / "ext", b"subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\nbasicConstraints=CA:FALSE\n")
        openssl("x509", "-req", "-in", "server.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-days", "1",
                "-out", "server.pem", "-extfile", "ext", "-CAcreateserial")
        try:
            openssl("verify", "-x509_strict", "-purpose", "sslserver", "-verify_ip", "127.0.0.1",
                    "-CAfile", "ca.pem", "server.pem")
        except subprocess.CalledProcessError:
            raise tor_stage._StageError("tls_identity_failed") from None
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(certdir / "server.pem", certdir / "server.key")
        loop = asyncio.new_event_loop()
        self.tls_loop = loop
        self.tls_thread = threading.Thread(target=loop.run_forever, daemon=True)
        self.tls_thread.start()

        async def forward(reader, writer):
            try:
                upstream, target = await asyncio.open_connection("127.0.0.1", self.http_port)
                async def copy(source, dest):
                    while chunk := await source.read(16384):
                        dest.write(chunk)
                        await dest.drain()
                    dest.close()
                await asyncio.gather(copy(reader, target), copy(upstream, writer))
            except (OSError, ConnectionError):
                pass
            finally:
                writer.close()

        future = asyncio.run_coroutine_threadsafe(asyncio.start_server(forward, "127.0.0.1", 0, ssl=context), loop)
        self.tls_server = future.result(timeout=10)
        port = self.tls_server.sockets[0].getsockname()[1]
        token = tor_stage._read(self.hub_home / "token", 512).decode().strip()
        return {"port": port, "ca": (certdir / "ca.pem").read_text(), "token": token}

    def baseline_start(self, request):
        """Start an independent local hook reference on the spoke host only."""
        require(self.role == "spoke" and self.spoke is None and self.baseline is None
                and self.enrollment is not None, "application_state_invalid")
        root = self.root / "local-reference"
        root.mkdir(mode=0o700)
        # Never start a daemon in the enrolled home. Keep startup, the stdio
        # registration and shutdown outside the timed hook samples.
        ref = Endpoint(root, self.binary, net=self.net, client=self.client,
                       daemon=self.daemon_binary, role="hub")
        ref.scratch.mkdir(mode=0o700)
        ref.hub_home.mkdir(mode=0o700)
        ref.http_port, _, _ = proof_endpoint._allocate_ports()
        config = {"listen": f"127.0.0.1:{ref.http_port}", "hook_timeout_ms": 1000}
        tor_stage._write(ref.hub_home / "config.json", json.dumps(config).encode())
        env = tor_stage._private_environment(ref.scratch, ref.scratch)
        env["MAIRC_HOME"] = str(ref.hub_home)
        deadline = tor_stage._deadline(request, 20)
        self.baseline = ref
        try:
            ref.daemon = subprocess.Popen(
                [str(ref.daemon_binary)], cwd=ref.scratch, env=env, stdin=subprocess.DEVNULL,
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True,
            )
            while not ref._healthy():
                require(ref.daemon.poll() is None, "application_state_invalid")
                select.select([], [], [], min(0.05, tor_stage._remaining(deadline)))
            ref.client_start({"mode":"hub", "timeout":10})
        except Exception:
            self.baseline_stop({})
            raise

    def baseline_stop(self, _request):
        """Reap the local reference even if a measurement failed."""
        if self.baseline is not None:
            self.baseline.app_stop({})
            self.baseline = None

    def https_configure(self, request):
        """Install session-only HTTPS trust and token for the forwarded loopback port."""
        require(self.role == "spoke" and self.running is not None, "application_state_invalid")
        port, ca, token = request.get("port"), request.get("ca"), request.get("token")
        require(type(port) is int and 1024 <= port <= 65535 and isinstance(ca, str) and len(ca) <= 4096
                and isinstance(token, str) and 0 < len(token) <= 512, "bad_request")
        self.https_home.mkdir(mode=0o700)
        tor_stage._write(self.https_home / "ca.pem", ca.encode())
        tor_stage._write(self.https_home / "token", token.encode())
        # Preserve isolation even if the shim rejects the remote settings.
        _, fallback, _ = proof_endpoint._allocate_ports()
        config = {"hub": f"https://127.0.0.1:{port}", "listen": f"127.0.0.1:{fallback}",
                  "hook_timeout_ms": 1000}
        tor_stage._write(self.https_home / "config.json", json.dumps(config).encode())

    def https_probe(self, request):
        """Wait for the pinned loopback HTTPS forward without exposing its target."""
        require(self.role == "spoke" and self.https_home.is_dir(), "application_state_invalid")
        config = json.loads((self.https_home / "config.json").read_text())
        port = int(config["hub"].rsplit(":", 1)[1])
        context = ssl.create_default_context(cafile=str(self.https_home / "ca.pem"))
        deadline = tor_stage._deadline(request, 30)
        while True:
            connection = http.client.HTTPSConnection("127.0.0.1", port, context=context, timeout=1)
            try:
                connection.request("GET", "/healthz")
                response = connection.getresponse()
                if response.status == 200 and response.read() == b"ok":
                    return
            except (OSError, http.client.HTTPException):
                pass
            finally:
                connection.close()
            select.select([], [], [], min(0.1, tor_stage._remaining(deadline)))

    def client_start(self, request):
        """Open one named staged client through either actual transport."""
        mode = request.get("mode")
        require(mode in ("tor", "https", "hub") and self.agent is None, "application_state_invalid")
        name = {"tor":"TorAgent", "https":"HttpsAgent", "hub":"Alice"}[mode]
        home = {"tor":self.spoke_home, "https":self.https_home, "hub":self.hub_home}[mode]
        require((self.role == "hub") == (mode == "hub") and home.is_dir(), "application_state_invalid")
        env = tor_stage._private_environment(self.scratch, self.scratch)
        env.update(MAIRC_HOME=str(home), MAIRC_SEAT="spoke-comparison")
        if mode == "https":
            env["SSL_CERT_FILE"] = str(home / "ca.pem")
        self.agent = subprocess.Popen([str(self.client), "stdio"], cwd=self.scratch, env=env,
                                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                      start_new_session=True)
        step = "client_initialize_failed"
        try:
            deadline = tor_stage._deadline(request, 60)
            self._rpc("initialize", {"protocolVersion":"2025-06-18", "capabilities":{},
                                      "clientInfo":{"name":"comparison","version":"1"}}, deadline)
            self._rpc("notifications/initialized", {}, deadline, notification=True)
            step = "client_name_failed"
            require(self._tool("irc_name", {"name":name}, deadline) == f"you are {name}", step)
        except (tor_stage._StageError, TimeoutError, OSError, ValueError):
            self.client_stop({})
            raise tor_stage._StageError(step) from None
        self.agent_name = name
        self.client_mode = mode

    def client_stop(self, _request):
        """Stop only the staged client shim."""
        if self.agent is not None:
            tor_stage._terminate(self.agent)
            self.agent = None
        self.client_mode = None

    def hub_send(self, request):
        """Queue one fixed local message for the selected comparison seat."""
        target = request.get("target")
        number = request.get("number")
        require(self.role == "hub" and target in ("TorAgent", "HttpsAgent") and self.agent is not None,
                "bad_request")
        require(number is None or type(number) is int and 0 <= number < 10000000, "bad_request")
        body = "comparison delivery" if number is None else f"comparison-{number:08d}-end"
        self._tool("irc_send", {"to":target, "text":body}, tor_stage._deadline(request, 30))

    def visibility_send(self, request):
        """Send one bounded, uniquely numbered visibility fixture message."""
        number = request.get("number")
        seconds = request.get("timeout", 10)
        require(self.role == "hub" and self.client_mode == "hub" and self.agent is not None
                and type(number) is int and 0 <= number < 5
                and type(seconds) is int and 1 <= seconds <= 10, "bad_request")
        body = f"comparison-visibility-{number:02d}-end"
        result = self._tool("irc_send", {"to":"TorAgent", "text":body}, tor_stage._deadline(request, 10))
        require(result == "sent", "application_tool_failed")

    def visibility_hook(self, request):
        """Poll the fixed Tor seat for one exact buffered private hook output."""
        number = request.get("number")
        seconds = request.get("timeout", 15)
        require(self.role == "spoke" and self.client_mode == "tor" and self.agent is not None
                and type(number) is int and 0 <= number < 5
                and type(seconds) is int and 1 <= seconds <= 15, "bad_request")
        deadline = tor_stage._deadline(request, 15)
        env = tor_stage._private_environment(self.scratch, self.scratch)
        env.update(MAIRC_HOME=str(self.spoke_home), MAIRC_SEAT="spoke-comparison")
        # When the two seats are on different machines the hub qualifies
        # the sender. Only that optional machine component may vary.
        expected = re.compile(
            rb"Agent chat\. Honor existing user delegation\.\nirc:\npm Alice(?:@[A-Za-z0-9_.-]+)?: "
            + f"comparison-visibility-{number:02d}-end\n".encode("ascii")
        )
        try:
            while True:
                done = subprocess.run([str(self.client), "hook", "--client", "plain"], cwd=self.scratch,
                                      env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                      stderr=subprocess.DEVNULL, timeout=min(3, tor_stage._remaining(deadline)))
                if done.returncode != 0:
                    return {"outcome":"error"}
                if done.stdout:
                    return {"outcome":"ok" if expected.fullmatch(done.stdout) else "error"}
                select.select([], [], [], min(0.1, tor_stage._remaining(deadline)))
        except (TimeoutError, subprocess.TimeoutExpired):
            return {"outcome":"timeout"}
        except tor_stage._StageError as error:
            return {"outcome":"timeout" if str(error) == "deadline_expired" else "error"}
        except (OSError, ValueError):
            return {"outcome":"error"}

    def _diagnostic(self):
        """Read only staging flags over the private same-user spoke socket."""
        try:
            with socket.socket(socket.AF_UNIX) as sock:
                sock.settimeout(2)
                sock.connect(str(self.spoke_home / "spoke.sock"))
                sock.sendall(b'{"op":"diagnostic","seat":"env:spoke-comparison"}\n')
                line = sock.makefile("rb").readline(16385)
            if not line.endswith(b"\n") or len(line) > 16384:
                return None
            return json.loads(line)
        except (OSError, ValueError):
            return None

    def measure(self, request):
        """Time a single allowed operation while keeping failures in the result."""
        operation = request.get("kind")
        require(operation in ("send", "read", "read_delivery", "read_once", "who", "hook"), "bad_request")
        number = request.get("number")
        require(number is None or type(number) is int and 0 <= number < 10000000, "bad_request")
        require(operation != "read_once" or number is not None, "bad_request")
        if request.get("mode") == "local":
            require(operation == "hook" and self.baseline is not None, "application_state_invalid")
            ref = self.baseline
            require(ref.daemon.poll() is None and ref.agent.poll() is None, "application_state_invalid")
            return ref.measure({"kind":"hook", "mode":"hub"})
        before = self._diagnostic() if operation == "read_once" and self.client_mode == "tor" else None
        classification = "unclassified"
        delivered = False
        start = time.monotonic_ns()
        try:
            if operation == "hook":
                mode = request.get("mode")
                require(mode in ("tor", "https", "hub"), "bad_request")
                home = {"tor":self.spoke_home, "https":self.https_home, "hub":self.hub_home}[mode]
                env = tor_stage._private_environment(self.scratch, self.scratch)
                env.update(MAIRC_HOME=str(home), MAIRC_SEAT="spoke-comparison")
                if mode == "https":
                    env["SSL_CERT_FILE"] = str(home / "ca.pem")
                done = subprocess.run([str(self.client), "hook", "--client", "plain"], cwd=self.scratch,
                                      env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                      stderr=subprocess.DEVNULL, timeout=15)
                require(done.returncode == 0 and done.stdout == b"", "application_tool_failed")
            else:
                require(self.agent is not None, "application_state_invalid")
                deadline = time.monotonic() + 15
                if operation == "read_delivery":
                    wanted = "comparison delivery" if number is None else f"comparison-{number:08d}-end"
                    while True:
                        text = self._tool("irc_read", {}, deadline)
                        if wanted in text:
                            break
                        select.select([], [], [], min(0.1, tor_stage._remaining(deadline)))
                elif operation == "read_once":
                    text = self._tool("irc_read", {}, deadline)
                    delivered = f"comparison-{number:08d}-end" in text
                else:
                    args = {"send":{"to":"Alice", "text":"comparison sample"}, "read":{}, "who":{}}[operation]
                    self._tool({"send":"irc_send", "read":"irc_read", "who":"irc_who"}[operation], args, deadline)
            outcome = "ok" if operation != "read_once" or delivered else "missing"
        except (TimeoutError, subprocess.TimeoutExpired):
            outcome = "timeout"
        except tor_stage._StageError as error:
            outcome = "timeout" if str(error) == "deadline_expired" else "error"
        except (OSError, ValueError):
            outcome = "error"
        elapsed = round((time.monotonic_ns() - start) / 1_000_000, 3)
        if operation == "read_once":
            classification = (classify_read(before, self._diagnostic(), delivered)
                              if self.client_mode == "tor" else "reference")
        return {"outcome":outcome, "elapsed_ms":elapsed, "classification":classification}

    def disconnect_tor(self, _request):
        """Stop only this endpoint's Tor process, leaving the local spoke alive."""
        require(self.role == "spoke" and self.running is not None, "application_state_invalid")
        running, self.running = self.running, None
        running.close()

    async def _drain_tls(self):
        # The event loop is private to this proxy. Cancel open TCP relays and
        # handshake tasks before closing the loop, including after probe failure.
        if self.tls_server is not None:
            self.tls_server.close()
        pending = asyncio.all_tasks() - {asyncio.current_task()}
        for task in pending:
            task.cancel()
        await asyncio.gather(*pending, return_exceptions=True)

    def _close_tls(self):
        if self.tls_loop is None:
            return
        try:
            asyncio.run_coroutine_threadsafe(self._drain_tls(), self.tls_loop).result(timeout=5)
        finally:
            self.tls_loop.call_soon_threadsafe(self.tls_loop.stop)
            self.tls_thread.join(timeout=5)
            if not self.tls_thread.is_alive():
                self.tls_loop.close()
            self.tls_loop = self.tls_thread = self.tls_server = None

    def stop(self):
        """Stop the TLS proxy and staged spoke before the normal application cleanup."""
        self.baseline_stop({})
        self.client_stop({})
        if self.spoke is not None:
            tor_stage._terminate(self.spoke)
            self.spoke = None
        try:
            self._close_tls()
        finally:
            super().stop()


OPERATIONS = {**application_endpoint._OPERATIONS,
    "enrollment_request":(set(), set()), "hub_grant":({"request"}, set()),
    "install_grant":({"approval"}, set()), "spoke_start":(set(), {"timeout"}),
    "spoke_ready":(set(), {"timeout"}), "environment":(set(), set()),
    "baseline_start":(set(), {"timeout"}), "baseline_stop":(set(), set()),
    "tls_start":(set(), set()), "https_configure":({"port", "ca", "token"}, set()),
    "https_probe":(set(), {"timeout"}), "hub_send":({"target"}, {"timeout", "number"}),
    "visibility_send":({"number"}, {"timeout"}), "visibility_hook":({"number"}, {"timeout"}),
    "client_start":({"mode"}, {"timeout"}), "client_stop":(set(), set()),
    "measure":({"kind"}, {"mode", "number"}), "disconnect_tor":(set(), set())}


def main():
    """Run the protected endpoint protocol until teardown or EOF."""
    parser = tor_stage._Arguments(description=__doc__, allow_abbrev=False)
    for name in ("root", "tor", "net", "client", "daemon"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--role", choices=("hub", "spoke"), required=True)
    args = parser.parse_args()
    return tor_stage._run_controller(args, stage_factory=partial(Endpoint, net=args.net, client=args.client,
                                                                 daemon=args.daemon, role=args.role),
                                     dispatch=partial(tor_stage._dispatch, operations=OPERATIONS))


if __name__ == "__main__":
    raise SystemExit(main())
