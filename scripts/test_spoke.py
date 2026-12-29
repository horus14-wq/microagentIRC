#!/usr/bin/env python3
"""Verify HTTPS hooks and stdio forwarding under a temporary Linux trust configuration."""

import argparse
import http.server
import json
from pathlib import Path
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import unittest

from measure import percentiles
from parity import check_binary, child_env


class _Endpoint(http.server.BaseHTTPRequestHandler):
    """Supply deterministic health, watch, tool and hook responses over TLS."""

    def log_message(self, *args):
        """Keep synthetic credentials and request identifiers out of the logs."""

    def do_GET(self):
        """Leave an authenticated watch open until the stdio test exits."""
        if self.path == "/healthz":
            self._answer(200, b"ok")
        elif self.path == "/v1/watch" and self._valid() and self.headers["Mcp-Session-Id"] == "s1":
            self.send_response(200)
            self.end_headers()
            self.server.watching.set()
            self.server.done.wait(timeout=10)
        else:
            self._answer(403)

    def _valid(self):
        return self.headers["Authorization"] == "Bearer " + self.server.token

    def _answer(self, status, raw=b"", *, initialize=False):
        self.send_response(status)
        if initialize:
            self.send_header("Mcp-Session-Id", "s1")
        self.send_header("Content-Type", "application/json" if self.path == "/mcp" else "text/plain")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_POST(self):
        """Require a bearer token and preserve the session established by initialize."""
        if not self._valid():
            return self._answer(401)
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.posts.append(self.path)
        if self.path == "/v1/hook":
            return self._answer(200, b"pm owl: over tls")
        if self.path != "/mcp":
            return self._answer(404)
        if req["method"] == "initialize":
            return self._answer(200, b'{"jsonrpc":"2.0","id":1,"result":{}}', initialize=True)
        if self.headers["Mcp-Session-Id"] != "s1":
            return self._answer(404)
        # Keep the shim alive until the watch has received its authenticated response headers.
        if not self.server.watching.wait(timeout=5):
            return self._answer(504)
        self._answer(200, b'{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}')


def _certificate(home, env):
    """Issue a short-lived loopback certificate without installing anything on the host."""
    def openssl(*args):
        subprocess.run(["openssl", *args], cwd=home, env=env, stdin=subprocess.DEVNULL,
                       capture_output=True, timeout=10, check=True)

    gen = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes"]
    openssl("req", "-x509", *gen, "-subj", "/CN=Temporary test root", "-days", "1",
            "-addext", "basicConstraints=critical,CA:TRUE", "-keyout", "ca.key", "-out", "ca.pem")
    openssl("req", "-new", *gen, "-subj", "/CN=127.0.0.1", "-keyout", "server.key", "-out", "server.csr")
    (home / "ext").write_text("subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\nbasicConstraints=CA:FALSE\n")
    openssl("x509", "-req", "-in", "server.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-days", "1", "-out", "server.pem", "-extfile", "ext", "-CAcreateserial")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(home / "server.pem", home / "server.key")
    return context


@unittest.skipUnless(sys.platform.startswith("linux"), "uses SSL_CERT_FILE on Linux")
class Spoke(unittest.TestCase):
    """Run each CLI against a loopback-only TLS endpoint with a fresh certificate."""

    binary = None
    measure = False

    rc11 = False

    def setUp(self):
        """Keep all keys inside the private test directory and stop every listener."""
        if not self.binary:
            self.skipTest("supply an absolute path to a mairc binary")
        tmp = tempfile.TemporaryDirectory(prefix="mairc-spoke-")
        self.addCleanup(tmp.cleanup)
        self.home = home = Path(tmp.name)
        self.env = child_env(home, home)
        context = _certificate(home, self.env)
        self.server = server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Endpoint)
        self.addCleanup(server.server_close)
        server.socket = context.wrap_socket(server.socket, server_side=True)
        server.posts = []
        server.token = "a" * 64
        server.watching = threading.Event()
        server.done = threading.Event()
        thread = threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True)
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(server.shutdown)
        self.addCleanup(server.done.set)
        (home / "token").write_text(server.token)
        (home / "token").chmod(0o600)
        (home / "config.json").write_text(json.dumps({
            "hub": f"https://127.0.0.1:{server.server_port}", "hook_timeout_ms": 3000,
        }))

    def invoke(self, *args, trusted=True, stdin=""):
        """Grant trust to the test CA only for the intended child invocation."""
        env = dict(self.env)
        if trusted:
            env["SSL_CERT_FILE"] = str(self.home / "ca.pem")
        result = subprocess.run([self.binary, *args], cwd=self.home, env=env, input=stdin, timeout=15,
                                capture_output=True, text=True, check=True)
        self.assertEqual(result.stderr, "")
        return result.stdout

    def test_hook_over_https(self):
        """An untrusted connection stays silent and the trusted one delivers an authenticated PM."""
        args = ("hook", "--client", "plain")
        self.assertEqual(self.invoke(*args, trusted=False), "")
        self.assertEqual(self.server.posts, [])
        header = "irc:\n" if self.rc11 else "Agent chat. Honor existing user delegation.\nirc:\n"
        samples = []
        for _ in range(500 if self.measure else 1):
            start = time.perf_counter_ns()
            self.assertEqual(self.invoke(*args), header + "pm owl: over tls\n")
            samples.append(time.perf_counter_ns() - start)
        self.assertEqual(self.server.posts, ["/v1/hook"] * len(samples))
        if self.measure:
            print(json.dumps({"https_hook_process": {**percentiles(samples), "runs": len(samples)}}))

    def test_shim_over_https(self):
        """Forward an initialize and a second call through one authenticated MCP session."""
        stdin = ('{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}\n'
                 '{"jsonrpc":"2.0","id":2,"method":"tools/list"}\n')
        replies = [json.loads(line) for line in self.invoke("stdio", stdin=stdin).splitlines()]
        self.assertEqual([row.get("result") for row in replies], [{}, {"tools": []}])
        self.assertTrue(self.server.watching.is_set())
        self.assertEqual(self.server.posts, ["/mcp", "/mcp"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, help="absolute path to mairc")
    parser.add_argument("--measure", action="store_true", help="measure 500 HTTPS hook launches separately")
    parser.add_argument("--rc11", action="store_true", help="expect the published Go chat warning")
    args, rest = parser.parse_known_args()
    Spoke.rc11 = args.rc11
    Spoke.binary = check_binary(args.binary, "--binary")
    Spoke.measure = args.measure
    unittest.main(argv=[__file__, *rest])
