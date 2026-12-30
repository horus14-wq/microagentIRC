"""Test the offline Linux transaction harness using synthetic executables and dumps."""

import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from scripts.federation import linux_supervisor as check


def _job(index, name, action="start"):
    return f"\t-> Job {index}:\n\t\tAction: {name} -> {action}\n\t\tState: waiting\n"


_DEFAULT = "-> By jobs:\n" + _job(1, "default.target")
_START = _job(2, check._NAME)
_UNIT = (
    "# Managed by mairc spoke service.\n[Unit]\nDescription=mairc spoke network service\n"
    "StartLimitIntervalSec=60\nStartLimitBurst=5\n\n[Service]\n"
    f"ExecStart={check.supervisor._systemd_quote(check._NETWORK)} spoke "
    f"{check.supervisor._systemd_quote(check._HOME).replace('$', '$$')}\n"
    "Restart=on-failure\nRestartSec=5s\n\n[Install]\nWantedBy=default.target\n"
)


class LinuxSupervisor(unittest.TestCase):
    """Keep the rehearsal offline and distinguish queued starts from unit metadata."""

    def test_only_exact_start_job_is_evidence(self):
        """Reject missing, duplicate, unrelated, reversed or wrongly scoped actions."""
        check._check_jobs(_DEFAULT, False)
        check._check_jobs(_START + _DEFAULT + _START, True)
        for enabled, dump in (
            (True, ""), (True, _START), (False, _DEFAULT + _START),
            (True, _START + _DEFAULT), (True, _DEFAULT * 2 + _START),
            (True, _DEFAULT + f"-> Unit {check._NAME}:\n"),
            (True, _DEFAULT + _START * 2), (True, _DEFAULT + _job(2, check._NAME, "stop")),
            (True, _DEFAULT + _job(2, "mairc-spoke-0000000000000000.service")),
            (True, _DEFAULT + _START + _job(3, "foreign.service")),
        ):
            with self.subTest(dump=dump), self.assertRaises(check.supervisor.CheckError):
                check._check_jobs(dump, enabled)

    @patch.object(check, "_inputs")
    @patch.object(check, "_run")
    def test_evidence_does_not_claim_real_login(self, run, inputs):
        """Compare both transactions for the same validated candidate definition."""
        binary = Path("/stage/mairc")
        run.side_effect = [_UNIT, _DEFAULT, _DEFAULT + _START]
        result = check.exercise(binary)
        inputs.assert_called_once_with(binary)
        self.assertEqual(run.call_args_list[1].args, (binary, _UNIT))
        self.assertEqual([call.kwargs["enabled"] for call in run.call_args_list[1:]], [False, True])
        self.assertEqual(result["linux_registration_login_restart_removal"], "unverified")
        self.assertEqual(result["live_tor"], "unverified")

    @patch.object(check, "_inputs")
    @patch.object(check, "_run")
    def test_wrong_definition_prevents_simulation(self, run, inputs):
        """Reject extra service actions before passing the definition to systemd."""
        run.return_value = _UNIT.replace("RestartSec=5s", "RestartSec=5s\nExecStartPre=/foreign")
        with self.assertRaises(check.supervisor.CheckError):
            check.exercise(Path("/stage/mairc"))
        run.assert_called_once()

    @unittest.skipUnless(sys.platform == "linux", "Linux file descriptors required")
    @patch.object(check, "_cgroup", return_value=Path("/sys/fs/cgroup/current.scope"))
    @patch.object(check, "_TARGETS", ())
    @patch.object(subprocess, "run")
    def test_sandbox_has_no_host_state_or_manager_fallback(self, run, scope):
        """Inspect fixed commands and file descriptors without invoking bubblewrap."""
        run.return_value = subprocess.CompletedProcess([], 0, b"", b"")
        with TemporaryDirectory() as work, patch.dict(os.environ, {
            "DBUS_SESSION_BUS_ADDRESS": "unix:path=/live/bus", "HOME": "/live",
            "SYSTEMD_UNIT_PATH": "/live/user", "MAIRC_HOME": "/live/home",
            "LD_PRELOAD": "/live/helper",
        }):
            binary = Path(work) / "mairc"
            for path in (binary, binary.with_name("mairc-net")):
                path.write_bytes(b"fixture")
            for body, enabled in ((None, False), (_UNIT, False), (_UNIT, True)):
                check._run(binary, body, enabled=enabled)
                args = run.call_args.args[0]
                kwargs = run.call_args.kwargs
                self.assertEqual(args[0], "/usr/bin/bwrap")
                self.assertEqual(args[args.index("--") + 1:],
                                 ["/candidate % &/mairc", "spoke-service", "print"]
                                 if body is None else ["/usr/lib/systemd/systemd", "--user", "--test"])
                self.assertEqual(kwargs["env"], {"PATH": os.defpath})
                self.assertEqual(kwargs["cwd"], "/")
                self.assertEqual(kwargs["stdin"], subprocess.DEVNULL)
                self.assertNotIn("/live", repr(args))
                self.assertNotIn(work, repr(args))
                for flag in ("--unshare-net", "--unshare-user", "--unshare-pid", "--unshare-ipc",
                             "--unshare-cgroup", "--unshare-uts", "--die-with-parent", "--clearenv",
                             "--new-session", "--cap-drop"):
                    self.assertIn(flag, args)
                self.assertFalse({"--bind", "--dev-bind", "--share-net"} & set(args))
                self.assertEqual("/sys/fs/cgroup" in args, body is not None)
                for i, arg in enumerate(args):
                    if arg == "--ro-bind":
                        self.assertIn(args[i + 1:i + 3], [
                            ["/usr/lib"] * 2, ["/usr/lib64"] * 2,
                            ["/sys/fs/cgroup/current.scope", "/sys/fs/cgroup"],
                        ])
                link = str(check._UNITS / "default.target.wants" / check._NAME)
                self.assertEqual(link in args, enabled)
                for fd in kwargs["pass_fds"]:
                    with self.assertRaises(OSError):
                        os.fstat(fd)
            run.reset_mock()
            run.return_value = subprocess.CompletedProcess([], 1, b"secret", b"secret")
            with self.assertRaisesRegex(check.supervisor.CheckError, "^offline systemd test failed$"):
                check._run(binary, _UNIT)
            run.assert_called_once()

    def test_only_the_callers_scoped_cgroup_is_visible(self):
        """Reject root, traversal, multiple controllers and cgroup v1 paths."""
        with patch.object(Path, "read_text", return_value="0::/a/b.scope\n"):
            self.assertEqual(check._cgroup(), Path("/sys/fs/cgroup/a/b.scope"))
        for entry in ("0::/", "0:://etc", "0::/a/../etc", "1::/a", "0::/a\n1::/b"):
            with patch.object(Path, "read_text", return_value=entry):
                with self.assertRaises(check.supervisor.CheckError):
                    check._cgroup()

    def test_native_proc_exposes_private_process_state_only(self):
        """Keep global process-system controls masked for native service launches."""
        args = check._arguments(simulation=False, writable_process_state=True)
        self.assertIn("--unshare-pid", args)
        self.assertIn("--unshare-net", args)
        self.assertIn("--unshare-cgroup", args)
        self.assertIn("/proc", [args[i + 1] for i, item in enumerate(args) if item == "--proc"])
        protected = {args[i + 1] for i, item in enumerate(args) if item == "--remount-ro"}
        self.assertEqual(protected, {"/proc/sys", "/proc/irq", "/proc/fs", "/proc/bus"})
        self.assertIn(("/dev/null", "/proc/sysrq-trigger"),
                      [tuple(args[i + 1:i + 3]) for i, item in enumerate(args) if item == "--ro-bind"])

    @patch.object(os, "geteuid", return_value=0, create=True)
    @patch.object(subprocess, "run")
    def test_no_elevated_execution(self, run, user):
        """Reject privileged callers before preparing a sandbox."""
        with self.assertRaises(check.supervisor.CheckError):
            check.exercise(Path("/stage/mairc"))
        run.assert_not_called()


if __name__ == "__main__":
    unittest.main()
