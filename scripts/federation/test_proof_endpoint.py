"""Exercise the proof endpoint with offline controller and process fixtures."""

import json
import shutil
import socket
import subprocess
import sys
import tempfile
import unittest
from contextlib import ExitStack
from io import BytesIO, StringIO
from pathlib import Path
from unittest.mock import patch

from scripts.federation import proof_endpoint as endpoint
from scripts.federation.test_tor_stage import _TorFixture

_PROOF_OUTPUT = b"ok connect_us=3 first_us=5 warm_us=13\n"
_NET_FIXTURE = r"""
import pathlib
import re
import signal
import sys

op, *args = sys.argv[1:]
if op == "flood":
    print("fragment" * 200)
    sys.exit(0)

profile = pathlib.Path(args[0])
key = profile / "identity.key"
if op in {"init", "peer"}:
    if op == "init" and not key.exists():
        profile.mkdir(mode=0o700)
        key.write_text(("2" if profile.name == "wrong-noise" else "1") * 52 + "\n")
        key.chmod(0o600)
    print(key.read_text(), end="")
elif op == "dial":
    address = sys.stdin.buffer.readline(100)
    assert re.fullmatch(rb"[a-z2-7]{56}\.onion:4278\n", address), "invalid payload"
    assert re.fullmatch(r"127\.0\.0\.1:[0-9]+", args[2]), "invalid listener"
    assert all(".onion" not in item for item in sys.argv), "endpoint in argv"
    if profile.name == "wrong-noise":
        print("mairc-net: yamux negotiation failed", file=sys.stderr)
        sys.exit(1)
    print("ok connect_us=3 first_us=5 warm_us=13")
elif op == "listen":
    print("ready " + args[2], flush=True)
    if (pathlib.Path.cwd() / "hold").exists():
        signal.pause()
    else:
        print("ok connect_us=3 first_us=5 warm_us=13")
"""


class EndpointTest(unittest.TestCase):
    """Check endpoint state transitions without a staged Tor or proof candidate."""

    def setUp(self):
        """Create an owned scratch tree, fake child binary and fake Tor controller."""
        temporary = tempfile.TemporaryDirectory(prefix="mairc-ep-")
        self.addCleanup(temporary.cleanup)
        self.parent = Path(temporary.name)
        self.net = self.parent / "fake-net"
        self.net.write_text(f"#!{sys.executable}\n" + _NET_FIXTURE)
        self.net.chmod(0o700)
        self.binary = Path(shutil.which("true")).resolve()
        self.root = self.parent / "profile"
        self.fixture = _TorFixture()
        shim = patch.object(endpoint.tor_stage, "_tor", self.fixture.launch)
        shim.start()
        self.addCleanup(shim.stop)

    def _dispatch(self, profile, request):
        return endpoint.tor_stage._dispatch(profile, request, endpoint._OPERATIONS)

    def _new_profile(self):
        endpoint.tor_stage._create_root(self.root)
        profile = endpoint._Endpoint(self.root, self.binary, net=self.net)
        self.addCleanup(profile.teardown)
        data = self._dispatch(profile, {"op": "prepare"})
        peer_root = self.parent / "peer"
        endpoint.tor_stage._create_root(peer_root)
        peer = endpoint.tor_stage._Stage(peer_root, self.binary)
        remote = peer.prepare(
            {
                "peer_id": "3" * 52,
                "backend_port": 20001,
                "socks_port": 20002,
                "onion_port": 4278,
            }
        )["facts"]
        self._dispatch(
            profile,
            {
                "op": "approve",
                "local_approved": data["facts"],
                "remote_observed": remote,
                "remote_approved": remote,
            },
        )
        return profile, data

    def test_prepare_and_verify(self):
        """Allocate distinct ports and compare reloaded public keys to enrolled facts."""
        profile, data = self._new_profile()
        self.assertEqual(data["facts"]["peer_id"], "1" * 52)
        self.assertEqual(data["facts"]["onion_port"], 4278)
        self.assertEqual(
            len(
                {
                    profile.ports["backend_port"],
                    profile.ports["socks_port"],
                    profile.negative_port,
                }
            ),
            3,
        )
        self.assertRegex(data["net_sha256"], r"^[0-9a-f]{64}$")
        self.assertRegex(data["tor_sha256"], r"^[0-9a-f]{64}$")
        self.assertEqual(
            self._dispatch(profile, {"op": "verify"}), {"facts": data["facts"]}
        )
        (profile.profile / "identity.key").write_text("4" * 52 + "\n")
        with self.assertRaisesRegex(
            endpoint.tor_stage._StageError, "approval_mismatch"
        ):
            self._dispatch(profile, {"op": "verify"})
        (profile.profile / "identity.key").write_text("1" * 52 + "\n")
        (profile.root / "auth.key").write_bytes(b"\x38" * 32)
        with self.assertRaisesRegex(
            endpoint.tor_stage._StageError, "approval_mismatch"
        ):
            self._dispatch(profile, {"op": "verify"})

    def test_dial_listen_receive_and_cancel(self):
        """Keep the onion on stdin and collect bounded valid results from both roles."""
        profile, _ = self._new_profile()
        with self.assertRaisesRegex(endpoint.tor_stage._StageError, "tor_not_running"):
            self._dispatch(profile, {"op": "dial"})
        self.assertEqual(self._dispatch(profile, {"op": "listen"}), {})
        self.assertEqual(
            self._dispatch(profile, {"op": "receive"}),
            {"result": "ok", "connect_us": 3, "first_us": 5, "warm_us": 13},
        )
        profile.running = ExitStack()
        self.assertEqual(
            self._dispatch(profile, {"op": "dial"}),
            {"result": "ok", "connect_us": 3, "first_us": 5, "warm_us": 13},
        )
        self.assertEqual(
            self._dispatch(profile, {"op": "dial", "wrong_key": True}),
            {"result": "yamux negotiation failed"},
        )

        (profile.scratch / "hold").touch()
        self._dispatch(profile, {"op": "listen"})
        running = profile.listener[0].process
        self._dispatch(profile, {"op": "cancel"})
        self.assertIsNotNone(running.poll())
        with self.assertRaisesRegex(
            endpoint.tor_stage._StageError, "listener_required"
        ):
            self._dispatch(profile, {"op": "receive"})

    def test_guard_and_negative_client_use_allocated_ports(self):
        """Detect queued loopback connects and provide the separate Tor probe port."""
        profile, _ = self._new_profile()
        self._dispatch(profile, {"op": "guard"})
        self.assertEqual(
            self._dispatch(profile, {"op": "guard_result"}), {"accepts": 0}
        )
        self._dispatch(profile, {"op": "guard"})
        with (
            socket.create_connection(
                ("127.0.0.1", profile.ports["backend_port"]), timeout=2
            ),
            self.assertRaisesRegex(
                endpoint.tor_stage._StageError, "guard_unexpected_connection"
            ),
        ):
            self._dispatch(profile, {"op": "guard_result"})
        with patch.object(
            endpoint.tor_stage, "_probe_socks", return_value=0xF4
        ) as probe:
            self.assertEqual(
                self._dispatch(profile, {"op": "probe_unapproved"}),
                {"socks_reply": 244},
            )
            self.assertEqual(probe.call_args.args[0], profile.negative_port)

    def test_strict_request_results_and_redaction(self):
        """Reject traffic overrides, unrecognized output and excess candidate bytes."""
        profile, _ = self._new_profile()
        source = BytesIO(
            b'{"op":"dial","host":"private-marker"}\n'
            b'{"op":"listen","pin":"private-marker"}\n'
            b'{"op":"probe_unapproved","socks_port":32000}\n'
        )
        output = StringIO()
        endpoint.tor_stage._serve(profile, source, output, self._dispatch)
        self.assertEqual(
            [json.loads(line) for line in output.getvalue().splitlines()],
            [{"ok": False, "error": "bad_request"}] * 3,
        )
        for status, stdout, stderr in (
            (0, _PROOF_OUTPUT + b"extra", b""),
            (1, _PROOF_OUTPUT, b""),
            (1, b"", b"mairc-net: peer mismatch private-marker\n"),
            (1, b"", b"mairc-net: peer mismatch\nextra\n"),
        ):
            with (
                self.subTest(status=status),
                self.assertRaisesRegex(
                    endpoint.tor_stage._StageError, "^invalid_proof_output$"
                ),
            ):
                endpoint._proof_result(status, stdout, stderr)
        with (
            profile._child(["flood"]) as proc,
            self.assertRaisesRegex(
                endpoint.tor_stage._StageError, "^invalid_proof_output$"
            ),
        ):
            proc.finish(endpoint._deadline({}, 2))

    def test_isolated_cli_teardown_and_eof(self):
        """Resolve the sibling helper in isolated mode and delete each owned root."""
        script = Path(endpoint.__file__).resolve()
        for request in (b"", b'{"op":"teardown"}\n'):
            with self.subTest(request=request):
                process = subprocess.run(
                    [
                        sys.executable,
                        "-I",
                        str(script),
                        "--root",
                        str(self.root),
                        "--tor",
                        str(self.binary),
                        "--net",
                        str(self.net),
                    ],
                    input=request,
                    capture_output=True,
                    timeout=10,
                    check=True,
                )
                self.assertEqual(process.stderr, b"")
                self.assertEqual(process.stdout, b'{"ok":true}\n' if request else b"")
                self.assertFalse(self.root.exists())

    def test_entry_point_refuses_nonprivate_input(self):
        """Reject a readable input file before creating a stage root."""
        script = Path(endpoint.__file__).resolve()
        source = self.parent / "shared-input"
        source.write_text('{"op":"teardown"}\n')
        source.chmod(0o644)
        with source.open("rb") as pipe:
            process = subprocess.run(
                [
                    sys.executable,
                    "-I",
                    str(script),
                    "--root",
                    str(self.root),
                    "--tor",
                    str(self.binary),
                    "--net",
                    str(self.net),
                ],
                stdin=pipe,
                capture_output=True,
                timeout=10,
                check=False,
            )
        self.assertEqual(process.stderr, b"")
        self.assertEqual(process.returncode, 2)
        self.assertEqual(
            json.loads(process.stdout), {"ok": False, "error": "private_ipc_required"}
        )
        self.assertFalse(self.root.exists())


if __name__ == "__main__":
    unittest.main()
