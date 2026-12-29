#!/usr/bin/env python3
"""Check that a release checksum manifest names exactly the expected assets."""

import json
from pathlib import Path
import re
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]


def main():
    """Reject malformed, duplicated, missing, or unexpected release asset entries."""
    lines = Path(sys.argv[1]).read_text(encoding="utf-8").splitlines()
    names = []
    for line in lines:
        match = re.fullmatch(r"[a-f0-9]{64}  ([^/\\]+)", line)
        if not match:
            raise SystemExit("invalid checksum entry")
        names.append(match.group(1))
    archives = {f"mairc_{os}_{arch}.{ext}" for os, ext in
                (("linux", "tar.gz"), ("darwin", "tar.gz"), ("windows", "zip"))
                for arch in ("amd64", "arm64")}
    python = tomllib.loads((ROOT / "sdk/python/pyproject.toml").read_text(encoding="utf-8"))["project"]
    npm = json.loads((ROOT / "sdk/typescript/package.json").read_text(encoding="utf-8"))
    packages = {f"mairc-{python['version']}-py3-none-any.whl", f"mairc-{npm['version']}.tgz"}
    if len(names) != 8 or set(names) != archives | packages:
        raise SystemExit("expected six distinct archives and both versioned SDK packages")
    print("Verified eight distinct release asset names")


if __name__ == "__main__":
    main()
