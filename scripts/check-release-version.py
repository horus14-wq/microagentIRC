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
    cargo = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    packages = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))["package"]
    locked = [p["version"] for p in packages if p["name"] == "mairc" and "source" not in p]
    tag = sys.argv[1]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-rc[0-9]+)?", version):
        raise SystemExit("invalid release version")
    if version != cargo or locked != [version] or (tag and tag != "v" + version):
        raise SystemExit("release tag, plugin, Cargo manifest and lockfile versions differ")
    print("Release version:", version)


if __name__ == "__main__":
    main()
