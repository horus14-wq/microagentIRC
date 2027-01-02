"""Exercise dependency and remote-build guards using disposable fixtures."""

import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class DependencyGuardTests(unittest.TestCase):
    """Check accepted and rejected workspace and lockfile changes."""

    def setUp(self):
        """Copy the reviewed manifests and add one pinned registry fixture."""
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        (self.root / "scripts").mkdir()
        (self.root / "scripts/check-dependencies.py").write_text(
            (ROOT / "scripts/check-dependencies.py").read_text()
        )
        self.manifest = (ROOT / "Cargo.toml").read_text()
        self.net = (ROOT / "crates/mairc-net/Cargo.toml").read_text()
        self.lock = (ROOT / "Cargo.lock").read_text()
        self.lock += '\n[[package]]\nname = "example-guard-fixture"\n'
        self.lock += (
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
        )
        self.lock += 'checksum = "' + "a" * 64 + '"\n'

    def check(self, accepted):
        """Run the guard on isolated input and verify its exit status."""
        (self.root / "Cargo.toml").write_text(self.manifest)
        net = self.root / "crates/mairc-net/Cargo.toml"
        net.parent.mkdir(parents=True, exist_ok=True)
        net.write_text(self.net)
        (self.root / "Cargo.lock").write_text(self.lock)
        result = subprocess.run(
            [sys.executable, str(self.root / "scripts/check-dependencies.py")],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode == 0, accepted, result.stderr)

    def test_reviewed_workspace(self):
        """The reviewed declarations and a pinned registry entry are sufficient."""
        self.check(True)

    def test_optional_providers_do_not_change_silently(self):
        """Reject unintended relay, codec and HPKE provider changes."""
        original = self.manifest
        for before, after in (
            ("[features]", '[features]\ndefault = ["discovery"]'),
            ('"getrandom", "x25519"', '"getrandom", "p256"'),
            ('"ed25519", "peerid", "serde"', '"ed25519", "peerid", "serde", "rand"'),
            ('"std", "os-rng"', '"std", "os-rng", "all-nips"'),
            ('version = "=0.45.12"', 'version = "0.45"'),
            ("rusqlite/bundled-sqlcipher-vendored-openssl", "rusqlite/sqlcipher"),
            ('"dep:tokio-socks"', '"tokio-socks"'),
        ):
            with self.subTest(change=before):
                self.assertIn(before, original)
                self.manifest = original.replace(before, after, 1)
                self.check(False)

    def test_transport_features_are_explicit(self):
        """Review default transports, discovery and platform-specific additions."""
        original = self.net
        for changed in (
            re.sub(r"(?m)^iroh-relay = .*", 'iroh-relay = "1"', original),
            original.replace(
                "[dev-dependencies]", 'iroh-relay = "1"\n[dev-dependencies]'
            ),
            original.replace(
                'features = ["tls-ring"]', 'features = ["tls-ring", "metrics"]'
            ),
            original.replace('"kad", "macros"', '"kad", "mdns", "macros"'),
            re.sub(r"(?m)^(iroh = .*)default-features = false, ", r"\1", original),
            original + "\n[target.'cfg(target_os = \"linux\")'.dependencies]\n"
            'iroh = "1"\n',
        ):
            self.net = changed
            self.check(False)

    def test_reject_unreviewed_workspace_member(self):
        """Require review for new members even with an unchanged lockfile."""
        self.manifest = self.manifest.replace(
            '"crates/mairc-net"]', '"crates/mairc-net", "extra"]'
        )
        self.check(False)

    def test_reject_workspace_exclusion(self):
        """An exclusion cannot silently narrow the workspace checks."""
        self.manifest = self.manifest.replace(
            "[workspace]\n", '[workspace]\nexclude = ["crates/mairc-net"]\n'
        )
        self.check(False)

    def test_reject_unreviewed_runtime_crate(self):
        """Reject additions even to the isolated networking package."""
        self.net = self.net.replace(
            "[dev-dependencies]", 'extra = "1"\n[dev-dependencies]'
        )
        self.check(False)

    def test_reject_path_and_renamed_dependencies(self):
        """A familiar dependency name cannot stand in for an alternate source."""
        for spec in ('{ path = "../tokio" }', '{ package = "other", version = "1" }'):
            with self.subTest(spec=spec):
                original = self.net
                self.net = self.net.replace(
                    'async-socks5 = "0.6"', f"async-socks5 = {spec}"
                )
                self.check(False)
                self.net = original

    def test_reject_unreviewed_or_unpinned_lock_entries(self):
        """Reject unexpected local and git sources and missing registry checksums."""
        original = self.lock
        for replacement in (
            'source = "git+https://example.com/repo"',
            "",
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
            'checksum = "bad"',
        ):
            with self.subTest(replacement=replacement):
                self.lock = original.replace(
                    'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
                    'checksum = "' + "a" * 64 + '"',
                    replacement,
                )
                self.check(False)

    def test_reject_unbundled_sqlite(self):
        """The shipped executable must continue to bundle SQLite."""
        self.manifest = self.manifest.replace('features = ["bundled"]', "features = []")
        self.check(False)

    def test_reject_build_and_dev_crates(self):
        """Check platform-specific development and build dependencies as well."""
        for section in ("build-dependencies", "dev-dependencies"):
            with self.subTest(section=section):
                original = self.net
                self.net += f'\n[target."cfg(unix)".{section}]\nextra = "1"\n'
                self.check(False)
                self.net = original


@unittest.skipIf(os.name == "nt", "the build wrapper requires a POSIX shell")
class RemoteBuildGuardTests(unittest.TestCase):
    """Check build selections using a harmless remote-execution stub."""

    def setUp(self):
        """Use a private wrapper, stub and temporary quiet window."""
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        stub = self.root / "rch"
        stub.write_text(
            '#!/bin/sh\n[ "$RCH_REQUIRE_REMOTE" = 1 ] || exit 77\n'
            'printf "%s\\000" "$@"\n'
        )
        stub.chmod(0o755)
        self.wrapper = self.root / "rch-mairc"
        self.sentinel = self.root / "quiet-window"
        self.wrapper.write_text(
            (ROOT / "scripts/rch-mairc")
            .read_text()
            .replace("/data/tmp/fable-window.on", str(self.sentinel))
        )
        self.wrapper.chmod(0o755)
        self.env = dict(
            os.environ, PATH=f"{self.root}:{os.environ['PATH']}", HOME=str(self.root)
        )

    def run_guard(self, *args):
        """Capture the build selector's decision without submitting any job."""
        return subprocess.run(
            [str(self.wrapper), *args],
            env=self.env,
            capture_output=True,
            text=True,
            check=False,
        )

    def test_builds_reject_extra_or_mismatched_selections(self):
        """Refuse conflicting package and binary names or additional targets."""
        cases = [
            ("--bin", "mairc-net"),
            ("--bin", "mairc", "-p", "mairc-net"),
            ("--bin", "mairc", "--bin", "other"),
            (
                "--release",
                "-p",
                "mairc",
                "-p",
                "mairc-net",
                "--bin",
                "mairc",
                "--bin",
                "maircd",
                "--bin",
                "other",
            ),
            (
                "-p",
                "mairc",
                "-p",
                "mairc-net",
                "--bin",
                "mairc",
                "--bin",
                "maircd",
                "--bin",
                "mairc-net",
            ),
            ("--bin", "mairc", "--workspace"),
            ("--bin", "mairc", "--example", "other"),
            ("--bin", "other"),
            ("--bin", "mairc-net", "-p", "other"),
        ]
        for args in cases:
            with self.subTest(args=args):
                self.assertEqual(self.run_guard("build", *args).returncode, 2)

    def test_reviewed_builds_use_remote_execution(self):
        """Each accepted selector must reach the stub with remote execution required."""
        for args in (
            ("--bin", "mairc-discovery", "--features", "discovery"),
            ("--release", "-p", "mairc", "-p", "mairc-net", "--bin", "mairc",
             "--bin", "maircd", "--bin", "mairc-net", "--bin", "mairc-discovery",
             "--features", "discovery"),
            ("--bin", "mairc"),
            ("--bin", "mairc", "-p", "mairc"),
            ("--bin", "maircd"),
            (
                "--release",
                "-p",
                "mairc",
                "-p",
                "mairc-net",
                "--bin",
                "mairc",
                "--bin",
                "maircd",
                "--bin",
                "mairc-net",
            ),
            ("--bin", "maircd", "-p", "mairc"),
            ("--bin", "mairc-net", "-p", "mairc-net"),
        ):
            with self.subTest(args=args):
                result = self.run_guard("build", *args)
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_overlay_arguments_preserve_cargo_boundary(self):
        """Forward every argument exactly once without an empty option on macOS."""
        cargo = ("test", "--lib", "--", "one test")
        for overlay in (
            (),
            (
                "--base",
                "HEAD",
                "--clean-overlay",
                "--no-overlay",
                "--source-content-receipt",
            ),
            ("--overlay-path", "file with spaces"),
        ):
            with self.subTest(overlay=overlay):
                result = self.run_guard(*overlay, "--", *cargo)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(
                    result.stdout.split("\0"),
                    ["exec", "--require-remote", *overlay, "--", "cargo", *cargo, ""],
                )

    def test_quiet_window_guard_remains_present(self):
        """Only focused library tests can run during a quiet window."""
        self.sentinel.touch()
        result = self.run_guard("build", "--bin", "mairc")
        self.assertEqual(result.returncode, 2)
        self.assertIn("Only focused library jobs", result.stderr)
        self.assertEqual(self.run_guard("test", "--lib").returncode, 0)


if __name__ == "__main__":
    unittest.main()
