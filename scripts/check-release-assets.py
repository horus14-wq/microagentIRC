#!/usr/bin/env python3
"""Check the exact manifest and contents of candidate release assets."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import stat
import tarfile
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[1]
BINARIES = ("mairc", "maircd", "mairc-net", "mairc-discovery")
ARCHIVE_NAME = re.compile(r"mairc_(linux|darwin|windows)_(amd64|arm64)\.(tar\.gz|zip)")
DOCUMENTS = {"LICENSE", "NOTICE", "THIRD-PARTY.txt", "skills/mairc/SKILL.md"}


def digest(path):
    """Read a file incrementally and return its lower-case SHA-256 digest."""
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def checksum_entries(path):
    """Parse GNU checksum lines with exactly one entry per safe basename."""
    entries = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        match = re.fullmatch(r"[a-f0-9]{64}  ([^/\\]+)", line)
        if not match:
            raise ValueError("invalid checksum entry")
        checksum, name = line.split("  ", 1)
        if name in entries:
            raise ValueError("duplicate checksum entry")
        entries[name] = checksum
    return entries


def _windows_machine(archive, name, arch):
    # ARM64 Windows can run x64 programs under emulation. Check the PE
    # signature and COFF machine field on each sibling before native smoke.
    machine = {"amd64": 0x8664, "arm64": 0xAA64}[arch]
    with archive.open(name) as source:
        dos = source.read(64)
        offset = int.from_bytes(dos[60:64], "little")
        if len(dos) != 64 or dos[:2] != b"MZ" or not 64 <= offset <= 1_048_576:
            raise ValueError(f"invalid Windows executable header in {name}")
        source.read(offset - 64)
        header = source.read(26)
        if (len(header) != 26 or header[:4] != b"PE\x00\x00"
                or int.from_bytes(header[4:6], "little") != machine
                or header[24:26] != b"\x0b\x02"):
            raise ValueError(f"expected {arch} PE32+ executable in {name}")


def _linux_machine(archive, member, arch):
    # The supported targets use 64-bit little-endian ELF. Static PIE uses
    # ET_DYN, so check the entry address as well as the image type.
    cpu = {"amd64": 62, "arm64": 183}[arch]
    with archive.extractfile(member) as source:
        header = source.read(64)
    if (len(header) != 64 or header[:7] != b"\x7fELF\x02\x01\x01"
            or int.from_bytes(header[16:18], "little") not in (2, 3)
            or int.from_bytes(header[18:20], "little") != cpu
            or int.from_bytes(header[24:32], "little") == 0):
        raise ValueError(f"expected {arch} ELF executable in {member.name}")


def _darwin_machine(archive, member, arch):
    # A per-target build must contain a thin Mach-O executable. Rosetta can
    # otherwise make a mislabeled x86-64 member pass smoke on Apple silicon.
    cpu = {"amd64": 0x01000007, "arm64": 0x0100000C}[arch]
    with archive.extractfile(member) as source:
        header = source.read(32)
    if (len(header) != 32 or header[:4] != b"\xcf\xfa\xed\xfe"
            or int.from_bytes(header[4:8], "little") != cpu
            or int.from_bytes(header[12:16], "little") != 2):
        raise ValueError(f"expected {arch} Mach-O executable in {member.name}")


def check_darwin_linkage(path):
    """Validate an otool -L listing for one executable and reject external database or OpenSSL libraries."""
    lines = path.read_text(encoding="utf-8").splitlines()
    if not lines or not lines[0].endswith(":"):
        raise ValueError("invalid macOS linkage listing")
    executable = lines[0].removesuffix(":")
    for line in lines[1:]:
        dependency = line.strip().rsplit(" (", 1)[0]
        if (not dependency.startswith(("/usr/lib/", "/System/Library/"))
                or ".." in dependency.split("/")):
            raise ValueError(f"non-system macOS dependency {dependency} in {executable}")
        library = dependency.rsplit("/", 1)[-1].casefold()
        if "sqlite" in library:
            raise ValueError(f"dynamic SQLite dependency {dependency} in {executable}")
        if any(name in library for name in ("sqlcipher", "libcrypto", "libssl")):
            raise ValueError(f"dynamic codec dependency {dependency} in {executable}")


def check_archive(path):
    """Require exactly the named regular files and all four nonempty executables."""
    match = ARCHIVE_NAME.fullmatch(path.name)
    if not match or (match[1] == "windows") != (match[3] == "zip"):
        raise ValueError(f"unexpected archive name {path.name}")
    windows = match[1] == "windows"
    executables = {name + (".exe" if windows else "") for name in BINARIES}
    expected = DOCUMENTS | executables
    if windows:
        with zipfile.ZipFile(path) as archive:
            members = archive.infolist()
            names = [member.filename for member in members]
            for member in members:
                kind = stat.S_IFMT(member.external_attr >> 16)
                if (member.orig_filename != member.filename or member.is_dir()
                        or kind not in (0, stat.S_IFREG) or member.file_size == 0):
                    raise ValueError(f"invalid ZIP member {member.filename} in {path.name}")
            if len(names) != len(expected) or set(names) != expected:
                raise ValueError(f"missing, duplicate or unexpected member in {path.name}")
            for name in sorted(executables):
                _windows_machine(archive, name, match[2])
            bad = archive.testzip()
            if bad:
                raise ValueError(f"corrupt ZIP member {bad} in {path.name}")
            notices = archive.read("THIRD-PARTY.txt") if "THIRD-PARTY.txt" in names else b""
    else:
        check_machine = _darwin_machine if match[1] == "darwin" else _linux_machine
        with tarfile.open(path, "r:gz") as archive:
            members = archive.getmembers()
            names = [member.name for member in members]
            for member in members:
                if (not member.isfile() or member.size == 0
                        or (member.name in executables and not member.mode & stat.S_IXUSR)):
                    raise ValueError(f"invalid tar member {member.name} in {path.name}")
                if member.name in executables:
                    check_machine(archive, member, match[2])
            notices = b""
            if "THIRD-PARTY.txt" in names:
                with archive.extractfile("THIRD-PARTY.txt") as source:
                    notices = source.read()
    if len(names) != len(expected) or set(names) != expected:
        raise ValueError(f"missing, duplicate or unexpected member in {path.name}")
    required = (
        b"* rusqlite ", b"* libp2p-noise ", b"* nostr ", b"* sqlcipher-src ", b"* openssl-src ",
        b"sqlcipher/LICENSE-sqlcipher", b"sqlcipher/LICENSE-libtomcrypt",
    )
    if not all(marker in notices for marker in required):
        raise ValueError(f"incomplete cargo-about notices in {path.name}")


def expected_assets(omitted_mac):
    """Return the target archives and two SDK package names for this checkout."""
    archives = {f"mairc_{os}_{arch}.{ext}" for os, ext in
                (("linux", "tar.gz"), ("darwin", "tar.gz"), ("windows", "zip"))
                for arch in ("amd64", "arm64")}
    if len(omitted_mac) != len(set(omitted_mac)):
        raise ValueError("duplicate Mac omission")
    for arch in omitted_mac:
        archives.remove(f"mairc_darwin_{arch}.tar.gz")
    python = tomllib.loads((ROOT / "sdk/python/pyproject.toml").read_text(encoding="utf-8"))["project"]
    npm = json.loads((ROOT / "sdk/typescript/package.json").read_text(encoding="utf-8"))
    packages = {f"mairc-{python['version']}-py3-none-any.whl", f"mairc-{npm['version']}.tgz"}
    return archives, packages


def collect_artifacts(source, output):
    """Flatten downloaded artifacts only after checking for basename collisions."""
    files = {}
    for artifact in source.iterdir():
        if artifact.is_symlink() or not artifact.is_dir():
            raise ValueError(f"unexpected artifact entry {artifact.name}")
        for path in artifact.iterdir():
            if path.is_symlink() or not path.is_file():
                raise ValueError(f"unexpected artifact file {path.name}")
            if path.name in files:
                raise ValueError(f"duplicate artifact file {path.name}")
            files[path.name] = path
    output.mkdir()
    for name, path in files.items():
        shutil.copyfile(path, output / name)


def check_files(manifest, entries, archives, packages):
    """Verify the merged staging directory, source checksums and archive layout."""
    shards = {
        f"SHA256SUMS.{name.removesuffix('.tar.gz').removesuffix('.zip')}": {name}
        for name in archives
    }
    shards["SHA256SUMS.sdk"] = packages
    expected = archives | packages | set(shards) | {manifest.name}
    files = {path.name: path for path in manifest.parent.iterdir()}
    if set(files) != expected or any(path.is_symlink() or not path.is_file() for path in files.values()):
        raise ValueError("missing, duplicate or unexpected staged file")
    for shard, names in shards.items():
        if checksum_entries(files[shard]) != {name: entries[name] for name in names}:
            raise ValueError(f"checksum shard differs from manifest in {shard}")
    for name, checksum in entries.items():
        if digest(files[name]) != checksum:
            raise ValueError(f"checksum mismatch in {name}")
        if name in archives:
            check_archive(files[name])


def main():
    """Validate a manifest or inspect one archive without running its contents."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", nargs="?", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--archive", type=Path)
    mode.add_argument("--collect", nargs=2, type=Path, metavar=("ARTIFACTS", "OUTPUT"))
    mode.add_argument("--darwin-linkage", type=Path, metavar="OTOOL_LISTING")
    parser.add_argument("--files", action="store_true", help="check the exact staging directory")
    parser.add_argument("--omit-mac", nargs="*", choices=["amd64", "arm64"], default=[])
    args = parser.parse_args()
    try:
        if any(value is not None for value in (args.archive, args.collect, args.darwin_linkage)):
            if args.manifest is not None or args.files or args.omit_mac:
                parser.error("archive, collection and linkage checks are separate from manifest validation")
            if args.archive is not None:
                check_archive(args.archive)
            elif args.collect is not None:
                collect_artifacts(*args.collect)
            else:
                check_darwin_linkage(args.darwin_linkage)
            return
        if args.manifest is None:
            parser.error("a manifest or --archive is required")
        entries = checksum_entries(args.manifest)
        archives, packages = expected_assets(args.omit_mac)
        if set(entries) != archives | packages:
            raise ValueError("missing, duplicate or unexpected archive or SDK package")
        if args.files:
            check_files(args.manifest, entries, archives, packages)
        print(f"Verified {len(entries)} distinct release asset names")
    except (OSError, ValueError, tarfile.TarError, zipfile.BadZipFile) as error:
        raise SystemExit(str(error)) from error


if __name__ == "__main__":
    main()
