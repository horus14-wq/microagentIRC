#!/usr/bin/env python3
"""Check that a release checksum manifest names exactly the expected assets."""

import argparse
import json
from pathlib import Path
import re
import tomllib

ROOT = Path(__file__).resolve().parents[1]


def main():
    """Reject malformed, duplicated, missing, or unexpected release asset entries."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("--omit-mac", nargs="*", choices=["amd64", "arm64"], default=[])
    args = parser.parse_args()
    lines = args.manifest.read_text(encoding="utf-8").splitlines()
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
    expected = archives | packages
    for arch in args.omit_mac:
        expected.remove(f"mairc_darwin_{arch}.tar.gz")
    if len(names) != len(expected) or set(names) != expected:
        raise SystemExit("missing, duplicate or unexpected archive or SDK package")
    print(f"Verified {len(expected)} distinct release asset names")


if __name__ == "__main__":
    main()
