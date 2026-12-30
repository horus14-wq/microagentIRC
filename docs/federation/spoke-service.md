# Spoke network service

The spoke role is persisted before registration. A failed registration leaves the
role in place, and the configured spoke must not start a local chat daemon.
The service runs the sibling `mairc-net spoke <absolute-mairc-home>` for the
current user. The health report distinguishes a missing or broken SOCKS
proxy from a reachable proxy that explicitly refused the hub connection.
On Unix, startup keeps a live local listener intact. Cleanup only removes
a private socket after a connection refusal and an ownership and inode
check. The service releases its own socket before dropping the home lock.

On Linux, the user systemd unit starts with the user's default target,
restarts after failures with a five-second delay, and has a bounded start rate.
Systemd 259 accepts spaces, percent signs, dollar signs and ampersands in
the executable path. Use a path without either type of quote or a backslash.
The home is a separate escaped argument.
The Linux manager must load this exact unit file without drop-ins. A foreign
unit, override, or unrecognized manager result prevents starting or removing it.
On macOS, the per-user launch agent starts at login and uses launchd's
five-second throttle for failure restarts. Each definition has a per-home name.
Registration and removal operate only on that name. A changed definition is
left in place and reported as a conflict. Removing the service does not clear
the spoke role. A manager failure can be retried.
The launchd check compares the saved plist. It does not prove that an existing
job with the same label was loaded from that file. Verify the loaded job when
another tool or operator may have used that label. A failed launchd query can
also appear as an absent job during removal.

With an approved profile, retry registration using `mairc spoke-service install`.
Use `mairc spoke-service print` to inspect the exact definition without writing
it. The corresponding `print-launchd` renders Apple XML for offline checks.
Use `mairc spoke-service remove` to stop and deregister this entry. These commands
use the absolute sibling executable, a per-home name and a per-user manager.
On Linux, provision the [dedicated Tor instance](tor-auth.md) under
`MAIRC_HOME/tor` before importing an approval or retrying installation.
The spoke uses a numeric loopback address in the private `spoke-socks` file,
defaulting to `127.0.0.1:9050`. The supervisor never receives either private key.

Linux and macOS write new keys and approvals to separate private files, sync
them, then publish each one without replacing an existing file. A failed
publication leaves the previous identity in place. If setup stops between
steps, retry with the same profile. Temporary files left by a crash are
ignored and may contain secrets. Keep them private. A damaged or missing
bound key still requires operator recovery. Do not delete an existing
identity to make a retry succeed.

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

## Return to a prior legacy seat

Keep the exact recovery request and its `auditId` in the operator's private
handover record. The database keeps a digest of the return inputs. A grant
alone cannot recover the original seat. Do not include seat values, credentials
or recovery records in logs or public evidence.

To reverse a move, quiesce the selected spoke and account for delivered IDs
and outstanding acknowledgments. Preserve the current hub and its receipts.
Use the authenticated local operator socket and the
[recovery contract](../protocol.md#enrollment-and-grants) to submit
`restore_legacy_seat` before revoking the machine grant. Check the result
for each name. If a return is refused, keep that name stopped, check for a
live offer, changed grant, conflicting occupant or later move, and reconcile
the current state. Never choose another destination or replace the current
database with an earlier snapshot. Reopen each returned seat using the
original forward and confirm private mail and room progress before completing
the handover.
