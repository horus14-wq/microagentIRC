"""Check a staged spoke's Linux default-target jobs in an offline bubblewrap sandbox.

Use an explicit trusted package. Each invocation gets a new empty mount tree,
namespaces and tmpfs fixtures. Only systemd's startup transaction is computed.
No session manager, bus, Tor, network service or installer is started.
"""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys

if __package__:
    from . import supervisor
else:
    import supervisor

_BWRAP = "/usr/bin/bwrap"
_SYSTEMD = "/usr/lib/systemd/systemd"
_TEST = (_SYSTEMD, "--user", "--test")
_ROOT = Path("/home/fixture")
_HOME = _ROOT / 'spoke %$ &"'
_BINARY = Path('/candidate % &/mairc')
_NETWORK = _BINARY.with_name("mairc-net")
_PRINT = (str(_BINARY), "spoke-service", "print")
_UNITS = _ROOT / "config/systemd/user"
_NAME = f"mairc-spoke-{supervisor._slug(_HOME)}.service"
_TARGETS = ("default.target", "basic.target", "shutdown.target", "sockets.target",
            "paths.target", "timers.target", "app.slice")
_REQUIRE = supervisor._require


def _inputs(candidate):
    _REQUIRE(sys.platform == "linux" and os.geteuid() != 0 and os.getegid() != 0
             and os.getuid() == os.geteuid() and os.getgid() == os.getegid(),
             "an unprivileged Linux user is required")
    _REQUIRE(candidate.is_absolute() and candidate.name == "mairc",
             "an explicit staged mairc path is required")
    for path in (Path(_BWRAP), Path(_SYSTEMD), candidate, candidate.with_name("mairc-net")):
        info = path.lstat()
        _REQUIRE(stat.S_ISREG(info.st_mode) and not info.st_mode & (stat.S_ISUID | stat.S_ISGID)
                 and os.access(path, os.X_OK), "regular unprivileged executables required")


def _cgroup():
    # systemd 259 checks the filesystem type even with --test. Mount only the
    # caller's own cgroup subtree, read-only, and only for that simulation.
    entry = Path("/proc/self/cgroup").read_text().rstrip("\n")
    prefix = "0::/"
    suffix = entry.removeprefix(prefix)
    _REQUIRE(entry.startswith(prefix) and "\n" not in suffix
             and all(part not in ("", ".", "..") for part in suffix.split("/")),
             "a scoped cgroup v2 directory is required")
    return Path("/sys/fs/cgroup") / suffix


def _arguments(*, simulation, writable_process_state=False):
    # Require each namespace explicitly. No --*-try options, shared networking,
    # host home, /etc, /run or writable bind mounts.
    args = [
        _BWRAP, "--die-with-parent", "--new-session", "--clearenv",
        "--unshare-user", "--unshare-pid", "--unshare-ipc", "--unshare-uts",
        "--unshare-cgroup", "--unshare-net", "--cap-drop", "ALL",
        "--ro-bind", "/usr/lib", "/usr/lib", "--symlink", "usr/lib", "/lib",
        "--dir", "/tmp", "--dir", "/run/systemd/system", "--dir", "/empty",
    ]
    args += ["--proc", "/proc", "--dev", "/dev"]
    if writable_process_state:
        # The native manager adjusts its own descendants through the PID-private
        # proc mount. Hide the global control subtrees and privileged host devices.
        for path in ("/proc/sys", "/proc/irq", "/proc/fs", "/proc/bus"):
            args += ["--tmpfs", path, "--remount-ro", path]
        args += ["--ro-bind", "/dev/null", "/proc/sysrq-trigger"]
    else:
        args += ["--remount-ro", "/proc"]
    if simulation:
        args += ["--ro-bind", str(_cgroup()), "/sys/fs/cgroup"]
    if Path("/usr/lib64").is_dir():
        args += ["--ro-bind", "/usr/lib64", "/usr/lib64", "--symlink", "usr/lib64", "/lib64"]
    for directory in (_ROOT, _ROOT / "runtime", _HOME, _UNITS):
        args += ["--perms", "0700", "--dir", str(directory)]
    env = supervisor.isolated_environment(_ROOT, _HOME) | {
        "SYSTEMD_UNIT_PATH": str(_UNITS), "SYSTEMD_GENERATOR_PATH": "/empty",
        "SYSTEMD_ENVIRONMENT_GENERATOR_PATH": "/empty", "SYSTEMD_COLORS": "0",
        "SYSTEMD_OFFLINE": "1", "SYSTEMD_PROC_CMDLINE": "", "SYSTEMD_LOG_TARGET": "console",
    }
    for key, value in env.items():
        args += ["--setenv", key, value]
    return args + ["--chdir", str(_HOME)]


def _fixture_files(body):
    uid, gid = os.geteuid(), os.getegid()
    files = {
        Path("/etc/passwd"): f"fixture:x:{uid}:{gid}::{_ROOT}:/bin/false\n",
        Path("/etc/group"): f"fixture:x:{gid}:\n",
        Path("/etc/machine-id"): "1" * 32 + "\n",
        _HOME / "spoke": "",
    }
    if body is not None:
        files[_UNITS / _NAME] = body
        for name in _TARGETS:
            files[_UNITS / name] = (Path("/usr/lib/systemd/user") / name).read_text()
    return files


def _run(candidate, body=None, *, enabled=False):
    args = _arguments(simulation=body is not None)
    # --file copies only the selected open files into the sandbox's private tmpfs.
    # No mount of the staging directory or persistent fixture directory is needed.
    with ExitStack() as stack:
        fds = []
        for dest, text in _fixture_files(body).items():
            stream = stack.enter_context(os.fdopen(os.memfd_create("fixture"), "wb"))
            stream.write(text.encode())
            stream.seek(0)
            fds.append(stream.fileno())
            args += ["--perms", "0600", "--file", str(stream.fileno()), str(dest)]
        for dest in (_BINARY, _NETWORK):
            source = candidate.with_name(dest.name)
            fd = os.open(source, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
            stack.callback(os.close, fd)
            _REQUIRE(stat.S_ISREG(os.fstat(fd).st_mode), "invalid staged executable")
            fds.append(fd)
            args += ["--perms", "0700", "--file", str(fd), str(dest)]
        if enabled:
            args += ["--symlink", f"../{_NAME}", str(_UNITS / "default.target.wants" / _NAME)]
        action = _PRINT if body is None else _TEST
        result = subprocess.run(
            [*args, "--", *action], env={"PATH": os.defpath}, cwd="/",
            stdin=subprocess.DEVNULL, pass_fds=fds, capture_output=True, timeout=20, check=False,
        )
    _REQUIRE(result.returncode == 0,
             "sandboxed candidate rendering failed" if body is None else "offline systemd test failed")
    if body is None:
        _REQUIRE(not result.stderr, "unexpected candidate rendering diagnostic")
    return result.stdout.decode("utf-8")


def _check_jobs(dump, enabled):
    # Unit descriptions in the dump do not prove that a start job was enqueued.
    # systemd 259 repeats jobs in each unit's metadata. Count the job table only.
    marker = "-> By jobs:\n"
    _REQUIRE(dump.count(marker) == 1, "missing or ambiguous offline job table")
    jobs = dump.partition(marker)[2]
    actions = re.findall(r"^[ \t]*-> Job [0-9]+:\n[ \t]+Action: (\S+) -> (\S+)[ \t]*$",
                         jobs, re.MULTILINE)
    _REQUIRE(("default.target", "start") in actions, "could not verify default target startup")
    services = [(name, action) for name, action in actions if name.endswith(".service")]
    _REQUIRE(services == ([(_NAME, "start")] if enabled else []),
             "unexpected offline startup jobs")


def exercise(candidate):
    """Check disabled and enabled startup plans without registering the service."""
    _inputs(candidate)
    body = _run(candidate)
    supervisor.systemd_definition(body, _NETWORK, _HOME)
    for enabled in (False, True):
        _check_jobs(_run(candidate, body, enabled=enabled), enabled)
    return {
        "linux_systemd_user_test_disabled": "passed",
        "linux_systemd_user_test_enabled": "passed",
        "linux_registration_login_restart_removal": "unverified",
        "live_tor": "unverified",
    }


def main():
    """Run the offline transaction comparison, suppressing any fixture output."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mairc", required=True, type=Path)
    args = parser.parse_args()
    try:
        print(json.dumps(exercise(args.mairc), sort_keys=True))
    except supervisor.CheckError as error:
        parser.exit(1, f"{error}\n")
    except (OSError, ValueError, subprocess.SubprocessError):
        parser.exit(1, "Linux offline user-service check unavailable\n")


if __name__ == "__main__":
    main()
