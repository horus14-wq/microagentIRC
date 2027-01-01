"""Run managed conversation checks against a staged Linux binary in a disposable home."""

import argparse
import contextlib
import json
import os
import secrets
import select
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
from pathlib import Path


@contextlib.contextmanager
def _daemon(binary, env):
    home = Path(env["MAIRC_HOME"])
    with subprocess.Popen(
        [binary, "daemon"], env=env, cwd=home, stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    ) as process:
        try:
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline and process.poll() is None:
                try:
                    if (home / "daemon.pid").read_text().strip() == str(process.pid):
                        break
                except FileNotFoundError:
                    pass
                os.sched_yield()
            else:
                raise RuntimeError("disposable listener failed to start")
            yield
        finally:
            if process.poll() is None:
                process.terminate()
            process.wait(timeout=10)


@contextlib.contextmanager
def _shim(binary, env):
    with _shim_streams(binary, env) as (call, _):
        yield call


@contextlib.contextmanager
def _shim_streams(binary, env):
    """Expose the initialized process for tests that interrupt a stdio stream."""
    with subprocess.Popen(
        [binary, "stdio", *env.get("MAIRC_FIXTURE_STDIO_FLAG", "").split()],
        env=env, cwd=env["HOME"], text=True,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    ) as process:
        def rpc(method, params):
            data = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
            process.stdin.write(json.dumps(data) + "\n")
            process.stdin.flush()
            if not select.select([process.stdout], [], [], 15)[0]:
                raise TimeoutError("stdio reply")
            response = json.loads(process.stdout.readline())
            if "error" in response:
                return response["error"]["message"]
            if method == "initialize":
                return response["result"]["protocolVersion"]
            return response["result"]["content"][0]["text"]

        def call(tool, **args):
            return rpc("tools/call", {"name": "irc_" + tool, "arguments": args})

        try:
            assert rpc("initialize", {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "fixture", "version": "1"},
            }) == "2025-06-18"
            yield call, process
        finally:
            process.stdin.close()
            if process.wait(timeout=10) != 0:
                raise RuntimeError("stdio failed")


def _hook(binary, env, native, **extra):
    return subprocess.run(
        [binary, "hook", *env.get("MAIRC_FIXTURE_HOOK_FLAG", "").split()],
        env=env, cwd=env["HOME"], timeout=5, check=True,
        input=json.dumps({"session_id": native, "hook_event_name": "PostToolUse", **extra}),
        text=True, capture_output=True,
    ).stdout


def _owner_main(binary):
    """Serve fixture operations as one OS-visible CLI process."""
    env = dict(os.environ)
    with contextlib.ExitStack() as stack:
        call = None
        for line in sys.stdin:
            request = json.loads(line)
            op, args, kwargs = request
            if op == "start":
                assert call is None
                call = stack.enter_context(_shim(binary, env))
                result = None
            elif op == "hook":
                hook_env = dict(env, **kwargs.pop("overrides", {}))
                result = _hook(binary, hook_env, *args, **kwargs)
            else:
                result = call(*args, **kwargs)
            print(json.dumps(result), flush=True)


class _Owner:
    def __init__(self, process):
        self.process = process

    def _request(self, op, args, kwargs):
        self.process.stdin.write(json.dumps([op, args, kwargs]) + "\n")
        self.process.stdin.flush()
        if not select.select([self.process.stdout], [], [], 20)[0]:
            raise TimeoutError("synthetic CLI reply")
        return json.loads(self.process.stdout.readline())

    def start(self):
        """Start this owner's stdio connection."""
        self._request("start", (), {})

    def call(self, tool, **kwargs):
        """Call one tool over this owner's dedicated stdio connection."""
        return self._request("tool", (tool,), kwargs)

    def hook(self, native, **kwargs):
        """Invoke a hook as a child of this owner."""
        return self._request("hook", (native,), kwargs)


@contextlib.contextmanager
def _owner(binary, env, family, shared=False):
    # The executable basename is the OS-visible fixture family. Separate
    # workers have separate native lifetimes even in the same directory.
    executable = Path(env["HOME"]) / family
    if family == "claude":
        # Linux exposes the target of a native installation's version symlink.
        local = Path(env["HOME"]) / ".local"
        executable = local / "bin/claude"
        if not executable.exists():
            image = local / "share/claude/versions/2.1.358"
            image.parent.mkdir(parents=True, exist_ok=True)
            executable.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(Path(sys.executable).resolve(), image)
            executable.symlink_to(image)
    if not executable.exists():
        shutil.copy2(Path(sys.executable).resolve(), executable)
    runner = Path(__file__).resolve()
    if shared:
        app_server = Path(env["HOME"]) / "app-server"
        app_server.symlink_to(runner)
        argv = ["app-server"]
    else:
        argv = ["--", str(runner)]
    with subprocess.Popen(
        [executable, *argv, "--owner", binary], env=env,
        cwd=env["HOME"], text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    ) as process:
        try:
            yield _Owner(process)
        finally:
            process.stdin.close()
            try:
                if process.wait(timeout=15) != 0:
                    raise RuntimeError("synthetic CLI exited unsuccessfully")
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
                raise


def _exercise(binary, env):
    first_id, second_id = "native-private-one", "native-private-two"
    late = dict(env, MAIRC_FIXTURE_STDIO_FLAG="--managed-cli=codex",
                MAIRC_FIXTURE_HOOK_FLAG="--managed-cli=codex", MAIRC_SEAT="one")
    claude = dict(env, MAIRC_MANAGED_CLI="claude", CLAUDE_CODE_SESSION_ID=second_id, MAIRC_SEAT="two")
    with _daemon(binary, env), _owner(binary, late, "codex") as first, _owner(binary, claude, "claude") as second:
        first.start()
        second.start()
        assert first.call("name").startswith("conversation pending")
        assert second.call("name").startswith("conversation pending")
        assert not first.hook(first_id)
        assert not second.hook(second_id)
        assert first.call("name", name="Finch", rooms="#garden") == "you are Finch in #garden"
        assert second.call("name", name="Owl") == "you are Owl"
        with _owner(binary, claude, "claude") as duplicate:
            assert not duplicate.hook(second_id)
            duplicate.start()
            assert duplicate.call("name").startswith("conversation conflict")
        assert first.call("send", to="Owl", text="only-owl") == "sent"
        assert second.call("send", to="Finch", text="only-finch") == "sent"
        assert not first.hook(first_id, agent_id="child")
        assert not _hook(binary, late, first_id)
    late["MAIRC_SEAT"], claude["MAIRC_SEAT"] = "two", "one"
    with _daemon(binary, env), _owner(binary, claude, "claude") as second, _owner(binary, late, "codex") as first:
        assert not first.hook(first_id)
        assert not second.hook(second_id)
        second.start()
        first.start()
        assert second.call("name") == "you are Owl"
        assert first.call("name") == "you are Finch in #garden"
        with _shim(binary, dict(env, MAIRC_MANAGED_CLI="codex", MAIRC_CONVERSATION_ID="fresh")) as fresh:
            assert fresh("name", name="Finch") == "name taken"
            assert fresh("name", name="Fox") == "you are Fox"
            assert "only-" not in fresh("read")
        assert first.call("name", name="Robin") == "you are Robin in #garden"
        assert not first.hook(first_id, overrides={"MAIRC_PRIVATE": "required"})
        assert not first.hook(first_id, sessionId=second_id)
        assert "pm Owl: only-finch" in first.hook(first_id)
        assert not first.hook(first_id)
        assert "pm Finch: only-owl" in second.call("read")
        assert "only-" not in second.call("read")
        assert not first.hook("ambiguous")
        assert not first.hook(first_id)
        assert first.call("read").startswith("conversation pending")

        # A shared runtime, unrelated parent, or inherited operator hint
        # cannot cause an installed shim or an idle hook to select mail.
        with _owner(binary, late, "codex", shared=True) as shared:
            assert not shared.hook(first_id)
            shared.start()
            assert shared.call("read").startswith("conversation pending")
        for family in ("devin", "grok", "pi", "opencode", "prime-agent"):
            mode = dict(env, MAIRC_FIXTURE_STDIO_FLAG=f"--managed-cli={family}",
                        MAIRC_FIXTURE_HOOK_FLAG=f"--managed-cli={family}",
                        MAIRC_MANAGED_CLI="codex", MAIRC_CONVERSATION_ID="fresh")
            with _owner(binary, mode, family) as shared:
                assert not shared.hook(first_id)
                shared.start()
                assert shared.call("read").startswith("conversation pending")
        for family, native_key, event in (
            ("gemini", "sessionId", "BeforeAgent"),
            ("agy", "conversationId", "SessionStart"),
        ):
            mode = dict(env, MAIRC_FIXTURE_STDIO_FLAG=f"--managed-cli={family}",
                        MAIRC_FIXTURE_HOOK_FLAG=f"--managed-cli={family} --client {family}")
            with _owner(binary, mode, family) as owner:
                owner.start()
                assert owner.call("name").startswith("conversation pending")
                assert not owner.hook(first_id, **{native_key: first_id, "hook_event_name": event})
                label = "Aster" if family == "agy" else "Wren"
                reply = owner.call("name", name=label)
                assert reply == f"you are {label}"
        # An ordinary shim still uses the legacy path when it has no opt-in.
        legacy = dict(env, MAIRC_SEAT="legacy-fixture")
        with _shim(binary, legacy) as client:
            assert client("name", name="Bramble") == "you are Bramble"
        with _shim(binary, legacy) as client:
            assert client("name") == "you are Bramble"
    home = Path(env["MAIRC_HOME"])
    with contextlib.closing(sqlite3.connect(home / "mairc.db")) as db:
        assert db.execute("pragma foreign_key_check").fetchall() == []
        assert db.execute("select count(*) from conversation_v1").fetchone() == (5,)
    for path in (home / "mairc.db", home / "daemon.log"):
        data = path.read_bytes()
        assert all(item.encode() not in data for item in (first_id, second_id))


def main():
    """Start only the specified binary with fresh credentials and loopback configuration."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    binary = parser.parse_args().binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="mairc-id-") as root:
        home = Path(root)
        secret = home / "mairc-vault"
        secret.touch(mode=0o600)
        secret.write_bytes(secrets.token_bytes(32))
        env = {key: root for key in (
            "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
            "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "CREDENTIALS_DIRECTORY",
            "MAIRC_HOME",
        )}
        env["PATH"] = os.defpath
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
        (home / "config.json").write_text(json.dumps({
            "listen": f"127.0.0.1:{port}", "private_cooldown_s": 0,
        }))
        try:
            _exercise(binary, env)
        finally:
            subprocess.run([binary, "keys", "stop"], cwd=home, env=env,
                           timeout=10, capture_output=True, check=True)
    print("conversation startup orders, restart, owner conflict, rename and hook isolation passed")


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--owner":
        _owner_main(sys.argv[2])
    else:
        main()
