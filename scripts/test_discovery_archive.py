"""Exercise optional archive checks without a build, credentials or network."""

import hashlib
import importlib
import io
import json
import os
import platform
import sqlite3
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from contextlib import closing
from pathlib import Path
from unittest import mock

archive = importlib.import_module("scripts.discovery-archive")
SCRIPT = Path(archive.__file__)
process = importlib.import_module("src.bin.discovery.process")
NOTICES = (
    b"* nostr 0.45.12\n* tokio-tungstenite 0.29.0\n* rusqlite 0.43.0\n"
    b"secp256k1-sys 0.10.1 / depend/secp256k1/COPYING\n"
)


class DiscoveryArchiveTests(unittest.TestCase):
    """Check exact manifests, malicious members and private staging."""

    def setUp(self):
        """Create only synthetic build inputs in a disposable directory."""
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve() / "trial #1"
        self.root.mkdir()
        self.notices = self.root / "third-party"
        self.notices.write_bytes(NOTICES)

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
            for arch in ("amd64", "arm64"):
                with self.subTest(target=target, arch=arch):
                    self._bundle(target, arch)

    def _bundle(self, target, arch):
        windows = target == "windows"
        name = "mairc-discovery.exe" if windows else "mairc-discovery"
        binary = self.root / name
        binary.write_bytes(b"fixture")
        binary.chmod(0o755)
        stem = f"mairc-discovery_{target}_{arch}"
        filename = stem + (".zip" if windows else ".tar.gz")
        sums = "SHA256SUMS." + stem
        expected = {
            name: b"fixture",
            "THIRD-PARTY.txt": NOTICES,
            "LICENSE": (archive.ROOT / "LICENSE").read_bytes(),
            "NOTICE": (archive.ROOT / "NOTICE").read_bytes(),
            "nostr.md": (archive.ROOT / "docs/federation/nostr.md").read_bytes(),
        }
        outputs = []
        for index in range(2):
            os.utime(binary, (1000000000 + index * 60,) * 2)
            out = self.root / f"{target}-{arch}-{index}"
            result = self._run(binary, target, out, arch=arch)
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
        self.assertNotEqual(self._run(binary, target, out, arch=arch).returncode, 0)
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
            for journal in (
                "owner/publisher/publisher-v1.sqlite",
                "browser/reader/browser-v1.sqlite",
            ):
                (home / journal).parent.mkdir(parents=True)
                (home / journal).write_bytes(b"withdrawn")

        with mock.patch.object(
            archive.runpy, "run_path", return_value={"exercise": exercise}
        ) as run:
            archive._trial(stage, files, "mairc-discovery", True)
            run.assert_called_once_with(str(archive.SMOKE))
        self.assertFalse(stage.exists())
        self.assertEqual(
            (self.root / "home/owner/publisher/publisher-v1.sqlite").read_bytes(),
            b"withdrawn",
        )
        self.assertEqual(
            (self.root / "home/browser/reader/browser-v1.sqlite").read_bytes(),
            b"withdrawn",
        )

    def test_notice_coverage(self):
        """Reject default-only or incomplete bundled license reports."""
        for line in NOTICES.splitlines(keepends=True):
            with self.subTest(missing=line):
                self.notices.write_bytes(NOTICES.replace(line, b""))
                with self.assertRaisesRegex(ValueError, "incomplete discovery notices"):
                    archive._notices(self.notices)

    def test_native_targets(self):
        """Match native host spellings and reject a mismatched runner before execution."""
        for system, machines in (
            ("Windows", ("AMD64", "ARM64")),
            ("Linux", ("x86_64", "aarch64")),
            ("Darwin", ("x86_64", "arm64")),
        ):
            for machine, arch in zip(machines, ("amd64", "arm64"), strict=True):
                with (
                    mock.patch.object(platform, "system", return_value=system),
                    mock.patch.object(platform, "machine", return_value=machine),
                ):
                    self.assertEqual(archive._host(), (system.lower(), arch))
        target = "linux" if platform.system() != "Linux" else "darwin"
        out = self.root / "unverified"
        result = self._run(self.root / "mairc-discovery", target, out, "--native")
        self.assertIn(b"--native requires a matching host", result.stderr)
        self.assertFalse(out.exists())

    def test_modified_bundle(self):
        """Detect changed staged bytes before removing the affected file."""
        stage = self.root / "bundle"
        files = {"mairc-discovery": b"x"}
        archive._unpack(archive._pack(files, False), files, False, stage)
        helper = stage / "mairc-discovery"
        helper.write_bytes(b"y")
        with self.assertRaisesRegex(ValueError, "staged file changed"):
            archive._trial(stage, files, helper.name, False)
        self.assertEqual(helper.read_bytes(), b"y")

    def test_changed_private_state(self):
        """Fail removal if an unexpected empty profile directory appears."""
        stage = self.root / "bundle"
        files = {"mairc-discovery": b"x"}
        archive._unpack(archive._pack(files, False), files, False, stage)
        original = Path.unlink

        def unexpected_change(path):
            original(path)
            (self.root / "home/extra").mkdir()

        with (
            mock.patch.object(Path, "unlink", unexpected_change),
            self.assertRaisesRegex(ValueError, "removal changed private state"),
        ):
            archive._trial(stage, files, "mairc-discovery", False)

    def test_separate_profiles(self):
        """Keep the reader installation independent and exclude inherited settings."""
        binary = self.root / "mairc-discovery"
        binary.write_bytes(b"fixture")
        home = self.root / "separate"
        home.mkdir()

        def check(owner, reader, root):
            self.assertFalse(owner.samefile(reader))
            self.assertEqual(reader.read_bytes(), owner.read_bytes())
            for name in ("owner", "browser"):
                profile = root / name
                env = process._environment(profile)
                for key in (
                    "HOME",
                    "USERPROFILE",
                    "APPDATA",
                    "MAIRC_HOME",
                    "TMP",
                    "TEMP",
                ):
                    self.assertEqual(env[key], str(profile))
                self.assertNotIn("CREDENTIALS_DIRECTORY", env)
                self.assertNotIn("HTTPS_PROXY", env)

        with (
            mock.patch.dict(
                os.environ, {"CREDENTIALS_DIRECTORY": "unused", "HTTPS_PROXY": "unused"}
            ),
            mock.patch.object(process, "_exercise", side_effect=check) as trial,
        ):
            process.exercise(binary, home)
        trial.assert_called_once()
        self.assertFalse(list(home.iterdir()))

    def test_cache_fixture(self):
        """Copy only matching public events, retaining the reader clock across revisions."""
        publisher, reader = self.root / "publisher", self.root / "reader"
        journal = publisher / "publisher-v1.sqlite"
        cache = reader / "browser-v1.sqlite"
        for path in (journal, cache):
            path.parent.mkdir()
            with closing(sqlite3.connect(path)) as db, db:
                db.execute(
                    "CREATE TABLE snapshot(id INTEGER PRIMARY KEY, body TEXT NOT NULL)"
                )
                db.execute(
                    "INSERT INTO snapshot VALUES(1,?)",
                    (json.dumps({"authors": {}, "clock": 42}),),
                )
        relay = "wss://relay.invalid/"
        for state in ("active", "withdrawn"):
            vector = archive.ROOT / f"testdata/vectors/federation/nostr/{state}.json"
            event = json.loads(vector.read_bytes())
            body = {"current": {"event": event, "grant": {"private": True}}}
            with closing(sqlite3.connect(journal)) as db, db:
                db.execute("UPDATE snapshot SET body=?", (json.dumps(body),))
            preview = {k: v for k, v in event.items() if k != "sig"}
            with self.assertRaises(AssertionError):
                process._seed_cache(publisher, reader, dict(preview, id="wrong"), relay)
            if state == "active":
                process._seed_cache(publisher, reader, preview, relay, tamper=True)
                with closing(sqlite3.connect(cache)) as db:
                    row = db.execute("SELECT body FROM snapshot").fetchone()[0]
                altered = json.loads(row)["authors"][event["pubkey"]]["event"]
                self.assertNotEqual(altered["content"], event["content"])
                self.assertEqual(altered["sig"], event["sig"])
            process._seed_cache(publisher, reader, preview, relay)
            with closing(sqlite3.connect(cache)) as db:
                result = json.loads(
                    db.execute("SELECT body FROM snapshot").fetchone()[0]
                )
            lead = {"event": event, "sources": [relay]}
            self.assertEqual(result, {"authors": {event["pubkey"]: lead}, "clock": 42})
