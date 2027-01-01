"""Exercise optional archive checks without a build, credentials or network."""

import hashlib
import importlib
import io
import os
import platform
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

archive = importlib.import_module("scripts.discovery-archive")
SCRIPT = Path(archive.__file__)


class DiscoveryArchiveTests(unittest.TestCase):
    """Check exact manifests, malicious members and private staging."""

    def setUp(self):
        """Create only synthetic build inputs in a disposable directory."""
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.notices = self.root / "third-party"
        self.notices.write_bytes(b"fixture notices")

    def _run(self, binary, target, out, *flags, arch="amd64"):
        return subprocess.run(
            [
                sys.executable,
                SCRIPT,
                binary,
                target,
                arch,
                "--licenses",
                self.notices,
                "--out",
                out,
                *flags,
            ],
            capture_output=True,
            check=False,
            timeout=20,
        )

    def test_repeatable_bundles(self):
        """Verify exact bytes, modes, checksum records and separate outputs."""
        for target in ("windows", "darwin", "linux"):
            windows = target == "windows"
            name = "mairc-discovery.exe" if windows else "mairc-discovery"
            binary = self.root / name
            binary.write_bytes(b"fixture")
            binary.chmod(0o755)
            stem = f"mairc-discovery_{target}_amd64"
            filename = stem + (".zip" if windows else ".tar.gz")
            sums = "SHA256SUMS." + stem
            expected = {
                name: b"fixture",
                "THIRD-PARTY.txt": b"fixture notices",
                "LICENSE": (archive.ROOT / "LICENSE").read_bytes(),
                "NOTICE": (archive.ROOT / "NOTICE").read_bytes(),
                "nostr.md": (archive.ROOT / "docs/federation/nostr.md").read_bytes(),
            }
            outputs = []
            for index in range(2):
                os.utime(binary, (1000000000 + index * 60,) * 2)
                out = self.root / f"{target}-{index}"
                result = self._run(binary, target, out)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(set(out.iterdir()), {out / filename, out / sums})
                data = (out / filename).read_bytes()
                outputs.append(data)
                digest = hashlib.sha256(data).hexdigest()
                self.assertEqual(
                    (out / sums).read_bytes(), f"{digest}  {filename}\n".encode()
                )
            self.assertEqual(*outputs)
            if windows:
                with zipfile.ZipFile(out / filename) as bundle:
                    self.assertCountEqual(bundle.namelist(), expected)
                    for member in bundle.infolist():
                        self.assertEqual(bundle.read(member), expected[member.filename])
            else:
                with tarfile.open(out / filename) as bundle:
                    self.assertCountEqual(bundle.getnames(), expected)
                    for member in bundle:
                        self.assertEqual(
                            member.mode, 0o755 if member.name == name else 0o644
                        )
                        self.assertEqual(
                            bundle.extractfile(member).read(), expected[member.name]
                        )
            self.assertNotEqual(self._run(binary, target, out).returncode, 0)
            self.assertEqual(binary.read_bytes(), b"fixture")

    def test_invalid_inputs(self):
        """Refuse empty files, symlinks and non-executable Unix helpers."""
        binary = self.root / "mairc-discovery"
        out = self.root / "out"
        binary.touch(mode=0o700)
        self.assertNotEqual(self._run(binary, "linux", out).returncode, 0)
        if os.name == "posix":
            binary.write_bytes(b"helper")
            binary.chmod(0o600)
            self.assertNotEqual(self._run(binary, "linux", out).returncode, 0)
            binary.unlink()
            binary.symlink_to(self.notices)
            self.assertNotEqual(self._run(binary, "linux", out).returncode, 0)
        self.assertFalse(out.exists())

    def test_manifest(self):
        """Reject extra, traversal, missing and same-size substituted members."""
        for windows in (False, True):
            for files in (
                {"a": b"a", "mairc": b"x"},
                {"../escape": b"x"},
                {},
                {"a": b"b"},
            ):
                with (
                    self.subTest(windows=windows, files=files),
                    tempfile.TemporaryDirectory() as root,
                ):
                    stage = Path(root) / "stage"
                    with self.assertRaises(ValueError):
                        archive._unpack(
                            archive._pack(files, windows), {"a": b"a"}, windows, stage
                        )
                    self.assertFalse((stage.parent / "escape").exists())

    def test_member_types(self):
        """Reject links, duplicates and missing executable mode before smoke."""
        name = "mairc-discovery"
        for kind in ("zip-link", "tar-link", "hardlink", "mode", "duplicate"):
            stream = io.BytesIO()
            if kind == "zip-link":
                with zipfile.ZipFile(stream, "w") as bundle:
                    entry = zipfile.ZipInfo(name)
                    entry.external_attr = (stat.S_IFLNK | 0o777) << 16
                    bundle.writestr(entry, b"x")
            else:
                with tarfile.open(fileobj=stream, mode="w:gz") as bundle:
                    member = tarfile.TarInfo(name)
                    member.mode = 0o644 if kind == "mode" else 0o755
                    member.type = {
                        "tar-link": tarfile.SYMTYPE,
                        "hardlink": tarfile.LNKTYPE,
                    }.get(kind, tarfile.REGTYPE)
                    member.linkname = "x"
                    member.size = 1
                    for _ in range(2 if kind == "duplicate" else 1):
                        bundle.addfile(member, io.BytesIO(b"x"))
            with self.subTest(kind=kind), self.assertRaises(ValueError):
                archive._unpack(
                    stream.getvalue(),
                    {name: b"x"},
                    kind == "zip-link",
                    self.root / kind,
                )

    @unittest.skipUnless(platform.system() in ("Linux", "Darwin"), "Unix fixture")
    def test_failed_process_blocks_output(self):
        """Exercise the real process harness with a refusing synthetic helper."""
        machine = platform.machine().lower()
        arch = {"x86_64": "amd64", "aarch64": "arm64"}.get(machine, machine)
        if arch not in ("arm64", "amd64"):
            self.skipTest("unsupported host")
        binary = self.root / "mairc-discovery"
        binary.write_bytes(b"#!/bin/sh\nexit 1\n")
        binary.chmod(0o700)
        out = self.root / "failed"
        result = self._run(
            binary, platform.system().lower(), out, "--native", arch=arch
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"unexpected CLI status for fingerprint", result.stderr)
        self.assertFalse(out.exists())

    def test_native_removal(self):
        """Verify the smoke receives a private unpacked binary and keeps its journal."""
        stage = self.root / "bundle"
        files = {"mairc-discovery": b"x"}
        archive._unpack(archive._pack(files, False), files, False, stage)

        def exercise(binary, home):
            self.assertEqual(binary.read_bytes(), b"x")
            self.assertEqual(home, self.root / "home")
            if os.name == "posix":
                self.assertEqual(stage.stat().st_mode & 0o777, 0o700)
                self.assertEqual(home.stat().st_mode & 0o777, 0o700)
            (home / "publisher").mkdir()
            (home / "publisher/publisher-v1.sqlite").write_bytes(b"withdrawn")

        with mock.patch.object(
            archive.runpy, "run_path", return_value={"exercise": exercise}
        ) as run:
            archive._trial(stage, files, "mairc-discovery", True)
            run.assert_called_once_with(str(archive.SMOKE))
        self.assertFalse(stage.exists())
        self.assertEqual(
            (self.root / "home/publisher/publisher-v1.sqlite").read_bytes(),
            b"withdrawn",
        )
