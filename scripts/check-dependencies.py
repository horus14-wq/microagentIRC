#!/usr/bin/env python3
"""Check the reviewed runtime dependency set and bundled database choices against Cargo.lock."""

import re
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
RUNTIME = frozenset("""
    axum futures-util hex hostname hyper hyper-util libc rand reqwest rusqlite rustls
    serde serde_json sha2 subtle time tokio tokio-stream tokio-util unicode-general-category
    url windows-sys
""".split())


def main():
    """Reject unreviewed runtime crates and unpinned sources before building release binaries."""
    manifest = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    locked = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))["package"]
    runtime = set()
    for group in (manifest, *manifest.get("target", {}).values()):
        for dep, spec in group.get("dependencies", {}).items():
            runtime.add(spec.get("package", dep) if isinstance(spec, dict) else dep)
    if runtime != RUNTIME:
        raise SystemExit(f"review the runtime dependency change: {sorted(runtime ^ RUNTIME)}")
    if "bundled" not in manifest["dependencies"]["rusqlite"].get("features", []):
        raise SystemExit("the executable must include SQLite")
    for package in locked:
        if package["name"] == "mairc" and "source" not in package:
            continue
        if package.get("source") != "registry+https://github.com/rust-lang/crates.io-index":
            raise SystemExit(f"unreviewed dependency source for {package['name']}")
        if not re.fullmatch("[0-9a-f]{64}", package.get("checksum", "")):
            raise SystemExit(f"missing checksum for {package['name']}")
    print(f"{len(runtime)} reviewed runtime dependencies, {len(locked) - 1} pinned crates")


if __name__ == "__main__":
    main()
