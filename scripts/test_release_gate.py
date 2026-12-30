"""Check skipped-job handling and exact release manifests without contacting GitHub."""

import contextlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest.mock import patch

from scripts import release_gate

_ROOT = Path(__file__).resolve().parents[1]
_MAC_TEST = "Rust tests (macos-15)"
_MAC_ARM = "Archive (darwin/arm64)"
_MAC_INTEL = "Archive (darwin/amd64)"
_MATRIX = [
    _MAC_TEST, _MAC_ARM, _MAC_INTEL, "Rust tests (ubuntu-latest)",
    "Rust tests (windows-latest)", "Archive (linux/amd64)", "Archive (linux/arm64)",
    "Archive (windows/amd64)", "Archive (windows/arm64)",
]
_CAPACITY = [{"message": "The job was not acquired by Runner of type hosted even after multiple attempts"}]


def _jobs(**changes):
    jobs = []
    for number, name in enumerate(_MATRIX):
        job = dict(id=number, name=name, status="completed", conclusion="success",
                   check_run_url=f"https://api.github.com/repos/example/project/check-runs/{number + 10}",
                   runner_id=42, runner_name="host", steps=[{"name": "Set up job"}])
        if name in changes:
            job.update(runner_id=0, runner_name="", steps=[], conclusion=changes[name])
        jobs.append(job)
    return jobs


class ReleaseJobs(unittest.TestCase):
    """Verify decisions for ordinary CI and nested release workflow job names."""

    def setUp(self):
        """Keep the synthetic runner warnings out of the real Actions annotations."""
        self.enterContext(contextlib.redirect_stdout(io.StringIO()))

    def test_success_and_skipped_mac_tests_keep_every_archive(self):
        """A skipped check must not remove the archive built by a separate job."""
        self.assertEqual(release_gate.check_jobs(_jobs()), [])
        jobs = _jobs(**{_MAC_TEST: "skipped"})
        jobs[0]["runner_id"] = None
        for job in jobs:
            job["name"] = "Build and verify release assets / " + job["name"]
        self.assertEqual(release_gate.check_jobs(jobs), [])

    @patch.object(release_gate, "_api", return_value=_CAPACITY)
    def test_unassigned_runner(self, api):
        """Accept the hosted-runner diagnostic only for jobs that never started."""
        jobs = _jobs(**{_MAC_TEST: "cancelled"})
        self.assertEqual(release_gate.check_jobs(jobs), [])
        api.assert_called_once_with("check-runs/10/annotations")
        for fields in ({"steps": [{}]}, {"runner_id": 42}, {"runner_name": "mac-1"},
                       {"check_run_url": "https://example.org/ten"}):
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                release_gate.check_jobs([jobs[0] | fields, *jobs[1:]])

    @patch.object(release_gate, "_api", return_value=_CAPACITY)
    def test_only_unstarted_mac_packages_may_be_omitted(self, _api):
        """The exact set of missing targets comes from the unstarted jobs."""
        jobs = _jobs(**{_MAC_ARM: "cancelled", _MAC_INTEL: "skipped"})
        self.assertEqual(release_gate.check_jobs(jobs), ["amd64", "arm64"])
        for name in _MATRIX[3:]:
            for result in ("skipped", "cancelled"):
                with self.subTest(name=name, result=result), self.assertRaises(ValueError):
                    release_gate.check_jobs(_jobs(**{name: result}))

    @patch.object(release_gate, "_api", return_value=_CAPACITY)
    def test_independent_archives_still_wait_for_every_mac_result(self, _api):
        """An unavailable ARM runner cannot excuse a running or timed-out Intel build."""
        jobs = _jobs(**{_MAC_ARM: "cancelled"})
        intel = next(job for job in jobs if job["name"] == _MAC_INTEL)
        others = [job for job in jobs if job is not intel]
        others.extend([{"name": "SDK tests and installed packages"},
                       {"name": "Verify Windows ARM64 archive natively"}])
        for late in ([], [dict(intel, status="in_progress", conclusion=None)],
                     [dict(intel, conclusion="cancelled")]):
            with self.subTest(late=late), self.assertRaises(ValueError):
                release_gate.check_jobs(others + late)
        self.assertEqual(release_gate.check_jobs(others + [intel]), ["arm64"])

    def test_failure_cancellation_and_missing_evidence_block(self):
        """Reject a manual stop, unknown cause, incomplete job list or actual failure."""
        for name in _MATRIX:
            for result in ("failure", "timed_out", "action_required", "neutral"):
                with self.subTest(name=name, result=result), self.assertRaises(ValueError):
                    release_gate.check_jobs(_jobs(**{name: result}))
        for annotations in ([], [{"message": "The operation was canceled."}]):
            with patch.object(release_gate, "_api", return_value=annotations), self.assertRaises(ValueError):
                release_gate.check_jobs(_jobs(**{_MAC_TEST: "cancelled"}))
        jobs = _jobs()
        for bad in (jobs[1:], jobs + jobs[:1], [jobs[0] | {"status": "queued"}, *jobs[1:]]):
            with self.assertRaises(ValueError):
                release_gate.check_jobs(bad)


class ReleaseManifest(unittest.TestCase):
    """Exercise the same CLI used during staging with synthetic manifest entries."""

    def _check(self, names, *args):
        with tempfile.TemporaryDirectory() as tmp:
            manifest = Path(tmp) / "SHA256SUMS"
            manifest.write_text("".join(f"{'f' * 64}  {name}\n" for name in names), encoding="utf-8")
            return subprocess.run(
                [sys.executable, str(_ROOT / "scripts/check-release-assets.py"), str(manifest), *args],
                capture_output=True, check=False,
            ).returncode

    def test_exact_assets_even_with_omissions(self):
        """Reject a missing SDK, stale archive, duplicate or mismatched exception."""
        wheel = tomllib.loads((_ROOT / "sdk/python/pyproject.toml").read_text(encoding="utf-8"))
        npm = json.loads((_ROOT / "sdk/typescript/package.json").read_text(encoding="utf-8"))
        mac = ["mairc_darwin_amd64.tar.gz", "mairc_darwin_arm64.tar.gz"]
        required = [
            "mairc_linux_amd64.tar.gz", "mairc_linux_arm64.tar.gz",
            "mairc_windows_amd64.zip", "mairc_windows_arm64.zip",
            f"mairc-{wheel['project']['version']}-py3-none-any.whl", f"mairc-{npm['version']}.tgz",
        ]
        self.assertEqual(self._check(required + mac), 0)
        self.assertEqual(self._check(required + mac[:1], "--omit-mac", "arm64"), 0)
        both = ("--omit-mac", "amd64", "arm64")
        self.assertEqual(self._check(required, *both), 0)
        self.assertNotEqual(self._check(required), 0)
        self.assertNotEqual(self._check(required + mac[:1], "--omit-mac", "amd64"), 0)
        self.assertNotEqual(self._check(required + mac, "--omit-mac", "arm64"), 0)
        for bad in (required[1:], required[:-1], required * 2, required + ["../stale"]):
            self.assertNotEqual(self._check(bad, *both), 0)


if __name__ == "__main__":
    unittest.main()
