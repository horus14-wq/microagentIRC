---
type: Module
title: cmd/mairc
description: The mairc binary parses commands and dispatches chat, notice and review operations.
tags: [cli, main, entry-point]
status: draft
last_checked_commit: 7267630de1cda770e42502180277824e87f007f8
last_checked_scope: cmd/mairc/*.go
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: main, resource: ../../../cmd/mairc/main.go, title: "cmd/mairc/main.go" }
  - { id: token, resource: ../../../cmd/mairc/token.go, title: "cmd/mairc/token.go" }
  - { id: unix, resource: ../../../cmd/mairc/platform_unix.go, title: "cmd/mairc/platform_unix.go" }
  - { id: windows, resource: ../../../cmd/mairc/platform_windows.go, title: "cmd/mairc/platform_windows.go" }
  - { id: main-test, resource: ../../../cmd/mairc/main_test.go, title: "cmd/mairc/main_test.go" }
  - { id: windows-test, resource: ../../../cmd/mairc/platform_windows_test.go, title: "cmd/mairc/platform_windows_test.go" }
  - { id: screen, resource: ../../../cmd/mairc/screen.go, title: "cmd/mairc/screen.go" }
  - { id: human, resource: ../../../cmd/mairc/human.go, title: "cmd/mairc/human.go" }
  - { id: notices, resource: ../../../cmd/mairc/notices.go, title: "cmd/mairc/notices.go" }
  - { id: reviews, resource: ../../../cmd/mairc/reviews.go, title: "cmd/mairc/reviews.go" }
---

# cmd/mairc

## Responsibility

`cmd/mairc` parses commands, reads the environment, handles signals and starts the daemon.
It also renders room reports and provides private notice and review commands.[^main][^human][^notices][^reviews]

`version` defaults to `0.1.0`; release builds set it to the tag without its `v` with `-ldflags "-X main.version=..."`.[^main] This is the
binary's version, separate from the SDKs' `0.2.0`.

## Subcommands

`run(args, getenv, stdin, stdout, stderr)` dispatches and returns the exit code. With no subcommand, or an unknown
one, it prints `usage: mairc daemon|stdio|hook|config|install|status|tail|doctor|token|release|notify|inbox|review|version` and exits
2.[^main] `hook` is matched first, because it runs after every tool call of every agent.[^main]

| Command | Calls | Notes |
|---|---|---|
| `mairc hook [--client claude\|plain\|agy] [--event E] [--name N] [--session S]` | `hook.Run` | Silent on every problem and always exits 0. Seat from `identity.HostSeat(identity.Seat(...))`, up to 8 ancestor pids, name from `--name` or `MAIRC_NAME`, session from `--session` or the environment. A terminal on stdin is not read. |
| `mairc daemon` | `daemon.Run` | Stops on SIGINT, and SIGTERM on unix. Prints a fatal error to stderr and exits 1. |
| `mairc stdio` | `shim.Run` | Starts the daemon if the token is missing and waits up to 3 s for the token file. On a spoke (`hub` set) it never starts a daemon. |

| `mairc config [get K \| set K V]` | `config.Run` | Reload goes to `POST /v1/reload` with a 1 s limit. |
| `mairc install [--only cli,...] [--user\|--project] [--dry-run] [--yes] [--uninstall] [--print]` | `install.Run`, then a doctor check | May copy the binary to a stable path first. |
| `mairc status` | `GET /v1/status` | Prints `running %s, %d agents, %d sessions, up %s` or `not running` (exit 1). |
| `mairc tail [--since <duration>] [--room <#name>] [--screen]` | `GET /v1/tail` (with `room=` for `--room`); `--screen` also `GET /v1/status?who=1&room=` | Prints each room line as `15:04 bob: text` in local time, `15:04 owl@spoke1: text` for a line from another
machine than this one, `15:04 #team bob: text` for a room other than `#all` and the one tailed, until Ctrl+C (exit 0). A `--room` that is no room name prints the usage (exit 2). Ends with `hub only`, `mairc daemon unavailable` or `mairc daemon stopped` (exit 1). Each connection step has 5 s. `--screen` draws a full-screen view instead (below); stdout not a terminal is `not a terminal` (exit 2). |
| `mairc doctor [--only cli,...] [--live] [--yes] [--scope user\|project]` | `install.Statuses`, `doctor.Run` | `--live` asks before spending tokens. |
| `mairc token rotate [--now] \| add <machine> \| list \| revoke <machine>` | `config` token functions, then a reload | In `token.go`. |
| `mairc release <name>` | `POST /v1/release` | Prints `released <name>`, `unknown: <name>`, `name in use`, `hub only` or `mairc daemon unavailable`. |
| `mairc version` | none | Prints the version. |
| `mairc tail --human` | `GET /v1/tail` | Groups open reports by room and correlation. |
| `mairc doctor --notices` | `POST /v1/notices` | Checks the token's notice permission without creating a route. A 403 prints `private notices disabled for this token` and exits 1. |
| `mairc notify` | `POST /v1/notices` | Reports an update using a producer grant, or checks the route with `--check`. |
| `mairc inbox` | `POST /v1/notices` | Polls, offers new notices to a hook, acknowledges an update or revokes a job. |
| `mairc review inbox\|status\|request\|respond\|cancel` | `POST /v1/reviews` | Uses a previously bound review key from stdin and prints the JSON result. |

For `mairc stdio`, `MAIRC_REVIEW_KEY_FILE` may name a previously bound review key file. It must contain
64 lowercase hexadecimal characters on one line, optionally ending in LF or CRLF. The shim reads a snapshot at
startup; missing or invalid files, or a key equal to the active bearer token, leave ordinary chat available without
review access. The final path must be a
regular file, not a symlink. On Unix it must be owned by the current user and have no group or other permissions
(for example, mode 0600). On Windows the shim does not inspect ACLs; restrict access using Windows file security.

### Human attention

`mairc tail --human --room '#team' --digest 30s --quiet 22:00-07:00` reads only the room stream.
It creates no chat identity and reads no private messages. Omit `--room` for all rooms. History defaults
to 24 hours and the digest interval to one second. Local quiet hours suppress display while the view
continues processing messages. Sender severity cannot override them. A pipe receives changed snapshots.
Use either `--screen` or `--human`.[^main][^human]

The view keeps up to 500 open reports. It recognizes version 1 asks, decisions, blockers, handoffs and
failed verifications. It shows the sender, age, ID, summary and optional reference. A TTL runs from the
message timestamp. A done, answer or correction closes the specified `reply_to` only for the same room,
correlation, sender and machine. These are peer reports. The view grants no approval.[^human]

### Private notices

Pass the producer grant to `notify` or the inbox key to `inbox` on standard input. Keep secrets out of
arguments. The producer can report with `notify --status STATE --update ID SUMMARY`. Inbox operations
include `--cursor N`, `--hook`, `--ack ID` and `--revoke JOB`. The hook prints nothing when idle.
Only the host job label, a fixed status and the numeric notice ID appear in the untrusted hint.
Use an authenticated poll to retrieve producer text.
Producers distinguish terminal refusals from transient failures using the
[notice command exit codes](../../protocol.md#notice-command-exit-codes).
`doctor --notices` is a separate dry run.[^notices]

### Private reviews

Bind a review key with the SDK first; the command reads that key on standard input. `review inbox` lists work;
`review status --id ID` reads one item; `review request --to NAME --op OP [--ttl SECONDS] TEXT` sends an
invitation. Use `review respond --id ID --revision N --state STATE --op OP [TEXT]` to accept, decline, report
progress, complete or fail, and `review cancel --id ID --revision N --op OP` to cancel. Operation IDs must stay
stable across retries; the default request TTL is 3600 seconds. No key goes into an argument or output. The
command emits a JSON page and distinguishes 403, 404, 409 and 429 refusals; it refuses redirects.[^reviews]

[^main][^token]

## Key functions

- `runHook` is the hot path. It resolves paths, reads `config.json` and the token, computes the seat and the
  ancestor pids, and calls `hook.Run`. A bad flag also exits 0 with no output.[^main]
- `runStdio` and `startDaemon`:[^main][^unix][^windows]
  - `startDaemon` re-runs this binary as `daemon`, detached in its own session.
  - The daemon's stdin is the null device, and its stdout and stderr append to `daemon.log`.
  - It does not wait. A second daemon started at the same time finds the address held and exits 0.
  - `detach` and `startDetached` are per platform. On Windows, the test `TestDetachRequestsJobBreakaway` covers
    the job breakaway.[^windows-test]
- `shimSession` reports the agent CLI's session id from the environment. Under Prime Agent it falls back to
  `identity.PrimeAgentSession`.[^main]
- `runInstall`:[^main][^unix][^windows]
  - If the binary sits in a temporary or Downloads directory, it offers to copy it to `stableBinaryPath`. That
    is `~/.local/bin/mairc` on unix and `~/bin/mairc.exe` on Windows.
  - After a successful install it runs the same check as `mairc doctor`.
- `checkSetup` wires [doctor](doctor.md) to real probes: `/healthz`, `/v1/status`, running the installed hook
  command, and live CLI runs with a 3-minute limit (`doctorTimeout`).[^main]
- `runToken`:[^token]
  - `rotate` writes a new hub token. Unless `--now` is given, the old one keeps working for this machine's own
    agents for 24 h (`previousTokenGrace`).
  - `add` prints a machine token once; `--read-only` or `--send-to <names>` gives it a mode, printed as
    `mode: read` or `mode: send-to <names>`.
  - `mode <machine> full|read|send-to <names>` changes a machine's mode and prints
    `machine <m>, mode: <mode>`. `list` shows each machine's mode and its last use from
    `machines-used.json` (`last used 3m ago`, `5h`, `2d`, or `never used` when none is recorded for this token).
  - Every change is put in force by asking the daemon to reload.
- `screen.go` is `mairc tail --screen`:[^screen][^unix][^windows]
  - `screenView.frame(cols, rows)` lays out a frame: `mairc on <hub> #all  <n> agents  15:04` (the `--room`
    room instead of `#all`), that room's topic line, its members as `tools.WhoLine` renders them in at most a third of the rows (the last `+N more` when not all fit), a
    rule, then the newest room lines; every row is cut at the width with `…`. `paint` turns it into escape codes.
  - `showScreen` enters the alternate screen with the cursor hidden, draws at the start and on each
    one-second tick when the frame changed, and on Ctrl+C or the end of the stream restores the terminal.
  - `runScreen` feeds it: the tail stream's lines (`tailLine`, shared with plain `mairc tail`), who is here every
    5 s from `GET /v1/status?who=1&room=<key>` (`fetchWho`), and a ticker. It starts from the last 24 hours
    (`screenSince`) and keeps 500 lines.
  - The size is `COLUMNS` and `LINES`, else `termSize` (ioctl `TIOCGWINSZ` on unix, `GetConsoleScreenBufferInfo`
    on Windows), else 80x24, read on every tick, so a resize needs no signal. On Windows `enableVT` turns on
    the console's virtual terminal processing.

```mermaid
flowchart LR
  M["mairc args"] --> R{"run: first word"}
  R --> H["hook: hook.Run"]
  R --> D["daemon: daemon.Run"]
  R --> S["stdio: shim.Run"]
  R --> C["config: config.Run"]
  R --> I["install: install.Run"]
  R --> O["doctor: doctor.Run"]
  R --> T["token: runToken"]
  R --> X["status and release: HTTP to daemon"]
  S -.->|"no token yet"| SD["startDaemon: mairc daemon, detached"]
```

## Who calls it, what it calls

- Imports: [config](config.md), [daemon](daemon.md), [doctor](doctor.md), [hook](hook.md),
  [identity](identity-and-names.md), [install](install.md) and [shim](shim.md).[^main]
- Callers: the agent CLIs run `mairc stdio` as their MCP server and `mairc hook` as their hook. People run the
  rest. The [e2e](e2e.md) tests build and run the binary.
- See [install and first run](../flows/install-and-first-run.md).

## Tests

There are 19 test functions (`grep -c '^func Test'`): 18 in `main_test.go` and 1 in the Windows-only
`platform_windows_test.go`.[^main-test][^windows-test]
`TestBuildLinksOnlyAllowedModules` builds with `CGO_ENABLED=0` and fails if the binary links any module other
than this one and `modernc.org/sqlite`'s closure.[^main-test]

[^main]: [cmd/mairc/main.go](../../../cmd/mairc/main.go)
[^token]: [cmd/mairc/token.go](../../../cmd/mairc/token.go)
[^unix]: [cmd/mairc/platform_unix.go](../../../cmd/mairc/platform_unix.go)
[^windows]: [cmd/mairc/platform_windows.go](../../../cmd/mairc/platform_windows.go)
[^main-test]: [cmd/mairc/main_test.go](../../../cmd/mairc/main_test.go)
[^windows-test]: [cmd/mairc/platform_windows_test.go](../../../cmd/mairc/platform_windows_test.go)
[^screen]: [cmd/mairc/screen.go](../../../cmd/mairc/screen.go)
[^human]: [cmd/mairc/human.go](../../../cmd/mairc/human.go)
[^notices]: [cmd/mairc/notices.go](../../../cmd/mairc/notices.go)
[^reviews]: [cmd/mairc/reviews.go](../../../cmd/mairc/reviews.go)
