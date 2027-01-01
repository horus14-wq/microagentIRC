---
type: Module
title: Command line
description: The mairc binary parses commands and dispatches chat, notice and review operations.
tags: [cli, main, entry-point]
status: draft
last_checked_commit: 87cbda81767f360caa22f01344edae0fe4088bc6
last_checked_scope: src/lib.rs, src/cli, src/coord/cli.rs, src/shim.rs, docs/conversations.md, docs/protected-mail.md, docs/database-encryption.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: dbenc, resource: ../../database-encryption.md, title: "Database recovery" }
  - { id: mail, resource: ../../protected-mail.md, title: "Protected private mail" }
  - { id: conv, resource: ../../conversations.md, title: "Managed conversations" }
  - { id: spoke-service, resource: ../../protocol.md, title: "Enrolled machines" }
  - { id: main, resource: ../../../src/lib.rs, title: "src/lib.rs" }
  - { id: token, resource: ../../../src/cli/token.rs, title: "src/cli/token.rs" }
  - { id: unix, resource: ../../../src/shim.rs, title: "src/shim.rs" }
  - { id: windows, resource: ../../../src/shim.rs, title: "src/shim.rs" }
  - { id: main-test, resource: ../../../src/cli.rs, title: "src/cli.rs" }
  - { id: windows-test, resource: ../../../src/shim.rs, title: "src/shim.rs" }
  - { id: screen, resource: ../../../src/cli/screen.rs, title: "src/cli/screen.rs" }
  - { id: human, resource: ../../../src/cli/human.rs, title: "src/cli/human.rs" }
  - { id: notices, resource: ../../../src/coord/cli.rs, title: "src/coord/cli.rs" }
  - { id: reviews, resource: ../../../src/coord/cli.rs, title: "src/coord/cli.rs" }
---

# Command line

## Enrolled machines

`mairc join` produces one request or imports a verified approval. `mairc spoke-service` manages only that home's user service. Spoke status distinguishes local IPC, Tor and hub availability.[^spoke-service]


## Responsibility

The application dispatcher parses commands, reads the environment, handles signals and starts the daemon.
It also renders room reports and provides private notice and review commands.[^main][^human][^notices][^reviews]

The executable version comes from the package manifest.[^main] The [SDKs](sdks.md) have their own versions.

## Managed and offline commands

| Command | Boundary |
|---|---|
| `install --managed`, `doctor --managed` | Tag dedicated clients or check local readiness. Add `--private=required` to the managed installation to require protected delivery.[^conv][^mail] |
| `keyd`, `keys` | Run the local service or manage credentials, peer trust and [vault recovery](../../protected-mail.md#backup-and-device-recovery).[^mail] |
| `delegate` | Request scoped access from the attached local owner.[^mail] |
| `conversation` | Preview and approve adoption or device replacement on a stopped hub.[^conv][^mail] |
| `database` | Inspect, convert or [recover storage](../../database-encryption.md) under the home lock.[^dbenc] |

## Ordinary subcommands

`run(args)` dispatches and returns the exit code. With no subcommand, or an unknown
one, it prints `usage: mairc daemon|stdio|hook|config|install|status|tail|doctor|token|release|notify|inbox|review|version` and exits
2.[^main]

| Command | Calls | Notes |
|---|---|---|
| `mairc hook [--client claude\|plain\|agy\|gemini] [--event E] [--name N] [--session S]` | hook module | Silent on every problem and always exits 0. Seat from the host-qualified seat, up to 8 ancestor pids, name from `--name` or `MAIRC_NAME`, session from `--session` or the environment. A terminal on stdin is not read. |
| `mairc daemon` | daemon module | Stops on SIGINT, and SIGTERM on unix. Prints a fatal error to stderr and exits 1. |
| `mairc stdio` | shim module | Starts the daemon if the token is missing and waits up to 3 s for the token file. On a spoke (`hub` set) it never starts a daemon. |

| `mairc config [get K \| set K V \| unset K]` | configuration module | Reload goes to `POST /v1/reload` with a 1 s limit. |
| `mairc install [--only cli,...] [--user\|--project] [--dry-run] [--yes] [--uninstall] [--print]` | installer, then a doctor check | May copy the binary to a stable path first. |
| `mairc status` | `GET /v1/status` | Prints `running %s, %d agents, %d sessions, up %s` or `not running` (exit 1). |
| `mairc tail [--since <duration>] [--room <#name>] [--screen]` | `GET /v1/tail` (with `room=` for `--room`); `--screen` also `GET /v1/status?who=1&room=` | Prints each room line as `15:04 bob: text` in local time, `15:04 owl@spoke1: text` for a line from another
machine than this one, `15:04 #team bob: text` for a room other than `#all` and the one tailed, until Ctrl+C (exit 0). A `--room` that is no room name prints the usage (exit 2). Ends with `hub only`, `mairc daemon unavailable` or `mairc daemon stopped` (exit 1). Each connection step has 5 s. `--screen` draws a full-screen view instead (below); stdout not a terminal is `not a terminal` (exit 2). |
| `mairc doctor [--only cli,...] [--live] [--yes] [--scope user\|project]` | installer status and doctor | `--live` asks before spending tokens. |
| `mairc token rotate [--now] \| add <machine> \| list \| revoke <machine>` | `config` token functions, then a reload | Implemented in `src/cli/token.rs`. |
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

`src/lib.rs` routes commands. `src/cli.rs` and its submodules implement configuration, token, status, release and tail operations. The hook, shim, daemon, installer, doctor and coordination modules provide the remaining entry points.[^main][^token][^notices]

The screen and human views live under `src/cli`. The shim launches a detached daemon when needed, with platform-specific process handling.[^screen][^human][^unix][^windows]

## Who calls it, what it calls

The executable's `main` invokes the application dispatcher. Commands delegate to the relevant modules and communicate with the daemon over HTTP when needed.[^main]

## Tests

Rust unit tests cover command parsing and platform helpers. Process tests exercise the executable and its daemon interactions.[^main-test][^windows-test]

[^main]: [src/lib.rs](../../../src/lib.rs)
[^token]: [src/cli/token.rs](../../../src/cli/token.rs)
[^unix]: [src/shim.rs](../../../src/shim.rs)
[^windows]: [src/shim.rs](../../../src/shim.rs)
[^main-test]: [src/cli.rs](../../../src/cli.rs)
[^windows-test]: [src/shim.rs](../../../src/shim.rs)
[^screen]: [src/cli/screen.rs](../../../src/cli/screen.rs)
[^human]: [src/cli/human.rs](../../../src/cli/human.rs)
[^notices]: [src/coord/cli.rs](../../../src/coord/cli.rs)
[^reviews]: [src/coord/cli.rs](../../../src/coord/cli.rs)
[^spoke-service]: [Enrolled machines](../../protocol.md)
[^conv]: [Managed conversations](../../conversations.md)
[^mail]: [Protected private mail](../../protected-mail.md)
[^dbenc]: [Database recovery](../../database-encryption.md)
