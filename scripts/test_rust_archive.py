"""Exercise three-executable archives and exact staging with synthetic files."""

import hashlib
import json
from pathlib import Path
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
import warnings
import zipfile

ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
PROGRAMS = {"mairc", "maircd", "mairc-net"}
DOCUMENTS = {"LICENSE", "NOTICE", "THIRD-PARTY.txt", "skills/mairc/SKILL.md"}
TARGETS = [(platform, arch) for platform in ("linux", "darwin", "windows")
           for arch in ("amd64", "arm64")]
NOTICES = b"* rusqlite 0.43.0\n* libp2p-noise 0.46.1\n"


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

    def _build_outputs(self, platform):
        target = self.root / platform
        target.mkdir(exist_ok=True)
        suffix = ".exe" if platform == "windows" else ""
        for name in PROGRAMS:
            executable = target / (name + suffix)
            executable.write_text(f"fixture for {name}\n", encoding="utf-8")
            executable.chmod(0o755)
        return target / ("mairc" + suffix)

    def _archive(self, platform, arch, binary=None):
        if binary is None:
            binary = self._build_outputs(platform)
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
