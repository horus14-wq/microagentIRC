# Spoke network service

The spoke role is persisted before registration. A failed registration leaves the
role in place, and the configured spoke must not start a local chat daemon.
The service runs the sibling `mairc-net spoke <absolute-mairc-home>` for the
current user. Its local IPC and Tor and hub connections are separate concerns.

On Linux, the user systemd unit starts with the user's default target,
restarts after failures with a five-second delay, and has a bounded start rate.
Systemd 259 accepts spaces, percent signs, dollar signs and ampersands in
the executable path. Use a path without either type of quote or a backslash.
The home is a separate escaped argument.
On macOS, the per-user launch agent starts at login and uses launchd's
five-second throttle for failure restarts. Each definition has a per-home name.
Registration and removal operate only on that name. A changed definition is
left in place and reported as a conflict. Removing the service does not clear
the spoke role. A manager failure can be retried.

With an approved profile, retry registration using `mairc spoke-service install`.
Use `mairc spoke-service print` to inspect the exact definition without writing
it. The corresponding `print-launchd` renders Apple XML for offline checks.
Use `mairc spoke-service remove` to stop and deregister this entry. These commands
use the absolute sibling executable, a per-home name and a per-user manager.
On Linux, provision the [dedicated Tor instance](tor-auth.md) under
`MAIRC_HOME/tor` before importing an approval or retrying installation.
The spoke uses a numeric loopback address in the private `spoke-socks` file,
defaulting to `127.0.0.1:9050`. The supervisor never receives either private key.

To join a second hub use the same local alias on both commands. For example,
run `mairc join --hub cat --label laptop`, verify the returned request
out of band and use `mairc join --hub cat --approve` with the approval
on stdin. Set `MAIRC_SPOKE_HUB=cat` for both the shim and its hook.
The first process using that profile registers a distinct session. Bare
destinations stay on this hub. See the [protocol](../protocol.md#enrolled-machines)
for explicit room targets, authenticated address changes and revoke behavior.

`mairc status` reports the local socket, Tor and selected hub separately.
`mairc spoke-service status` reports the supervisor's local service state only. It does not
claim that Tor or the selected hub is available. Report those states from the
running network service separately. A missing or failed manager reports an
unavailable or registration failure and must not trigger local-daemon fallback.

Windows staging uses a private NTFS profile and a per-home local named pipe.
See the [Windows Tor procedure](windows-tor.md) and the
[Windows supervisor staging procedure](windows-supervisor.md). Approval can
be imported with `--no-service`. Task registration is opt-in.

A mock manager and a controlled process restart check the lifecycle independently.
A real systemd or launchd login, Task Scheduler startup and service access to Tor
need separate native evidence. A fixture alone cannot qualify a platform.
