"""Exercise private Tor staging profiles with offline process and SOCKS fixtures."""

import base64
import json
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from contextlib import contextmanager
from io import BytesIO, StringIO
from pathlib import Path
from unittest.mock import patch

from scripts.federation import tor_stage as stage


class _ControlFixture:
    def __init__(self, fixture, options):
        self.fixture = fixture
        self.options = options
        self.commands = []

    def command(self, command, _deadline, **_options):
        self.commands.append(command)
        if command.startswith(b"ADD_ONION "):
            key = command.split()[1]
            if key == b"NEW:ED25519-V3":
                index = len(self.fixture.keys) + 1
                key = b"ED25519-V3:" + base64.b64encode(bytes([index]) * 64)
                stem = bytes([96 + index]) * 56
                self.fixture.keys[key] = stem
                return {b"ServiceID": stem, b"PrivateKey": key}
            return {b"ServiceID": self.fixture.keys[key]}
        if command == b"GETCONF DisableNetwork":
            return {b"DisableNetwork": b"1"}
        if command == b"GETINFO status/bootstrap-phase":
            if self.fixture.bootstrap_error:
                raise stage._StageError("deadline_expired")
            return {
                b"status/bootstrap-phase": b"NOTICE BOOTSTRAP PROGRESS=100 TAG=done"
            }
        if command == b"GETINFO net/listeners/socks":
            active = b"SETCONF DisableNetwork=0" in self.commands
            return {
                b"net/listeners/socks": (
                    f'"127.0.0.1:{self.options["socks_port"]}"'.encode()
                    if active
                    else b""
                )
            }
        if command == b"SETCONF DisableNetwork=0":
            return {}
        raise AssertionError("unexpected controller command")


class _TorFixture:
    def __init__(self):
        self.children = []
        self.closed = []
        self.keys = {}
        self.bootstrap_error = False

    @contextmanager
    def launch(self, _binary, _root, _deadline, **options):
        control = _ControlFixture(self, options)
        self.children.append(control)
        try:
            yield control
        finally:
            self.closed.append(control)


class StageTest(unittest.TestCase):
    """Check the local state machine without executing Tor."""

    def setUp(self):
        """Create private roots and substitute a deterministic Tor control channel."""
        directory = tempfile.TemporaryDirectory(prefix="mairc-stg-")
        self.addCleanup(directory.cleanup)
        self.parent = Path(directory.name)
        self.tor = _TorFixture()
        interceptor = patch.object(stage, "_tor", self.tor.launch)
        interceptor.start()
        self.addCleanup(interceptor.stop)

    def _new(self, index):
        root = self.parent / f"stage-{index}"
        stage._create_root(root)
        profile = stage._Stage(root, Path("/unused/tor"))
        response = stage._dispatch(
            profile,
            {
                "op": "prepare",
                "peer_id": str(index) * 52,
                "backend_port": 25000 + index,
                "socks_port": 26000 + index,
                "onion_port": 27000 + index,
            },
        )
        return profile, response["facts"]

    @staticmethod
    def _approve(profile, local, remote):
        stage._dispatch(
            profile,
            {
                "op": "approve",
                "local_approved": local,
                "remote_observed": remote,
                "remote_approved": remote,
            },
        )

    def test_private_paths_modes_and_independent_identities(self):
        """Reject unsafe roots and create distinct onion, authorization and Noise IDs."""
        first, local = self._new(1)
        _, remote = self._new(2)
        for field in ("peer_id", "auth_public_key", "onion"):
            self.assertNotEqual(local[field], remote[field])
        self.assertEqual(stat.S_IMODE(first.root.stat().st_mode), 0o700)
        for key in ("auth.key", "onion.key"):
            self.assertEqual(stat.S_IMODE((first.root / key).stat().st_mode), 0o600)
        exposed = self.parent / "exposed"
        exposed.mkdir(mode=0o755)
        exposed.chmod(0o755)
        linked = self.parent / "linked"
        linked.symlink_to(first.root, target_is_directory=True)
        for path in (
            Path("relative"),
            exposed / "child",
            linked / "child",
            first.root / "a b",
        ):
            with (
                self.subTest(path=path.name),
                self.assertRaisesRegex(stage._StageError, "unsafe_path"),
            ):
                stage._create_root(path)
        with self.assertRaises(FileExistsError):
            stage._create_root(first.root)

    def test_approval_and_rotation(self):
        """Require matching facts and reapproval after replacing only the onion key."""
        profile, local = self._new(1)
        _, remote = self._new(2)
        with self.assertRaisesRegex(stage._StageError, "approval_required"):
            stage._dispatch(profile, {"op": "start"})
        with self.assertRaisesRegex(stage._StageError, "identities_not_independent"):
            self._approve(profile, local, local)
        self._approve(profile, local, remote)
        with self.assertRaisesRegex(stage._StageError, "approval_mismatch"):
            stage._dispatch(
                profile,
                {
                    "op": "approve",
                    "local_approved": local,
                    "remote_observed": remote,
                    "remote_approved": {**remote, "onion_port": 3},
                },
            )
        with self.assertRaisesRegex(stage._StageError, "approval_required"):
            stage._dispatch(profile, {"op": "start"})
        self._approve(profile, local, remote)
        rotated = stage._dispatch(profile, {"op": "rotate"})["facts"]
        self.assertEqual(rotated["peer_id"], local["peer_id"])
        self.assertEqual(rotated["auth_public_key"], local["auth_public_key"])
        self.assertNotEqual(rotated["onion"], local["onion"])
        with self.assertRaisesRegex(stage._StageError, "approval_required"):
            stage._dispatch(profile, {"op": "start"})
        with self.assertRaisesRegex(stage._StageError, "approval_mismatch"):
            self._approve(profile, local, remote)

    def test_service_installation_precedes_network(self):
        """Install exact v3 authorization before enabling Tor networking."""
        profile, local = self._new(1)
        _, remote = self._new(2)
        self._approve(profile, local, remote)
        stage._dispatch(profile, {"op": "check_offline"})
        checked = self.tor.children[-1]
        self.assertFalse(checked.options["publish"])
        self.assertIn(checked, self.tor.closed)
        self.assertNotIn(b"SETCONF DisableNetwork=0", checked.commands)

        stage._dispatch(profile, {"op": "start"})
        running = self.tor.children[-1]
        service, enabled = running.commands[:2]
        self.assertIn(b" Flags=V3Auth,DiscardPK Port=27001,127.0.0.1:25001 ", service)
        self.assertTrue(
            service.endswith(b" ClientAuthV3=" + remote["auth_public_key"].encode())
        )
        self.assertEqual(enabled, b"SETCONF DisableNetwork=0")
        auth_key = stage._b32((profile.root / "auth.key").read_bytes())
        self.assertEqual(
            running.options["client_auth"],
            f"{remote['onion'][:-6]}:descriptor:x25519:{auth_key}\n".encode(),
        )
        stage._dispatch(profile, {"op": "stop"})
        self.assertIn(running, self.tor.closed)
        self.assertTrue((profile.root / "onion.key").exists())

    def test_failure_and_teardown(self):
        """Close the child on a readiness failure and delete only the owned profile."""
        profile, local = self._new(1)
        other, remote = self._new(2)
        self._approve(profile, local, remote)
        (profile.root / "onion.key").chmod(0o644)
        with self.assertRaisesRegex(stage._StageError, "unsafe_path"):
            stage._dispatch(profile, {"op": "start"})
        (profile.root / "onion.key").chmod(0o600)
        self.tor.bootstrap_error = True
        with self.assertRaisesRegex(stage._StageError, "deadline_expired"):
            stage._dispatch(profile, {"op": "start"})
        self.assertIn(self.tor.children[-1], self.tor.closed)
        self.assertIsNone(profile.running)
        self.tor.bootstrap_error = False
        stage._dispatch(profile, {"op": "start"})
        stage._dispatch(profile, {"op": "teardown"})
        profile.teardown()
        self.assertIn(self.tor.children[-1], self.tor.closed)
        self.assertFalse(profile.root.exists())
        self.assertTrue(other.root.is_dir())

    def test_unapproved_client_receives_explicit_refusal(self):
        """Use a separate keyless Tor and treat only F4 as proof of missing authorization."""
        profile, local = self._new(1)
        _, remote = self._new(2)
        self._approve(profile, local, remote)
        request = {"op": "probe_unapproved", "socks_port": 26003}
        for code in (0x00, 0xF0, 0xF4, 0xF5):
            with (
                self.subTest(code=code),
                patch.object(stage, "_probe_socks", return_value=code) as probe,
            ):
                if code == 0xF4:
                    self.assertEqual(
                        stage._dispatch(profile, request), {"socks_reply": 244}
                    )
                else:
                    with self.assertRaisesRegex(
                        stage._StageError, "authorization_refusal_unconfirmed"
                    ):
                        stage._dispatch(profile, request)
                self.assertEqual(probe.call_args.args[:2], (26003, remote))
                client = self.tor.children[-1]
                self.assertNotIn("client_auth", client.options)
                self.assertFalse(
                    any(command.startswith(b"ADD_ONION") for command in client.commands)
                )
                self.assertIn(client, self.tor.closed)

    def test_private_protocol_and_redacted_failures(self):
        """Replace malformed requests and operational failures with fixed error codes."""
        profile, local = self._new(1)
        _, remote = self._new(2)
        self._approve(profile, local, remote)
        marker = b"internal-diagnostic-marker"
        source = BytesIO(
            b'{"op":"start","unexpected":"' + marker + b'"}\n'
            b'{"op":"stop","op":"start"}\n'
            b'{"op":"start"}\n'
        )
        output = StringIO()
        with patch.object(stage, "_tor", side_effect=OSError(marker.decode())):
            stage._serve(profile, source, output)
        self.assertEqual(
            [json.loads(line) for line in output.getvalue().splitlines()],
            [
                {"ok": False, "error": "bad_request"},
                {"ok": False, "error": "bad_request"},
                {"ok": False, "error": "io_failed"},
            ],
        )


class FixtureTest(unittest.TestCase):
    """Validate Tor config, wire framing and the stdio entry point offline."""

    def test_config_and_verification_cleanup(self):
        """Require loopback-only listeners and check config before a child can start."""
        with tempfile.TemporaryDirectory(prefix="mairc-stg-") as temporary:
            root = Path(temporary)

            def reject_config(command, **launch):
                self.assertIn("--verify-config", command)
                self.assertEqual(launch["stderr"], subprocess.DEVNULL)
                self.assertTrue((Path(launch["env"]["HOME"])).is_relative_to(root))
                defaults, config = Path(command[2]), Path(command[4])
                self.assertEqual(defaults.read_bytes(), b"")
                expected = {
                    "ControlPort 0",
                    "SocksPort 127.0.0.1:25123 OnionTrafficOnly ExtendedErrors",
                    "CookieAuthentication 1",
                    "DisableNetwork 1",
                    "PublishHidServDescriptors 0",
                }
                body = config.read_text()
                self.assertTrue(expected <= set(body.splitlines()))
                self.assertNotRegex(body, r"(?m)^(OR|Dir|DNS|Trans)Port\b")
                values = dict(line.split(maxsplit=1) for line in body.splitlines())
                self.assertTrue(Path(values["ControlSocket"]).is_relative_to(root))
                return subprocess.CompletedProcess(command, 1)

            with (
                patch.object(stage.subprocess, "run", side_effect=reject_config),
                patch.object(stage.subprocess, "Popen") as start,
            ):
                with (
                    self.assertRaisesRegex(stage._StageError, "tor_config_invalid"),
                    stage._tor(
                        Path("/unused/tor"),
                        root,
                        stage._deadline({}, 1),
                        socks_port=25123,
                    ),
                ):
                    self.fail("invalid configuration started a child")
                start.assert_not_called()
            self.assertEqual(list(root.iterdir()), [])

    def test_socks_passes_domain_and_reads_complete_reply(self):
        """Build a SOCKS5 domain request and reject a truncated denial response."""

        class SocksFixture:
            def __init__(self, reply):
                self.incoming = bytearray(reply)
                self.sent = []

            def __enter__(self):
                return self

            def __exit__(self, *_exception):
                pass

            def settimeout(self, _seconds):
                pass

            def connect(self, endpoint):
                self.endpoint = endpoint

            def sendall(self, data):
                self.sent.append(data)

            def recv(self, count):
                size = min(count, 2)
                result, self.incoming = self.incoming[:size], self.incoming[size:]
                return bytes(result)

        onion = "a" * 56 + ".onion"
        facts = {"onion": onion, "onion_port": 443}
        reply = b"\x05\x00\x05\xf4\x00\x01" + b"\x00" * 6
        fixture = SocksFixture(reply)
        with patch.object(stage.socket, "socket", return_value=fixture):
            self.assertEqual(
                stage._probe_socks(25234, facts, stage._deadline({}, 1)), 0xF4
            )
        self.assertEqual(fixture.endpoint, ("127.0.0.1", 25234))
        self.assertEqual(
            fixture.sent,
            [
                b"\x05\x01\x00",
                b"\x05\x01\x00\x03\x3e" + onion.encode() + b"\x01\xbb",
            ],
        )
        with (
            patch.object(stage.socket, "socket", return_value=SocksFixture(reply[:-1])),
            self.assertRaisesRegex(stage._StageError, "invalid_socks_reply"),
        ):
            stage._probe_socks(25234, facts, stage._deadline({}, 1))

    def test_entry_point_teardown_and_eof(self):
        """Report completion over pipes and clean the owned profile on explicit or implicit exit."""
        script = Path(stage.__file__).resolve()
        binary = Path(shutil.which("true")).resolve()
        for request in (b"", b'{"op":"teardown"}\n'):
            with (
                self.subTest(request=request),
                tempfile.TemporaryDirectory() as temporary,
            ):
                root = Path(temporary) / "profile"
                process = subprocess.run(
                    [
                        sys.executable,
                        "-I",
                        str(script),
                        "--root",
                        str(root),
                        "--tor",
                        str(binary),
                    ],
                    input=request,
                    capture_output=True,
                    timeout=10,
                    check=True,
                )
                self.assertEqual(process.stderr, b"")
                self.assertEqual(process.stdout, b'{"ok":true}\n' if request else b"")
                self.assertFalse(root.exists())


if __name__ == "__main__":
    unittest.main()
