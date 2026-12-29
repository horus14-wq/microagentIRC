#!/usr/bin/env python3
"""Build and check one Rust candidate archive without publishing it."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]


def archive(binary, platform, architecture, licenses, output, native):
    """Stage a platform binary with its skill and notices and verify the resulting package."""
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    if version != json.loads((ROOT / "plugin.json").read_text(encoding="utf-8"))["version"]:
        raise SystemExit("Cargo and plugin versions differ")
    if not licenses.is_file() or "* rusqlite " not in licenses.read_text(encoding="utf-8"):
        raise SystemExit("expected cargo-about output with dependency notices")
    windows = platform == "windows"
    name = "mairc.exe" if windows else "mairc"
    stem = f"mairc_{platform}_{architecture}"
    output.mkdir(parents=True, exist_ok=True)
    dest = output / (stem + (".zip" if windows else ".tar.gz"))
    skill = Path("skills/mairc/SKILL.md")
    files = {
        name: binary, "LICENSE": ROOT / "LICENSE", "NOTICE": ROOT / "NOTICE",
        "THIRD-PARTY.txt": licenses, skill.as_posix(): ROOT / skill,
    }
    with tempfile.TemporaryDirectory(prefix="mairc-candidate-") as temp:
        unpacked = Path(temp)
        if windows:
            with zipfile.ZipFile(dest, "w", compression=zipfile.ZIP_DEFLATED) as bundle:
                for member, path in files.items():
                    bundle.write(path, member)
            with zipfile.ZipFile(dest) as bundle:
                bundle.extractall(unpacked)
        else:
            with tarfile.open(dest, "w:gz") as bundle:
                for member, path in files.items():
                    bundle.add(path, member, recursive=False)
            with tarfile.open(dest) as bundle:
                bundle.extractall(unpacked, filter="data")
        for member, path in files.items():
            if (unpacked / member).read_bytes() != path.read_bytes():
                raise SystemExit(f"archive mismatch in {member}")
        if native:
            subprocess.run([sys.executable, ROOT / "scripts/verify-release.py",
                            unpacked / name, version], check=True)
    digest = hashlib.sha256(dest.read_bytes()).hexdigest()
    (output / f"SHA256SUMS.{stem}").write_bytes(f"{digest}  {dest.name}\n".encode())
    print(digest, dest.name)


def main():
    """Package a release build in the same format and naming scheme as the Go distribution."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("platform", choices=("linux", "darwin", "windows"))
    parser.add_argument("architecture", choices=("amd64", "arm64"))
    parser.add_argument("--licenses", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=ROOT / "dist/rust")
    parser.add_argument("--native", action="store_true", help="run the unpacked executable on this host")
    args = parser.parse_args()
    archive(args.binary.resolve(strict=True), args.platform, args.architecture,
            args.licenses, args.out, args.native)


if __name__ == "__main__":
    main()
