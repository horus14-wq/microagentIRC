"""Check a staged Linux spoke with a native systemd user manager in a private sandbox.

The only writable host mount is a new child of the caller's delegated cgroup.
The fixture has private manager sockets, a simulated Unix Tor controller, and
no access to the host's manager buses, profiles, or network namespace.
"""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import resource
import stat
import subprocess
import sys
import tempfile
import time

if __package__:
    from . import linux_supervisor as sandbox, supervisor
else:
    import linux_supervisor as sandbox
    import supervisor

_SYSTEMCTL = "/usr/bin/systemctl"
_REQUIRE = supervisor._require
_FAILURE = "private manager check: "


def _ctl(*args, timeout=8):
    return supervisor._call(_SYSTEMCTL, ("--user", *args), Path.cwd(), os.environ, timeout=timeout)


@contextmanager
def _manager():
    process = subprocess.Popen(
        (sandbox._SYSTEMD, "--user", "--unit=default.target"), cwd="/", env=os.environ,
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        supervisor._await(
            lambda: process.poll() is None and _ctl("is-active", "default.target").returncode == 0,
            "private systemd default target did not start",
        )
        yield process
    finally:
        if process.poll() is None:
            _ctl("exit", timeout=3)
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=3)
        _REQUIRE(process.returncode == 0, "private systemd manager did not stop cleanly")


def _install(tor):
    from test_spoke_tor import _Controller

    with ExitStack() as stack:
        control = _Controller(tor)
        stack.enter_context(control.sock)
        worker = stack.enter_context(ThreadPoolExecutor(max_workers=1))
        response = worker.submit(control.handle, b"RELOAD")
        result = supervisor._call(sandbox._BINARY, ("spoke-service", "install"),
                                  sandbox._HOME, os.environ)
        response.result()
    for name in ("control", "cookie"):
        (tor / name).unlink()
    return result


def _stage(home, root, binary):
    # The simulated Tor controller accepts only the private Unix control socket.
    tor = home / "tor"
    tor.mkdir(mode=0o700)
    for part in ("auth", "data", "service"):
        (tor / part).mkdir(mode=0o700)
    supervisor._private_file(home / "spoke-socks", "127.0.0.1:1\n")
    supervisor._approve(binary, sandbox._NETWORK, root, home, os.environ)
    return tor


def _properties(unit):
    result = _ctl("show", "--all", "--property=MainPID,LoadState,FragmentPath,DropInPaths",
                  "--", unit)
    return dict(line.split("=", 1) for line in
                supervisor._ok(result, "private systemd properties unavailable").splitlines())


def _status():
    return supervisor._call(sandbox._BINARY, ("spoke-service", "status"), sandbox._HOME, os.environ)


def _remove():
    return supervisor._call(sandbox._BINARY, ("spoke-service", "remove"), sandbox._HOME, os.environ)


def _active():
    _REQUIRE(supervisor._ok(_status(), "candidate did not report a running unit")
             == "spoke service running\n", "candidate service status text differed")
    supervisor._ready(sandbox._HOME)
    supervisor._status(sandbox._BINARY, sandbox._HOME, os.environ, supervisor.DISCONNECTED)


def _guard(tor, path, unit, pid):
    drop_in = path.with_name(path.name + ".d")
    drop_in.mkdir(mode=0o700)
    override = drop_in / "fixture.conf"
    supervisor._private_file(override, "[Unit]\nDescription=disposable override\n")
    supervisor._ok(_ctl("daemon-reload"), "private systemd did not reload the fixture override")
    properties = _properties(unit)
    _REQUIRE(properties["DropInPaths"] == str(override), "systemd did not load the override")
    error = "spoke service definition conflicts with a loaded unit\n"
    for operation in (_status, lambda: _install(tor), _remove):
        result = operation()
        _REQUIRE(result.returncode == 1 and result.stderr == error and not result.stdout,
                 "candidate did not refuse the loaded systemd override")
    _REQUIRE(_properties(unit)["MainPID"] == pid and path.is_file() and override.is_file(),
             "candidate changed the conflicting unit or its running process")
    override.unlink()
    drop_in.rmdir()
    supervisor._ok(_ctl("daemon-reload"), "private systemd did not clear the fixture override")


def _exercise(check_guard):
    home, binary, unit = sandbox._HOME, sandbox._BINARY, sandbox._NAME
    path = sandbox._UNITS / unit
    enabled = sandbox._UNITS / "default.target.wants" / unit
    tor = _stage(home, sandbox._ROOT, binary)
    failed = _install(tor)
    failure = ("spoke service manager unavailable\n" if check_guard
               else "spoke service registration failed\n")
    _REQUIRE(failed.returncode == 1 and failed.stderr == failure and not failed.stdout,
             "candidate did not report the unavailable private manager")
    _REQUIRE(not enabled.is_symlink(), "failed registration unexpectedly enabled the unit")
    supervisor._identity(home)
    with _manager():
        _REQUIRE(_properties(unit)["MainPID"] == "0" and _status().returncode == 1,
                 "private systemd already had a running spoke unit")
        supervisor._ok(_install(tor), "candidate did not register and start the native unit")
        _active()
        initial = _properties(unit)
        _REQUIRE(initial["FragmentPath"] == str(path) and not initial["DropInPaths"]
                 and int(initial["MainPID"]) > 0 and enabled.resolve(strict=True) == path,
                 "private systemd did not enable the exact staged unit")
        supervisor._ok(_install(tor), "candidate repeat installation failed")
        _REQUIRE(_properties(unit)["MainPID"] == initial["MainPID"],
                 "candidate repeat installation restarted the active unit")

    with _manager():
        _active()
        pid = _properties(unit)["MainPID"]
        _REQUIRE(int(pid) > 0, "private systemd did not start the enabled unit")
        failed_at = time.monotonic()
        supervisor._ok(_ctl("kill", "--kill-whom=main", "--signal=KILL", "--", unit),
                       "private systemd could not kill the fixture service")

        def restarted():
            current = _properties(unit)["MainPID"]
            return current if current not in ("0", pid) else None

        after = supervisor._await(restarted, "private systemd did not restart the fixture", timeout=15)
        _REQUIRE(time.monotonic() - failed_at >= 5, "systemd restarted before the configured delay")
        _active()
        if check_guard:
            _guard(tor, path, unit, after)
        supervisor._ok(_remove(), "candidate failed to deregister the native unit")
        supervisor._ok(_remove(), "candidate repeat removal failed")
        _REQUIRE(not path.exists() and not enabled.is_symlink(), "candidate left its unit enabled")
        _REQUIRE(_status().returncode == 1 and supervisor.ipc(home, {"op": "status"}) is None,
                 "candidate service stayed available after removal")
        supervisor._identity(home)
        supervisor._no_daemon(binary, binary.with_name("maircd"), home, os.environ,
                              "spoke service unavailable")
    with _manager():
        _REQUIRE(_properties(unit)["LoadState"] == "not-found" and _status().returncode == 1,
                 "private systemd restarted the removed unit on its default target")
    return {
        "linux_native_registration_restart_removal": "passed",
        "linux_private_default_target_startup": "passed",
        "linux_loaded_unit_guard": "passed" if check_guard else "unverified",
        "linux_interactive_login": "unverified",
        "live_tor": "unverified",
    }


def _add_file(stack, args, fds, dest, *, source=None, data=None, executable=False):
    if source is None:
        fd = os.memfd_create("mairc-fixture")
        stack.callback(os.close, fd)
        os.write(fd, data)
        os.lseek(fd, 0, os.SEEK_SET)
    else:
        fd = os.open(source, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        stack.callback(os.close, fd)
        info = os.fstat(fd)
        _REQUIRE(stat.S_ISREG(info.st_mode) and not info.st_mode & (stat.S_ISUID | stat.S_ISGID),
                 "regular unprivileged fixture files required")
    fds.append(fd)
    args.extend(("--perms", "0700" if executable else "0600", "--file", str(fd), str(dest)))


@contextmanager
def _private_cgroup():
    parent = sandbox._cgroup()
    _REQUIRE(parent.stat().st_uid == os.geteuid() and os.access(parent, os.W_OK),
             "the current process must already be in a delegated cgroup")
    directory = Path(tempfile.mkdtemp(prefix="mairc-manager-", dir=parent))
    try:
        yield directory
    finally:
        for path in sorted(directory.rglob("*"), key=lambda p: len(p.parts), reverse=True):
            if path.is_dir():
                path.rmdir()
        directory.rmdir()


def exercise(candidate, *, check_guard=True):
    """Run the staged candidate against a native manager with no host bus or network."""
    sandbox._inputs(candidate)
    _REQUIRE(__debug__, "Python assertions are required for the synthetic Tor controller")
    interpreter = Path(sys.executable).resolve(strict=True)
    _REQUIRE(interpreter.parent == Path("/usr/bin")
             and interpreter.name == f"python3.{sys.version_info.minor}",
             "the distribution Python interpreter is required")
    files = Path(__file__).resolve().parent
    with _private_cgroup() as group, ExitStack() as stack:
        args = sandbox._arguments(simulation=False, writable_process_state=True) + [
            "--disable-userns", "--bind", str(group), "/sys/fs/cgroup",
            "--setenv", "SYSTEMD_OFFLINE", "0", "--setenv", "SYSTEMD_IGNORE_CHROOT", "1",
        ]
        fds = []
        for dest, body in sandbox._fixture_files(None).items():
            _add_file(stack, args, fds, dest, data=body.encode())
        for unit in (*sandbox._TARGETS, "exit.target", "systemd-exit.service"):
            _add_file(stack, args, fds, sandbox._UNITS / unit,
                      source=Path("/usr/lib/systemd/user") / unit)
        for name in ("linux_user_manager.py", "linux_supervisor.py", "supervisor.py"):
            _add_file(stack, args, fds, f"/fixture/{name}", source=files / name)
        _add_file(stack, args, fds, "/fixture/test_spoke_tor.py",
                  source=files.parent / "test_spoke_tor.py")
        for dest, source in (
            (sandbox._BINARY, candidate), (sandbox._NETWORK, candidate.with_name("mairc-net")),
            (sandbox._BINARY.with_name("maircd"), candidate.with_name("maircd")),
            ("/usr/bin/python3", interpreter), (_SYSTEMCTL, _SYSTEMCTL),
        ):
            _add_file(stack, args, fds, dest, source=source, executable=True)
        attach_fd = os.open(group / "cgroup.procs", os.O_WRONLY | os.O_NOFOLLOW)
        stack.callback(os.close, attach_fd)

        def attach_self():
            # Move only the not-yet-execed child, never the fixture runner or an existing process.
            resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
            os.write(attach_fd, b"0")

        args.extend(("--", "/usr/bin/python3", "-E", "-B", "/fixture/linux_user_manager.py",
                     "--inside", "guard" if check_guard else "lifecycle"))
        result = subprocess.run(
            args, env={"PATH": os.defpath}, cwd="/", stdin=subprocess.DEVNULL,
            pass_fds=fds, preexec_fn=attach_self, capture_output=True, timeout=65, text=True,
        )
    _REQUIRE(result.returncode == 0 and not result.stderr,
             result.stderr.removeprefix(_FAILURE).rstrip() if result.returncode == 1
             and result.stderr.startswith(_FAILURE)
             and result.stderr.count("\n") == 1 else "private manager sandbox failed")
    return json.loads(result.stdout)


def main():
    """Run the native lifecycle proof and print only bounded evidence labels."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mairc", type=Path)
    parser.add_argument("--lifecycle-only", action="store_true")
    parser.add_argument("--inside", choices=["lifecycle", "guard"], help=argparse.SUPPRESS)
    args = parser.parse_args()
    try:
        if args.inside:
            _REQUIRE(Path(__file__).resolve() == Path("/fixture/linux_user_manager.py")
                     and Path("/proc/self/cgroup").read_text() == "0::/\n"
                     and os.environ.get("DBUS_SESSION_BUS_ADDRESS")
                     == "unix:path=/home/fixture/runtime/no-session-bus"
                     and os.environ.get("DBUS_SYSTEM_BUS_ADDRESS")
                     == "unix:path=/home/fixture/runtime/no-system-bus",
                     "the private exercise requires the sandbox")
            evidence = _exercise(args.inside == "guard")
        else:
            _REQUIRE(args.mairc is not None, "an explicit staged mairc path is required")
            evidence = exercise(args.mairc, check_guard=not args.lifecycle_only)
        print(json.dumps(evidence, sort_keys=True))
    except supervisor.CheckError as error:
        parser.exit(1, f"{_FAILURE}{error}\n")
    except (OSError, ValueError, subprocess.SubprocessError):
        parser.exit(1, f"{_FAILURE}fixture setup or execution failed\n")


if __name__ == "__main__":
    main()
