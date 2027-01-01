"""Rehearse local rc12 adoption, an interrupted upgrade and a legacy reopen on Linux."""

import argparse
import contextlib
import json
import os
import re
import secrets
import socket
import sqlite3
import subprocess
import tempfile
from pathlib import Path

if __package__:
    from .test_conversations import _daemon, _shim
    from .test_protected import _agent, _keys
else:
    from test_conversations import _daemon, _shim
    from test_protected import _agent, _keys


def _command(binary, env, *args, ok=True, data=""):
    result = subprocess.run(
        [binary, *args], env=env, cwd=env["HOME"], text=True, input=data,
        timeout=20, check=False, capture_output=True,
    )
    if (result.returncode == 0) != ok:
        raise AssertionError(f"unexpected {args[0]} status {result.returncode}")
    return (result.stdout if ok else result.stderr).strip()


def _check_old_hub(reference, candidate, profile):
    init = {"method": "initialize", "id": 1, "jsonrpc": "2.0", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "adoption-fixture", "version": "1"},
    }}
    request = json.dumps(init) + "\n"
    required = dict(profile, MAIRC_PRIVATE="required")
    # A private connection must not initialize as ordinary mail after a
    # binary rollback, even if the older client ignores the environment.
    for option in ("--private=required", "--managed-private=codex"):
        old = subprocess.run(
            [reference, "stdio", option], env=required, cwd=required["HOME"],
            input=request, capture_output=True, text=True, timeout=10,
        )
        assert (old.returncode, old.stdout, old.stderr) == (2, "", "usage: mairc stdio\n")
    assert _command(candidate, profile, "stdio", "--private=required", ok=False, data=request) == (
        "usage: mairc stdio"
    )
    for client, args in ((profile, []), (required, ["--private=required"])):
        result = json.loads(_command(candidate, client, "stdio", *args, data=request))
        assert result["error"]["message"] == (
            "hub lacks conversation v1: upgrade the hub or choose a separate legacy profile"
        )
        assert not Path(profile["MAIRC_KEY_HOME"]).exists()


def _preview(binary, env, agent, count):
    preview = _command(binary, env, "conversation", "preview", "finch", agent)
    assert re.fullmatch(
        rf"name=Finch hub=[0-9a-f]{{32}} agent={agent} public=[0-9a-f]{{64}} unread={count} approval=[0-9a-f]{{64}}",
        preview,
    )
    return preview.rsplit("=", 1)[1]


def _check_ownership(home, agent, pending):
    with contextlib.closing(sqlite3.connect((home / "mairc.db").as_uri() + "?mode=ro", uri=True)) as db:
        assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        assert not db.execute("PRAGMA foreign_key_check").fetchall()
        assert db.execute(
            "SELECT c.agent,i.id FROM agent a JOIN conversation_v1 c ON c.seat=a.seat "
            "JOIN conversation_identity_v1 i ON i.name=a.name WHERE a.name='Finch'"
        ).fetchall() == [(agent, agent)]
        assert db.execute(
            "SELECT count(*) FROM delivery WHERE recipient='Finch' AND delivered_ms IS NULL"
        ).fetchone() == (pending,)


def _exercise(reference, candidate, root):
    env = {key: str(root) for key in (
        "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "XDG_DATA_HOME",
        "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "TMPDIR", "CREDENTIALS_DIRECTORY", "MAIRC_HOME",
    )}
    env["PATH"] = os.defpath
    secret = root / "mairc-vault"
    secret.touch(mode=0o600)
    secret.write_bytes(secrets.token_bytes(32))
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    (root / "config.json").write_text(json.dumps({
        "listen": f"127.0.0.1:{port}", "private_cooldown_s": 0,
    }))
    old = dict(env, MAIRC_SEAT="old-terminal")
    friend = dict(env, MAIRC_SEAT="friend")
    profile = dict(
        env, MAIRC_MANAGED_CLI="bot", MAIRC_CONVERSATION_ID="fresh-native-id",
        MAIRC_KEY_HOME=str(root / "private-keys"), MAIRC_SEAT="new-terminal",
    )
    with _daemon(reference, env):
        with _shim(reference, old) as legacy:
            assert legacy("name", name="Finch", rooms="#garden") == "you are Finch in #garden"
        with _shim(reference, friend) as sender:
            assert sender("name", name="Owl") == "you are Owl"
            assert sender("send", to="Finch", text="before migration") == "sent"
        _check_old_hub(reference, candidate, profile)

    with contextlib.ExitStack() as cleanup:
        cleanup.callback(_keys, candidate, profile, "stop", ok=None)
        with _daemon(candidate, env), _shim(candidate, profile) as target:
            # An identity may register before it takes a name. Leave it unused for adoption.
            target("who")
            agent = _agent(candidate, profile)
            assert re.fullmatch("[0-9a-f]{32}", agent)
            _command(candidate, env, "conversation", "preview", "Finch", agent, ok=False)
        first = _preview(candidate, env, agent, 1)

        # Another write between preview and approval must invalidate the old receipt.
        with _daemon(candidate, env), _shim(reference, friend) as sender:
            assert sender("name") == "you are Owl"
            assert sender("send", to="finch", text="after migration") == "sent"
        assert _command(candidate, env, "conversation", "adopt", "Finch", agent, first, ok=False) == (
            "adoption changed: review a new preview"
        )
        latest = _preview(candidate, env, agent, 2)
        assert latest != first
        assert _command(candidate, env, "conversation", "adopt", "Finch", agent, latest).startswith(
            "adopted name=Finch "
        )
        _check_ownership(root, agent, 2)

        # A rollback rehearsal uses this disposable compatibility copy only.
        # Neither the old terminal nor a legacy release may reclaim the adopted name.
        for daemon in (candidate, reference):
            with _daemon(daemon, env):
                _command(reference, env, "release", "Finch", ok=False)
                with _shim(reference, old) as legacy:
                    assert legacy("name", name="Finch") == "name taken"
                    assert "migration" not in legacy("read")
            _check_ownership(root, agent, 2)

        with _daemon(candidate, env), _shim(candidate, profile) as target:
            assert target("name") == "you are Finch in #garden"
            assert target("read").splitlines() == ["pm Owl: before migration", "pm Owl: after migration"]
            assert target("read") == "nothing new"
        _check_ownership(root, agent, 0)


def main():
    """Run with two different reviewed binaries and private temporary profiles."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--reference", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    args = parser.parse_args()
    reference = args.reference.resolve(strict=True)
    candidate = args.candidate.resolve(strict=True)
    if not __debug__ or reference.samefile(candidate):
        parser.error("use assertion-enabled Python and distinct rc12 and candidate binaries")
    with tempfile.TemporaryDirectory(prefix="mairc-adopt-") as folder:
        _exercise(reference, candidate, Path(folder))
    print("rc12 refusal, approved adoption, name isolation, legacy reopen and recovery passed")


if __name__ == "__main__":
    main()
