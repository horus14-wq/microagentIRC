"""Distinguish unstarted macOS jobs from failed builds before staging a release."""

import json
import os
import subprocess

# A matrix result alone cannot distinguish a capacity problem from a real failure.
_MAC_JOBS = {
    "Rust tests (macos-15)": None,
    "Archive (darwin/amd64)": "amd64",
    "Archive (darwin/arm64)": "arm64",
}
_REQUIRED_JOBS = {
    "Rust tests (ubuntu-latest)",
    "Rust tests (windows-latest)",
    "Archive (linux/amd64)",
    "Archive (linux/arm64)",
    "Archive (windows/amd64)",
    "Archive (windows/arm64)",
}
_NO_RUNNER = "The job was not acquired by Runner of type hosted even after multiple attempts"


def _api(path):
    repo = os.environ["GITHUB_REPOSITORY"]
    return json.loads(subprocess.check_output(["gh", "api", f"repos/{repo}/{path}"]))


def _unstarted(job):
    if job["steps"] != [] or job["runner_id"] not in (0, None) or job.get("runner_name"):
        return False
    if job["conclusion"] == "skipped":
        return True
    if job["conclusion"] != "cancelled":
        return False
    check_id = job["check_run_url"].rsplit("/", 1)[-1]
    if not check_id.isascii() or not check_id.isdecimal():
        return False
    annotations = _api(f"check-runs/{check_id}/annotations")
    return any(item["message"] == _NO_RUNNER for item in annotations)


def check_jobs(jobs):
    """Return omitted Mac architectures after checking each matrix entry.

    Raises:
        ValueError: A required result is absent, ambiguous or unsuccessful.
        subprocess.CalledProcessError: GitHub could not confirm a runner shortage.
    """
    pending = _REQUIRED_JOBS.union(_MAC_JOBS)
    omitted = []
    for job in jobs:
        # Reusable workflow job names include the calling job's display name.
        name = job["name"].rsplit(" / ", 1)[-1]
        if not name.startswith(("Rust tests", "Archive (")):
            continue
        if name not in pending or job["status"] != "completed":
            raise ValueError(f"unexpected, duplicate or unfinished job: {name}")
        pending.remove(name)
        if job["conclusion"] == "success":
            continue
        if name not in _MAC_JOBS or not _unstarted(job):
            raise ValueError(f"{name} ended with {job['conclusion']}")
        print(f"::warning::{name} did not run ({job['conclusion']})")
        if arch := _MAC_JOBS[name]:
            omitted.append(arch)
    if pending:
        raise ValueError(f"missing jobs: {sorted(pending)}")
    return sorted(omitted)


def main():
    """Write only explicitly skipped or capacity-cancelled Mac targets to the step output."""
    run = os.environ["GITHUB_RUN_ID"]
    result = _api(f"actions/runs/{run}/jobs?filter=latest&per_page=100")
    if result["total_count"] != len(result["jobs"]):
        raise SystemExit("incomplete workflow job list")
    omitted = check_jobs(result["jobs"])
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        print(f"omitted={' '.join(omitted)}", file=output)


if __name__ == "__main__":
    main()
