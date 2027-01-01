"""Exercise protected managed clients over loopback SSH forwarding or verified HTTPS."""

import argparse
import asyncio
import concurrent.futures
import contextlib
import http.client
import json
import os
import re
import secrets
import select
import socket
import sqlite3
import ssl
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path

LOOPBACK = "127.0.0.1"
LOCAL = "LocalOak"
REMOTE = "RemoteAsh"
MACHINE = "fixture-remote"
UNAVAILABLE = "protected delivery unavailable: check attachment, key service and peer pins"
TIMEOUT = 12
ID = re.compile(r"[0-9a-f]{32}")
FINGERPRINT = re.compile(r"[0-9a-f]{64}")


class TrialError(RuntimeError):
    """Report a fixture stage without echoing child output or request data."""


def _require(condition, stage):
    if not condition:
        raise TrialError(stage)


def _env(home):
    env = dict.fromkeys((
        "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "MAIRC_HOME", "TMPDIR",
        "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME", "XDG_RUNTIME_DIR",
        "XDG_CACHE_HOME", "CREDENTIALS_DIRECTORY",
    ), str(home))
    return dict(env, PATH=os.defpath, LC_ALL="C", NO_PROXY=LOOPBACK)


def _write(path, data):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "wb") as output:
        output.write(data)


def _json(value):
    return json.dumps(value, separators=(",", ":")).encode()


def _port():
    with socket.socket() as reserve:
        reserve.bind((LOOPBACK, 0))
        return reserve.getsockname()[1]


def _http(port, *, trust=None, path="/healthz", token=None, document=None):
    if trust is None:
        connection = http.client.HTTPConnection(LOOPBACK, port, timeout=2)
    else:
        context = ssl.create_default_context(cafile=str(trust))
        connection = http.client.HTTPSConnection(LOOPBACK, port, timeout=2, context=context)
    headers = {}
    if token is not None:
        headers["Authorization"] = "Bearer " + token
    if document is not None:
        headers["Content-Type"] = "application/json"
    with contextlib.closing(connection):
        connection.request(
            "GET" if document is None else "POST", path, body=document, headers=headers,
        )
        response = connection.getresponse()
        return response.status, response.read(256)


def _wait_for_health(process, port, stage, *, pid_file=None):
    deadline = time.monotonic() + TIMEOUT
    while process.poll() is None and time.monotonic() < deadline:
        try:
            owns_listener = pid_file is None or pid_file.read_text().strip() == str(process.pid)
            if owns_listener and _http(port) == (200, b"ok"):
                return
        except (OSError, http.client.HTTPException):
            pass
        # Wait for process failure or probe again before the overall deadline.
        with contextlib.suppress(subprocess.TimeoutExpired):
            process.wait(timeout=0.05)
    raise TrialError(stage)


def _stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=4)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=4)


@contextlib.contextmanager
def _process(argv, env, log=subprocess.DEVNULL):
    with subprocess.Popen(
        argv, cwd=env["HOME"], env=env, stdin=subprocess.DEVNULL,
        stdout=log, stderr=log,
    ) as process:
        try:
            yield process
        finally:
            _stop(process)


def _run(binary, env, *args, document=None):
    return subprocess.run(
        [binary, *args], cwd=env["HOME"], env=env, timeout=TIMEOUT, check=False,
        input=b"" if document is None else _json(document),
        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    )


def _certificate(home):
    """Return a server context and the fresh, process-local CA certificate."""
    def openssl(*args):
        result = subprocess.run(
            ["openssl", *args], cwd=home, env=_env(home), timeout=TIMEOUT, check=False,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        _require(result.returncode == 0, "loopback TLS certificate setup")

    ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes"]
    openssl("req", "-x509", *ec, "-subj", "/CN=Temporary mairc trial CA", "-days", "1",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign",
            "-keyout", "ca.key", "-out", "ca.pem")
    openssl("req", "-new", *ec, "-subj", "/CN=127.0.0.1",
            "-keyout", "server.key", "-out", "server.csr")
    _write(home / "extension", b"subjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n"
           b"basicConstraints=critical,CA:FALSE\n")
    openssl("x509", "-req", "-in", "server.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-days", "1", "-out", "server.pem", "-extfile", "extension", "-CAcreateserial")
    openssl("verify", "-x509_strict", "-purpose", "sslserver", "-verify_ip", LOOPBACK,
            "-CAfile", "ca.pem", "server.pem")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(home / "server.pem", home / "server.key")
    return context, home / "ca.pem"


@contextlib.contextmanager
def _https_forward(upstream, context):
    """Terminate TLS on ephemeral loopback and relay bytes to the fixed hub port."""
    ready = concurrent.futures.Future()
    connections = set()

    async def relay(client_read, client_write):
        task = asyncio.current_task()
        connections.add(task)
        upstream_write = None
        tasks = []
        try:
            upstream_read, upstream_write = await asyncio.open_connection(LOOPBACK, upstream)

            async def copy(reader, writer):
                while data := await reader.read(16384):
                    writer.write(data)
                    await writer.drain()

            tasks = [asyncio.create_task(copy(client_read, upstream_write)),
                     asyncio.create_task(copy(upstream_read, client_write))]
            await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
        except OSError:
            pass
        finally:
            client_write.close()
            if upstream_write is not None:
                upstream_write.close()
            for copy_task in tasks:
                copy_task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
            connections.discard(task)

    async def serve():
        stop = asyncio.Event()
        server = await asyncio.start_server(
            relay, LOOPBACK, 0, ssl=context, ssl_handshake_timeout=4, ssl_shutdown_timeout=2,
        )
        try:
            ready.set_result((asyncio.get_running_loop(), stop, server.sockets[0].getsockname()[1]))
            await stop.wait()
        finally:
            server.close()
            closing = tuple(connections)
            for task in closing:
                task.cancel()
            await asyncio.gather(*closing, return_exceptions=True)
            await asyncio.wait_for(server.wait_closed(), timeout=6)

    with concurrent.futures.ThreadPoolExecutor(max_workers=1) as executor:
        work = executor.submit(asyncio.run, serve())

        def report_start_failure(task):
            if not ready.done():
                ready.set_exception(task.exception() or TrialError("HTTPS adapter startup"))

        work.add_done_callback(report_start_failure)
        loop, stop, port = ready.result(timeout=TIMEOUT)
        try:
            yield port
        finally:
            loop.call_soon_threadsafe(stop.set)
            work.result(timeout=TIMEOUT)


def _ssh_command(args, forwarded, upstream):
    return [
        "ssh", "-F", "/dev/null", "-N", "-T", "-p", str(args.ssh_port),
        "-i", str(args.ssh_identity), "-o", "IdentitiesOnly=yes", "-o", "IdentityAgent=none",
        "-o", "BatchMode=yes", "-o", "PreferredAuthentications=publickey",
        "-o", "StrictHostKeyChecking=yes", "-o", f"UserKnownHostsFile={args.ssh_known_hosts}",
        "-o", "GlobalKnownHostsFile=/dev/null", "-o", "UpdateHostKeys=no",
        "-o", "VerifyHostKeyDNS=no", "-o", "ProxyCommand=none",
        "-o", "ControlMaster=no", "-o", "ForwardAgent=no", "-o", "ForwardX11=no",
        "-o", "ExitOnForwardFailure=yes", "-o", "ConnectTimeout=4",
        "-L", f"{LOOPBACK}:{forwarded}:{LOOPBACK}:{upstream}", "--", f"{args.ssh_user}@{LOOPBACK}",
    ]


@contextlib.contextmanager
def _transport(args, root, upstream):
    home = root / "transport"
    home.mkdir(mode=0o700)
    if args.transport == "https":
        context, trust = _certificate(home)
        with _https_forward(upstream, context) as port:
            _require(_http(port, trust=trust) == (200, b"ok"), "verified HTTPS health")
            yield port, trust
    else:
        port = _port()
        with _process(_ssh_command(args, port, upstream), _env(home)) as process:
            _wait_for_health(process, port, "pinned SSH forward health")
            yield port, None


def _profile(root, label, port, token, *, trust=None, hub_id=None):
    home = root / label
    home.mkdir(mode=0o700)
    config = {"hub": f"https://{LOOPBACK}:{port}"} if trust else {"listen": f"{LOOPBACK}:{port}"}
    _write(home / "config.json", _json(config))
    _write(home / "token", token.encode())
    _write(home / "mairc-vault", secrets.token_bytes(32))
    env = dict(_env(home), MAIRC_MANAGED_CLI="bot", MAIRC_CONVERSATION_ID=label,
               MAIRC_PRIVATE="required", MAIRC_KEY_HOME=str(home / "keys"))
    if trust:
        env["SSL_CERT_FILE"] = str(trust)
    if hub_id:
        env["MAIRC_MANAGED_HUB"] = hub_id
    return env


class _Shim:
    def __init__(self, process):
        self.process = process
        self.sequence = 0

    def request(self, method, params):
        """Send one request and read its bounded response before the deadline."""
        self.sequence += 1
        outgoing = {"jsonrpc": "2.0", "id": self.sequence, "method": method, "params": params}
        self.process.stdin.write(_json(outgoing) + b"\n")
        self.process.stdin.flush()
        deadline = time.monotonic() + TIMEOUT
        line = bytearray()
        while not line.endswith(b"\n"):
            ready, _, _ = select.select([self.process.stdout], [], [], max(0, deadline - time.monotonic()))
            _require(ready and len(line) < 16384, "stdio response deadline or size")
            chunk = os.read(self.process.stdout.fileno(), 16384 - len(line))
            _require(chunk, "staged shim exited before replying")
            line.extend(chunk)
        response = json.loads(line)
        _require(response.get("id") == self.sequence, "stdio response ID")
        return response

    def initialize(self):
        """Negotiate a dedicated stdio MCP session."""
        return self.request("initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "protected-remote-fixture", "version": "1"},
        })

    def tool(self, name, /, *, error=False, **arguments):
        """Return one tool result, checking its success or error shape."""
        response = self.request("tools/call", {"name": "irc_" + name, "arguments": arguments})
        result = response.get("result", {})
        content = result.get("content", [])
        _require(bool(result.get("isError")) == error and len(content) == 1
                 and isinstance(content[0].get("text"), str), f"irc_{name} result shape")
        return content[0]["text"]


@contextlib.contextmanager
def _shim(binary, env, *, initialize=True):
    with subprocess.Popen(
        [binary, "stdio", "--private=required"], cwd=env["HOME"], env=env,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    ) as process:
        try:
            shim = _Shim(process)
            if initialize:
                result = shim.initialize().get("result", {})
                _require(result.get("protocolVersion") == "2025-06-18", "managed shim initialize")
            yield shim
        finally:
            try:
                process.stdin.close()
                _require(process.wait(timeout=TIMEOUT) == 0, "managed shim detach")
            finally:
                _stop(process)


def _status(binary, env, healthy):
    result = _run(binary, env, "status")
    if healthy:
        _require(result.returncode == 0 and result.stdout.startswith(b"running "), "remote status")
    else:
        _require(result.returncode == 1 and result.stdout.strip() == b"not running", "unavailable status")


def _keys(binary, env, *args, document=None):
    result = _run(binary, env, "keys", *args, document=document)
    _require(result.returncode == 0 and len(result.stdout) <= 8192, f"keys {args[0]}")
    return json.loads(result.stdout)


def _agent(db, name, machine):
    row = db.execute(
        "SELECT c.agent,h.hub,c.machine FROM conversation_v1 c JOIN agent a ON a.seat=c.seat "
        "CROSS JOIN conversation_hub_v1 h WHERE a.name=? AND c.retired=0 AND h.singleton=1",
        (name,),
    ).fetchone()
    _require(row is not None and ID.fullmatch(row[0]) and ID.fullmatch(row[1])
             and row[2] == machine, "managed hub registration")
    return row[:2]


def _card(binary, env, agent, hub, name):
    _require([slot["agent"] for slot in _keys(binary, env, "status")["agents"]] == [agent],
             "client vault identity")
    document = _keys(binary, env, "publish", agent, name)
    binding = document["card"]["binding"]
    _require((binding["agent"], binding["hub"], binding["name"]) == (agent, hub, name)
             and FINGERPRINT.fullmatch(document["fingerprint"]), "current agent card")
    return document


def _mail(db):
    return db.execute(
        "SELECT src_hub,sender,recipient,id,envelope,state FROM protected_mail_v1 ORDER BY seq"
    ).fetchall()


def _pending(row, hub, sender, recipient, marker):
    src, actual_sender, actual_recipient, message_id, blob, state = row
    _require((src, actual_sender, actual_recipient, state) == (hub, sender, recipient, "pending")
             and ID.fullmatch(message_id) and blob and marker.encode() not in blob,
             "opaque queue row")
    envelope = json.loads(blob)
    header = envelope["header"]
    _require((header["source_hub"], header["destination_hub"], header["source"],
              header["recipient"], header["id"], header["purpose"])
             == (hub, hub, sender, recipient, message_id, "private")
             and envelope["enc"] and envelope["body"], "bound envelope routing")


def _name(shim, expected, **arguments):
    _require(shim.tool("name", **arguments).split(" in ", 1)[0] == f"you are {expected}",
             "managed name attach")


def _deliver(binary, db, hub_home, hub, sender, recipient, marker, previous_count):
    sender_env, sender_name, sender_id = sender
    recipient_env, recipient_name, recipient_id = recipient
    with _shim(binary, sender_env) as send:
        _name(send, sender_name)
        _require(send.tool("send", to=recipient_name, text=marker) == "sent", "protected send")
    rows = _mail(db)
    _require(len(rows) == previous_count + 1, "single protected inbox insert")
    _pending(rows[-1], hub, sender_id, recipient_id, marker)
    _scan_hub(hub_home, marker)
    with _shim(binary, recipient_env) as read:
        _name(read, recipient_name)
        _require(read.tool("read") == f"pm {sender_name}: {marker}", "attributed protected read")
        _require(read.tool("read") == "nothing new", "protected read acknowledges once")
    _require(_mail(db)[-1] == (*rows[-1][:4], None, "delivered"), "exact durable acknowledgment")


def _scan_hub(home, marker):
    for artifact in ("mairc.db", "mairc.db-wal", "mairc.db-shm", "daemon.log", "fixture.log"):
        file = home / artifact
        if file.exists():
            body = file.read_bytes()
            _require(marker.encode() not in body, "hub artifact plaintext")


def _session_checks(binary, db, hub_env, local, remote, hub, local_id, port, trust, token, marker):
    _status(binary, remote, True)
    body = _json({"op": "protected", "request": {"action": "options"}})
    _require(_http(port, trust=trust, path="/v1/conversation", token=token, document=body)[0] == 400,
             "bearer-only protected HTTP refusal")

    with _shim(binary, remote) as client:
        _name(client, REMOTE, name=REMOTE, rooms="#trial")
        remote_id, remote_hub = _agent(db, REMOTE, MACHINE)
        _require(remote_id != local_id and remote_hub == hub, "distinct agents on one hub")
        local_card = _card(binary, local, local_id, hub, LOCAL)
        remote_card = _card(binary, remote, remote_id, hub, REMOTE)
        _require(_keys(binary, remote, "fetch", LOCAL) == local_card
                 and _keys(binary, local, "fetch", REMOTE) == remote_card, "routed public cards")
        _require(client.tool("send", to=LOCAL, text=marker + "-unpinned", error=True) == UNAVAILABLE,
                 "missing peer pin refusal")
        _require(client.tool("fixture_unsupported", text=marker + "-unsupported", error=True)
                 == "unavailable in protected mode", "unsupported protected tool")
        _keys(binary, local, "trust", local_id, remote_card["fingerprint"], document=remote_card)
        _keys(binary, remote, "trust", remote_id, local_card["fingerprint"], document=local_card)

    edges = ((local, LOCAL, local_id), (remote, REMOTE, remote_id))
    hub_home = Path(hub_env["MAIRC_HOME"])
    _deliver(binary, db, hub_home, hub, *edges, marker + "-outbound", 0)
    _deliver(binary, db, hub_home, hub, *reversed(edges), marker + "-inbound", 1)

    with _shim(binary, local) as owner, _shim(binary, remote) as client:
        _name(owner, LOCAL)
        _name(client, REMOTE)
        _require(client.tool("send", to="#hidden", text=marker + "-denied-room", error=True)
                 == "room not allowed", "machine room write restriction")
        _require(owner.tool("send", to="#hidden", text="fixture hidden room") == "sent"
                 and owner.tool("send", to="#trial", text="fixture visible room") == "sent",
                 "seed public room controls")
        room_read = client.tool("read")
        _require("fixture visible room" in room_read and "fixture hidden room" not in room_read,
                 "machine room visibility restriction")
        _require(client.tool("send", to="#trial", text="fixture approved room write") == "sent"
                 and "fixture approved room write" in owner.tool("read"), "permitted remote room write")
        result = _run(binary, hub_env, "token", "mode", MACHINE, "read")
        _require(result.returncode == 0, "reload read-only machine scope")
        _require(client.tool("send", to=LOCAL, text=marker + "-denied-pm", error=True) == UNAVAILABLE,
                 "read-only protected send refusal")
        _require(not any(line.startswith("pm ") for line in owner.tool("read").splitlines()),
                 "no private fallback delivery")
    _require(_agent(db, REMOTE, MACHINE) == (remote_id, hub), "resumed current agent ID")
    _require(len(_mail(db)) == 2
             and db.execute("SELECT count(*) FROM message WHERE kind='pm'").fetchone() == (0,),
             "no extra protected or legacy private messages")


def _no_local_daemon(env):
    home = Path(env["MAIRC_HOME"])
    _require(not any((home / name).exists() for name in ("daemon.pid", "daemon.log", "mairc.db")),
             "remote profile attempted local daemon startup")


def _unavailable(binary, remote):
    _status(binary, remote, False)
    with _shim(binary, remote, initialize=False) as client:
        response = client.initialize()
        _require(response.get("error") == {"code": -32000, "message": "mairc daemon unavailable"},
                 "remote connection diagnostic")
    _no_local_daemon(remote)


def _trial(args, root):
    hub_port = args.hub_port or _port()
    hub_home = root / "hub"
    hub_home.mkdir(mode=0o700)
    _write(hub_home / "config.json", _json({
        "listen": f"{LOOPBACK}:{hub_port}", "private_cooldown_s": 0, "public_cooldown_s": 0,
    }))
    _write(hub_home / "policy.json", _json({
        "version": 1, "roles": {"limited": {"rooms": ["#trial"], "send": "both",
                                             "recipients": [LOCAL]}},
        "machines": {MACHINE: "limited"},
    }))
    binary, hub_env = args.mairc, _env(hub_home)
    marker = "protected-remote-" + secrets.token_hex(16)
    log_path = hub_home / "fixture.log"
    _write(log_path, b"")
    with contextlib.ExitStack() as cleanup:
        log = cleanup.enter_context(log_path.open("ab", buffering=0))
        daemon = cleanup.enter_context(_process([binary, "daemon"], hub_env, log))
        _wait_for_health(daemon, hub_port, "staged hub health", pid_file=hub_home / "daemon.pid")
        local = _profile(root, "local", hub_port, (hub_home / "token").read_text().strip())
        cleanup.callback(_run, binary, local, "keys", "stop")
        result = _run(binary, hub_env, "token", "add", MACHINE)
        tokens = [line for line in result.stdout.decode().splitlines() if FINGERPRINT.fullmatch(line)]
        _require(result.returncode == 0 and len(tokens) == 1, "issue fixture machine bearer")
        with _shim(binary, local) as owner:
            _name(owner, LOCAL, name=LOCAL)
        uri = (hub_home / "mairc.db").as_uri() + "?mode=ro"
        with contextlib.closing(sqlite3.connect(uri, uri=True)) as db:
            local_id, hub = _agent(db, LOCAL, "")
            with _transport(args, root, hub_port) as (port, trust):
                remote = _profile(root, "remote", port, tokens[0], trust=trust, hub_id=hub)
                cleanup.callback(_run, binary, remote, "keys", "stop")
                if trust:
                    untrusted = dict(remote)
                    del untrusted["SSL_CERT_FILE"]
                    _unavailable(binary, untrusted)
                wrong = "0" * 32 if hub != "0" * 32 else "1" * 32
                mismatch = _profile(root, "wrong-hub", port, tokens[0], trust=trust, hub_id=wrong)
                cleanup.callback(_run, binary, mismatch, "keys", "stop")
                with _shim(binary, mismatch) as client:
                    response = client.request("tools/call", {"name": "irc_name", "arguments": {}})
                    _require(response.get("error") == {
                        "code": -32001,
                        "message": "conversation hub changed: check the configured endpoint and hub ID",
                    }, "managed hub pin mismatch diagnostic")
                _require(not Path(mismatch["MAIRC_KEY_HOME"]).exists(), "pin mismatch before vault lookup")
                _no_local_daemon(mismatch)
                _session_checks(binary, db, hub_env, local, remote, hub, local_id, port, trust, tokens[0], marker)
                _no_local_daemon(remote)
            _unavailable(binary, remote)
            _status(binary, local, True)
    _scan_hub(hub_home, marker)


def _private_file(value):
    path = Path(value)
    try:
        info = path.lstat()
    except OSError:
        raise argparse.ArgumentTypeError("an existing private regular file is required") from None
    if (not path.is_absolute() or not re.fullmatch(r"/[A-Za-z0-9_./-]+", value)
            or path.resolve() != path or not stat.S_ISREG(info.st_mode)
            or info.st_uid != os.getuid() or stat.S_IMODE(info.st_mode) != 0o600):
        raise argparse.ArgumentTypeError("use an absolute, owner-only regular file path (mode 0600)")
    return path


def _high_port(value):
    if not re.fullmatch(r"[0-9]{4,5}", value) or not 1024 <= int(value) <= 65535:
        raise argparse.ArgumentTypeError("use a port between 1024 and 65535")
    return int(value)


def _arguments(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mairc", required=True, type=Path, help="absolute path to staged mairc")
    parser.add_argument("--transport", required=True, choices=("ssh", "https"))
    parser.add_argument("--hub-port", type=_high_port, help="required for the SSH server's PermitOpen")
    parser.add_argument("--ssh-port", type=_high_port, help="approved SSH server on 127.0.0.1")
    parser.add_argument("--ssh-user", help="approved disposable SSH account")
    parser.add_argument("--ssh-identity", type=_private_file, help="dedicated private identity file")
    parser.add_argument("--ssh-known-hosts", type=_private_file, help="independently pinned SSH host key")
    args = parser.parse_args(argv)
    ssh = (args.ssh_port, args.ssh_user, args.ssh_identity, args.ssh_known_hosts)
    if args.transport == "ssh":
        if not all(ssh) or not args.hub_port or not re.fullmatch(r"[a-z_][a-z0-9_-]{0,31}", args.ssh_user):
            parser.error("SSH requires a hub port, SSH port, disposable account and private pin files")
        if args.hub_port == args.ssh_port:
            parser.error("hub and SSH server require distinct ports")
    elif any(ssh):
        parser.error("SSH settings apply only to --transport ssh")
    if not (args.mairc.is_absolute() and args.mairc.is_file() and os.access(args.mairc, os.X_OK)):
        parser.error("--mairc must be a staged executable at an absolute path")
    return args


def main():
    """Run one operator-selected acceptance case against a staged Linux candidate."""
    args = _arguments()
    if sys.platform != "linux":
        print("this fixture requires Linux", file=sys.stderr)
        return 2
    try:
        with tempfile.TemporaryDirectory(prefix="mairc-remote-", dir="/tmp") as temporary:
            _trial(args, Path(temporary))
    except TrialError as error:
        print(f"{args.transport} fixture failed at {error}", file=sys.stderr)
        return 1
    except (OSError, ValueError, KeyError, TypeError, sqlite3.Error, http.client.HTTPException,
            subprocess.SubprocessError):
        print(f"{args.transport} fixture failed while running a local process or reading its reply",
              file=sys.stderr)
        return 1
    print(json.dumps({"transport": args.transport, "result": "passed", "protected_deliveries": 2}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
