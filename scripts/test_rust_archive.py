"""Exercise three-executable archives and exact staging with synthetic files."""

import hashlib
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
from unittest.mock import patch
import warnings
import zipfile

ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
PROGRAMS = {"mairc", "maircd", "mairc-net"}
DOCUMENTS = {"LICENSE", "NOTICE", "THIRD-PARTY.txt", "skills/mairc/SKILL.md"}
TARGETS = [(platform, arch) for platform in ("linux", "darwin", "windows")
           for arch in ("amd64", "arm64")]
NOTICES = b"* rusqlite 0.43.0\n* libp2p-noise 0.46.1\n"


def _pe(arch):
    # Minimal inert DOS, PE signature, COFF and optional header fixture.
    header = bytearray(154)
    header[:2] = b"MZ"
    header[60:64] = (128).to_bytes(4, "little")
    header[128:132] = b"PE\x00\x00"
    header[132:134] = {"amd64": b"\x64\x86", "arm64": b"\x64\xaa"}[arch]
    header[152:154] = b"\x0b\x02"
    return bytes(header)


def _macho(arch):
    # Minimal inert 64-bit Mach-O executable header.
    header = bytearray(32)
    header[:4] = b"\xcf\xfa\xed\xfe"
    header[4:8] = {"amd64": b"\x07\x00\x00\x01", "arm64": b"\x0c\x00\x00\x01"}[arch]
    header[12:16] = b"\x02\x00\x00\x00"
    return bytes(header)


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
                executable.write_text(f"fixture for {name}\n", encoding="utf-8")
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

    def test_every_target_contains_three_named_executables(self):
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
                             ("@rpath/libexample.dylib", "non-system macOS dependency")]:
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

    def test_missing_executable_blocks_packaging(self):
        """Neither a daemon-only nor a network-only omission produces a package."""
        for missing in ("maircd", "mairc-net"):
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
            ([name for name in baseline if name != "maircd.exe"], None),
            (baseline + ["helper.exe"], None),
            (baseline, "mairc-net.exe"),
        ]
        for names, empty in variants:
            with self.subTest(names=names, empty=empty):
                with zipfile.ZipFile(path, "w") as bundle:
                    for name in names:
                        value = NOTICES if name == "THIRD-PARTY.txt" else b"fixture"
                        bundle.writestr(name, b"" if name == empty else value)
                result = self._run("check-release-assets.py", "--archive", path)
                self.assertNotEqual(result.returncode, 0)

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


if __name__ == "__main__":
    unittest.main()
