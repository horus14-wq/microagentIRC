# Spoke supervisor verification

Use the [spoke service guide](spoke-service.md) for setup and the [multiple machines guide](../multi-machine.md) for the existing connection path. The disposable checks separate supervisor policy, local IPC, Tor and application availability. Keep the existing connection path available until the relevant platform checks pass.

## Linux staged candidate

Use the three executables from the same staged archive and run the fixture from that candidate's source checkout.

```sh
python3 -m unittest scripts.federation.test_supervisor
python3 scripts/federation/supervisor.py --mairc /absolute/staged/path/mairc
```

The fixture copies the candidate into a temporary directory, configures a synthetic spoke and imports its approval without registering a service. It isolates home, runtime and D-Bus paths and uses an owned loopback socket that never listens as the SOCKS endpoint. The test deliberately attempts Linux installation with its disposable Tor directory absent. The expected error leaves the role marker private and precedes the service manager operation.

The fixture checks two identical systemd renders from the candidate, verifies the systemd user unit with `systemd-analyze --user verify` when available, and parses the candidate's launchd property list. The definitions must name the expected executable and home, including paths that need escaping. The fixture then starts the candidate networking process, verifies its private same-user IPC socket and checks separate service, Tor and hub states. It kills and reaps only the child it started, waits for the configured restart delay and checks the replacement socket. The configured and partially enrolled paths both exercise the daemon refusal, silent hook and unavailable stdio response.

The fake-clock checks cover the five-second restart delay and the five-start allowance in a 60-second window. The real candidate run exercises one abnormal exit and replacement. Its JSON summary records only the outcomes exercised during that invocation.

## Evidence by platform

| Evidence | What this verifier can establish |
| --- | --- |
| Linux definition | The staged CLI renders the same scoped unit twice. The systemd analyzer can verify the user unit on the test host. |
| Linux fixture supervisor | First fixture startup, late availability, abnormal exit, delayed restart, and both IPC failure and recovery around that restart. |
| Linux native user manager | The isolated manager exercises registration, default-target startup, restart and removal. Interactive login needs a separate test. |
| macOS | The candidate's launchd plist is checked statically. An isolated GUI user or VM still needs to exercise bootstrap at login, failed registration, restart and removal. |
| Windows | The Task Scheduler adapter is opt-in for staging. A native logon and restart remain unverified. |
| Live Tor and hub | This fixture measures local behavior with deliberately disconnected Tor. Use separate disposable integration evidence for real Tor and hub recovery. |

A native Linux run needs a dedicated disposable account or an isolated private user manager. Check first login, repeated registration, restart throttling, partial enrollment, failed registration and removal in that environment. Record the candidate revision, OS and supervisor version alongside the outcomes.

## Isolated native Linux lifecycle

Use an ordinary account with a delegated cgroup v2 directory, the
distribution Python, systemd and bubblewrap. The harness binds a fresh
child cgroup, masks the host buses and uses private user, process, cgroup,
mount and network namespaces. It never invokes the host's user manager.
It fails if it cannot prepare the sandbox. The synthetic Tor controller
only serves the temporary supervisor profile.

```sh
umask 077
/usr/bin/python3 -B scripts/federation/linux_user_manager.py --mairc "$stage/mairc"
```

On 30 December 2026, Linux amd64 with systemd 259 and the staged
`688eec3331bac1408f8ee9025d8eac9fc395faf9` binaries passed the
`--lifecycle-only` run. The test observed a failed registration before
manager startup, successful retry, repeat installation with the same PID,
default-target startup in a fresh user manager, IPC recovery after a
five-second crash restart and repeated removal. No job started on the next
manager restart. The default mode also tests refusal of a drop-in that
changes the loaded definition. The earlier binary predates that check.

The full default run on the same platform passed at
`1f96b6a194fc93a7bec6e98ca4f34788fefd35ff` on 30 December. The
manager refused the changed loaded unit and passed the registration,
private default-target startup, restart and removal checks. The separate
unit analyzer passed with the candidate both enabled and disabled.
This fixture starts a native manager directly and cannot establish a
successful interactive desktop login.

The full check and both analyzer modes passed again with the
[Linux binaries at `8e1f2de`](upgrade-rehearsal.md#repeat-after-spoke-recovery-changes).
The network path was simulated. Live Tor enrollment and revocation are
covered by the [separate authorization test](auth-lifecycle.md).

## Windows staging

The [Windows supervisor procedure](windows-supervisor.md) covers registration
with a disposable non-elevated account. The explicit staging flag is required.
A successful archive check can exercise the private named pipes, enrollment,
and protected storage. The Windows spoke fixture invokes both `mairc daemon`
and `maircd --` with a pending registration, after approval and while the
network process is running without Tor. Each must refuse startup, leave
the spoke status unchanged and create no daemon files. Separate native
evidence is required for Task Scheduler permissions, real logon, restart
policy and safe removal.
