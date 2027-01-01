#!/usr/bin/env python3
"""Snapshot, migrate and recover a quiescent, explicitly named hub profile."""

import argparse
from contextlib import closing, contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import sqlite3
import stat
import subprocess
import tempfile

SQL = Path(__file__).resolve().parents[2] / "assets/sql"
DB = "mairc.db"
SQLITE_FILES = {DB, DB + "-wal", DB + "-shm", DB + "-journal"}
NET = "federation-net"
KEY = f"{NET}/identity.key"
MARKER = "federation-migration.json"
INTENT = ".federation-migration.pending.json"
STAGED_JSON = ".federation-migration.write.tmp"
OPERATOR_FILES = {INTENT, MARKER, STAGED_JSON}
BASE_TABLES = {"agent", "agent_room", "delivery", "hook_session", "message", "room_topic", "send_receipt"}
BASE_OBJECTS = {("index", "message_in_room")}
COORD_TABLES = {
    "notice_route": {"grant_hash", "owner_hash", "issuer", "origin", "name", "job", "deadline",
                     "retain_until", "ttl_ms"},
    "notice_update": {"id", "route", "update_key", "state", "summary", "at_ms", "offered", "acknowledged"},
    "review_binding": {"owner", "issuer", "name", "seat"},
    "review_request": {"id", "requester", "reviewer", "text", "reply", "state", "revision",
                       "created_ms", "updated_ms", "deadline_ms", "retain_until"},
    "review_operation": {"op_hash", "fingerprint", "review_id", "result"},
}
COORD_OBJECTS = {
    ("index", "notice_expiry"), ("index", "review_expiry"), ("index", "review_from"),
    ("index", "review_to"), ("index", "review_history"),
    ("trigger", "drop_notices_on_forget"), ("trigger", "revoke_review"),
}
EXTENSIONS = (
    "federation-pairs.sql", "federation-outbox.sql", "federation-inbox.sql",
    "federation-grants.sql", "federation-bindings.sql", "federation-delivery.sql",
    "federation-migration.sql",
)
# Only the daemon owns these migrations. A snapshot can contain any installed
# set. Running these assets on a legacy profile would create identities during
# an unrelated federation operation.
PRESERVED_SCHEMAS = (
    "identity-v1.sql", "protected-v1.sql", "protected-workflow-v1.sql",
    "fed-protected-v2.sql", "fed-protected-mail-v2.sql",
)
HUB_ID = re.compile(r"[0-9a-f]{32}")
PEER_ID = re.compile(r"[1-9A-HJ-NP-Za-km-z]{1,128}")
SHA256 = re.compile(r"[0-9a-f]{64}")


class MigrationError(Exception):
    """Report a recovery decision without exposing paths, credentials or message bodies."""


def _explicit(path):
    if not path.is_absolute() or ".." in path.parts:
        raise MigrationError("paths must be absolute and canonical")
    if path != path.resolve():
        raise MigrationError("paths must not pass through a symbolic link")
    return path


def _disjoint(*paths):
    paths = [_explicit(path) for path in paths]
    for index, path in enumerate(paths):
        for other in paths[index + 1:]:
            if path.is_relative_to(other) or other.is_relative_to(path):
                raise MigrationError("profile, snapshot and recovery paths must be disjoint")


def _offline(profile):
    if not profile.is_dir() or not (profile / DB).is_file():
        raise MigrationError("existing hub profile required")
    if os.path.lexists(profile / "daemon.pid"):
        raise MigrationError("stop the daemon and verify removal of its pid file first")


def _try_lock(descriptor, message):
    try:
        if os.name == "nt":
            import msvcrt
            msvcrt.locking(descriptor, msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError as error:
        raise MigrationError(message) from error


def _reparse(info):
    return bool(getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT)


def _check_lock_file(path, info):
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or _reparse(info):
        raise MigrationError("invalid profile lock")
    if os.name != "nt" and (info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) != 0o600):
        raise MigrationError("invalid profile lock")
    if not os.path.samestat(info, path.lstat()):
        raise MigrationError("profile lock changed")


@contextmanager
def _lock(profile):
    # The sibling persists so operations on an absent restore destination can coordinate.
    path = profile.with_name(f".{profile.name}.federation-migration.lock")
    if path.is_symlink() or (os.path.lexists(path) and _reparse(path.lstat())):
        raise MigrationError("invalid profile lock")
    flags = os.O_RDWR | os.O_CREAT | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    descriptor = os.open(path, flags, 0o600)
    try:
        _check_lock_file(path, os.fstat(descriptor))
        _try_lock(descriptor, "another profile operation is active")
        _check_lock_file(path, os.fstat(descriptor))
        yield
    finally:
        os.close(descriptor)


@contextmanager
def _writer_lock(profile):
    # Retain the same shared-kernel lock as a current daemon, including before PID publication.
    if os.name == "nt":
        path = profile / "daemon.lock"
        try:
            _check_lock_file(path, path.lstat())
        except FileNotFoundError:
            yield
            return
        descriptor = os.open(path, os.O_RDWR)
    else:
        path = profile
        descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        info = os.fstat(descriptor)
        if os.name == "nt":
            _check_lock_file(path, info)
        _try_lock(descriptor, "profile writer is active")
        if not os.path.samestat(info, path.lstat()):
            raise MigrationError("profile writer lock changed")
        yield
    finally:
        os.close(descriptor)


@contextmanager
def _profile(profile):
    with _lock(profile):
        _offline(profile)
        with _writer_lock(profile):
            _offline(profile)
            yield


def _file_digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def _inventory(root):
    entries = {}

    def visit(path):
        mode = path.lstat()
        name = path.relative_to(root).as_posix()
        bits = stat.S_IMODE(mode.st_mode)
        if stat.S_ISDIR(mode.st_mode):
            entries[name] = ["directory", bits]
            for item in sorted(path.iterdir()):
                visit(item)
        elif stat.S_ISREG(mode.st_mode) and mode.st_nlink == 1:
            entries[name] = ["file", bits, _file_digest(path)]
        else:
            raise MigrationError("profile contains a link or unsupported file type")

    visit(root)
    return entries


def _sync_directory(path):
    if os.name != "nt":
        descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)


def _sync_tree(path, entries):
    for name, entry in entries.items():
        if entry[0] == "file":
            with (path / name).open("rb") as file:
                os.fsync(file.fileno())
    for name, entry in reversed(entries.items()):
        if entry[0] == "directory":
            _sync_directory(path / name)


def _json_bytes(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode() + b"\n"


def _json_file(path, value, scratch):
    raw = _json_bytes(value)
    if scratch.exists():
        mode = scratch.lstat()
        if not stat.S_ISREG(mode.st_mode) or mode.st_nlink != 1:
            raise MigrationError("invalid migration staging file")
        scratch.unlink()
    descriptor = os.open(scratch, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(descriptor, "wb") as output:
        output.write(raw)
        output.flush()
        os.fsync(output.fileno())
    scratch.replace(path)
    _sync_directory(path.parent)


def _json_read(path):
    raw = path.read_bytes()
    try:
        value = json.loads(raw)
    except (UnicodeError, ValueError) as error:
        raise MigrationError("invalid snapshot or migration record") from error
    if not isinstance(value, dict) or raw != _json_bytes(value):
        raise MigrationError("invalid snapshot or migration record")
    return value


def _schema_objects(db):
    items = db.execute("SELECT type, name, tbl_name, sql FROM sqlite_schema "
                       "WHERE substr(name, 1, 7) != 'sqlite_' ORDER BY type, name")
    return {(kind, name): (table, sql) for kind, name, table, sql in items}


def _columns(db, name):
    return {item[1]: item[2:] for item in db.execute("SELECT * FROM pragma_table_xinfo(?)", (name,))}


def _schema(db):
    if (db.execute("PRAGMA user_version").fetchone() != (0,)
            or db.execute("PRAGMA application_id").fetchone() != (0,)):
        raise MigrationError("unsupported hub schema")
    actual = _schema_objects(db)
    with closing(sqlite3.connect(":memory:")) as reference:
        reference.executescript((SQL / "schema.sql").read_text(encoding="utf-8"))
        for filename in EXTENSIONS:
            reference.executescript((SQL / filename).read_text(encoding="utf-8"))
        supported = _schema_objects(reference)
        for filename in PRESERVED_SCHEMAS:
            reference.executescript((SQL / filename).read_text(encoding="utf-8"))
            updated = _schema_objects(reference)
            group = updated.keys() - supported.keys()
            # In particular, accepting conversation rows without the ownership
            # triggers would make a subsequent legacy reopen unsafe.
            supported = updated
            if group.isdisjoint(actual):
                continue
            for key in group:
                if actual.get(key) != supported[key]:
                    raise MigrationError("unsupported hub schema")
                if key[0] == "table":
                    parents = reference.execute('SELECT "table" FROM pragma_foreign_key_list(?)', (key[1],))
                    if any(("table", parent) not in actual for parent, in parents):
                        raise MigrationError("unsupported hub schema")
        extras = BASE_OBJECTS | COORD_OBJECTS | {("table", name) for name in COORD_TABLES}
        if set(actual) - (set(supported) | extras):
            raise MigrationError("unsupported hub schema")
        if not BASE_TABLES <= {name for kind, name in actual if kind == "table"}:
            raise MigrationError("unsupported hub schema")
        for key, (table, definition) in actual.items():
            kind, name = key
            if key in supported and table != supported[key][0]:
                raise MigrationError("unsupported hub schema")
            if kind == "table" and name in COORD_TABLES:
                if set(_columns(db, name)) != COORD_TABLES[name]:
                    raise MigrationError("unsupported hub schema")
            elif kind == "table":
                foreign_keys = "SELECT * FROM pragma_foreign_key_list(?)"
                if (_columns(db, name) != _columns(reference, name)
                        or list(db.execute(foreign_keys, (name,)))
                        != list(reference.execute(foreign_keys, (name,)))):
                    raise MigrationError("unsupported hub schema")
                if name in BASE_TABLES and "COLLATE NOCASE" in supported[key][1].upper():
                    if "COLLATE NOCASE" not in definition.upper():
                        raise MigrationError("unsupported hub schema")
            elif key in supported and definition != supported[key][1]:
                raise MigrationError("unsupported hub schema")
    return actual


def _integrity(db):
    if db.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
        raise MigrationError("SQLite integrity verification failed")
    if db.execute("PRAGMA foreign_key_check").fetchone() is not None:
        raise MigrationError("SQLite foreign-key verification failed")


@contextmanager
def _database_copy(profile):
    if any(os.path.lexists(profile / (DB + suffix)) for suffix in (".switch", ".cipher")):
        raise MigrationError("finish database maintenance with a compatible mairc build")
    # SQLite may recover or recreate a sidecar on open. Do that on a private copy.
    with tempfile.TemporaryDirectory(prefix="mairc-recovery-db-") as temp:
        root = Path(temp)
        for name in SQLITE_FILES:
            if (profile / name).is_file():
                shutil.copy2(profile / name, root / name)
        with closing(sqlite3.connect((root / DB).as_uri() + "?mode=rw", uri=True)) as db:
            _integrity(db)
            _schema(db)
            yield db


def _restore_copy(source, entries, destination):
    if os.path.lexists(destination):
        raise MigrationError("recovery destination already exists")
    with tempfile.TemporaryDirectory(prefix=".mairc-recovery-", dir=destination.parent) as temp:
        copy = Path(temp) / "profile"
        shutil.copytree(source, copy)
        if _inventory(copy) != entries:
            raise MigrationError("profile changed during copy")
        with _database_copy(copy):
            pass
        _sync_tree(copy, entries)
        if os.path.lexists(destination):
            raise MigrationError("recovery destination already exists")
        copy.rename(destination)
        _sync_directory(destination.parent)


def backup(profile, snapshot):
    """Publish a restorable full copy only after all original bytes are verified."""
    _disjoint(profile, snapshot)
    with _profile(profile):
        if os.path.lexists(snapshot):
            raise MigrationError("snapshot destination already exists")
        entries = _inventory(profile)
        with tempfile.TemporaryDirectory(prefix=".mairc-snapshot-", dir=snapshot.parent) as temp:
            staged = Path(temp) / "snapshot"
            staged.mkdir(mode=0o700)
            _restore_copy(profile, entries, staged / "profile")
            if _inventory(profile) != entries:
                raise MigrationError("profile changed during backup")
            _json_file(staged / "manifest.json", {"version": 1, "files": entries}, staged / ".manifest")
            staged.rename(snapshot)
            _sync_directory(snapshot.parent)


def verify_snapshot(snapshot):
    """Check every archived path, byte digest, mode and recovered SQLite relationship."""
    _explicit(snapshot)
    if not snapshot.is_dir() or set(item.name for item in snapshot.iterdir()) != {"manifest.json", "profile"}:
        raise MigrationError("verified full-profile snapshot required")
    manifest_path = snapshot / "manifest.json"
    mode = manifest_path.lstat()
    if not stat.S_ISREG(mode.st_mode) or mode.st_nlink != 1:
        raise MigrationError("invalid snapshot manifest")
    if os.name != "nt" and (stat.S_IMODE(snapshot.stat().st_mode) & 0o077
                            or stat.S_IMODE(mode.st_mode) & 0o077):
        raise MigrationError("snapshot and manifest must be private")
    manifest = _json_read(manifest_path)
    entries = _inventory(snapshot / "profile")
    if manifest != {"version": 1, "files": entries} or DB not in entries:
        raise MigrationError("snapshot is incomplete or has changed")
    with _database_copy(snapshot / "profile"):
        pass
    return entries, _file_digest(manifest_path)


def _quote(table):
    return '"' + table.replace('"', '""') + '"'


def _data_digest(db, table):
    fields = [f"{_quote(name)} COLLATE BINARY" for name in _columns(db, table)]
    order = ", ".join(fields)
    digest = hashlib.sha256()
    for row in db.execute(f"SELECT * FROM {_quote(table)} ORDER BY {order}"):
        values = [{"blob": value.hex()} if isinstance(value, bytes) else value for value in row]
        digest.update(_json_bytes(values))
    return digest.digest()


def _local(db):
    if ("table", "federation_hub") not in _schema_objects(db):
        return None
    row = db.execute("SELECT hub_id, display, handle FROM federation_hub WHERE singleton = 1").fetchone()
    if row is not None and (not HUB_ID.fullmatch(row[0]) or not isinstance(row[1], str)):
        raise MigrationError("invalid stored hub identity")
    return row


def _record(db):
    if ("table", "federation_migration") not in _schema_objects(db):
        return None
    row = db.execute("SELECT hub_id, hub_display, peer_id, key_digest, snapshot_digest "
                     "FROM federation_migration WHERE singleton = 1").fetchone()
    if row is None:
        return None
    hub_id, display, peer, key_digest, snapshot = row
    if not (HUB_ID.fullmatch(hub_id) and re.fullmatch(r"[A-Za-z][A-Za-z0-9_-]{1,39}", display)
            and PEER_ID.fullmatch(peer)
            and SHA256.fullmatch(key_digest) and SHA256.fullmatch(snapshot)):
        raise MigrationError("invalid committed migration record")
    return {"version": 1, "hubId": hub_id, "display": display, "peerId": peer,
            "keyDigest": key_digest, "snapshotDigest": snapshot}


def _assert_unchanged(profile, old, snapshot_entries, prior, current, prepared):
    files = _inventory(profile)
    ignored = SQLITE_FILES | (OPERATOR_FILES if prepared else set())
    if prepared and KEY not in snapshot_entries:
        ignored |= {KEY}
        if NET not in snapshot_entries:
            ignored |= {NET}
    if {path: entry for path, entry in files.items() if path not in ignored} != {
        path: entry for path, entry in snapshot_entries.items() if path not in ignored
    }:
        raise MigrationError("profile has later writes and requires reconciliation")
    before = _schema_objects(prior)
    after = _schema_objects(current)
    if any(after.get(key) != value for key, value in before.items()):
        raise MigrationError("profile schema changed and requires reconciliation")
    before_tables = {name for kind, name in before if kind == "table"} | {"sqlite_sequence"}
    if _local(prior) is None:
        before_tables.discard("federation_hub")
    for table in before_tables:
        if _data_digest(prior, table) != _data_digest(current, table):
            raise MigrationError("profile has later writes and requires reconciliation")
    if not prepared and before != after:
        raise MigrationError("reference snapshot differs from profile schema")
    for kind, table in set(after) - set(before):
        if kind == "table" and table not in {"federation_hub", "federation_migration"}:
            if current.execute(f"SELECT 1 FROM {_quote(table)} LIMIT 1").fetchone() is not None:
                raise MigrationError("federation data requires reconciliation")
    if _inventory(old) != snapshot_entries:
        raise MigrationError("snapshot changed during verification")


def _run_identity(executable, operation, profile):
    environment = {key: os.environ[key] for key in ("SystemRoot", "WINDIR") if key in os.environ}
    result = subprocess.run([executable, operation, profile], env=environment, cwd=profile.parent,
                            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=15,
                            encoding="ascii", check=False)
    if result.returncode != 0:
        raise MigrationError("network identity provisioning or verification failed")
    return result.stdout.strip()


def _peer(executable, profile, run, *, create=False):
    key = profile / KEY
    if create and not key.exists():
        created = run(executable, "init", profile / NET)
    else:
        created = None
    info = key.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise MigrationError("invalid network identity file")
    if os.name != "nt" and stat.S_IMODE(info.st_mode) != 0o600:
        raise MigrationError("network identity file must be private")
    peer = run(executable, "peer", profile / NET)
    if not PEER_ID.fullmatch(peer) or (created is not None and created != peer):
        raise MigrationError("network identity verification failed")
    return peer, _file_digest(key)


def _read_intent(profile, snapshot_digest, display):
    intent = _json_read(profile / INTENT)
    required = {"version", "hubId", "display", "snapshotDigest"}
    if (set(intent) not in (required, required | {"peerId", "keyDigest"})
            or intent.get("version") != 1 or intent.get("snapshotDigest") != snapshot_digest
            or intent.get("display") != display or not HUB_ID.fullmatch(intent.get("hubId", ""))):
        raise MigrationError("pending migration does not match this snapshot and display")
    if "peerId" in intent and (not PEER_ID.fullmatch(intent["peerId"])
                              or not SHA256.fullmatch(intent["keyDigest"])):
        raise MigrationError("invalid pending network identity")
    return intent


def _marker(profile, db, snapshot_digest, peer, key_digest):
    record = _record(db)
    local = _local(db)
    if (record is None or local is None or record["hubId"] != local[0]
            or record["snapshotDigest"] != snapshot_digest
            or record["peerId"] != peer or record["keyDigest"] != key_digest):
        raise MigrationError("committed hub and network identity do not match")
    if (profile / MARKER).exists() and _json_read(profile / MARKER) != record:
        raise MigrationError("completion marker does not match committed migration")
    return record


def _install_sql(db, filename):
    statement = ""
    for line in (SQL / filename).read_text(encoding="utf-8").splitlines(keepends=True):
        statement += line
        if sqlite3.complete_statement(statement):
            db.execute(statement)
            statement = ""
    if statement.strip():
        raise MigrationError("invalid migration schema asset")


def _checkpoint(_name):
    pass


def migrate(profile, snapshot, net_executable, display, *, run=_run_identity, checkpoint=_checkpoint):
    """Initialize an offline profile and resume at the file or SQLite commit boundary."""
    _disjoint(profile, snapshot, net_executable)
    if not net_executable.is_file() or not re.fullmatch(r"[A-Za-z][A-Za-z0-9_-]{1,39}", display):
        raise MigrationError("explicit network executable and valid hub display required")
    with _profile(profile):
        current_entries = _inventory(profile)
        entries, digest = verify_snapshot(snapshot)
        original = snapshot / "profile"
        pending = profile / INTENT
        completed = profile / MARKER
        with _database_copy(original) as prior, _database_copy(profile) as current:
            identity = _local(current)
            record = _record(current)
            have_intent = pending.exists()
            scratch_present = (profile / STAGED_JSON).exists()
            if record is not None:
                if not completed.exists():
                    _read_intent(profile, digest, display)
                    _assert_unchanged(profile, original, entries, prior, current, True)
                if KEY not in current_entries:
                    raise MigrationError("committed network identity is missing")
                peer, key_digest = _peer(net_executable, profile, run)
                marker = _marker(profile, current, digest, peer, key_digest)
                if not completed.exists():
                    _json_file(completed, marker, profile / STAGED_JSON)
                pending.unlink(missing_ok=True)
                _sync_directory(profile)
                return
            if completed.exists():
                raise MigrationError("migration marker exists without a committed identity")
            if have_intent:
                intent = _read_intent(profile, digest, display)
            else:
                current_entries.pop(STAGED_JSON, None)
                if current_entries != entries or OPERATOR_FILES.intersection(entries):
                    raise MigrationError("snapshot does not match the original profile")
                if identity is not None and identity[1] != display:
                    raise MigrationError("existing hub display differs from requested display")
                if KEY not in entries:
                    tables = _schema_objects(current)
                    for table in ("federation_pair", "federation_spoke_endpoint", "federation_machine_grant"):
                        if ("table", table) in tables and current.execute(
                            f"SELECT 1 FROM {_quote(table)} LIMIT 1"
                        ).fetchone():
                            raise MigrationError("existing federation requires its original private identity")
                intent = {"version": 1, "hubId": identity[0] if identity else secrets.token_hex(16),
                          "display": display, "snapshotDigest": digest}
            _assert_unchanged(profile, original, entries, prior, current, have_intent or scratch_present)
            if not have_intent:
                _json_file(pending, intent, profile / STAGED_JSON)

        if "peerId" in intent and not (profile / KEY).exists():
            raise MigrationError("prepared network identity is missing")
        peer, key_digest = _peer(net_executable, profile, run, create="peerId" not in intent)
        checkpoint("identity-file-written")
        if "peerId" in intent and (intent["peerId"], intent["keyDigest"]) != (peer, key_digest):
            raise MigrationError("prepared network identity changed")
        intent.update(peerId=peer, keyDigest=key_digest)
        _json_file(pending, intent, profile / STAGED_JSON)
        checkpoint("identity-ready")

        _offline(profile)
        with _database_copy(original) as prior:
            uri = (profile / DB).as_uri() + "?mode=rw"
            with closing(sqlite3.connect(uri, uri=True, isolation_level=None)) as db:
                db.execute("PRAGMA foreign_keys = ON")
                db.execute("PRAGMA synchronous = FULL")
                db.execute("BEGIN IMMEDIATE")
                try:
                    _integrity(db)
                    _schema(db)
                    _assert_unchanged(profile, original, entries, prior, db, True)
                    for filename in EXTENSIONS:
                        _install_sql(db, filename)
                    hub_id = intent["hubId"]
                    if _local(db) is None:
                        db.execute("INSERT INTO federation_hub VALUES(1, ?, ?, ?)",
                                   (hub_id, display, f"{display}-{hub_id[:7]}"))
                    if _local(db)[:2] != (hub_id, display):
                        raise MigrationError("hub identity changed before commit")
                    db.execute("INSERT INTO federation_migration VALUES(1, ?, ?, ?, ?, ?)",
                               (hub_id, display, peer, key_digest, digest))
                    _integrity(db)
                    marker = _marker(profile, db, digest, peer, key_digest)
                    checkpoint("before-commit")
                    db.execute("COMMIT")
                except BaseException:
                    if db.in_transaction:
                        db.execute("ROLLBACK")
                    raise
        checkpoint("after-commit")
        _json_file(completed, marker, profile / STAGED_JSON)
        pending.unlink()
        _sync_directory(profile)


def verify(profile, snapshot, net_executable, *, run=_run_identity):
    """Verify both identity components and the durable completion marker."""
    _disjoint(profile, snapshot, net_executable)
    with _profile(profile):
        _inventory(profile)
        _, digest = verify_snapshot(snapshot)
        with _database_copy(profile) as db:
            if not (profile / MARKER).is_file():
                raise MigrationError("migration completion marker is missing")
            peer, key_digest = _peer(net_executable, profile, run)
            _marker(profile, db, digest, peer, key_digest)


def restore(snapshot, destination):
    """Materialize an independently verified snapshot at a new explicit path."""
    _disjoint(snapshot, destination)
    with _lock(destination):
        entries, _ = verify_snapshot(snapshot)
        _restore_copy(snapshot / "profile", entries, destination)


def rollback(profile, snapshot, destination=None):
    """Retain compatible state or stage a rollback that discards no later writes."""
    _disjoint(profile, snapshot, *([destination] if destination is not None else []))
    with _profile(profile):
        _inventory(profile)
        entries, digest = verify_snapshot(snapshot)
        original = snapshot / "profile"
        with _database_copy(profile) as current, _database_copy(original) as prior:
            record = _record(current)
            prepared = (profile / INTENT).exists()
            completed = (profile / MARKER).exists()
            if completed and record is None:
                raise MigrationError("migration marker exists without a committed identity")
            if record is not None:
                _marker(profile, current, digest, record["peerId"], _file_digest(profile / KEY))
            elif prepared:
                intent = _json_read(profile / INTENT)
                _read_intent(profile, digest, intent.get("display"))
                if "keyDigest" in intent and _file_digest(profile / KEY) != intent["keyDigest"]:
                    raise MigrationError("prepared network identity changed")
            if destination is None:
                return
            if record is not None and _local(current)[1:] != (
                record["display"], f"{record['display']}-{record['hubId'][:7]}"
            ):
                raise MigrationError("hub display changed and requires reconciliation")
            _assert_unchanged(profile, original, entries, prior, current, prepared or record is not None)
        with _lock(destination):
            _restore_copy(original, entries, destination)


def main():
    """Dispatch explicit offline profile operations without printing private data."""
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for command in ("backup", "verify-snapshot", "migrate", "verify", "rollback", "restore"):
        sub = commands.add_parser(command)
        sub.add_argument("--snapshot", type=Path, required=True)
        if command in {"backup", "migrate", "verify", "rollback"}:
            sub.add_argument("--profile", type=Path, required=True)
        if command in {"migrate", "verify"}:
            sub.add_argument("--net-executable", type=Path, required=True)
        if command == "migrate":
            sub.add_argument("--display", required=True)
        if command in {"restore", "rollback"}:
            sub.add_argument("--restore-to", type=Path, required=command == "restore")
    args = parser.parse_args()
    try:
        match args.command:
            case "backup":
                backup(args.profile, args.snapshot)
                result = "snapshot verified"
            case "verify-snapshot":
                verify_snapshot(args.snapshot)
                result = "snapshot verified"
            case "migrate":
                migrate(args.profile, args.snapshot, args.net_executable, args.display)
                result = "migration verified"
            case "verify":
                verify(args.profile, args.snapshot, args.net_executable)
                result = "migration verified"
            case "rollback":
                rollback(args.profile, args.snapshot, args.restore_to)
                result = "current profile compatible" if args.restore_to is None else "rollback copy verified"
            case "restore":
                restore(args.snapshot, args.restore_to)
                result = "snapshot copy verified"
    except MigrationError as error:
        parser.exit(1, f"{error}\n")
    except (OSError, ValueError, TypeError, sqlite3.Error, subprocess.SubprocessError):
        parser.exit(1, "profile operation failed; preserve the profile and snapshot\n")
    print(result)


if __name__ == "__main__":
    main()
