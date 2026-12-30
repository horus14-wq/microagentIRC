"""Rehearse a migrated, populated synthetic hub and rollback in private temporary homes."""

import argparse
import asyncio
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
from contextlib import closing, contextmanager
import sqlite3
import stat
import subprocess
import sys
import tarfile
import tempfile
import traceback

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))


class Refusal(Exception):
    """Represent a safe-to-report refusal without exposing private data."""


def require(condition, code):
    """Stop the rehearsal on missing or inconsistent evidence."""
    if not condition:
        raise Refusal(code)


def digest(path):
    """Hash an ordinary staged file without publishing its contents."""
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def _unique_object(pairs):
    value = dict(pairs)
    require(len(value) == len(pairs), "ambiguous source content receipt")
    return value


def check_receipt(text, sha, tree):
    """Validate both RCH receipt lines and their base/tree against the candidate."""
    clean = [line for line in text.splitlines() if line.startswith("[RCH] clean-overlay receipt: ")]
    content = [line for line in text.splitlines() if line.startswith("[RCH] source content receipt: ")]
    require(len(clean) == len(content) == 1, "missing or ambiguous source receipt")
    pattern = r"\[RCH\] clean-overlay receipt: base=([0-9a-f]+) overlay-fingerprint=([0-9a-f]{64}) tree=([0-9a-f]+)"
    match = re.fullmatch(pattern, clean[0])
    require(match is not None and match[1] == sha and match[3] == tree, "source receipt mismatch")
    try:
        document = json.loads(content[0].split(": ", 1)[1], object_pairs_hook=_unique_object)
        roots = document["roots"]
        primary = roots[0]
        valid = (document["schema"] == "rch.source_content_receipt.v1"
                 and type(document["command_exit_code"]) is int and document["command_exit_code"] == 0
                 and re.fullmatch(r"[0-9a-f]{64}", document["command_sha256"]) is not None
                 and document["root_count"] == 1 and isinstance(roots, list) and len(roots) == 1
                 and primary["is_primary"] is True and primary["project_id"] == "microagentIRC"
                 and primary["mode"] == "full" and type(primary["file_count"]) is int
                 and isinstance(primary["files"], list) and len(primary["files"]) > 0
                 and primary["file_count"] == len(primary["files"])
                 and isinstance(primary["content_root"], str) and len(primary["content_root"]) > 0)
    except (ValueError, TypeError, KeyError, IndexError):
        valid = False
    require(valid, "invalid source content receipt")
    return primary


def verify_content(source, sha, primary):
    """Compare every received file to its Git blob using one cat-file batch."""
    expected = {}
    for item in primary["files"]:
        try:
            path, hashed, size, executable = item["path"], item["sha256"], item["byte_count"], item["executable"]
            safe = (isinstance(path, str) and path and not PurePosixPath(path).is_absolute()
                    and ".." not in PurePosixPath(path).parts and "\\" not in path
                    and re.fullmatch(r"[0-9a-f]{64}", hashed) is not None
                    and type(size) is int and size >= 0 and type(executable) is bool and path not in expected)
        except (KeyError, TypeError):
            safe = False
        require(safe, "invalid source content receipt")
        expected[path] = (hashed, size, executable)
    tree = subprocess.run(["git", "-C", str(source), "ls-tree", "-rz", "--full-tree", sha],
                          stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                          timeout=30, check=False)
    require(tree.returncode == 0, "candidate tree unavailable")
    objects = []
    seen = set()
    try:
        for entry in tree.stdout.split(b"\0"):
            if not entry:
                continue
            header, raw_path = entry.split(b"\t", 1)
            mode, kind, oid = header.split(b" ")
            path = raw_path.decode("utf-8", "strict")
            require(kind == b"blob" and mode in (b"100644", b"100755") and path not in seen
                    and path in expected and expected[path][2] == (mode == b"100755"), "dirty source overlay")
            seen.add(path)
            objects.append((path, oid))
    except (ValueError, UnicodeError):
        raise Refusal("candidate tree unavailable") from None
    require(seen == set(expected), "dirty source overlay")
    data = b"".join(oid + b"\n" for _, oid in objects)
    blobs = subprocess.run(["git", "-C", str(source), "cat-file", "--batch"], input=data,
                           stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=120, check=False)
    require(blobs.returncode == 0, "candidate content unavailable")
    stream = io.BytesIO(blobs.stdout)
    for path, oid in objects:
        header = stream.readline().rstrip(b"\n").split(b" ")
        try:
            valid_header = len(header) == 3 and header[0] == oid and header[1] == b"blob"
            size = int(header[2]) if valid_header else -1
        except ValueError:
            size = -1
        require(size == expected[path][1] and size >= 0, "dirty source overlay")
        content = stream.read(size)
        require(len(content) == size and stream.read(1) == b"\n"
                and hashlib.sha256(content).hexdigest() == expected[path][0], "dirty source overlay")
    require(stream.read() == b"", "candidate content unavailable")


def source_tree(source, sha):
    """Resolve a clean-overlay base commit tree without changing the repository."""
    require(re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", sha) is not None, "invalid candidate SHA")
    result = subprocess.run(["git", "-C", str(source), "rev-parse", "--verify", f"{sha}^{{tree}}"],
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                            timeout=15, check=False)
    tree = result.stdout.decode("ascii", "strict").strip()
    require(result.returncode == 0 and re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", tree) is not None,
            "candidate tree unavailable")
    return tree


def unpack(archive, destination, required):
    """Extract only named binaries from a regular-file tar archive under the private root."""
    with tarfile.open(archive, "r:gz") as package:
        return _extract(package, destination, required)


def unpack_prior(archive, destination, expected_sha256):
    """Verify a private copy of the compressed prior archive before extracting it."""
    require(re.fullmatch(r"[0-9a-f]{64}", expected_sha256), "invalid prior archive checksum")
    fd = os.open(archive, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as source, tempfile.TemporaryFile(dir=destination.parent) as verified:
        require(stat.S_ISREG(os.fstat(source.fileno()).st_mode), "prior archive must be a regular file")
        checksum = hashlib.sha256()
        while chunk := source.read(1024 * 1024):
            checksum.update(chunk)
            verified.write(chunk)
        require(checksum.hexdigest() == expected_sha256, "prior archive checksum mismatch")
        verified.seek(0)
        with tarfile.open(fileobj=verified, mode="r:gz") as package:
            return _extract(package, destination, {"mairc"})["mairc"]


def _extract(package, destination, required):
    destination.mkdir(mode=0o700)
    found = {}
    for item in package:
        path = PurePosixPath(item.name)
        require(not path.is_absolute() and ".." not in path.parts and "\\" not in item.name,
                "unsafe archive")
        require(item.isfile() or item.isdir(), "unsafe archive")
        if not item.isfile() or path.name not in required:
            continue
        require(path.name not in found and 0 < item.size <= 512 * 1024 * 1024, "ambiguous archive")
        stream = package.extractfile(item)
        require(stream is not None, "archive read failed")
        target = destination / path.name
        with stream, target.open("xb") as output:
            shutil.copyfileobj(stream, output, length=1024 * 1024)
        target.chmod(0o700)
        found[path.name] = target
    require(set(found) == set(required), "missing archive binary")
    return found


@contextmanager
def _profile_db(home):
    path = home / "mairc.db"
    require(not home.is_symlink() and os.path.lexists(path), "database unavailable")
    with tempfile.TemporaryDirectory(prefix="inspect-", dir=home.parent) as temporary:
        copy = Path(temporary)
        for suffix in ("", "-wal", "-shm", "-journal"):
            source = home / ("mairc.db" + suffix)
            if os.path.lexists(source):
                info = source.lstat()
                require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, "unsafe database file")
                shutil.copy2(source, copy / source.name)
        with closing(sqlite3.connect((copy / "mairc.db").as_uri() + "?mode=rw", uri=True)) as db, db:
            yield db


def inspect_db(home):
    """Require SQLite integrity on a copy, preserving the original sidecars."""
    with _profile_db(home) as db:
        require(db.execute("PRAGMA integrity_check").fetchall() == [("ok",)], "database integrity failed")
        require(db.execute("PRAGMA foreign_key_check").fetchall() == [], "database integrity failed")


def _files(home, names):
    records = {}
    for name in names:
        path = home / name
        require(path.is_file() and not path.is_symlink() and path.stat().st_nlink == 1,
                "identity or credential unavailable")
        records[name] = (digest(path), stat.S_IMODE(path.stat().st_mode))
    return records


def _legacy(home):
    # Bob stays on the same seat throughout. Carol's binding deliberately
    # changes during the approved spoke recovery on the first hub.
    with _profile_db(home) as db:
        rows = db.execute("SELECT a.name, a.seat FROM hook_session h JOIN agent a ON a.name=h.name "
                          "WHERE h.session='rehearsal-bob'").fetchall()
        require(len(rows) == 1 and rows[0][0] == "Bob" and rows[0][1], "legacy hook binding missing")
    return rows[0], _files(home, ("token", "config.json"))


def _identity(home):
    return _files(home, ("federation-migration.json", "federation-net/identity.key"))


def _continuity(home, legacy, identity):
    require(_legacy(home) == legacy, "legacy credentials or hook binding changed")
    require(_identity(home) == identity, "migration identity changed")


def federation_fingerprint(home):
    """Fingerprint federation schema, rows, credentials and marker on a private copy."""
    output = hashlib.sha256()
    for name in ("token", "config.json", "federation-migration.json", "federation-net/identity.key"):
        path = home / name
        require(path.is_file() and not path.is_symlink(), "identity or credential unavailable")
        output.update(name.encode() + b"\0" + oct(path.stat().st_mode & 0o7777).encode() + b"\0")
        output.update(bytes.fromhex(digest(path)))
    with _profile_db(home) as db:
        objects = db.execute("SELECT type, name, tbl_name, sql FROM sqlite_schema "
                             "WHERE substr(name, 1, 11) = 'federation_' "
                             "OR substr(tbl_name, 1, 11) = 'federation_' ORDER BY type, name").fetchall()
        require(any(kind == "table" and name == "federation_migration" for kind, name, _, _ in objects),
                "migration record unavailable")
        for item in objects:
            output.update(repr(item).encode() + b"\0")
            if item[0] == "table":
                table = '"' + item[1].replace('"', '""') + '"'
                rows = sorted(repr(row).encode() for row in db.execute(f"SELECT * FROM {table}"))
                for row in rows:
                    output.update(len(row).to_bytes(8, "big") + row)
    return output.hexdigest()


async def stop_legacy(world):
    """Stop a legacy daemon and require a clean exit before offline profile work."""
    if world.daemon is None:
        return
    await asyncio.to_thread(world.stop_daemon)
    events = [item for item in world.events if item.get("kind") == "daemon" and item.get("event") == "stop"]
    require(events and events[-1].get("code") == 0, "legacy daemon shutdown failed")


def tree_digest(root):
    """Fingerprint all regular profile bytes and modes while rejecting symlinks."""
    require(not root.is_symlink() and root.is_dir(), "unsafe profile")
    output = hashlib.sha256()
    for path in sorted(root.rglob("*")):
        require(not path.is_symlink() and (path.is_dir() or (path.is_file() and path.stat().st_nlink == 1)),
                "unsafe profile")
        output.update(str(path.relative_to(root)).encode() + b"\0")
        output.update(oct(path.stat().st_mode & 0o7777).encode() + b"\0")
        if path.is_file():
            output.update(bytes.fromhex(digest(path)))
    return output.hexdigest()


def _confine(root, *paths):
    # The migration adapter also creates sibling locks, so the root itself
    # cannot serve as a profile or recovery destination. New paths may be absent.
    root = root.resolve(strict=True)
    for raw in paths:
        path = Path(raw)
        require(path != root and path.is_relative_to(root) and path == path.resolve(), "unsafe profile")


def migrate(root, operation, profile, snapshot, net, *, expect=True):
    """Run the fixed migration adapter with all mutable paths under the temporary root."""
    root = root.resolve(strict=True)
    _confine(root, profile, snapshot)
    require(profile.is_dir(), "unsafe profile")
    script = SCRIPTS / "federation" / "migrate.py"
    require(script.is_file(), "migration adapter unavailable")
    args = [sys.executable, str(script), operation, "--profile", str(profile), "--snapshot", str(snapshot)]
    if operation in ("migrate", "verify"):
        _confine(root, net)
        args += ["--net-executable", str(net)]
    if operation == "migrate":
        args += ["--display", "StageHub"]
    env = {key:os.environ[key] for key in ("PATH", "LANG", "LC_ALL") if key in os.environ}
    env.update(HOME=str(root), USERPROFILE=str(root), APPDATA=str(root), LOCALAPPDATA=str(root),
               TMPDIR=str(root), TEMP=str(root), TMP=str(root))
    result = subprocess.run(args, cwd=root, env=env, stdin=subprocess.DEVNULL,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=60, check=False)
    require((result.returncode == 0) == expect, "migration operation failed" if expect else "migration refusal failed")


def verify_snapshot(root, snapshot):
    """Verify and materialize a snapshot only under the rehearsal root."""
    script = SCRIPTS / "federation" / "migrate.py"
    restored = root / (snapshot.name + "-restored")
    _confine(root, snapshot, restored)
    env = {key:os.environ[key] for key in ("PATH", "LANG", "LC_ALL") if key in os.environ}
    env.update(HOME=str(root), USERPROFILE=str(root), APPDATA=str(root), LOCALAPPDATA=str(root),
               TMPDIR=str(root), TEMP=str(root), TMP=str(root))
    for args in (("verify-snapshot", "--snapshot", str(snapshot)),
                 ("restore", "--snapshot", str(snapshot), "--restore-to", str(restored))):
        result = subprocess.run([sys.executable, str(script), *args], cwd=root, env=env,
                                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                stderr=subprocess.DEVNULL, timeout=60, check=False)
        require(result.returncode == 0, "snapshot verification failed")
    inspect_db(restored)
    return restored


def fail_startup(root, hub, candidate):
    """Inject an invalid operator socket path against an isolated profile copy."""
    from parity import child_env
    profile = root / ("startup-failure-" + hub.name)
    operator = root / ("fault-operator-" + hub.name)
    _confine(root, hub.world.home, profile, operator, candidate["maircd"], candidate["mairc-net"])
    tree_digest(hub.world.home)
    shutil.copytree(hub.world.home, profile, symlinks=False)
    operator.mkdir(mode=0o700)
    credential = operator / "credential"
    credential.write_text("temporary startup failure credential")
    credential.chmod(0o600)
    result = subprocess.run([str(candidate["maircd"]), "--admin-socket", str(operator / "missing" / "admin.sock"),
                             "--admin-credential-file", str(credential), "--net-executable", str(candidate["mairc-net"]),
                             "--net-profile", str(profile / "federation-net"), "--net-listen", f"127.0.0.1:{hub.listen}",
                             "--net-socks", hub.proxy], cwd=root, env=child_env(profile, root),
                            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                            timeout=15, check=False)
    require(result.returncode != 0, "invalid service startup succeeded")
    inspect_db(profile)
    _continuity(profile, hub.legacy, hub.identity)
    migrate(root, "verify", profile, root / ("snapshot-" + hub.name), candidate["mairc-net"])


def reject_unsafe_restore(root, profile, snapshot):
    """Refuse restoring a stale snapshot after the candidate accepted newer work."""
    destination = root / (snapshot.name + "-unsafe-restore")
    _confine(root, profile, snapshot, destination)
    env = {key:os.environ[key] for key in ("PATH", "LANG", "LC_ALL") if key in os.environ}
    env.update(HOME=str(root), USERPROFILE=str(root), APPDATA=str(root), LOCALAPPDATA=str(root),
               TMPDIR=str(root), TEMP=str(root), TMP=str(root))
    result = subprocess.run([sys.executable, str(SCRIPTS / "federation" / "migrate.py"), "rollback",
                             "--profile", str(profile), "--snapshot", str(snapshot),
                             "--restore-to", str(destination)], cwd=root, env=env,
                            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                            timeout=60, check=False)
    require(result.returncode == 1 and result.stderr.strip() in {
                b"profile has later writes and requires reconciliation",
                b"federation data requires reconciliation",
            }
            and not os.path.lexists(destination), "stale snapshot restore was not refused")


async def seed(hub):
    """Populate a reference-binary home with names, rooms, hook and pending inbox."""
    await asyncio.to_thread(hub.world.start_daemon)
    try:
        alice = await hub.agent("alice", "Alice")
        bob = await asyncio.to_thread(hub.world.stdio, "bob", {"CLAUDE_CODE_SESSION_ID": "rehearsal-bob"})
        hub.clients.append(bob)
        await asyncio.to_thread(bob.initialize)
        require(await asyncio.to_thread(bob.join, {"name": "Bob"}) == "you are Bob", "legacy seat missing")
        await hub.agent("carol", "Carol")
        await asyncio.to_thread(alice.ok, "irc_name", {"rooms":"#all,#work"})
        await asyncio.to_thread(alice.ok, "irc_send", {"to":"#work", "topic":True, "text":f"room on {hub.name}"})
        await asyncio.to_thread(alice.ok, "irc_send", {"to":"Bob", "text":"pending before migration"})
        await asyncio.to_thread(alice.ok, "irc_send", {"to":"Carol", "text":"hook before migration"})
    finally:
        await hub.stop()
        await stop_legacy(hub.world)


def _require_validation(results):
    required = {"prior_pending_checked", "paired_replay_checked", "spoke_recovery_checked", "newer_write_pending"}
    require(isinstance(results, dict) and set(results) == required and all(v is True for v in results.values()),
            "candidate validation incomplete")


async def run_profiles(root, prior, candidate):
    """Seed, migrate and exercise paired staged hubs, then reopen with prior binaries."""
    from parity import Bins, child_env, quiet_port
    from test_federation_end_to_end import Hub
    from test_net_service import _Proxy, _host
    from test_staged_pair import validate

    proxy = _Proxy()
    server = await asyncio.start_server(proxy.forward, "127.0.0.1", 0)
    address = f"127.0.0.1:{server.sockets[0].getsockname()[1]}"
    ports = [quiet_port(), quiet_port()]
    while ports[0] == ports[1]:
        ports[1] = quiet_port()
    hubs = [Hub(root, name, str(prior), str(candidate["maircd"]), str(candidate["mairc-net"]), address, port)
            for name, port in zip(("a", "b"), ports)]
    try:
        async with server:
            for hub in hubs:
                await seed(hub)
                inspect_db(hub.world.home)
                snapshot = root / ("snapshot-" + hub.name)
                before = tree_digest(hub.world.home)
                migrate(root, "migrate", hub.world.home, snapshot, candidate["mairc-net"], expect=False)
                require(tree_digest(hub.world.home) == before, "failed migration changed profile")
                migrate(root, "backup", hub.world.home, snapshot, candidate["mairc-net"])
                restored = verify_snapshot(root, snapshot)
                require(tree_digest(restored) == tree_digest(hub.world.home), "snapshot changed profile")
                hub.legacy = _legacy(restored)
                migrate(root, "migrate", hub.world.home, snapshot, candidate["mairc-net"])
                hub.identity = _identity(hub.world.home)
                migrate(root, "migrate", hub.world.home, snapshot, candidate["mairc-net"])
                migrate(root, "verify", hub.world.home, snapshot, candidate["mairc-net"])
                _continuity(hub.world.home, hub.legacy, hub.identity)
                await asyncio.to_thread(fail_startup, root, hub, candidate)
                hub.profile = hub.world.home / "federation-net"
                peer = subprocess.run([str(candidate["mairc-net"]), "peer", str(hub.profile)],
                                      cwd=root, env=child_env(hub.world.home, root),
                                      stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                      stderr=subprocess.DEVNULL, timeout=15, check=True)
                hub.peer = peer.stdout.decode("ascii").strip()
                hub.world.use(Bins(*(str(candidate["mairc"]),) * 4), "candidate")
                proxy.targets[_host(hub.name)] = hub.listen
            results = await validate(root, hubs, str(candidate["mairc-net"]), proxy, _host)
            _require_validation(results)
            for hub in hubs:
                inspect_db(hub.world.home)
                _continuity(hub.world.home, hub.legacy, hub.identity)
                reject_unsafe_restore(root, hub.world.home, root / ("snapshot-" + hub.name))
                migrate(root, "rollback", hub.world.home, root / ("snapshot-" + hub.name), candidate["mairc-net"])
                # The prior engine is untrusted for forward compatibility. Probe a
                # complete copy before allowing it near the retained current home.
                probe = root / ("prior-probe-" + hub.name)
                _confine(root, probe, hub.world.home, prior)
                before_probe = tree_digest(hub.world.home)
                shutil.copytree(hub.world.home, probe, symlinks=False)
                require(tree_digest(probe) == before_probe, "prior probe copy differs")
                hub.rollback_fingerprint = federation_fingerprint(hub.world.home)
                hub.world.home = probe
                hub.world.use(Bins(*(str(prior),) * 4), "rollback")
                await asyncio.to_thread(hub.world.start_daemon)
            bob = await hubs[0].agent("bob", "Bob")
            line = await asyncio.to_thread(bob.ok, "irc_read")
            require(line.count("write after upgrade") == 1, "newer write needs reconciliation")
            require("write after upgrade" not in await asyncio.to_thread(bob.ok, "irc_read"),
                    "rollback replay duplicated")
            # This older inbox on the second hub intentionally stayed unread.
            require((await hubs[1].hook("carol")).count("hook before migration") == 1,
                    "prior inbox needs reconciliation")
            require("hook before migration" not in await hubs[1].hook("carol"), "prior hook replay duplicated")
            for hub in hubs:
                await hub.stop()
                await stop_legacy(hub.world)
                inspect_db(hub.world.home)
                _continuity(hub.world.home, hub.legacy, hub.identity)
                require(federation_fingerprint(hub.world.home) == hub.rollback_fingerprint,
                        "prior engine changed federation state or credentials")
                migrate(root, "verify", hub.world.home, root / ("snapshot-" + hub.name), candidate["mairc-net"])
    finally:
        for hub in hubs:
            await hub.stop()
            await stop_legacy(hub.world)


def failure_site(exc):
    """Return only a checked-in helper's name and line, never profile paths or child output."""
    site = "rehearse.py"
    for frame, line in traceback.walk_tb(exc.__traceback__):
        path = Path(frame.f_code.co_filename)
        if path.parent in (SCRIPTS, SCRIPTS / "federation") and path.name in {
                "rehearse.py", "test_staged_pair.py", "test_federation_end_to_end.py",
                "test_net_service.py", "parity.py", "migrate.py"}:
            if frame.f_code.co_name == "require" and site != "rehearse.py":
                continue
            site = f"{path.name}:{frame.f_code.co_name}:{line}"
            if path.name == "test_staged_pair.py":
                break
    return site


def main():
    """Run only from explicit archives and an RCH receipt, never a user profile."""
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--candidate-archive", type=Path, required=True)
    parser.add_argument("--prior-archive", type=Path, required=True)
    parser.add_argument("--prior-archive-sha256", required=True,
                        help="lowercase SHA-256 from independently verified prior release evidence")
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--sha", required=True)
    parser.add_argument("--rch-stderr", type=Path, required=True)
    args = parser.parse_args()
    try:
        require(__debug__, "rehearsal assertions disabled")
        with tempfile.TemporaryDirectory(prefix="mairc-upgrade-rehearsal-") as temporary:
            root = Path(temporary).resolve()
            prior = unpack_prior(args.prior_archive, root / "prior", args.prior_archive_sha256)
            prior_provenance = {"archive_sha256": args.prior_archive_sha256, "binary_sha256": digest(prior)}
            tree = source_tree(args.source, args.sha)
            primary = check_receipt(args.rch_stderr.read_text(), args.sha, tree)
            verify_content(args.source, args.sha, primary)
            old_tempdir, tempfile.tempdir = tempfile.tempdir, str(root)
            try:
                candidate = unpack(args.candidate_archive, root / "candidate", {"mairc", "maircd", "mairc-net"})
                hashes = {name:digest(path) for name, path in candidate.items()}
                asyncio.run(asyncio.wait_for(run_profiles(root, prior, candidate), 300))
                print(json.dumps({"candidate_sha": args.sha, "binary_sha256": hashes,
                                  "prior": prior_provenance, "result": "passed"}, sort_keys=True))
            finally:
                tempfile.tempdir = old_tempdir
    except Exception as exc:
        # CLI boundary. Scenario failures and unexpected library errors may contain credentials.
        print(json.dumps({"result":"failed", "site":failure_site(exc),
                          "reconciliation":"required if newer writes cannot be reopened"}))
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
