r"""Exercise native Codex or Claude Code against a synthetic loopback provider.

Record /proc/self/ns/net with readlink before entering a fresh Linux network
namespace. Bring up only lo and drop root before running this script. Pass the
recorded value as --outside-netns and supply reviewed, staged executables:

    python3 -B scripts/test_native_conversations.py --family codex \
        --cli /absolute/native/codex --mairc /absolute/stage/mairc \
        --outside-netns "$OUTSIDE_NETNS" --mode ordinary

Some headless Codex versions need --allow-codex-hook-trust-bypass to run the
fixture's generated hooks. --check-fork adds a fork before either inbox is
opened. Required mode needs a staged mairc with managed-private support.
--check-catalogue checks all advertised names at the model endpoint.
The endpoint still requests only name and read.
Use Python 3.14 or later for CLIs that compress requests with zstd.
"""

import argparse
import contextlib
import http.server
import io
import json
import os
import re
import secrets
import shlex
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

if __package__:
    from .test_native_managed import (
        _daemon, _environment, _expect, _hub_id, _keyd, _keys, _profile, _shim,
    )
else:
    from test_native_managed import (
        _daemon, _environment, _expect, _hub_id, _keyd, _keys, _profile, _shim,
    )

_PEERS = ("Quail", "Lark")
_MARKERS = {name: f"fixture-inbox-{name}-6f8c" for name in _PEERS}
_TOOLS = ("irc_name", "irc_read")
_BODY_LIMIT = 2 * 1024 * 1024
_TIMEOUT = 60


def _isolation(outside):
    if sys.platform != "linux" or 0 in (os.getuid(), os.geteuid()):
        raise ValueError("the fixture requires an unprivileged Linux process")
    current = os.readlink("/proc/self/ns/net")
    if not re.fullmatch(r"net:\[\d+\]", outside) or current == outside:
        raise ValueError("enter a fresh network namespace and pass the enclosing namespace ID")
    if [name for _, name in socket.if_nameindex()] != ["lo"]:
        raise ValueError("the network namespace must contain only loopback")


def _executable(path, basename):
    if not path.is_absolute() or path.name != basename or path.is_symlink():
        raise ValueError(f"provide an absolute, staged {basename} executable")
    resolved = path.resolve(strict=True)
    if not resolved.is_file() or not os.access(resolved, os.X_OK):
        raise ValueError(f"the staged {basename} is not executable")
    # Use native binaries directly. Shell wrappers can load configuration and
    # change the process identity the mairc hook and stdio shim must agree on.
    with resolved.open("rb") as stream:
        if stream.read(4) != b"\x7fELF":
            raise ValueError(f"the staged {basename} must be a native Linux executable")
    return resolved


def _objects(value):
    if isinstance(value, dict):
        yield value
        for child in value.values():
            yield from _objects(child)
    elif isinstance(value, list):
        for child in value:
            yield from _objects(child)


def _result(history, call_id, family):
    for item in _objects(history):
        if family == "codex" and item.get("type") == "function_call_output":
            if item.get("call_id") == call_id:
                return item.get("output")
        if family == "claude" and item.get("type") == "tool_result":
            if item.get("tool_use_id") == call_id:
                return item.get("content") if not item.get("is_error") else None
    return None


def _result_values(result):
    if isinstance(result, str):
        # Codex 0.180 wraps the preferred MCP structuredContent as JSON after
        # its tool-output header.
        body = result.split("Output:\n", 1)[-1].strip()
        with contextlib.suppress(json.JSONDecodeError):
            parsed = json.loads(body)
            if isinstance(parsed, (list, dict)):
                yield from _result_values(parsed)
                return
        yield body
    if isinstance(result, dict):
        if result.get("isError"):
            return
        yield result
        for key in ("structuredContent", "text"):
            if key in result:
                yield from _result_values(result[key])
    if isinstance(result, list):
        for item in result:
            yield from _result_values(item)


def _catalogue(args):
    ordinary = ("irc_name", "irc_read", "irc_send", "irc_who")
    if args.mode == "required":
        return ordinary + ("irc_protected_review", "irc_protected_notice")
    return ordinary


def _offered(tools):
    # Both flat MCP names and a Codex namespace occur on the model wire.
    for tool in tools:
        name = tool.get("name", "")
        if name.startswith("mcp__mairc__"):
            yield name.removeprefix("mcp__mairc__")
        elif name == "mcp__mairc" and tool.get("type") == "namespace":
            for child in tool["tools"]:
                yield child["name"]


class _Turn:
    def __init__(self, args, serial, name, resume):
        self.family = args.family
        self.expected = _catalogue(args) if args.check_catalogue else ()
        self.serial = serial
        self.name = name
        self.resume = resume
        self.calls = []
        self.done = False

    def next_response(self, request):
        history = request["input" if self.family == "codex" else "messages"]
        marker_text = json.dumps(history)
        found = {name for name, marker in _MARKERS.items() if marker in marker_text}
        _expect(found - ({self.name} if self.resume else set()), set(),
                "cross-conversation inbox exclusion")
        if not self.calls:
            if self.expected:
                _expect(sorted(_offered(request["tools"])), sorted(self.expected),
                        "mairc catalogue offered to the model")
            args = {} if self.resume else {"name": self.name}
            return self._call(request["tools"], "irc_name", args)
        name_result = _result(history, self.calls[0], self.family)
        name_values = list(_result_values(name_result))
        _expect(f"you are {self.name}" in name_values or {"name": self.name} in name_values,
                True, "native MCP conversation name")
        if self.resume and len(self.calls) == 1:
            # At this point the only requested tool was irc_name. A queued PM
            # in the model context therefore came through a native hook.
            _expect(found, {self.name}, "native hook inbox")
            return self._call(request["tools"], "irc_read", {"n": 0})
        if self.resume:
            read_result = _result(history, self.calls[1], self.family)
            read_values = list(_result_values(read_result))
            _expect("nothing new" in read_values or {"lines": []} in read_values,
                    True, "native MCP inbox empty after hook delivery")
            _expect(_MARKERS[self.name] in json.dumps(read_result), False, "duplicate inbox delivery")
        self.done = True
        return None

    def _call(self, tools, method, args):
        for tool in tools:
            name = tool.get("name", "")
            if name == f"mcp__mairc__{method}":
                namespace = None
                break
            if (self.family == "codex" and tool.get("type") == "namespace"
                    and name == "mcp__mairc"
                    and any(child.get("name") == method for child in tool.get("tools", []))):
                namespace, name = name, method
                break
        else:
            raise AssertionError(f"native CLI did not offer mairc {method}")
        call_id = f"toolu_fixture_{self.serial}_{len(self.calls)}"
        self.calls.append(call_id)
        return call_id, name, namespace, args


def _responses(request, call, serial):
    response = {"id": f"resp_fixture_{serial}", "model": request["model"],
                "object": "response", "status": "in_progress", "output": [], "created_at": 1}
    if call:
        call_id, name, namespace, args = call
        item = {"type": "function_call", "id": "fc_" + call_id, "name": name,
                "arguments": json.dumps(args), "call_id": call_id}
        if namespace:
            item["namespace"] = namespace
    else:
        item = {"type": "message", "id": f"msg_fixture_{serial}", "role": "assistant",
                "content": [{"type": "output_text", "text": "Fixture complete.", "annotations": []}]}
    completed = dict(response, output=[item], status="completed",
                     usage={"input_tokens": 1, "output_tokens": 1, "total_tokens": 2})
    return completed, [
        {"type": "response.created", "response": response},
        {"type": "response.output_item.added", "output_index": 0, "item": item},
        {"type": "response.output_item.done", "output_index": 0, "item": item},
        {"type": "response.completed", "response": completed},
    ]


def _messages(request, call, serial):
    start = {"id": f"msg_fixture_{serial}", "model": request["model"], "type": "message",
             "role": "assistant", "content": [], "stop_reason": None, "stop_sequence": None,
             "usage": {"input_tokens": 1, "output_tokens": 1}}
    if call:
        call_id, name, _, args = call
        reason = "tool_use"
        content = {"type": "tool_use", "id": call_id, "name": name, "input": args}
        empty = dict(content, input={})
        delta = {"type": "input_json_delta", "partial_json": json.dumps(args)}
    else:
        reason = "end_turn"
        content = {"type": "text", "text": "Fixture complete."}
        empty = dict(content, text="")
        delta = {"type": "text_delta", "text": content["text"]}
    return dict(start, content=[content], stop_reason=reason), [
        {"type": "message_start", "message": start},
        {"type": "content_block_start", "index": 0, "content_block": empty},
        {"type": "content_block_delta", "index": 0, "delta": delta},
        {"type": "content_block_stop", "index": 0},
        {"type": "message_delta", "delta": {"stop_reason": reason, "stop_sequence": None},
         "usage": {"output_tokens": 1}},
        {"type": "message_stop"},
    ]


class _Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        """Suppress HTTP access logs for the synthetic provider."""

    def _reply(self, status, value, events=None):
        if events is None:
            kind, body = "application/json", json.dumps(value).encode()
        else:
            kind = "text/event-stream"
            body = "".join(
                f"event: {event['type']}\ndata: {json.dumps(event)}\n\n" for event in events
            ).encode()
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        """Serve the synthetic model list."""
        if self.path.split("?", 1)[0] in {"/v1/models", "/api/models"}:
            self._reply(200, {"object": "list", "data": [], "models": []})
        else:
            self._reply(404, {})

    def do_POST(self):
        """Answer a synthetic model request using the current fixture turn."""
        path = self.path.split("?", 1)[0]
        turn = self.server.turn
        if turn is None or self.server.failure:
            self._reply(404, {})
            return
        if turn.family == "claude" and path == "/v1/messages/count_tokens":
            self._reply(200, {"input_tokens": 1})
            return
        endpoint = "/v1/responses" if turn.family == "codex" else "/v1/messages"
        if path != endpoint or turn.done:
            self._reply(404, {})
            return
        try:
            size = int(self.headers.get("Content-Length", "0"))
            if not 0 < size <= _BODY_LIMIT:
                raise ValueError("synthetic provider request size")
            body = self.rfile.read(size)
            encoding = self.headers.get("Content-Encoding", "identity")
            if encoding == "zstd":
                from compression import zstd

                with zstd.ZstdFile(io.BytesIO(body)) as stream:
                    body = stream.read(_BODY_LIMIT + 1)
            if encoding not in {"identity", "zstd"} or len(body) > _BODY_LIMIT:
                raise ValueError("synthetic provider request encoding or size")
            request = json.loads(body)
            call = turn.next_response(request)
            format_response = _responses if turn.family == "codex" else _messages
            step = len(turn.calls) if call else "done"
            reply, events = format_response(request, call, f"{turn.serial}_{step}")
        except (AssertionError, ValueError) as error:
            self.server.failure = (str(error) if isinstance(error, AssertionError)
                                   else "synthetic provider rejected the request or tool list")
        except ImportError:
            self.server.failure = "the native CLI's zstd requests require Python 3.14 or later"
        except (KeyError, TypeError, OSError):
            self.server.failure = "synthetic provider could not process the request"
        if self.server.failure:
            self._reply(400, {"error": {"message": self.server.failure}})
        else:
            self._reply(200, reply, events if request.get("stream") else None)


class _Server(http.server.HTTPServer):
    turn = None
    failure = None

    def get_request(self):
        """Apply a deadline to each accepted loopback connection."""
        connection, address = super().get_request()
        connection.settimeout(10)
        return connection, address

    def handle_error(self, _request, _address):
        """Record a content-free transport failure."""
        self.failure = self.failure or "synthetic provider connection failed"


@contextlib.contextmanager
def _provider():
    # A single request thread keeps the scripted tool sequence deterministic.
    with _Server(("127.0.0.1", 0), _Handler) as server:
        thread = threading.Thread(target=server.serve_forever)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            thread.join()


def _client_config(args, binary, root, work, env, api):
    config = root / args.family
    config.mkdir(mode=0o700)
    flag = "--managed-private" if args.mode == "required" else "--managed-cli"
    tag = f"{flag}={args.family}"
    hook = shlex.join([str(binary), "hook", "--client", "claude", tag])
    hooks = {"hooks": {event: [{"hooks": [{"type": "command", "command": hook, "timeout": 10}]}]
                       for event in ("SessionStart", "UserPromptSubmit", "PostToolUse")}}
    mcp_args = ["stdio", tag]
    mcp_env = {key: env[key] for key in (
        "HOME", "MAIRC_HOME", "MAIRC_KEY_HOME", "MAIRC_MANAGED_HUB", "CREDENTIALS_DIRECTORY",
    )}
    if args.family == "claude":
        env.update(CLAUDE_CONFIG_DIR=str(config), ANTHROPIC_API_KEY="synthetic-fixture",
                   ANTHROPIC_BASE_URL=api, CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1",
                   DISABLE_AUTOUPDATER="1", ENABLE_TOOL_SEARCH="false",
                   CLAUDE_CODE_DISABLE_BACKGROUND_TASKS="1")
        (config / "settings.json").write_text(json.dumps(hooks), encoding="utf-8")
        mcp = config / "mcp.json"
        mcp.write_text(json.dumps({"mcpServers": {"mairc": {
            "type": "stdio", "command": str(binary), "args": mcp_args, "env": mcp_env,
        }}}), encoding="utf-8")
        return [
            "-p", "--setting-sources", "user", "--strict-mcp-config", "--mcp-config", str(mcp),
            "--tools", "",
            "--allowedTools", ",".join(f"mcp__mairc__{method}" for method in _TOOLS),
            "--output-format", "json", "--max-turns", "4", "--model", "sonnet",
        ]
    env["CODEX_HOME"] = str(config)
    (config / "hooks.json").write_text(json.dumps(hooks), encoding="utf-8")
    toml_env = ", ".join(f"{key} = {json.dumps(value)}" for key, value in mcp_env.items())
    (config / "config.toml").write_text(f"""
model = "gpt-5.4"
model_provider = "fixture"
approval_policy = "never"
sandbox_mode = "read-only"
web_search = "disabled"
[model_providers.fixture]
name = "synthetic-loopback"
base_url = "{api}/v1"
wire_api = "responses"
requires_openai_auth = false
[mcp_servers.mairc]
command = {json.dumps(str(binary))}
args = {json.dumps(mcp_args)}
env = {{ {toml_env} }}
enabled_tools = {json.dumps(_catalogue(args) if args.check_catalogue else _TOOLS)}
default_tools_approval_mode = "approve"
required = true
[projects.{json.dumps(str(work))}]
trust_level = "trusted"
""", encoding="utf-8")
    options = ["--skip-git-repo-check", "--json"]
    if args.allow_codex_hook_trust_bypass:
        # Only the disposable home above has trusted project scope. Its sole
        # hook command is the validated staged mairc at three named events.
        options.append("--dangerously-bypass-hook-trust")
    return options


def _session_id(stdout, family):
    if family == "codex":
        events = (json.loads(line) for line in stdout.splitlines())
        session = next((event.get("thread_id") for event in events
                        if event.get("type") == "thread.started"), None)
    else:
        result = json.loads(stdout)
        session = None if result.get("is_error") else result.get("session_id")
    if not isinstance(session, str) or not re.fullmatch(
        r"[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}", session,
    ):
        raise ValueError("native CLI did not return a conversation UUID")
    return session


def _native(args, cli, work, env, options, provider, turn, cancelled, session=None, fork=False):
    provider.turn, provider.failure = turn, None
    if args.family == "codex":
        command = ["exec"]
        if session:
            command.append("fork" if fork else "resume")
        command += options
        if session:
            command.append(session)
    else:
        command = list(options)
        if session:
            command += ["--resume", session]
        if fork:
            command.append("--fork-session")
    # Run in its own group so cancelling or timing out the CLI also stops its
    # hook and stdio children. Output can contain session IDs and stays local.
    if cancelled():
        raise KeyboardInterrupt
    with subprocess.Popen(
        [cli, *command, "Run the synthetic local fixture."], cwd=work, env=env,
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        encoding="utf-8", start_new_session=True,
    ) as process:
        try:
            deadline = time.monotonic() + _TIMEOUT
            while not cancelled():
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise subprocess.TimeoutExpired(args.family, _TIMEOUT)
                try:
                    stdout, _ = process.communicate(timeout=min(remaining, 0.25))
                    break
                except subprocess.TimeoutExpired:
                    continue
            else:
                raise KeyboardInterrupt
        finally:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=5)
    if provider.failure:
        raise RuntimeError(provider.failure)
    _expect(process.returncode, 0, "native CLI exit status")
    _expect(turn.done, True, "synthetic provider completed the scripted turn")
    return _session_id(stdout, args.family)


def _scan(hub, forbidden):
    encoded = tuple(value.encode() for value in forbidden)
    for path in hub.rglob("*"):
        if path.is_file():
            contents = path.read_bytes()
            if any(value in contents for value in encoded):
                raise AssertionError("hub files contain a native ID or a protected inbox marker")


def _query(hub, sql):
    uri = (hub / "mairc.db").as_uri() + "?mode=ro"
    with contextlib.closing(sqlite3.connect(uri, uri=True)) as database:
        return database.execute(sql).fetchall()


def _enroll_sender(binary, sender_env, env, agents):
    sender, = _keys(binary, sender_env, "status")["agents"]
    card = _keys(binary, sender_env, "public", sender["agent"], "Swift")
    for name, agent in agents.items():
        peer = _keys(binary, env, "public", agent, name)
        _keys(binary, sender_env, "trust", sender["agent"], peer["fingerprint"], data=peer)
        _keys(binary, env, "trust", agent, card["fingerprint"], data=card)


def _exercise(args, cli, binary, root, cancelled):
    hub, work, credentials = (root / name for name in ("hub", "work", "credentials"))
    for directory in (hub, work, credentials):
        directory.mkdir(mode=0o700)
    if args.claude_version:
        # Stage the reviewed ELF in the native layout. Never follow a launcher
        # supplied by an installed profile or link to an existing user home.
        image = root / ".local/share/claude/versions" / args.claude_version
        launcher = root / ".local/bin/claude"
        image.parent.mkdir(mode=0o700, parents=True)
        launcher.parent.mkdir(mode=0o700)
        shutil.copyfile(cli, image)
        image.chmod(0o700)
        launcher.symlink_to(Path("../share/claude/versions") / args.claude_version)
        cli = launcher
    vault = credentials / "mairc-vault"
    vault.touch(mode=0o600, exist_ok=False)
    vault.write_bytes(secrets.token_bytes(32))
    base = dict(_environment(root), MAIRC_HOME=str(hub), PATH="/usr/bin:/bin",
                LC_ALL="C.UTF-8", TERM="dumb")
    env = dict(base, CREDENTIALS_DIRECTORY=str(credentials), MAIRC_KEY_HOME=str(root / "keys"))
    required = args.mode == "required"
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    (hub / "config.json").write_text(json.dumps({
        "listen": f"127.0.0.1:{port}", "private_cooldown_s": 0,
    }), encoding="utf-8")
    sessions, agents = {}, {}
    with _provider() as provider, _keyd(binary, env):
        with _daemon(binary, base, port):
            env["MAIRC_MANAGED_HUB"] = _hub_id(base, port)
            api = f"http://127.0.0.1:{provider.server_port}"
            options = _client_config(args, binary, root, work, env, api)
            for serial, name in enumerate(_PEERS, 1):
                turn = _Turn(args, serial, name, resume=False)
                sessions[name] = _native(args, cli, work, env, options, provider, turn, cancelled)
                if required:
                    records = _keys(binary, env, "status")["agents"]
                    fresh = [row for row in records if row["agent"] not in agents.values()]
                    _expect([row["private"] for row in fresh], ["required"], "new vault policy")
                    agents[name] = fresh[0]["agent"]
            _expect(len(set(sessions.values())), 2, "distinct native conversation IDs")

            with contextlib.ExitStack() as stack:
                if required:
                    sender, _ = _profile(base, root, "sender", "fixture-sender")
                    sender["MAIRC_MANAGED_HUB"] = env["MAIRC_MANAGED_HUB"]
                    stack.enter_context(_keyd(binary, sender))
                else:
                    sender = dict(base, MAIRC_SEAT="fixture-sender")
                send = stack.enter_context(_shim(binary, sender))
                _expect(send("name", name="Swift"), "you are Swift", "fixture sender join")
                if required:
                    _enroll_sender(binary, sender, env, agents)
                for peer in _PEERS:
                    _expect(send("send", to=peer, text=_MARKERS[peer]), "sent", "fixture message send")
            if required:
                _expect(_query(hub, "SELECT count(*) FROM protected_mail_v1 WHERE state='pending'"),
                        [(2,)], "protected mail queued before resume")
            forbidden = list(_MARKERS.values()) if required else []
            _scan(hub, [*sessions.values(), *forbidden])

        with _daemon(binary, base, port):
            _expect(_hub_id(base, port), env["MAIRC_MANAGED_HUB"], "hub identity after restart")
            if args.check_fork:
                turn = _Turn(args, 3, "Tern", resume=False)
                fork_id = _native(args, cli, work, env, options, provider, turn, cancelled,
                                  session=sessions[_PEERS[0]], fork=True)
                _expect(fork_id in sessions.values(), False, "fork acquired a new native ID")
                sessions["Tern"] = fork_id
            for serial, name in enumerate(reversed(_PEERS), 4):
                turn = _Turn(args, serial, name, resume=True)
                native_id = _native(args, cli, work, env, options, provider, turn,
                                    cancelled, session=sessions[name])
                _expect(native_id, sessions[name], "native CLI resumed the selected conversation")
            _expect(_query(hub, "SELECT count(*) FROM conversation_v1"),
                    [(len(sessions) + int(required),)], "hub managed binding count")
            _scan(hub, [*sessions.values(), *forbidden])
    _scan(hub, [*sessions.values(), *forbidden])


def main():
    """Run only the requested native fixture and report a content-free result."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--family", choices=("codex", "claude"), required=True)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--claude-version", help="stage the native Claude launcher layout for this version")
    parser.add_argument("--mairc", type=Path, required=True)
    parser.add_argument("--mode", choices=("ordinary", "required"), required=True)
    parser.add_argument("--outside-netns", required=True, help="outer readlink /proc/self/ns/net")
    parser.add_argument("--allow-codex-hook-trust-bypass", action="store_true")
    parser.add_argument("--check-fork", action="store_true", help="require native fork independence")
    parser.add_argument("--check-catalogue", action="store_true",
                        help="advertise and check every expected mairc tool at the model endpoint")
    args = parser.parse_args()
    try:
        _isolation(args.outside_netns)
        if args.family == "claude" and args.allow_codex_hook_trust_bypass:
            raise ValueError("the hook-trust opt-in applies only to Codex")
        if args.claude_version is not None and (
            args.family != "claude" or not re.fullmatch(r"[0-9]{1,10}(?:\.[0-9]{1,10}){2}", args.claude_version)
        ):
            raise ValueError("a three-part release number applies only to Claude")
        managed = "codex" if args.family == "codex" else "claude-code"
        if os.path.lexists(f"/etc/{managed}"):
            raise ValueError("use a disposable runner without system-wide native client settings")
        cli, binary = _executable(args.cli, args.family), _executable(args.mairc, "mairc")
    except (OSError, ValueError) as error:
        parser.error(str(error))

    interrupted = False

    def cancel(_signal, _frame):
        # Raising here could interrupt Popen before it returns the child handle.
        nonlocal interrupted
        interrupted = True

    signal.signal(signal.SIGINT, cancel)
    signal.signal(signal.SIGTERM, cancel)
    os.umask(0o077)
    try:
        with tempfile.TemporaryDirectory(dir="/tmp", prefix="mairc-native-") as directory:
            _exercise(args, cli, binary, Path(directory), lambda: interrupted)
        if interrupted:
            raise KeyboardInterrupt
    except KeyboardInterrupt:
        print("Native conversation fixture interrupted.", file=sys.stderr)
        return 130
    except subprocess.TimeoutExpired:
        print("Native conversation fixture timed out.", file=sys.stderr)
        return 1
    except (AssertionError, RuntimeError) as error:
        print(f"Native conversation fixture failed. {error}", file=sys.stderr)
        return 1
    except (OSError, ValueError, TypeError, KeyError, sqlite3.Error):
        print("Native conversation fixture failed while processing local state.", file=sys.stderr)
        return 1
    fork = " and independent fork" if args.check_fork else ""
    layout = f" launcher {args.claude_version}" if args.claude_version else ""
    catalogue = f", {len(_catalogue(args))} tools" if args.check_catalogue else ""
    print(f"PASS {args.family}{layout} {args.mode} reverse resume, isolated inboxes{fork}{catalogue}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
