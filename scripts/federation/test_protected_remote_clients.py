"""Check the remote-client fixture with synthetic data and ephemeral loopback sockets."""

import contextlib
import http.server
import io
import json
import os
import socket
import ssl
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

if __package__:
    from . import protected_remote_clients as trial
else:
    import protected_remote_clients as trial


class _Backend(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        """Return a health response and record only the route."""
        self.server.requests.append(("GET", self.path))
        self.send_response(200)
        self.end_headers()
        self.wfile.write(b"ok")

    def do_POST(self):
        """Return a synthetic protected-endpoint refusal through the relay."""
        payload = self.rfile.read(int(self.headers["Content-Length"]))
        self.server.requests.append(("POST", self.path, payload))
        self.send_response(400)
        self.end_headers()
        self.wfile.write(b"fixture refusal")

    def log_message(self, *_args):
        """Keep transport probes out of request logs."""


@unittest.skipUnless(sys.platform == "linux", "Linux disposable fixture")
class RemoteClients(unittest.TestCase):
    """Verify the harness's transport, identity checks and fail-closed configuration."""

    def setUp(self):
        """Allocate a new private root for each test."""
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def test_name_attach_forwards_requested_name_and_rooms(self):
        """Keep the requested display name separate from the MCP tool name."""
        shim = trial._Shim(None)
        for expected, arguments in (
            (trial.LOCAL, {"name": trial.LOCAL}),
            (trial.REMOTE, {"name": trial.REMOTE, "rooms": "#trial"}),
            (trial.REMOTE, {}),
        ):
            reply = {"result": {"content": [{"text": f"you are {expected} in #trial"}]}}
            with self.subTest(arguments=arguments), mock.patch.object(
                shim, "request", return_value=reply,
            ) as request:
                trial._name(shim, expected, **arguments)
                request.assert_called_once_with("tools/call", {
                    "name": "irc_name", "arguments": arguments,
                })

    def test_https_relay_requires_valid_ca_and_loopback_identity(self):
        """Require a valid certificate before passing any request to the backend."""
        context, trust = trial._certificate(self.root)
        backend = self.enterContext(http.server.HTTPServer((trial.LOOPBACK, 0), _Backend))
        backend.requests = []
        server = threading.Thread(target=backend.serve_forever)
        server.start()
        self.addCleanup(server.join, 5)
        self.addCleanup(backend.shutdown)

        with trial._https_forward(backend.server_port, context) as port:
            client = ssl.create_default_context()
            with (
                socket.create_connection((trial.LOOPBACK, port), timeout=2) as raw,
                self.assertRaises(ssl.SSLCertVerificationError),
            ):
                client.wrap_socket(raw, server_hostname=trial.LOOPBACK)
            client = ssl.create_default_context(cafile=str(trust))
            with (
                socket.create_connection((trial.LOOPBACK, port), timeout=2) as raw,
                self.assertRaises(ssl.SSLCertVerificationError),
            ):
                client.wrap_socket(raw, server_hostname="localhost")
            self.assertEqual(backend.requests, [])
            self.assertEqual(trial._http(port, trust=trust), (200, b"ok"))
            document = b'{"op":"protected"}'
            path = "/v1/conversation"
            self.assertEqual(trial._http(port, trust=trust, path=path, document=document),
                             (400, b"fixture refusal"))
            self.assertEqual(backend.requests, [("GET", "/healthz"), ("POST", path, document)])
        with self.assertRaises(OSError):
            socket.create_connection((trial.LOOPBACK, port), timeout=2)

    def test_profiles_exclude_inherited_settings_and_pin_current_hub(self):
        """Write separate SSH and HTTPS configurations with private files."""
        with mock.patch.dict(os.environ, {"HTTPS_PROXY": "http://proxy.invalid:3128",
                                          "MAIRC_HOME": "/unused", "SSL_CERT_FILE": "/unused"}):
            ssh = trial._profile(self.root, "ssh", 23456, "synthetic-bearer", hub_id="a" * 32)
            https = trial._profile(self.root, "https", 34567, "synthetic-bearer",
                                   trust=self.root / "ca.pem", hub_id="b" * 32)
        for env in (ssh, https):
            with self.subTest(profile=env["MAIRC_HOME"]):
                home = Path(env["HOME"])
                self.assertEqual(home, Path(env["MAIRC_HOME"]))
                self.assertEqual(home, Path(env["XDG_CONFIG_HOME"]))
                self.assertNotIn("HTTPS_PROXY", env)
                self.assertEqual((home / "token").stat().st_mode & 0o777, 0o600)
                self.assertEqual((home / "mairc-vault").stat().st_mode & 0o777, 0o600)
                trial._no_local_daemon(env)
        self.assertEqual(ssh["MAIRC_MANAGED_HUB"], "a" * 32)
        self.assertNotIn("SSL_CERT_FILE", ssh)
        self.assertEqual(https["MAIRC_MANAGED_HUB"], "b" * 32)
        self.assertEqual(https["SSL_CERT_FILE"], str(self.root / "ca.pem"))
        self.assertEqual(json.loads((self.root / "ssh/config.json").read_text()),
                         {"listen": "127.0.0.1:23456"})
        self.assertEqual(json.loads((self.root / "https/config.json").read_text()),
                         {"hub": "https://127.0.0.1:34567"})
        trial._write(self.root / "ssh/daemon.log", b"")
        with self.assertRaisesRegex(trial.TrialError, "local daemon"):
            trial._no_local_daemon(ssh)

    def test_ssh_command_is_pinned_and_loopback_only(self):
        """Inspect the SSH command without starting SSH or opening a connection."""
        identity = self.root / "identity"
        pin = self.root / "known_hosts"
        for file in (identity, pin):
            trial._write(file, b"synthetic placeholder\n")
        args = trial._arguments([
            "--mairc", sys.executable, "--transport", "ssh", "--hub-port", "23456",
            "--ssh-port", "22222", "--ssh-user", "fixture", "--ssh-identity", str(identity),
            "--ssh-known-hosts", str(pin),
        ])
        command = trial._ssh_command(args, 34567, 23456)
        self.assertEqual(command[:5], ["ssh", "-F", "/dev/null", "-N", "-T"])
        self.assertEqual(command[-4:], ["-L", "127.0.0.1:34567:127.0.0.1:23456",
                                       "--", "fixture@127.0.0.1"])
        for option in ("StrictHostKeyChecking=yes", f"UserKnownHostsFile={pin}",
                       "GlobalKnownHostsFile=/dev/null", "UpdateHostKeys=no",
                       "IdentityAgent=none", "BatchMode=yes", "ExitOnForwardFailure=yes"):
            self.assertIn(option, command)
        self.assertNotIn("-R", command)
        self.assertNotIn("-g", command)
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            trial._arguments(["--mairc", sys.executable, "--transport", "ssh"])
        identity.chmod(0o644)
        with self.assertRaisesRegex(trial.argparse.ArgumentTypeError, "mode 0600"):
            trial._private_file(str(identity))

    def test_pending_envelope_agrees_with_queue_and_current_hub(self):
        """Reject swapped identities, a different hub, and plaintext in a row."""
        hub, sender, recipient, message = (letter * 32 for letter in "abcd")
        marker = "fixture-body"
        header = {"source_hub": hub, "destination_hub": hub, "source": sender,
                  "recipient": recipient, "id": message, "purpose": "private"}
        data = {"header": header, "enc": "opaque-key", "body": "opaque-ciphertext"}
        prefix = (hub, sender, recipient, message)
        trial._pending((*prefix, trial._json(data), "pending"), hub, sender, recipient, marker)
        for changes in ({"source": recipient}, {"destination_hub": "e" * 32}, {"id": "e" * 32}):
            tampered = dict(data, header=dict(header, **changes))
            with self.subTest(changes=changes), self.assertRaisesRegex(trial.TrialError, "routing"):
                trial._pending((*prefix, trial._json(tampered), "pending"), hub, sender, recipient, marker)
        data["body"] = marker
        with self.assertRaisesRegex(trial.TrialError, "opaque"):
            trial._pending((*prefix, trial._json(data), "pending"), hub, sender, recipient, marker)

    def test_https_shutdown_closes_an_open_connection(self):
        """Release open TLS clients and their upstream sockets when the adapter stops."""
        context, trust = trial._certificate(self.root)
        backend = self.enterContext(socket.socket())
        backend.bind((trial.LOOPBACK, 0))
        backend.listen()
        backend.settimeout(2)
        with contextlib.ExitStack() as sockets:
            with trial._https_forward(backend.getsockname()[1], context) as port:
                raw = sockets.enter_context(socket.create_connection((trial.LOOPBACK, port), timeout=2))
                client = ssl.create_default_context(cafile=str(trust))
                tls = sockets.enter_context(client.wrap_socket(raw, server_hostname=trial.LOOPBACK))
                upstream = sockets.enter_context(backend.accept()[0])
                upstream.settimeout(2)
            self.assertEqual(tls.recv(1), b"")
            self.assertEqual(upstream.recv(1), b"")

    def test_scan_checks_database_sidecars_and_log(self):
        """Find the synthetic marker in each scanned hub artifact."""
        marker = "fixture-marker"
        for name in ("mairc.db", "mairc.db-wal", "mairc.db-shm", "daemon.log", "fixture.log"):
            artifact = self.root / name
            with self.subTest(artifact=name):
                artifact.write_bytes(marker.encode())
                with self.assertRaisesRegex(trial.TrialError, "plaintext"):
                    trial._scan_hub(self.root, marker)
                artifact.unlink()
        trial._scan_hub(self.root, marker)
