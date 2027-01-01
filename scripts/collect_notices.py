"""Collect all reviewed build notices including bundled upstream C source licenses."""

import argparse
import json
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BUNDLED = {
    "sqlcipher-src": ("sqlcipher/LICENSE-sqlcipher", "sqlcipher/LICENSE-libtomcrypt"),
    "secp256k1-sys": ("depend/secp256k1/COPYING",),
}


def bundled_licenses():
    """Read upstream notices from exactly the sources resolved by the locked workspace."""
    metadata = json.loads(subprocess.check_output([
        "cargo", "metadata", "--locked", "--offline", "--format-version", "1",
        "--all-features",
    ], cwd=ROOT))
    complete = set()
    parts = []
    for package in metadata["packages"]:
        name = package["name"]
        if name in BUNDLED:
            base = Path(package["manifest_path"]).parent
            for path in BUNDLED[name]:
                data = (base / path).read_text(encoding="utf-8")
                if not data.strip():
                    raise ValueError(f"empty {name} notice")
                parts.append(f"\n{name} {package['version']} / {path}\n\n{data}\n")
            complete.add(name)
    if complete != set(BUNDLED):
        raise ValueError("review changed set of vendored sources")
    return "".join(parts)


def main():
    """Include the original upstream texts even when a crate only supplies SPDX metadata."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=ROOT / "THIRD-PARTY.txt")
    args = parser.parse_args()
    extra = bundled_licenses()
    report = subprocess.check_output([
        "cargo", "about", "generate", "--workspace", "--all-features", "--locked",
        "--offline", "--fail", "scripts/licenses.hbs",
    ], cwd=ROOT)
    args.output.write_bytes(report + extra.encode("utf-8"))


if __name__ == "__main__":
    main()
