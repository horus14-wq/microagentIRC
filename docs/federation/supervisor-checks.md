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
| Linux native user manager | First interactive login, registration retry and idempotent installation or removal through a real user manager remain unverified here. |
| macOS | The candidate's launchd plist is checked statically. An isolated GUI user or VM still needs to exercise bootstrap at login, failed registration, restart and removal. |
| Windows | Native spoke registration is unavailable in the current implementation. Archived executable version and fail-closed checks do not provide supervisor evidence. |
| Live Tor and hub | This fixture measures local behavior with deliberately disconnected Tor. Use separate disposable integration evidence for real Tor and hub recovery. |

A native Linux run needs a dedicated disposable account or an isolated private user manager. Check first login, repeated registration, restart throttling, partial enrollment, failed registration and removal in that environment. Record the candidate revision, OS and supervisor version alongside the outcomes.

## Windows feasibility

A future Windows implementation can use a per-user Task Scheduler login task with an interactive, non-elevated principal and a per-profile identifier. It needs an exact action and ownership check before update or removal, a bounded native retry policy and failure reporting that preserves the spoke role. Before enabling registration, give the profile, key files and role marker owner-scoped access controls. Restricted local IPC needs remote-client rejection and explicit same-user authentication at both ends. Exercise these controls and login, crash and rollback behavior on native Windows with a disposable user before recording support.
