#!/usr/bin/env python3
"""Package and rehearse removal of the opt-in discovery helper in isolation."""

import argparse
import gzip
import hashlib
import io
import os
import platform
import runpy
import stat
import tarfile
import tempfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SMOKE = ROOT / "src/bin/discovery/process.py"


def _read(path):
    if not stat.S_ISREG(path.lstat().st_mode) or not path.stat().st_size:
        raise ValueError(f"expected nonempty regular file: {path}")
    return path.read_bytes()


def _notices(path):
    # Catch a default-only report or a missing bundled C notice. The reviewed
    # all-feature collector remains responsible for the complete license set.
    data = _read(path)
    for marker in (
        b"* nostr ",
        b"* tokio-tungstenite ",
        b"* rusqlite ",
        b" / depend/secp256k1/COPYING",
    ):
        if marker not in data:
            raise ValueError("incomplete discovery notices from collect_notices.py")
    return data


def _host():
    machine = platform.machine().lower()
    arch = {"x86_64": "amd64", "aarch64": "arm64"}.get(machine, machine)
    return platform.system().lower(), arch


def _pack(files, windows):
    # Fix timestamps, ownership and permissions independently of the build host.
    stream = io.BytesIO()
    if windows:
        with zipfile.ZipFile(stream, "w") as bundle:
            for name, data in files.items():
                entry = zipfile.ZipInfo(name)
                entry.create_system = 3
                entry.external_attr = (stat.S_IFREG | 0o644) << 16
                bundle.writestr(entry, data, zipfile.ZIP_DEFLATED)
    else:
        with (
            gzip.GzipFile(fileobj=stream, mode="wb", mtime=0) as compressed,
            tarfile.open(fileobj=compressed, mode="w") as bundle,
        ):
            for name, data in files.items():
                member = tarfile.TarInfo(name)
                member.size = len(data)
                member.mode = 0o755 if name == "mairc-discovery" else 0o644
                bundle.addfile(member, io.BytesIO(data))
    return stream.getvalue()


def _unpack(blob, files, windows, stage):
    remaining = dict(files)
    stage.mkdir(mode=0o700)

    def copy(name, size, source):
        # Only use exact, single-use manifest names. Never extract archive paths.
        expected = remaining.pop(name, None)
        if expected is None or size != len(expected):
            raise ValueError("unexpected, duplicate or wrong-sized member")
        path = stage / name
        with path.open("xb") as output:
            output.write(source.read(size))
        if hashlib.sha256(_read(path)).digest() != hashlib.sha256(expected).digest():
            raise ValueError(f"SHA-256 mismatch for {name}")
        if name == "mairc-discovery" and os.name == "posix":
            path.chmod(0o700)
            if not os.access(path, os.X_OK):
                raise ValueError("staged helper cannot execute")

    stream = io.BytesIO(blob)
    if windows:
        with zipfile.ZipFile(stream) as bundle:
            for entry in bundle.infolist():
                if (
                    entry.orig_filename != entry.filename
                    or entry.external_attr & 0x410
                    or entry.external_attr >> 16 != (stat.S_IFREG | 0o644)
                ):
                    raise ValueError("invalid ZIP member")
                with bundle.open(entry) as source:
                    copy(entry.filename, entry.file_size, source)
    else:
        with tarfile.open(fileobj=stream, mode="r:gz") as bundle:
            for member in bundle:
                mode = 0o755 if member.name == "mairc-discovery" else 0o644
                if member.type != tarfile.REGTYPE or member.mode != mode:
                    raise ValueError("invalid tar member or mode")
                with bundle.extractfile(member) as source:
                    copy(member.name, member.size, source)
    if remaining:
        raise ValueError("incomplete archive")


def _snapshot(home):
    return {
        path.relative_to(home): (
            path.stat().st_mode,
            hashlib.sha256(path.read_bytes()).digest() if path.is_file() else None,
        )
        for path in home.rglob("*")
    }


def _trial(stage, files, binary, native):
    home = stage.parent / "home"
    home.mkdir(mode=0o700)
    marker = home / "keep"
    marker.write_bytes(b"private state")
    if native:
        if not __debug__:
            raise ValueError("process smoke requires Python assertions")
        runpy.run_path(str(SMOKE))["exercise"](stage / binary, home)
        _read(home / "owner/publisher/publisher-v1.sqlite")
        _read(home / "browser/reader/browser-v1.sqlite")
    before = _snapshot(home)
    for name, expected in files.items():
        path = stage / name
        if _read(path) != expected:
            raise ValueError("staged file changed during trial")
        path.unlink()
    stage.rmdir()
    if marker.read_bytes() != b"private state" or _snapshot(home) != before:
        raise ValueError("removal changed private state")


def main():
    """Write a checked archive and SHA-256 sidecar to a new directory."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("platform", choices=("linux", "darwin", "windows"))
    parser.add_argument("architecture", choices=("amd64", "arm64"))
    parser.add_argument("--licenses", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True, help="new output directory")
    parser.add_argument(
        "--native", action="store_true", help="run the staged CLI process smoke"
    )
    args = parser.parse_args()
    windows = args.platform == "windows"
    name = "mairc-discovery.exe" if windows else "mairc-discovery"
    if args.binary.name != name:
        parser.error(f"expected {name}")
    if args.native and _host() != (args.platform, args.architecture):
        parser.error("--native requires a matching host")
    files = {
        name: _read(args.binary),
        "LICENSE": _read(ROOT / "LICENSE"),
        "NOTICE": _read(ROOT / "NOTICE"),
        "THIRD-PARTY.txt": _notices(args.licenses),
        "nostr.md": _read(ROOT / "docs/federation/nostr.md"),
    }
    if (
        not windows
        and os.name == "posix"
        and not args.binary.stat().st_mode & stat.S_IXUSR
    ):
        parser.error("helper is missing its executable bit")
    blob = _pack(files, windows)
    with tempfile.TemporaryDirectory(prefix="discovery-") as temp:
        stage = Path(temp).resolve() / "bundle"
        _unpack(blob, files, windows, stage)
        _trial(stage, files, name, args.native)

    stem = f"mairc-discovery_{args.platform}_{args.architecture}"
    filename = stem + (".zip" if windows else ".tar.gz")
    args.out.mkdir(mode=0o700, parents=True)
    (args.out / filename).write_bytes(blob)
    line = f"{hashlib.sha256(blob).hexdigest()}  {filename}\n"
    (args.out / f"SHA256SUMS.{stem}").write_bytes(line.encode())
    print(line, end="")


if __name__ == "__main__":
    main()
