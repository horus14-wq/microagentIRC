#!/usr/bin/env python3
"""Build and check one four-executable Rust archive without publishing it."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]
BINARIES = ("mairc", "maircd", "mairc-net", "mairc-discovery")


def _digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def archive(binary, platform, architecture, licenses, output, native, disposable_windows=False):
    """Stage sibling build outputs at archive root, then validate and optionally smoke test."""
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    if version != json.loads((ROOT / "plugin.json").read_text(encoding="utf-8"))["version"]:
        raise SystemExit("Cargo and plugin versions differ")
    windows = platform == "windows"
    suffix = ".exe" if windows else ""
    name = "mairc" + suffix
    if binary.name != name:
        raise SystemExit(f"expected path to {name}")
    files = {program + suffix: binary.with_name(program + suffix) for program in BINARIES}
    for member, path in files.items():
        if not path.is_file() or path.stat().st_size == 0:
            raise SystemExit(f"missing or empty release executable {member}")
    skill = Path("skills/mairc/SKILL.md")
    files.update({
        "LICENSE": ROOT / "LICENSE", "NOTICE": ROOT / "NOTICE",
        "THIRD-PARTY.txt": licenses, skill.as_posix(): ROOT / skill,
    })
    stem = f"mairc_{platform}_{architecture}"
    output.mkdir(parents=True, exist_ok=True)
    dest = output / (stem + (".zip" if windows else ".tar.gz"))
    with tempfile.TemporaryDirectory(prefix="mairc-candidate-", dir=output) as temp:
        candidate = Path(temp) / dest.name
        unpacked = Path(temp) / "unpacked"
        if windows:
            with zipfile.ZipFile(candidate, "w", compression=zipfile.ZIP_DEFLATED) as bundle:
                for member, path in files.items():
                    bundle.write(path, member)
        else:
            def tar_metadata(info):
                # Windows chmod cannot represent an executable mode for the
                # extensionless Unix programs in cross-target archives.
                if os.name == "nt" and info.name in BINARIES:
                    info.mode = 0o755
                return info

            with tarfile.open(candidate, "w:gz") as bundle:
                for member, path in files.items():
                    bundle.add(path, member, recursive=False, filter=tar_metadata)
        subprocess.run([sys.executable, ROOT / "scripts/check-release-assets.py",
                        "--archive", candidate], check=True)
        if windows:
            with zipfile.ZipFile(candidate) as bundle:
                bundle.extractall(unpacked)
        else:
            with tarfile.open(candidate) as bundle:
                bundle.extractall(unpacked, filter="data")
        for member, path in files.items():
            if _digest(unpacked / member) != _digest(path):
                raise SystemExit(f"archive mismatch in {member}")
        if native:
            extra = ["--disposable-windows-runner"] if disposable_windows else []
            subprocess.run([sys.executable, ROOT / "scripts/verify-release.py",
                            unpacked / name, version, "--bundle", *extra], check=True)
        digest = _digest(candidate)
        candidate.replace(dest)
    (output / f"SHA256SUMS.{stem}").write_bytes(f"{digest}  {dest.name}\n".encode())
    print(digest, dest.name)


def main():
    """Package every executable from the configured target release directory."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="path to mairc alongside maircd, mairc-net and mairc-discovery")
    parser.add_argument("platform", choices=("linux", "darwin", "windows"))
    parser.add_argument("architecture", choices=("amd64", "arm64"))
    parser.add_argument("--licenses", type=Path, required=True)
    parser.add_argument("--out", type=Path, default=ROOT / "dist/rust")
    parser.add_argument("--native", action="store_true", help="smoke-test unpacked binaries on this host")
    parser.add_argument("--disposable-windows-runner", action="store_true")
    args = parser.parse_args()
    if args.disposable_windows_runner and (not args.native or args.platform != "windows"):
        parser.error("--disposable-windows-runner requires a native Windows smoke test")
    archive(args.binary.resolve(strict=True), args.platform, args.architecture,
            args.licenses, args.out, args.native, args.disposable_windows_runner)


if __name__ == "__main__":
    main()
