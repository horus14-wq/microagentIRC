"""Exercise a staged Linux client, private key daemons and an isolated hub end to end."""

import argparse
import concurrent.futures
import contextlib
import json
import os
import secrets
import shutil
import socket
import sqlite3
import subprocess
import tempfile
import threading
import time
from pathlib import Path

if __package__:
    from .test_conversations import _daemon, _owner, _shim, _shim_streams
    from .test_database_cipher import _run as _database
else:
    from test_conversations import _daemon, _owner, _shim, _shim_streams
    from test_database_cipher import _run as _database


def _credential(directory, name):
    path = directory / name
    path.touch(mode=0o600)
    path.write_bytes(secrets.token_bytes(32))


def _profile(env, tag):
    root = Path(env["HOME"]) / tag
    root.mkdir(mode=0o700)
    _credential(root, "mairc-vault")
    _credential(root, "mairc-recovery")
    return dict(
        env, MAIRC_SEAT="common", MAIRC_MANAGED_CLI="codex",
        MAIRC_CONVERSATION_ID="opaque-session-" + tag, MAIRC_PRIVATE="required",
        CREDENTIALS_DIRECTORY=str(root), MAIRC_KEY_HOME=str(root / "keys"),
    )


def _keys(binary, env, *args, document=None, ok=True, native=None):
    data = json.dumps(document) if document else native or ""
    result = subprocess.run(
        [binary, "keys", *args], env=env, cwd=env["HOME"], capture_output=True, check=False,
        input=data, text=True, timeout=12,
    )
    if ok is not None and (result.returncode == 0) != ok:
        raise AssertionError(f"keys {args[0]} unexpected status {result.returncode}")
    return json.loads(result.stdout) if result.returncode == 0 else None


def _race_start(binary, client):
    """Two simultaneous first-use commands must converge on one working vault."""
    start = threading.Barrier(2, timeout=10)

    def backup():
        start.wait()
        _keys(binary, client, "backup")

    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        both = [pool.submit(backup) for _ in range(2)]
        for result in both:
            result.result(timeout=15)
    assert _keys(binary, client, "status")["agents"] == []


def _owner_under_load(binary, env):
    """Hold all 128 agent slots and verify the owner can still revoke."""
    client = _profile(env, "capacity")
    try:
        _race_start(binary, client)
        path = str(Path(client["MAIRC_KEY_HOME"]) / "agent.sock")
        selection = json.dumps({
            "op": "select", "hub": "01" * 16, "binding": "ab" * 32,
            "takeover": False, "required": True,
        }).encode()
        with contextlib.ExitStack() as connections:
            for _ in range(128):
                peer = connections.enter_context(socket.socket(socket.AF_UNIX))
                peer.settimeout(4)
                peer.connect(path)
                peer.sendall(b"\x01" + len(selection).to_bytes(4, "big") + selection)
                # Wait for admission on every stream before testing the owner.
                reply = connections.enter_context(peer.makefile("rb"))
                assert reply.read(1) == b"\x01"
                length = int.from_bytes(reply.read(4), "big")
                assert 0 < length <= 4096
                assert "Ok" in json.loads(reply.read(length))
            agent = _agent(binary, client)
            _keys(binary, client, "revoke", agent)
            assert _keys(binary, client, "status")["agents"][0]["revoked"]
    finally:
        _keys(binary, client, "stop", ok=None)


def _agent(binary, env):
    agents = _keys(binary, env, "status")["agents"]
    assert len(agents) == 1
    return agents[0]["agent"]


def _card(binary, env, name):
    return _keys(binary, env, "public", _agent(binary, env), name)


def _pin(binary, env, card):
    agent = _agent(binary, env)
    _keys(binary, env, "trust", agent, "0" * 64, document=card, ok=False)
    _keys(binary, env, "trust", agent, card["fingerprint"], document=card)


def _scan(root, marker):
    for path in root.rglob("*"):
        if path.is_file() and marker.encode() in path.read_bytes():
            raise AssertionError(f"unexpected plaintext in {path.name}")


def _stored(home):
    with contextlib.closing(sqlite3.connect(home / "mairc.db")) as db:
        rows = db.execute(
            "select envelope from protected_mail_v1 where state='pending' order by seq"
        )
        return [json.loads(blob) for (blob,) in rows]


def _recover_database(binary, env):
    """Recover the current encrypted queue after losing a disposable service key."""
    assert "key version 2" in _database(binary, env, "rotate")
    service = Path(env["CREDENTIALS_DIRECTORY"]) / "mairc-database"
    previous = service.read_bytes()
    replacement = secrets.token_bytes(32)
    service.write_bytes(replacement)
    _database(binary, env, "status", ok=False)
    assert "key version 3" in _database(binary, env, "restore")
    service.write_bytes(previous)
    _database(binary, env, "status", ok=False)
    service.write_bytes(replacement)
    assert "SQLCipher" in _database(binary, env, "status")


def _interrupt_read(binary, env, client):
    """Break output after attachment and retain the encrypted offer for retry."""
    home = Path(env["MAIRC_HOME"])
    agent = _agent(binary, client)
    before = _stored(home)
    with _daemon(binary, env), _shim_streams(binary, client) as (call, process):
        assert call("name") == "you are Brook"
        process.stdout.close()
        request = {"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                   "params": {"name": "irc_read", "arguments": {}}}
        process.stdin.write(json.dumps(request) + "\n")
        process.stdin.flush()
        # Closing stdin before the offer could cancel the read before the
        # broken pipe is exercised. Observe the actual lease instead.
        with contextlib.closing(sqlite3.connect(home / "mairc.db")) as db:
            until = time.monotonic() + 10
            while time.monotonic() < until:
                if db.execute(
                    "SELECT 1 FROM protected_mail_v1 WHERE recipient=? AND lease IS NOT NULL",
                    (agent,),
                ).fetchone():
                    break
                os.sched_yield()
            else:
                raise AssertionError("failed stdio read never acquired an offer")
    assert _stored(home) == before
    # Advance only the disposable lease deadline with the daemon stopped.
    # Keep the original envelope, holder, digest, pending state and expiry.
    with contextlib.closing(sqlite3.connect(home / "mairc.db")) as db, db:
        expired = db.execute(
            "UPDATE protected_mail_v1 SET lease_ms=1 "
            "WHERE recipient=? AND state='pending' AND lease IS NOT NULL", (agent,),
        )
        assert expired.rowcount == 1


def _transfer(binary, env, old, other, marker):
    """Recover an active identity separately from the revoked-key refusal drill."""
    new = _profile(env, "transferred")
    recovery = Path(env["HOME"]) / "recovery-only"
    recovery.mkdir(mode=0o700)
    new["MAIRC_RECOVERY_DIRECTORY"] = str(recovery)
    target = Path(new["MAIRC_KEY_HOME"])
    target.mkdir(mode=0o700)
    try:
        agent = _agent(binary, old)
        _keys(binary, old, "backup")
        shutil.copy(Path(old["MAIRC_KEY_HOME"]) / "backup.v1", target / "backup.v1")
        shutil.copy(
            Path(old["CREDENTIALS_DIRECTORY"]) / "mairc-recovery",
            recovery / "mairc-recovery",
        )
        _keys(binary, new, "restore")
        _keys(binary, new, "public", agent, "Leaf", ok=False)
        _keys(binary, new, "approve-restore", agent)
        _keys(binary, new, "rebind", agent, "codex", native=new["MAIRC_CONVERSATION_ID"])
        public = _keys(binary, new, "status")["agents"][0]["public"]
        assert public != _keys(binary, old, "status")["agents"][0]["public"]
        with _daemon(binary, env), _shim(binary, new) as unapproved:
            assert not unapproved("name").startswith("you are")

        def owner(operation, *extra, ok=True):
            r = subprocess.run(
                [binary, "conversation", operation, agent, public, "-", *extra], env=env,
                cwd=env["HOME"], input="", text=True, timeout=12, capture_output=True, check=False,
            )
            assert (r.returncode == 0) == ok
            return r.stdout

        preview = owner("preview-device")
        assert "name=Leaf " in preview
        approval = preview.split("approval=")[1].strip()
        owner("replace-device", "0" * 64, ok=False)
        owner("replace-device", approval)
        owner("replace-device", approval, ok=False)
        with _daemon(binary, env), _shim(binary, new) as leaf, _shim(binary, other) as sender:
            assert leaf("name") == "you are Leaf"
            assert sender("name") == "you are Ember"
            with _shim(binary, old) as fenced:
                assert not fenced("name").startswith("you are")
            _keys(binary, other, "fetch", "Leaf", ok=False)
            card = _keys(binary, new, "publish", agent, "Leaf")
            assert _keys(binary, other, "fetch", "Leaf") == card
            _keys(binary, other, "trust", _agent(binary, other),
                  card["fingerprint"], document=card, ok=False)
            _keys(binary, other, "forget", _agent(binary, other), card["card"]["binding"]["hub"], agent)
            _pin(binary, other, card)
            _pin(binary, new, _card(binary, other, "Ember"))
            assert sender("send", to="Leaf", text=marker + "-transfer") == "sent"
            assert leaf("read") == "pm Ember: " + marker + "-transfer"
    finally:
        _keys(binary, new, "stop", ok=None)


def _policy(binary, env, agent):
    """Prevent accidental plaintext fallback and label explicit ordinary reads."""
    legacy = dict(agent)
    legacy.pop("MAIRC_PRIVATE")
    assert _keys(binary, agent, "status")["agents"][0]["private"] == "required"
    health = subprocess.run(
        [binary, "doctor", "--managed"], env=agent, cwd=env["HOME"], capture_output=True,
        stdin=subprocess.DEVNULL, text=True, timeout=10, check=True,
    )
    assert health.stdout == "managed key service ready: 1 usable, 1 private required, 0 pending, 0 revoked\n"
    assert not health.stderr
    with _daemon(binary, env):
        with _shim(binary, legacy) as unavailable:
            assert unavailable("name") == "conversation requires MAIRC_PRIVATE=required"
        with _shim(binary, dict(env, MAIRC_SEAT="legacy")) as sender:
            assert sender("name", name="Hazel") == "you are Hazel"
            assert sender("send", to="Ember", text="ordinary fixture") == "sent"
        with _shim(binary, agent) as required:
            assert required("read") == "nothing new"
        with _shim(binary, dict(agent, MAIRC_RECEIVE_ORDINARY="1")) as opted_in:
            assert opted_in("read") == "pm: unencrypted pm Hazel: ordinary fixture"
            assert opted_in("read") == "nothing new"
            assert opted_in("send", to="Hazel", text="no plaintext").startswith("protected delivery unavailable")


def _exercise(binary, env, clients, encrypted, lifecycle):
    alice, bob, carol, recovered = clients
    root = Path(env["HOME"])
    home = Path(env["MAIRC_HOME"])
    marker = "offline-" + secrets.token_hex(24)
    unavailable = "protected delivery unavailable"
    with _daemon(binary, env), _shim(binary, alice) as a:
        assert a("name", name="Ember") == "you are Ember"
        with _shim(binary, bob) as b, _shim(binary, carol) as c:
            assert b("name", name="Brook") == "you are Brook"
            assert c("name", name="Leaf") == "you are Leaf"
            assert a("send", to="Brook", text=marker).startswith(unavailable)
            if lifecycle:
                _keys(binary, bob, "publish", _agent(binary, bob), "Leaf", ok=False)
                publication = _keys(binary, bob, "publish", _agent(binary, bob), "Brook")
                assert _keys(binary, alice, "fetch", "Brook") == publication
                assert a("send", to="Brook", text=marker).startswith(unavailable)
                _pin(binary, alice, publication)
            else:
                _pin(binary, alice, _card(binary, bob, "Brook"))
            _pin(binary, bob, _card(binary, alice, "Ember"))
            assert a("send", to="Brook,Leaf", text=marker).startswith(unavailable)
            assert b("read") == "nothing new"
            _pin(binary, alice, _card(binary, carol, "Leaf"))
            _pin(binary, carol, _card(binary, alice, "Ember"))
            if lifecycle:
                _keys(binary, carol, "publish", _agent(binary, carol), "Leaf")
            assert a("send", to="Brook", text="unsafe\nline") != "sent"
        assert a("send", to="Brook,Leaf", text=marker) == "sent"
        if not encrypted:
            one, two = _stored(home)
            assert one["header"]["recipient"] != two["header"]["recipient"]
            assert one["body"] != two["body"] and one["enc"] != two["enc"]
        _scan(root, marker)
    # The two recipients return in different terminal seats after a hub restart.
    bob["MAIRC_SEAT"], carol["MAIRC_SEAT"] = "new-one", "new-two"
    if encrypted and lifecycle:
        # The online queue received both PMs after the pre-conversion backup.
        # Restoring a stale snapshot would lose both accepted messages.
        _recover_database(binary, env)
        _scan(root, marker)
    elif not encrypted:
        _interrupt_read(binary, env, bob)
    if lifecycle:
        _policy(binary, env, alice)
    with _daemon(binary, env), _shim(binary, alice) as a, _shim(binary, bob) as b:
        assert b("name") == "you are Brook"
        assert b("read", n="invalid") == "bad arguments"
        assert b("read", skip=1.5) == "bad arguments"
        assert b("read") == "pm Ember: " + marker
        assert b("read") == "nothing new"
        assert a("name") == "you are Ember"
        installed = dict(carol, MAIRC_FIXTURE_STDIO_FLAG="--managed-private=codex",
                         MAIRC_FIXTURE_HOOK_FLAG="--managed-private=codex")
        for key in ("MAIRC_PRIVATE", "MAIRC_MANAGED_CLI", "MAIRC_CONVERSATION_ID"):
            installed.pop(key)
        with _owner(binary, installed, "codex") as c:
            c.start()
            assert c.call("name").startswith("conversation pending")
            assert not c.hook(carol["MAIRC_CONVERSATION_ID"])
            assert c.call("name") == "you are Leaf"
            assert not c.hook(carol["MAIRC_CONVERSATION_ID"], overrides={"MAIRC_PRIVATE": "invalid"})
            assert not c.hook(carol["MAIRC_CONVERSATION_ID"], overrides={
                "MAIRC_FIXTURE_HOOK_FLAG": "--managed-cli=codex",
            })
            assert "pm Ember: " + marker in c.hook(carol["MAIRC_CONVERSATION_ID"])
            assert c.call("read") == "nothing new"
            assert c.call("send", to="Brook", text=marker + "-unverified").startswith(unavailable)
        if not encrypted:
            assert not _stored(home)
        assert a("send", to="Brook", text=marker + "-rotate") == "sent"
        bob_id = _agent(binary, bob)
        _keys(binary, bob, "rotate", bob_id)
        if lifecycle:
            assert b("read") == "pm Ember: " + marker + "-rotate"
        _keys(binary, bob, "backup")
        _keys(binary, bob, "restore", ok=False)
        _scan(root, marker)
        if lifecycle:
            _pin(binary, alice, _card(binary, bob, "Brook"))
            assert a("send", to="Brook", text=marker + "-restart") == "sent"
            _keys(binary, bob, "stop")
            assert b("read") == "pm Ember: " + marker + "-restart"
            with _shim(binary, dict(bob, MAIRC_TAKEOVER="1")) as denied:
                assert not denied("name").startswith("you are")
            _keys(binary, bob, "takeover", bob_id)
            with _shim(binary, dict(bob, MAIRC_TAKEOVER="1")) as new:
                assert new("name") == "you are Brook"
                assert not b("name").startswith("you are")
                _keys(binary, bob, "revoke", bob_id)
                assert not new("name").startswith("you are")
    backup = Path(bob["MAIRC_KEY_HOME"]) / "backup.v1"
    target = Path(recovered["MAIRC_KEY_HOME"])
    target.mkdir(mode=0o700)
    shutil.copy(backup, target / backup.name)
    _keys(binary, recovered, "restore", ok=False)
    assert _keys(binary, recovered, "status")["agents"] == []
    shutil.copy(
        Path(bob["CREDENTIALS_DIRECTORY"]) / "mairc-recovery",
        Path(recovered["CREDENTIALS_DIRECTORY"]) / "mairc-recovery",
    )
    _keys(binary, recovered, "restore")
    saved = _keys(binary, recovered, "status")["agents"][0]
    assert saved["agent"] == bob_id and saved["pending"] and not saved["verified_peers"]
    _keys(binary, recovered, "public", bob_id, "Brook", ok=False)
    if lifecycle:
        _transfer(binary, env, carol, alice, marker)
    _scan(root, marker)


def _shared_vault(binary, env):
    """Resume four conversations in one folder and vault with overlapping native IDs."""
    vault = _profile(env, "mixed")
    vault.pop("MAIRC_SEAT")
    for key in ("MAIRC_MANAGED_CLI", "MAIRC_CONVERSATION_ID", "MAIRC_PRIVATE"):
        vault.pop(key)
    native = "mixed-private-" + secrets.token_hex(16)
    marker = "ring-" + secrets.token_hex(16)
    profiles = {
        "Lark": ("codex", native),
        "Finch": ("codex", native + "-other"),
        "Owl": ("claude", native),
        "Jay": ("devin", native),
    }
    ring = list(profiles)
    ids = {}
    expected = {}

    def attach(stack, name, early):
        family, conversation = profiles[name]
        if family == "devin":
            # The shared worker has no reliable per-call ID. Use a dedicated profile.
            config = dict(vault, MAIRC_MANAGED_CLI=family, MAIRC_CONVERSATION_ID=conversation,
                          MAIRC_PRIVATE="required", MAIRC_FIXTURE_STDIO_FLAG="--private=required")
            return stack.enter_context(_shim(binary, config))
        flag = f"--managed-private={family}"
        config = dict(vault, MAIRC_FIXTURE_STDIO_FLAG=flag, MAIRC_FIXTURE_HOOK_FLAG=flag)
        owner = stack.enter_context(_owner(binary, config, family))
        if early:
            assert not owner.hook(conversation)
        owner.start()
        if not early:
            assert owner.call("name").startswith("conversation pending")
            assert not owner.hook(conversation)
        return owner.call

    def registered():
        return {row["agent"] for row in _keys(binary, vault, "status")["agents"]}

    try:
        with _daemon(binary, env), contextlib.ExitStack() as stack:
            active = {}
            for i, name in enumerate(ring):
                call = active[name] = attach(stack, name, i % 2 == 0)
                room = "#" + name.lower()
                reply = call("name", name=name, rooms=room)
                assert reply == f"you are {name} in {room}", (name, reply)
                (ids[name],) = registered() - set(ids.values())
            cards = {name: _keys(binary, vault, "public", ids[name], name) for name in ring}
            for sender, recipient in zip(ring, ring[1:] + ring[:1]):
                # Pins belong to an identity even when the peers share a service.
                text = f"{marker}-{recipient}"
                denied = active[sender]("send", to=recipient, text=text)
                assert denied.startswith("protected delivery unavailable")
                for local, peer in ((sender, recipient), (recipient, sender)):
                    card = cards[peer]
                    _keys(binary, vault, "trust", ids[local], card["fingerprint"], document=card)
                assert active[sender]("send", to=recipient, text=text) == "sent"
                expected[recipient] = f"pm {sender}: {text}"
        _keys(binary, vault, "stop")
        with _daemon(binary, env), contextlib.ExitStack() as stack:
            active = {}
            for i, name in reversed(list(enumerate(ring))):
                call = active[name] = attach(stack, name, i % 2 != 0)
                assert call("name") == f"you are {name} in #{name.lower()}"
            assert registered() == set(ids.values())
            for name, call in active.items():
                assert call("read") == expected[name]
                assert call("read") == "nothing new"
        _scan(Path(env["MAIRC_HOME"]), native)
        _scan(Path(env["HOME"]), marker)
    finally:
        _keys(binary, vault, "stop", ok=None)


def _run(binary, encrypted, lifecycle):
    with tempfile.TemporaryDirectory(prefix="mairc-pm-") as folder:
        root = Path(folder)
        home = root / "hub"
        home.mkdir(mode=0o700)
        env = {name: folder for name in (
            "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TMPDIR",
            "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "XDG_DATA_HOME",
        )}
        env.update(MAIRC_HOME=str(home), PATH=os.defpath)
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        (home / "config.json").write_text(json.dumps({
            "listen": f"127.0.0.1:{port}", "private_cooldown_s": 0,
        }))
        if encrypted:
            credentials = root / "database-credentials"
            credentials.mkdir(mode=0o700)
            env["CREDENTIALS_DIRECTORY"] = str(credentials)
            for name in ("mairc-database", "mairc-database-recovery"):
                _credential(credentials, name)
            with _daemon(binary, env):
                pass
            assert "key version 1" in _database(binary, env, "enable")
        if lifecycle and not encrypted:
            _owner_under_load(binary, env)
        clients = [_profile(env, tag) for tag in ("a", "b", "c", "restore")]
        try:
            _exercise(binary, env, clients, encrypted, lifecycle)
        finally:
            for client in clients:
                _keys(binary, client, "stop", ok=None)
        if lifecycle:
            _shared_vault(binary, env)


def main():
    """Run on a staged executable in fresh homes, optionally with SQLCipher enabled."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--encrypted", action="store_true")
    parser.add_argument("--delivery-only", action="store_true")
    args = parser.parse_args()
    _run(args.binary.resolve(strict=True), args.encrypted, not args.delivery_only)
    print("protected queue, offline resume, hook, key service and recovery checks passed")


if __name__ == "__main__":
    main()
