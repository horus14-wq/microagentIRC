#!/usr/bin/env python3
"""Validate the release tag and the versions used to build the executable."""

import json
from pathlib import Path
import re
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]


def main():
    """Check plugin and Cargo versions and, when supplied, the release tag."""
    version = json.loads((ROOT / "plugin.json").read_text(encoding="utf-8"))["version"]
    packages = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))["package"]
    manifests = {"mairc": ROOT / "Cargo.toml", "mairc-net": ROOT / "crates/mairc-net/Cargo.toml"}
    for name, path in manifests.items():
        cargo = tomllib.loads(path.read_text(encoding="utf-8"))["package"]
        locked = [p["version"] for p in packages if p["name"] == name and "source" not in p]
        if cargo["name"] != name or cargo["version"] != version or locked != [version]:
            raise SystemExit(f"{name} manifest, lockfile and plugin versions differ")
    tag = sys.argv[1]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-rc[0-9]+)?", version):
        raise SystemExit("invalid release version")
    if tag and tag != "v" + version:
        raise SystemExit("release tag and plugin versions differ")
    print("Release version:", version)


if __name__ == "__main__":
    main()
