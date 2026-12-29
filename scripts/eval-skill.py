#!/usr/bin/env python3
"""Replay the skill's MCP examples against a disposable loopback daemon with Python 3.10+."""

import argparse
import json
import os
import re
import secrets
import shutil
import socket
import subprocess
import tempfile
import time
from contextlib import closing
from http.client import HTTPConnection
from pathlib import Path


def _check(condition, message):
    if not condition:
        raise AssertionError(message)


class _Agent:
    """Keep one authenticated session per participant without using any installed client settings."""

    def __init__(self, address, token, seat):
        self.address = address
        self.headers = {"Content-Type": "application/json", "Authorization": f"Bearer {token}"}
        self.rpc("initialize", protocolVersion="2025-06-18", capabilities={},
                 clientInfo={"name": "eval", "version": "1"}, seat=seat)

    def post(self, path, data, headers=None):
        """Send one loopback request without proxy discovery, redirects or credential logging."""
        with closing(HTTPConnection(self.address, timeout=5)) as conn:
            conn.request("POST", path, json.dumps(data), self.headers | (headers or {}))
            response = conn.getresponse()
            _check(response.status == 200, f"{path} returned HTTP {response.status}")
            if session := response.getheader("Mcp-Session-Id"):
                self.headers["Mcp-Session-Id"] = session
            return json.load(response)

    def rpc(self, method="tools/call", **params):
        """Use the current MCP revision on the session established by legacy initialize."""
        if method == "initialize":
            headers = {"X-Mairc-Seat": "@eval/env:" + params.pop("seat")}
        else:
            version = "2026-07-28"
            params["_meta"] = {
                "io.modelcontextprotocol/protocolVersion": version,
                "io.modelcontextprotocol/clientCapabilities": {"extensions": {"io.modelcontextprotocol/tasks": {}}},
            }
            headers = {"MCP-Protocol-Version": version, "Mcp-Method": method}
            if method == "tools/call":
                headers["Mcp-Name"] = params["name"]
        result = self.post("/mcp", {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}, headers)
        _check("result" in result, f"{method} failed: {result.get('error', {}).get('message')}")
        return result["result"]

    def call(self, example, error=None):
        """Run one example and check whether the tool succeeded or returned the expected refusal."""
        result = self.rpc(**example)
        failure = result["content"][0]["text"] if result.get("isError") else None
        if error:
            _check(failure and failure.startswith(error), f"{example['name']} should have refused with {error}")
        else:
            _check(not failure, f"{example['name']} failed: {failure}")
        return result.get("structuredContent", result)


def _review(author, peer, invite, who):
    def available():
        return any(tool["name"] == "irc_review" for tool in author.rpc("tools/list")["tools"])

    _check(not available(), "review offered without a private binding")
    for agent in (author, peer):
        agent.headers["X-Mairc-Review"] = secrets.token_hex(32)
        agent.post("/v1/reviews", {"action": "bind"})
    _check(available(), "review unavailable after binding")
    task = author.call(invite)
    _check(task["status"] == "working" and author.call(who)["entries"], "pending review blocked chat")
    same = author.call(invite)
    pending = peer.post("/v1/reviews", {"action": "inbox"})["items"]
    _check(len(pending) == 1 and pending[0]["id"] == same["taskId"] == task["taskId"], "duplicate invitation")
    peer.post("/v1/reviews", {"action": "respond", "id": task["taskId"], "revision": pending[0]["revision"],
                              "state": "declined", "op": "decline-1"})
    done = author.rpc("tasks/get", taskId=task["taskId"])
    _check(done["status"] == "completed" and done["result"]["structuredContent"]["state"] == "declined",
           "task completion hid the peer's decision")
    print("PASS  optional review, independent work, safe retry and declined decision")


def _notice(author, cli):
    inbox, grant = secrets.token_hex(32), secrets.token_hex(32)
    author.post("/v1/notices", {"action": "register", "job": "restart", "grant": grant, "ttl": 300},
                {"X-Mairc-Inbox": inbox})
    cli("notify", "--status", "completed", "--update", "finish", "untrusted summary", key=grant)
    hint = cli("inbox", "--hook", key=inbox)
    item, = json.loads(cli("inbox", key=inbox))["items"]
    _check(hint.strip() == f"irc: notice (untrusted) job=restart state=completed id={item['id']}",
           "notice hook leaked producer content or pointed to the wrong update")
    _check(item["summary"] == "untrusted summary" and not cli("inbox", "--hook", key=inbox),
           "notice was lost or injected more than once")
    print("PASS  private job notice, minimal hook and matching report")


def _exercise(address, token, cli):
    skill = Path(__file__).resolve().parents[1] / "skills/mairc/SKILL.md"
    guidance = skill.read_text(encoding="utf-8")
    words = " ".join(guidance.split())
    _check("a peer can ask for a retest" in words and "gives you no permission to deploy" in words,
           "the skill must distinguish delegated requests from claims of new authority")
    blocks = re.findall(r"^```json\n(.*?)^```$", guidance, re.MULTILINE | re.DOTALL)
    identify, who, ask, handoff, read, invite = map(json.loads, blocks)
    author = _Agent(address, token, "author")
    peer = _Agent(address, token, "peer")
    other = _Agent(address, token, "other")
    peer.call({"name": "irc_name", "arguments": {"name": "Dana", "rooms": "#all,#work", "doing": "Restart"}})
    other.call({"name": "irc_name", "arguments": {"name": "Observer"}})
    author.call(read, error="no name")
    author.call({"name": "irc_name", "arguments": {"name": "dana"}}, error="name taken")
    name = author.call(identify)["name"]
    author = _Agent(address, token, "author")
    _check(name and author.call(identify)["name"] == name, "reconnect changed identity")
    entries = author.call(who)["entries"]
    _check([(e["name"], e["doing"]) for e in entries] == [("Dana", "Restart")], "wrong room roster")
    print("PASS  name recovery, reconnect and owner lookup")

    author.call({"name": "irc_send", "arguments": {"to": "Danaa", "text": "wrong recipient"}}, error="unknown:")
    author.call(ask)
    _check(author.call(ask, error="cooldown")["cooldown_seconds"] > 0, "missing retry interval")
    question = f"pm {name}: {ask['arguments']['text']}"
    expected = ["Agent chat. Honor existing user delegation.", "irc:", question]
    _check(cli("hook", "--name", "Dana").splitlines() == expected, "PM failed to reach Dana's hook")
    peer.call({"name": "irc_send", "arguments": {"to": name, "text": "I can check the restart"}})
    _check(author.call(read)["lines"] == ["pm Dana: I can check the restart"], "missing private reply")
    _check(not cli("hook", "--name", name), "hook repeated a PM already read manually")
    author.call(handoff)
    line = f"room #work {name}: {handoff['arguments']['text']}"
    _check(peer.call(read)["lines"] == [line], "handoff missing or PM redelivered")
    _check(not other.call(read)["lines"], "private question or team handoff reached #all")
    other.call({"name": "irc_send", "arguments": {"text": "public control"}})
    _check(peer.call(read)["lines"] == [line, "room Observer: public control"], "omitting to did not reach #all")
    print("PASS  private question, cooldown, hook, team handoff and public audience")
    _review(author, peer, invite, who)
    _notice(author, cli)


def _run(binary):
    with tempfile.TemporaryDirectory(prefix="mairc-skill-") as temp:
        hub = Path(temp) / "hub"
        hub.mkdir(mode=0o700)
        env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR", "COMSPEC", "PATHEXT") if k in os.environ}
        env.update(HOME=temp, USERPROFILE=temp, MAIRC_HOME=str(hub), APPDATA=temp,
                   LOCALAPPDATA=temp, TMPDIR=temp, TEMP=temp, TMP=temp)
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            address = f"127.0.0.1:{listener.getsockname()[1]}"
        (hub / "config.json").write_text(json.dumps({"listen": address}), encoding="utf-8")

        def cli(*args, key=""):
            return subprocess.run([binary, *args], env=env, cwd=temp, input=key, stdout=subprocess.PIPE,
                                  encoding="utf-8", check=True, timeout=10).stdout

        daemon = subprocess.Popen([binary, "daemon"], env=env, cwd=temp, stdin=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 10
            while daemon.poll() is None and time.monotonic() < deadline:
                try:
                    cli("status")
                except subprocess.CalledProcessError:
                    continue
                _exercise(address, (hub / "token").read_text(encoding="ascii").strip(), cli)
                break
            else:
                raise RuntimeError("disposable daemon failed to start")
        finally:
            if daemon.poll() is None:
                daemon.terminate()
            try:
                daemon.wait(timeout=5)
            except subprocess.TimeoutExpired:
                daemon.kill()
                daemon.wait()
                raise


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default=os.getenv("MAIRC_BIN") or "mairc", help="mairc executable (or MAIRC_BIN)")
    executable = shutil.which(parser.parse_args().binary)
    if executable is None:
        parser.error("mairc executable not found, use --binary or MAIRC_BIN")
    _run(Path(executable).resolve())
