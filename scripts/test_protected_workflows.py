"""Exercise protected coordination against one staged binary on disposable loopback."""

import argparse
import json
import os
import socket
import subprocess
import tempfile
from pathlib import Path

if __package__:
    from .test_conversations import _daemon, _shim
    from .test_protected import _card, _keys, _pin, _profile, _scan
else:
    from test_conversations import _daemon, _shim
    from test_protected import _card, _keys, _pin, _profile, _scan

_REVIEW = "protected_review"
_NOTICE = "protected_notice"
_MARKERS = ("request-private-43", "answer-private-17", "note-private-29", "summary-private-71")


def _call(client, tool, action, **fields):
    raw = client(tool, action=action, **fields)
    if not raw.startswith("{"):
        raise AssertionError(f"{tool} {action} failed")
    page = json.loads(raw)
    assert "items" in page
    return page


def _denied(client, tool, action, **fields):
    raw = client(tool, action=action, **fields)
    assert raw.startswith(("protected delivery unavailable", "invalid protected message",
                           "unavailable in protected mode"))


def _discovery(binary, profile):
    requests = [
        ("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                        "clientInfo": {"name": "workflow-test", "version": "1"}}),
        ("tools/list", {}),
        ("tools/list", {"_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {},
        }}),
    ]
    lines = "".join(json.dumps({"jsonrpc": "2.0", "id": i, "method": method,
                                "params": params}) + "\n"
                    for i, (method, params) in enumerate(requests))
    for required in (True, False):
        env = profile.copy()
        if not required:
            del env["MAIRC_PRIVATE"]
        result = subprocess.run([binary, "stdio"], cwd=env["HOME"], env=env, input=lines,
                                text=True, capture_output=True, timeout=20, check=True)
        replies = [json.loads(line) for line in result.stdout.splitlines()]
        assert [reply["id"] for reply in replies] == [0, 1, 2]
        assert replies[0].get("result", {}).get("protocolVersion") == "2025-06-18"
        for reply, modern in zip(replies[1:], (False, True), strict=True):
            if "error" in reply:
                code = reply["error"].get("code")
                raise AssertionError(
                    f"tools/list failed (required={required}, modern={modern}, "
                    f"code={code if isinstance(code, int) else 'unknown'})"
                )
            tools = reply["result"]["tools"]
            [name_tool] = [tool for tool in tools if tool["name"] == "irc_name"]
            assert ("outputSchema" in name_tool) == modern
            names = [tool["name"] for tool in tools]
            for name in ("irc_protected_review", "irc_protected_notice"):
                assert names.count(name) == int(required)
    for command in ("review", "notify", "inbox"):
        result = subprocess.run([binary, command], cwd=profile["HOME"], env=profile,
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=10, check=False)
        assert result.returncode != 0 and b"unavailable in protected mode" in result.stderr


def _exercise(binary, env, clients):
    owner, reviewer, worker = clients
    request, answer, note, summary = _MARKERS
    invitation = {"to": "Brook", "op": "request1", "text": request, "ttl": 120, "note": note}
    registration = {"job": "build1", "peer": "Leaf", "ttl": 120}
    report = {"peer": "Ember", "job": "build1", "update": "done", "state": "completed", "summary": summary}
    with (_daemon(binary, env), _shim(binary, owner) as a, _shim(binary, reviewer) as b,
          _shim(binary, worker) as c):
        _discovery(binary, owner)
        for client, name in zip((a, b, c), ("Ember", "Brook", "Leaf"), strict=True):
            assert client("name", name=name) == "you are " + name
        _call(a, _REVIEW, "bind")
        assert a("name", name="Maple") == "you are Maple"
        assert a("name", name="Ember") == "you are Ember"
        _call(a, _REVIEW, "bind")
        _call(b, _REVIEW, "bind")
        _denied(a, _REVIEW, "request", **invitation)
        _denied(a, "review", "request", **invitation)
        for profile, name in ((reviewer, "Brook"), (worker, "Leaf")):
            _pin(binary, owner, _card(binary, profile, name))
            _pin(binary, profile, _card(binary, owner, "Ember"))
        sent = _call(a, _REVIEW, "request", **invitation)
        assert a("name", name="Maple") == "name taken"
        assert b("name", name="Lake") == "name taken"
        assert _call(a, _REVIEW, "request", **invitation) == sent
        _denied(a, _REVIEW, "request", **dict(invitation, text="changed"))
        review_id = sent["items"][0]["id"]
        _denied(c, _REVIEW, "status", id=review_id)
        [item] = _call(b, _REVIEW, "inbox")["items"]
        assert item["text"] == request and item["note"] == note
        response = {"id": review_id, "revision": 1, "state": "accepted", "op": "accept",
                        "text": answer, "note": note}
        accepted = _call(b, _REVIEW, "respond", **response)
        assert _call(b, _REVIEW, "respond", **response) == accepted
        _denied(a, _REVIEW, "cancel", id=review_id, revision=1, op="stale")
        _denied(b, _REVIEW, "cancel", id=review_id, revision=2, op="wrong-owner")
        _call(a, _NOTICE, "register", **registration)
        _denied(b, _NOTICE, "report", **report)
        done = _call(c, _NOTICE, "report", **report)
        assert done == _call(c, _NOTICE, "report", **report)
        _denied(c, _NOTICE, "report", **dict(report, update="late"))
        _denied(c, _NOTICE, "report", **dict(report, summary="changed"))
        for marker in _MARKERS:
            _scan(Path(env["HOME"]), marker)
    with (_daemon(binary, env), _shim(binary, owner) as a, _shim(binary, worker) as c):
        assert a("name") == "you are Ember"
        assert c("name") == "you are Leaf"
        [item] = _call(a, _REVIEW, "status", id=review_id)["items"]
        assert item["reply"] == answer and item["note"] == note and item["revision"] == 2
        stopped = _call(a, _REVIEW, "cancel", id=review_id, revision=2, op="stop")
        assert stopped["items"][0]["state"] == "cancelled"
        page = _call(a, _NOTICE, "poll")
        [item] = page["items"]
        assert item["summary"] == summary and item["from"] == "Leaf"
        _call(a, _NOTICE, "ack", cursor=page["cursor"])
        assert _call(c, _NOTICE, "status", job="build1", peer="Ember")["acknowledged"]
        _call(a, _NOTICE, "revoke", job="build1")
        _denied(c, _NOTICE, "status", job="build1", peer="Ember")
        _denied(a, _NOTICE, "register", **registration)
        for marker in _MARKERS:
            _scan(Path(env["HOME"]), marker)


def main():
    """Use an explicit staged executable with fresh hub, client and key homes."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    binary = parser.parse_args().binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="mairc-wf-") as folder:
        home = Path(folder) / "hub"
        home.mkdir(mode=0o700)
        env = dict.fromkeys((
            "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TMPDIR", "XDG_CONFIG_HOME",
            "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "XDG_DATA_HOME",
        ), folder)
        env.update(MAIRC_HOME=str(home), PATH=os.defpath)
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        (home / "config.json").write_text(json.dumps({
            "listen": f"127.0.0.1:{port}", "private_cooldown_s": 0,
        }))
        clients = [_profile(env, tag) for tag in ("a", "b", "c")]
        try:
            _exercise(binary, env, clients)
        finally:
            for profile in clients:
                _keys(binary, profile, "stop", ok=None)
    print("Protected workflow checks passed")


if __name__ == "__main__":
    main()
