"""Exercise four-executable archives and exact staging with synthetic files."""

from contextlib import redirect_stderr
import hashlib
import io
import json
from pathlib import Path
import runpy
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, call, patch
import warnings
import zipfile

ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
PROGRAMS = {"mairc", "maircd", "mairc-net", "mairc-discovery"}
DOCUMENTS = {"LICENSE", "NOTICE", "THIRD-PARTY.txt", "skills/mairc/SKILL.md"}
TARGETS = [(platform, arch) for platform in ("linux", "darwin", "windows")
           for arch in ("amd64", "arm64")]
NOTICES = (
    b"* rusqlite 0.43.0\n* libp2p-noise 0.47.0\n* nostr 0.45.12\n"
    b"* sqlcipher-src 420.0.0\n* openssl-src 400.1.1\n"
    b"sqlcipher/LICENSE-sqlcipher\nsqlcipher/LICENSE-libtomcrypt\n"
)


def _pe(arch):
    # Minimal inert DOS, PE signature, COFF and optional header fixture.
    header = bytearray(154)
    header[:2] = b"MZ"
    header[60:64] = (128).to_bytes(4, "little")
    header[128:132] = b"PE\x00\x00"
    header[132:134] = {"amd64": b"\x64\x86", "arm64": b"\x64\xaa"}[arch]
    header[152:154] = b"\x0b\x02"
    return bytes(header)


def _elf(arch, *, image=3, entry=4096):
    # Inert ELF64 header for an executable or a static position-independent build.
    header = bytearray(64)
    header[:7] = b"\x7fELF\x02\x01\x01"
    header[16:18] = image.to_bytes(2, "little")
    header[18:20] = {"amd64": b"\x3e\x00", "arm64": b"\xb7\x00"}[arch]
    header[24:32] = entry.to_bytes(8, "little")
    return bytes(header)


def _macho(arch):
    # Minimal inert 64-bit Mach-O executable header.
    header = bytearray(32)
    header[:4] = b"\xcf\xfa\xed\xfe"
    header[4:8] = {"amd64": b"\x07\x00\x00\x01", "arm64": b"\x0c\x00\x00\x01"}[arch]
    header[12:16] = b"\x02\x00\x00\x00"
    return bytes(header)


class DaemonShutdown(unittest.TestCase):
    """Exercise lifecycle checks with a mock daemon and PID file on any host."""

    def setUp(self):
        """Simulate Windows console support without changing platform globals."""
        self.shutdown = runpy.run_path(str(SCRIPTS / "verify-release.py"))["_verify_shutdown"]
        self.platform = SimpleNamespace(name="nt")
        self.break_event = object()
        self.enterContext(patch.dict(self.shutdown.__wrapped__.__globals__, {
            "os": self.platform, "signal": SimpleNamespace(CTRL_BREAK_EVENT=self.break_event),
        }))
        self.stderr = self.enterContext(redirect_stderr(io.StringIO()))
        self.daemon = Mock(spec=subprocess.Popen)
        self.daemon.poll.return_value = None
        self.pid = Mock(spec=Path)

    def test_refuses_early_exit_even_with_success_status(self):
        """An already exited child cannot prove graceful shutdown."""
        self.daemon.poll.return_value = 0
        with self.assertRaisesRegex(RuntimeError, "exited before shutdown"):
            with self.shutdown(self.daemon, self.pid):
                pass
        self.daemon.send_signal.assert_not_called()
        self.daemon.terminate.assert_not_called()

    def test_graceful_shutdown_checks_exit_status_and_pid(self):
        """Windows console break and Unix terminate must both cleanly stop the daemon."""
        for platform in ("nt", "posix"):
            for status, pid_exists in ((0, False), (1, False), (0, True)):
                with self.subTest(platform=platform, status=status, pid_exists=pid_exists):
                    self.platform.name = platform
                    self.daemon.reset_mock()
                    self.daemon.poll.side_effect = [None, status]
                    self.daemon.wait.return_value = status
                    self.pid.exists.return_value = pid_exists
                    if status or pid_exists:
                        with self.assertRaisesRegex(RuntimeError, "did not shut down cleanly"):
                            with self.shutdown(self.daemon, self.pid):
                                pass
                    else:
                        with self.shutdown(self.daemon, self.pid):
                            pass
                    if platform == "nt":
                        self.daemon.send_signal.assert_called_once_with(self.break_event)
                        self.daemon.terminate.assert_not_called()
                        self.daemon.wait.assert_called_once_with(timeout=3)
                    else:
                        self.daemon.send_signal.assert_not_called()
                        self.daemon.terminate.assert_called_once_with()
                        self.daemon.wait.assert_called_once_with(timeout=8)
        self.assertEqual(self.stderr.getvalue(), "")

    def test_unavailable_console_break_reports_unverified_cleanup(self):
        """A runner without a console can reap the child without claiming a graceful stop."""
        self.daemon.send_signal.side_effect = OSError("no console")
        self.daemon.wait.return_value = 1
        self.pid.exists.return_value = True
        with self.shutdown(self.daemon, self.pid):
            pass
        self.daemon.terminate.assert_called_once_with()
        self.daemon.wait.assert_called_once_with(timeout=8)
        self.assertIn("Windows daemon shutdown unverified", self.stderr.getvalue())
        self.assertIn("Forced cleanup completed", self.stderr.getvalue())

    def test_exit_while_sending_console_break_is_still_an_error(self):
        """An early exit must not be mistaken for missing console support."""
        self.daemon.poll.side_effect = [None, 0, 0]
        self.daemon.send_signal.side_effect = OSError("process exited")
        with self.assertRaisesRegex(RuntimeError, "exited before shutdown"):
            with self.shutdown(self.daemon, self.pid):
                pass
        self.daemon.terminate.assert_not_called()
        self.assertEqual(self.stderr.getvalue(), "")

    def test_delivered_console_break_timeout_fails_and_has_bounded_cleanup(self):
        """A successful signal request still requires timely graceful exit."""
        timeout = subprocess.TimeoutExpired("maircd.exe", 3)
        self.daemon.wait.side_effect = [timeout, subprocess.TimeoutExpired("maircd.exe", 8), 1]
        with self.assertRaises(subprocess.TimeoutExpired) as caught:
            with self.shutdown(self.daemon, self.pid):
                pass
        self.assertIs(caught.exception, timeout)
        self.daemon.terminate.assert_called_once_with()
        self.daemon.kill.assert_called_once_with()
        self.assertEqual(self.daemon.wait.call_args_list, [call(timeout=3), call(timeout=8), call(timeout=5)])
        self.assertEqual(self.stderr.getvalue(), "")

    def test_cleanup_failure_preserves_the_primary_smoke_failure(self):
        """Evidence from a failed smoke test survives a cleanup error."""
        error = ValueError("smoke failed")
        self.daemon.terminate.side_effect = OSError("cleanup failed")
        with self.assertRaises(ValueError) as caught:
            with self.shutdown(self.daemon, self.pid):
                raise error
        self.assertIs(caught.exception, error)
        self.assertEqual(error.__notes__, ["verification daemon cleanup failed"])


class RustArchive(unittest.TestCase):
    """Package dummy executable bytes and reject malformed release artifacts."""

    def setUp(self):
        """Allocate an isolated staging directory and license fixture."""
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.out = self.root / "dist"
        self.notices = self.root / "notices.txt"
        self.notices.write_bytes(NOTICES)

    def _run(self, script, *args):
        return subprocess.run([sys.executable, SCRIPTS / script, *args],
                              capture_output=True, encoding="utf-8", check=False)

    def _success(self, result):
        self.assertEqual(result.returncode, 0, result.stderr)

    def _build_outputs(self, platform, arch="amd64"):
        target = self.root / platform
        target.mkdir(exist_ok=True)
        suffix = ".exe" if platform == "windows" else ""
        for name in PROGRAMS:
            executable = target / (name + suffix)
            if suffix:
                executable.write_bytes(_pe(arch))
            elif platform == "darwin":
                executable.write_bytes(_macho(arch))
            else:
                executable.write_bytes(_elf(arch, image=2 if name == "mairc" else 3))
            executable.chmod(0o755)
        return target / ("mairc" + suffix)

    def _archive(self, platform, arch, binary=None):
        if binary is None:
            binary = self._build_outputs(platform, arch)
        return self._run("rust-archive.py", binary, platform, arch,
                         "--licenses", self.notices, "--out", self.out)

    def _manifest(self):
        python = tomllib.loads((ROOT / "sdk/python/pyproject.toml").read_text(encoding="utf-8"))
        npm = json.loads((ROOT / "sdk/typescript/package.json").read_text(encoding="utf-8"))
        sdk = [f"mairc-{python['project']['version']}-py3-none-any.whl", f"mairc-{npm['version']}.tgz"]
        lines = []
        for name in sdk:
            fake = self.out / name
            fake.write_bytes(b"dummy SDK")
            lines.append(f"{hashlib.sha256(fake.read_bytes()).hexdigest()}  {name}\n")
        (self.out / "SHA256SUMS.sdk").write_bytes("".join(lines).encode())
        manifest = self.out / "SHA256SUMS"
        entries = [line for shard in self.out.glob("SHA256SUMS.*")
                   for line in shard.read_bytes().splitlines(keepends=True)]
        manifest.write_bytes(b"".join(sorted(entries)))
        return manifest

    def test_version_checks_both_workspace_members(self):
        """Stop before building when a sibling manifest or locked version is stale."""
        main = runpy.run_path(str(SCRIPTS / "check-release-version.py"))["main"]
        version, stale = "1.2.3-rc1", "1.2.2"
        (self.root / "plugin.json").write_text(json.dumps({"version": version}))
        net = self.root / "crates/mairc-net"
        net.mkdir(parents=True)
        for changed in ("none", "mairc manifest", "mairc lock", "mairc-net manifest", "mairc-net lock"):
            with self.subTest(changed=changed), patch.dict(main.__globals__, {"ROOT": self.root}), \
                    patch.object(sys, "argv", ["check-release-version.py", "v" + version]):
                entries = []
                for name, root in [("mairc", self.root), ("mairc-net", net)]:
                    cargo = stale if changed == name + " manifest" else version
                    locked = stale if changed == name + " lock" else version
                    (root / "Cargo.toml").write_text(f'[package]\nname="{name}"\nversion="{cargo}"\n')
                    entries.append(f'[[package]]\nname="{name}"\nversion="{locked}"\n')
                (self.root / "Cargo.lock").write_text("".join(entries))
                if changed == "none":
                    with patch("builtins.print"):
                        main()
                else:
                    with self.assertRaisesRegex(SystemExit, "versions differ"):
                        main()

    def test_native_feature_checks_require_both_programs(self):
        """Exercise the daemon with SQLCipher and run the discovery CLI in isolation."""
        exercise = runpy.run_path(str(SCRIPTS / "verify-release.py"))["_exercise_features"]
        binary = self.root / "mairc"
        daemon = self.root / "maircd"
        helper = self.root / "mairc-discovery"
        with patch("subprocess.run") as run:
            exercise(binary, daemon, helper, True)
            self.assertEqual(run.call_count, 2)
            first, second = run.call_args_list
            self.assertEqual(first.args[0][-5:], ["--binary", binary, "--daemon", daemon,
                                                 "--disposable-windows-runner"])
            self.assertEqual(second.args[0][-2:], [ROOT / "src/bin/discovery/process.py", helper])
            self.assertTrue(first.kwargs["check"] and second.kwargs["check"])
        with patch("subprocess.run", side_effect=subprocess.CalledProcessError(1, "fixture")):
            with self.assertRaises(subprocess.CalledProcessError):
                exercise(binary, daemon, helper, False)

    def test_every_target_contains_four_named_executables(self):
        """All target layouts and their checksum shards are staged exactly."""
        for platform, arch in TARGETS:
            with self.subTest(platform=platform, arch=arch):
                self._success(self._archive(platform, arch))
                windows = platform == "windows"
                stem = f"mairc_{platform}_{arch}"
                path = self.out / (stem + (".zip" if windows else ".tar.gz"))
                if windows:
                    with zipfile.ZipFile(path) as archive:
                        self.assertEqual(set(archive.namelist()),
                                         DOCUMENTS | {name + ".exe" for name in PROGRAMS})
                else:
                    with tarfile.open(path, "r:gz") as archive:
                        self.assertEqual(set(archive.getnames()), DOCUMENTS | PROGRAMS)
                expected = f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.name}\n"
                self.assertEqual((self.out / f"SHA256SUMS.{stem}").read_bytes(), expected.encode())
        manifest = self._manifest()
        command = ("check-release-assets.py", manifest, "--files")
        self._success(self._run(*command))

        checksum = self.out / "SHA256SUMS.mairc_linux_amd64"
        original = checksum.read_bytes()
        for variant in (b"", original * 2, b"0" * 64 + original[64:]):
            checksum.write_bytes(variant)
            self.assertNotEqual(self._run(*command).returncode, 0)
        checksum.write_bytes(original)
        candidate = self.out / "mairc_linux_amd64.tar.gz"
        raw = candidate.read_bytes()
        candidate.write_bytes(raw + b"extra")
        self.assertNotEqual(self._run(*command).returncode, 0)
        candidate.unlink()
        self.assertNotEqual(self._run(*command).returncode, 0)
        candidate.write_bytes(raw)
        unexpected = self.out / "mairc-copy.zip"
        unexpected.write_bytes(b"extra")
        self.assertNotEqual(self._run(*command).returncode, 0)
        unexpected.unlink()

        original = manifest.read_bytes()
        first, remaining = original.split(b"\n", 1)
        for variant in (remaining, first + b"\n" + original, original + b"0" * 64 + b"  mairc-copy.zip\n"):
            manifest.write_bytes(variant)
            self.assertNotEqual(self._run(*command).returncode, 0)

        mac = "mairc_darwin_arm64.tar.gz"
        (self.out / mac).unlink()
        (self.out / "SHA256SUMS.mairc_darwin_arm64").unlink()
        manifest.write_bytes(b"".join(line for line in original.splitlines(keepends=True)
                                      if not line.endswith(mac.encode() + b"\n")))
        self.assertNotEqual(self._run(*command).returncode, 0)
        self._success(self._run(*command, "--omit-mac", "arm64"))

    def test_windows_architecture_is_verified_for_each_sibling_before_smoke(self):
        """An emulatable x64 program must never pass as a native ARM64 helper."""
        for name in sorted(PROGRAMS):
            for invalid in (_pe("amd64"), _pe("arm64")[:-1], b"not a PE"):
                with self.subTest(name=name, size=len(invalid)):
                    binary = self._build_outputs("windows", "arm64")
                    binary.with_name(name + ".exe").write_bytes(invalid)
                    result = self._archive("windows", "arm64", binary)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(name + ".exe", result.stderr)
                    self.assertFalse((self.out / "mairc_windows_arm64.zip").exists())

    def test_darwin_architecture_is_verified_for_each_sibling_before_smoke(self):
        """Reject a wrong CPU, truncated header or library in any archive position."""
        library = bytearray(_macho("arm64"))
        library[12] = 6
        for name in sorted(PROGRAMS):
            for label, invalid in [("wrong CPU", _macho("amd64")),
                                   ("short header", _macho("arm64")[:-1]),
                                   ("dynamic library", library)]:
                with self.subTest(name=name, variant=label):
                    binary = self._build_outputs("darwin", "arm64")
                    binary.with_name(name).write_bytes(invalid)
                    result = self._archive("darwin", "arm64", binary)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(f"expected arm64 Mach-O executable in {name}", result.stderr)
                    self.assertFalse((self.out / "mairc_darwin_arm64.tar.gz").exists())

    def test_darwin_linkage_rejects_dynamic_sqlite_even_in_system_paths(self):
        """Apply the workflow's linkage check to sample otool output."""
        listing = self.root / "linkage.txt"
        imports = ["/usr/lib/libSystem.B.dylib",
                   "/System/Library/Frameworks/Security.framework/Versions/A/Security"]
        for extra, error in [(None, None),
                             ("/usr/lib/libsqlite3.dylib", "dynamic SQLite dependency"),
                             ("/System/Library/Frameworks/SQLite.framework/SQLite",
                              "dynamic SQLite dependency"),
                             ("/usr/lib/libsqlcipher.dylib", "dynamic codec dependency"),
                             ("/usr/lib/libssl.3.dylib", "dynamic codec dependency"),
                             ("/usr/lib/libcrypto.3.dylib", "dynamic codec dependency"),
                             ("@rpath/libexample.dylib", "non-system macOS dependency"),
                             ("/usr/lib/../../opt/local/lib/libexample.dylib", "non-system macOS dependency"),
                             ("/System/Library/SDK (archived)/../../../opt/local/lib/libexample.dylib",
                              "non-system macOS dependency")]:
            with self.subTest(extra=extra):
                dependencies = [*imports, extra] if extra is not None else imports
                listing.write_text("maircd:\n" + "".join(
                    f"\t{name} (compatibility version 1.0.0, current version 1.0.0)\n"
                    for name in dependencies
                ), encoding="utf-8")
                result = self._run("check-release-assets.py", "--darwin-linkage", listing)
                if error is None:
                    self._success(result)
                else:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(error, result.stderr)

    def test_windows_smoke_requires_stable_identity_and_matching_ready_frame(self):
        """The helper must reload the same identity and start its local controller."""
        exercise = runpy.run_path(str(SCRIPTS / "verify-release.py"))["_exercise_network"]
        for peer, ready, success in [
            ("Peer1", "Peer1", True),
            ("Peer2", "Peer1", False),
            ("Peer1", "Peer2", False),
        ]:
            event = json.dumps({"op": "ready", "listen": "127.0.0.1:4900", "peer": ready})
            results = [
                subprocess.CompletedProcess([], 0, "Peer1\n", ""),
                subprocess.CompletedProcess([], 0, peer, ""),
                subprocess.CompletedProcess([], 0, event, ""),
            ]
            with (self.subTest(peer=peer, ready=ready),
                  patch.dict(exercise.__globals__, {"os": SimpleNamespace(name="nt")}),
                  patch.object(subprocess, "run", side_effect=results) as run):
                if success:
                    exercise(self.root / "mairc-net.exe", self.root, {})
                    self.assertEqual([c.args[0][1] for c in run.call_args_list], ["init", "peer", "hub"])
                else:
                    with self.assertRaises(ValueError):
                        exercise(self.root / "mairc-net.exe", self.root, {})

    def test_linux_requires_matching_elf_for_each_executable(self):
        """Check Linux targets independently of host emulation or executable mode."""
        for name in PROGRAMS:
            for label, invalid in [("wrong CPU", _elf("amd64")), ("object", _elf("arm64", image=1)),
                                   ("short header", _elf("arm64")[:-1]), ("no entry", _elf("arm64", entry=0))]:
                with self.subTest(program=name, reason=label):
                    binary = self._build_outputs("linux", "arm64")
                    binary.with_name(name).write_bytes(invalid)
                    result = self._archive("linux", "arm64", binary)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(f"expected arm64 ELF executable in {name}", result.stderr)
                    self.assertFalse((self.out / "mairc_linux_arm64.tar.gz").exists())

    def test_unix_archive_rejects_missing_executable_mode(self):
        """Tar members need owner execute permission on every host."""
        path = self.root / "mairc_linux_amd64.tar.gz"
        with tarfile.open(path, "w:gz") as bundle:
            for name in sorted(DOCUMENTS | PROGRAMS):
                member = tarfile.TarInfo(name)
                member.mode = 0o644 if name == "mairc" else 0o755
                member.size = self.notices.stat().st_size
                with self.notices.open("rb") as source:
                    bundle.addfile(member, source)
        result = self._run("check-release-assets.py", "--archive", path)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("invalid tar member mairc", result.stderr)

    def test_missing_discovery_or_database_notices_blocks_packaging(self):
        """Refuse a bundle with stale notices from a smaller build."""
        for name in (b"nostr", b"sqlcipher-src", b"openssl-src", b"LICENSE-sqlcipher", b"LICENSE-libtomcrypt"):
            with self.subTest(license=name):
                self.notices.write_bytes(NOTICES.replace(name, b"omitted"))
                result = self._archive("linux", "amd64")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("incomplete cargo-about notices", result.stderr)

    def test_missing_executable_blocks_packaging(self):
        """Every sibling executable must be present before packaging."""
        for missing in ("maircd", "mairc-net", "mairc-discovery"):
            with self.subTest(program=missing):
                binary = self._build_outputs("linux")
                binary.with_name(missing).unlink()
                result = self._archive("linux", "amd64", binary)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(missing, result.stderr)
                self.assertFalse((self.out / "mairc_linux_amd64.tar.gz").exists())

    def test_collector_rejects_archive_collision_before_flattening(self):
        """No candidate can silently overwrite bytes from a separate artifact."""
        artifacts = self.root / "downloads"
        one = artifacts / "dist-linux-amd64"
        two = artifacts / "dist-linux-arm64"
        one.mkdir(parents=True)
        two.mkdir()
        name = "mairc_linux_amd64.tar.gz"
        (one / name).write_bytes(b"original")
        (two / name).write_bytes(b"duplicate")
        command = ("check-release-assets.py", "--collect", artifacts, self.out)
        result = self._run(*command)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("duplicate artifact file", result.stderr)
        self.assertFalse(self.out.exists())
        (two / name).rename(two / "mairc_linux_arm64.tar.gz")
        self._success(self._run(*command))
        self.assertEqual((self.out / name).read_bytes(), b"original")

    def test_member_validation_rejects_bad_zip_layouts(self):
        """Reject missing, duplicate, extra, empty, or non-regular executable entries."""
        path = self.root / "mairc_windows_arm64.zip"
        baseline = sorted(DOCUMENTS | {name + ".exe" for name in PROGRAMS})
        variants = [
            ([name for name in baseline if name != "maircd.exe"], None, "missing, duplicate or unexpected member"),
            (baseline + ["helper.exe"], None, "missing, duplicate or unexpected member"),
            (baseline, "mairc-net.exe", "invalid ZIP member mairc-net.exe"),
        ]
        for names, empty, error in variants:
            with self.subTest(names=names, empty=empty):
                with zipfile.ZipFile(path, "w") as bundle:
                    for name in names:
                        value = _pe("arm64") if name.endswith(".exe") else NOTICES
                        bundle.writestr(name, b"" if name == empty else value)
                result = self._run("check-release-assets.py", "--archive", path)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(error, result.stderr)

        with zipfile.ZipFile(path, "w") as bundle:
            for name in baseline:
                member = zipfile.ZipInfo(name)
                if name == "maircd.exe":
                    member.create_system = 3
                    member.external_attr = (stat.S_IFLNK | 0o777) << 16
                bundle.writestr(member, NOTICES)
        self.assertIn("invalid ZIP member maircd.exe",
                      self._run("check-release-assets.py", "--archive", path).stderr)

        with zipfile.ZipFile(path, "w") as bundle:
            for name in baseline:
                bundle.writestr(name, NOTICES)
            with warnings.catch_warnings():
                warnings.simplefilter("ignore", UserWarning)
                bundle.writestr("maircd.exe", b"duplicate")
        self.assertIn("duplicate", self._run("check-release-assets.py", "--archive", path).stderr)

    def test_zip_rejects_names_that_zipfile_truncates(self):
        """Enforce the raw member name when ZIP readers truncate at a NUL byte."""
        path = self.root / "mairc_windows_arm64.zip"
        with zipfile.ZipFile(path, "w") as bundle:
            for name in sorted(DOCUMENTS):
                bundle.writestr(name, NOTICES)
            for name in sorted(PROGRAMS):
                member = "maircd.exe!shadow" if name == "maircd" else name + ".exe"
                bundle.writestr(member, _pe("arm64"))
        contents = path.read_bytes()
        self.assertEqual(contents.count(b"maircd.exe!shadow"), 2)
        path.write_bytes(contents.replace(b"maircd.exe!shadow", b"maircd.exe\x00shadow"))
        result = self._run("check-release-assets.py", "--archive", path)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("invalid ZIP member maircd.exe", result.stderr)


if __name__ == "__main__":
    unittest.main()
