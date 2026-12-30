"""Test supervisor evidence collection with synthetic definitions and processes."""

import os
from pathlib import Path
import plistlib
import unittest
from unittest.mock import Mock, patch

from scripts.federation import supervisor


class Supervisor(unittest.TestCase):
    """Verify restricted service definitions and bounded fixture lifecycle."""

    def setUp(self):
        """Use string paths with characters requiring service-specific escaping."""
        self.binary = Path("/candidate directory/a%$&")
        self.home = Path('/fixture environment/s%$&"')
        self.body = (
            "[Unit]\nDescription=mairc spoke network service\n"
            "StartLimitIntervalSec=60\nStartLimitBurst=5\n\n"
            "[Service]\n"
            'ExecStart="/candidate directory/a%%$&" spoke '
            '"/fixture environment/s%%$$&\\""\n'
            "Restart=on-failure\nRestartSec=5s\n\n"
            "[Install]\nWantedBy=default.target\n"
        )

    def test_systemd_exact_scope_and_failure_policy(self):
        """Keep the native login target and reject extra executable directives."""
        unit = supervisor.systemd_definition(self.body, self.binary, self.home)
        self.assertEqual(unit.argv, (str(self.binary), "spoke", str(self.home)))
        self.assertEqual((unit.restart_s, unit.interval_s, unit.burst), (5, 60, 5))
        for body in (
            self.body.replace("RestartSec=5s", "RestartSec=1s"),
            self.body.replace("default.target", "multi-user.target"),
            self.body.replace("on-failure", "always"),
            self.body.replace("a%%$", "a%$"),
            self.body.replace("a%%$", "a%%$$"),
            self.body.replace("s%%$$", "s%%$"),
            self.body.replace("[Service]", "[Service]\nExecStartPre=/usr/bin/example"),
            self.body.replace("[Install]", "[Install]\nWantedBy=another.target"),
        ):
            with self.assertRaises(supervisor.CheckError):
                supervisor.systemd_definition(body, self.binary, self.home)

    def test_reject_unrepresentable_executable_paths(self):
        """Unit quoting cannot make systemd accept quotes or backslashes in the executable."""
        for unsupported in ('"', "'", "\\"):
            binary = self.binary.with_name(f"a{unsupported}b")
            body = self.body.replace(supervisor._systemd_quote(self.binary),
                                     supervisor._systemd_quote(binary))
            with self.assertRaisesRegex(supervisor.CheckError, "unsupported systemd executable"):
                supervisor.systemd_definition(body, binary, self.home)

    def test_launchd_exact_scope_and_throttle(self):
        """Check property types, real decoded paths and a narrow launch agent."""
        plist = {
            "Label": "local.mairc.spoke." + supervisor._slug(self.home),
            "ProgramArguments": [str(self.binary), "spoke", str(self.home)],
            "RunAtLoad": True, "KeepAlive": {"SuccessfulExit": False},
            "ThrottleInterval": 5,
        }
        encoded = plistlib.dumps(plist).decode()
        self.assertIn("&amp;", encoded)
        supervisor.launchd_definition(encoded, self.binary, self.home)
        for fields in (
            {"RunAtLoad": 1}, {"ThrottleInterval": 5.0}, {"KeepAlive": True},
            {"ProgramArguments": [str(self.binary), "spoke", "/outside"]},
            {"UserName": "root"}, {"Label": "local.mairc.spoke.other"},
        ):
            with self.assertRaises(supervisor.CheckError):
                supervisor.launchd_definition(plistlib.dumps(plist | fields).decode(),
                                              self.binary, self.home)
        with self.assertRaises(supervisor.CheckError):
            supervisor.launchd_definition("<plist><dict broken", self.binary, self.home)

    def test_restart_uses_failure_delay_and_start_rate_limit(self):
        """Model one login, four failure restarts and a bounded recovery window."""
        policy = supervisor.RestartPolicy(supervisor.systemd_definition(self.body, self.binary, self.home))
        for now in (0, 5, 10, 15, 20):
            self.assertTrue(policy.start(now))
            policy.failure(now)
            self.assertFalse(policy.start(now + 4.999))
        self.assertFalse(policy.start(25))
        self.assertFalse(policy.start(59.999))
        self.assertTrue(policy.start(60))

    def test_fixture_supervisor_controls_only_its_own_child(self):
        """Enforce delay without sleeping and reap first and replacement children."""
        first = Mock()
        first.poll.return_value = None
        first.wait.return_value = -9
        second = Mock()
        second.poll.return_value = None
        second.wait.return_value = 0
        popen = Mock(side_effect=[first, second])
        now = [0.0]
        unit = supervisor.systemd_definition(self.body, self.binary, self.home)
        harness = supervisor.FixtureSupervisor(unit, self.home, {}, clock=lambda: now[0], popen=popen)
        harness.start()
        self.assertEqual(popen.call_args.args[0], unit.argv)
        self.assertEqual(popen.call_args.kwargs["cwd"], self.home)
        self.assertTrue(popen.call_args.kwargs["start_new_session"])
        self.assertEqual(harness.fail(), 0.0)
        first.kill.assert_called_once_with()
        now[0] = 4.99
        with self.assertRaises(supervisor.CheckError):
            harness.start()
        self.assertEqual(popen.call_count, 1)
        now[0] = 5
        harness.start()
        harness.close()
        second.terminate.assert_called_once_with()
        self.assertIsNone(harness.child)

    def test_environment_cannot_inherit_live_profile_or_buses(self):
        """Keep settings, Tor routing and service lookup in the supplied fixture."""
        root = Path("/tmp/a-fixture")
        home = root / "spoke"
        with patch.dict(os.environ, {"MAIRC_HOME": "/unrelated", "MAIRC_SPOKE_HUB": "outside",
                                     "DBUS_SESSION_BUS_ADDRESS": "unix:path=/unrelated/bus",
                                     "DBUS_SYSTEM_BUS_ADDRESS": "unix:path=/unrelated/system"}, clear=True):
            env = supervisor.isolated_environment(root, home)
        self.assertEqual(env["MAIRC_HOME"], str(home))
        self.assertEqual(env["XDG_CONFIG_HOME"], str(root / "config"))
        self.assertEqual(env["XDG_RUNTIME_DIR"], str(root / "runtime"))
        self.assertEqual(env["DBUS_SESSION_BUS_ADDRESS"], f"unix:path={root}/runtime/no-session-bus")
        self.assertEqual(env["DBUS_SYSTEM_BUS_ADDRESS"], f"unix:path={root}/runtime/no-system-bus")
        self.assertNotIn("MAIRC_SPOKE_HUB", env)


if __name__ == "__main__":
    unittest.main()
