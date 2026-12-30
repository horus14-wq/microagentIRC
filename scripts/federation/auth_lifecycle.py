"""Exercise a staged Linux or macOS Tor package and mairc-net using disposable profiles."""

import argparse
import json
import os
import re
import signal
import socket
import stat
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

if __package__:
    from . import tor_stage as stage
else:
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import tor_stage as stage


def _require(value):
    if not value:
        raise ValueError("fixture check failed")


def _profile(root, name):
    run = root / name
    stage._create_root(run)
    for part in ("home", "auth", "data"):
        (run / part).mkdir(mode=0o700)
    stage._write(run / "defaults", b"")
    return run


def _command(binary, root, deadline, *args, body=None, denied=False):
    data = b"" if body is None else json.dumps(body, separators=(",", ":")).encode() + b"\n"
    environment = stage._private_environment(root, root)
    environment.update(MAIRC_HOME=str(root), APPDATA=str(root), LOCALAPPDATA=str(root))
    result = subprocess.run(
        [binary, *args], cwd=root, env=environment, input=data, capture_output=True,
        timeout=min(20, stage._remaining(deadline)), check=False,
    )
    if denied:
        _require(result.returncode != 0 and result.stderr and not result.stdout)
        return b""
    _require(result.returncode == 0 and not result.stderr and len(result.stdout) <= 4096)
    return result.stdout.strip()


def _auth(binary, run, deadline, op, *, denied=False, **fields):
    reply = _command(binary, run.parent, deadline, "tor-auth", run,
                     body=dict(op=op, **fields), denied=denied)
    if not denied:
        expected = {"guard": b"guard installed; start only with client authorization",
                    "approve": b"reload requested; restart required",
                    "provision": b"reload requested; restart required",
                    "revoke": b"shutdown requested; restart required"}
        _require(reply == expected[op])


def _guard(run):
    clients = run / "service" / "authorized_clients"
    for directory in (clients.parent, clients):
        stage._private(directory, stat.S_ISDIR, 0o700)
    path = clients / "mairc-guard.auth"
    data = stage._read(path, 96)
    _require(path.lstat().st_nlink == 1)
    match = re.fullmatch(rb"descriptor:x25519:([A-Z2-7]{52})\n", data)
    _require(match)
    stage._validate_public_key(match[1].decode("ascii"))
    return data


def _config(run, backend, socks):
    # Always start disconnected. Enable publication only in approved online probes.
    config = stage._config(run, run / "data", socks, False)
    if backend is not None:
        _require(socks is None)
        stage._port(backend)
        config += (f"HiddenServiceDir {run / 'service'}\n"
                   "HiddenServiceVersion 3\n"
                   f"HiddenServicePort 4278 127.0.0.1:{backend}\n").encode("ascii")
    return config


def _scope(control, run, deadline, service):
    expected = {b"DataDirectory": os.fsencode(run / "data"),
                b"ClientOnionAuthDir": os.fsencode(run / "auth"),
                b"DisableNetwork": b"1", b"PublishHidServDescriptors": b"0"}
    command = b"GETCONF " + b" ".join(expected)
    if service:
        command += b" HiddenServiceOptions"
        expected[b"HiddenServiceDir"] = os.fsencode(run / "service")
    fields = control.command(command, deadline)
    _require(all(fields.get(k, b"").rstrip(b"/") == v for k, v in expected.items()))


@contextmanager
def _instance(binary, run, deadline, *, guard=None, backend=None, socks=None):
    if backend is not None:
        _require(guard is not None and _guard(run) == guard)
    config = _config(run, backend, socks)
    path = run / "torrc"
    if path.exists():
        _require(stage._read(path, 4096) == config)
    else:
        stage._write(path, config)
    cmd = [str(binary), "--defaults-torrc", str(run / "defaults"), "-f", str(path)]
    launch = dict(cwd=run, env=stage._private_environment(run / "home", run),
                  stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    verified = subprocess.run([*cmd, "--verify-config"], **launch,
                              timeout=stage._remaining(deadline), check=False)
    _require(verified.returncode == 0)
    # The last foreground child in this private root was already reaped.
    for name in ("cookie", "control"):
        (run / name).unlink(missing_ok=True)
    process = subprocess.Popen(cmd, **launch)
    try:
        sock, cookie = stage._wait_for_control(process, run, deadline)
        key = stage._read(cookie, 32)
        _require(len(key) == 32)
        with socket.socket(socket.AF_UNIX) as channel:
            channel.settimeout(stage._remaining(deadline))
            channel.connect(str(sock))
            with channel.makefile("rb") as reader:
                control = stage._Control(channel, reader)
                control.command(b"AUTHENTICATE " + key.hex().encode("ascii"), deadline)
                _scope(control, run, deadline, backend is not None)
                yield process, control
    finally:
        stage._terminate(process)
        _require(process.poll() is not None)


def _loaded(control, stem, deadline):
    # This command returns a private key. Never return its line or attach it to an error.
    control.connection.settimeout(stage._remaining(deadline))
    control.connection.sendall(b"ONION_CLIENT_AUTH_VIEW " + stem + b"\r\n")
    seen = 0
    for _ in range(4):
        control.connection.settimeout(stage._remaining(deadline))
        line = control.reader.readline(512)
        if line == b"250 OK\r\n":
            return seen == 1
        _require(line.startswith(b"250-") and line.endswith(b"\r\n"))
        if line.startswith(b"250-CLIENT "):
            _require(line.startswith(b"250-CLIENT " + stem + b" x25519:"))
            seen += 1
    return False


def _enroll(binary, root, onion, deadline):
    profile = root / "profile"
    pin = _command(binary, root, deadline, "init", root / "hub-key").decode("ascii")
    request = json.loads(_command(binary, root, deadline, "join-request", profile, "exercise"))
    stage._validate_public_key(request["auth"])
    approval = dict(v=1, peer=request["peer"], auth=request["auth"], hub="f" * 32,
                    onion=onion + ":4278", pin=pin, expiresMs=time.time_ns() // 1000000 + 600000)
    _command(binary, root, deadline, "join-approve", profile, body=approval)
    return profile, request["auth"]


def _publish(control, deadline):
    control.command(b"SETCONF PublishHidServDescriptors=1 DisableNetwork=0", deadline)
    while True:
        phase = control.command(b"GETINFO status/bootstrap-phase", deadline)
        if b" PROGRESS=100 " in phase.get(b"status/bootstrap-phase", b""):
            return
        time.sleep(min(0.2, stage._remaining(deadline)))


def _probe(control, socks, onion, deadline, *, denied, revoked=False):
    stage._bootstrap(control, socks, deadline)
    expected = (0xF5 if revoked else stage._MISSING_AUTH) if denied else 0
    facts = dict(onion=onion, onion_port=4278)
    while True:
        reply = stage._probe_socks(socks, facts, deadline)
        if reply == expected:
            return
        _require(reply != 0)
        time.sleep(min(5, stage._remaining(deadline)))


def _free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def _exercise(args, root, backend, deadline, report):
    hub = _profile(root, "hub")
    client = _profile(root, "client")
    socks = _free_port() if args.online else None
    machine = "1" * 32
    clients = hub / "service" / "authorized_clients"
    entry = clients / f"mairc-{machine}.auth"
    report["step"] = "guard"
    _auth(args.net, hub, deadline, "guard")
    guard = _guard(hub)
    _auth(args.net, hub, deadline, "guard")
    _require(guard == _guard(hub))
    _auth(args.net, hub, deadline, "revoke", denied=True, machine=machine)
    _require(guard == _guard(hub))
    service = dict(backend=backend.getsockname()[1], guard=guard)
    report["step"] = "hub_start"
    with _instance(args.tor, hub, deadline, **service) as (_, control):
        version = control.command(b"GETINFO version", deadline).get(b"version", b"")
        match = re.match(rb"[0-9]+(?:\.[0-9]+){2,4}", version)
        _require(match)
        report["tor_version"] = match[0].decode("ascii")
        onion = stage._read(hub / "service" / "hostname", 128).strip().decode("ascii")
        _require(stage._ONION.fullmatch(onion))
        stem = onion[:-6].encode("ascii")
        report["step"] = "enroll"
        profile, public = _enroll(args.net, root, onion, deadline)
        report["step"] = "approve"
        for _ in range(2):
            _auth(args.net, hub, deadline, "approve", machine=machine, public=public)
            _require(stage._read(entry, 96) == b"descriptor:x25519:" + public.encode() + b"\n")
            _require(entry.lstat().st_nlink == 1)
            _scope(control, hub, deadline, True)
        _require(_guard(hub) == guard)
        report["approve_reload_ack"] = True
    report["step"] = "client_start"
    with _instance(args.tor, client, deadline, socks=socks) as (_, control):
        report["step"] = "provision"
        secret = stage._b32(stage._read(profile / "tor-client.key", 32)).encode("ascii")
        auth_file = client / "auth" / f"mairc-{stem.decode()}.auth_private"
        for _ in range(2):
            _auth(args.net, client, deadline, "provision", profile=str(profile))
            _require(stage._read(auth_file, 160) == stem + b":descriptor:x25519:" + secret + b"\n")
            _require(auth_file.lstat().st_nlink == 1)
            _scope(control, client, deadline, False)
        report["provision_reload_ack"] = True
    report["step"] = "restart"
    with _instance(args.tor, hub, deadline, **service) as (process, server):
        with _instance(args.tor, client, deadline, socks=socks) as (_, control):
            report["step"] = "client_key_loaded"
            _require(_loaded(control, stem, deadline))
            report["private_entry_loaded"] = True
            if args.online:
                report["step"] = "online_authorized"
                _publish(server, deadline)
                _probe(control, socks, onion, deadline, denied=False)
                backend.settimeout(stage._remaining(deadline))
                with backend.accept()[0]:
                    report["authorized"] = True
                report["step"] = "online_denied"
                port = _free_port()
                with stage._tor(args.tor, root, deadline, socks_port=port) as clean:
                    _probe(clean, port, onion, deadline, denied=True)
                    report["unauthorized_denied"] = True
        report["step"] = "revoke"
        _auth(args.net, hub, deadline, "revoke", machine=machine)
        _require(process.wait(timeout=min(30, stage._remaining(deadline))) == 0)
        _require(not entry.exists() and _guard(hub) == guard)
        _require(list(clients.glob("*.auth")) == [clients / "mairc-guard.auth"])
        report["revoke_shutdown"] = True
    report["step"] = "guard_restart"
    with _instance(args.tor, hub, deadline, **service) as (_, server):
        _require(stage._read(hub / "service" / "hostname", 128).strip() == onion.encode())
        _require(_guard(hub) == guard)
        report["guard_restart"] = True
        if args.online:
            report["step"] = "online_guard_denied"
            _publish(server, deadline)
            port = _free_port()
            with stage._tor(args.tor, root, deadline, socks_port=port) as clean:
                _probe(clean, port, onion, deadline, denied=True)
                report["guard_denied"] = True
            report["step"] = "online_revoked_denied"
            with stage._tor(args.tor, root, deadline, socks_port=port,
                            client_auth=stage._read(auth_file, 160)) as revoked:
                _probe(revoked, port, onion, deadline, denied=True, revoked=True)
                report["revoked_denied"] = True


def _stop(_signal, _frame):
    raise InterruptedError


def _run(args):
    report = {"platform": sys.platform, "online": args.online, "passed": False, "step": "setup"}
    try:
        _require(sys.platform in ("linux", "darwin") and 5 <= args.seconds <= 600)
        for key in ("net", "tor"):
            path = getattr(args, key)
            _require(path.is_absolute() and path.is_file() and os.access(path, os.X_OK))
            setattr(args, key, path.resolve(strict=True))
        deadline = time.monotonic() + args.seconds
        with tempfile.TemporaryDirectory(prefix="mairc-auth-") as temporary:
            root = Path(temporary).resolve()
            with socket.socket() as backend:
                backend.bind(("127.0.0.1", 0))
                if args.online:
                    backend.listen(1)
                _exercise(args, root, backend, deadline, report)
            report["step"] = "cleanup"
        report.update(passed=True, step="complete")
    except (Exception, KeyboardInterrupt):
        # Child output, Tor commands, exception messages and paths can contain private data.
        pass
    return report


def main():
    """Run the disposable lifecycle, printing only fixed milestones and the Tor version."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tor", type=Path, required=True)
    parser.add_argument("--mairc-net", dest="net", type=Path, required=True)
    parser.add_argument("--online", action="store_true",
                        help="publish the disposable authorized service on public Tor")
    parser.add_argument("--seconds", type=int, default=90)
    args = parser.parse_args()
    signal.signal(signal.SIGTERM, _stop)
    os.umask(0o077)
    result = _run(args)
    print(json.dumps(result, sort_keys=True))
    return int(not result["passed"])


if __name__ == "__main__":
    raise SystemExit(main())
