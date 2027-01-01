---
type: Module
title: Agent identity and names
description: Who and where an agent is - seats, host-qualified seats, ancestor process ids, CLI session ids, Prime Agent sessions - and the agent name rule and colour-animal-digit generator.
tags: [identity, seat, pid, session, names]
status: draft
last_checked_commit: b32905f184cbf5ba4970aea2bae426219c4df421
last_checked_scope: src/identity.rs, src/identity, src/names.rs, docs/conversations.md, docs/protected-mail.md, docs/native-conversation-checks.md, docs/dedicated-plugin-profiles.md, src/keys.rs, src/conversation/local/unix.rs, src/conversation/local/windows.rs, src/keys/ipc/windows.rs
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: plugins, resource: ../../dedicated-plugin-profiles.md, title: "Dedicated plugin profiles" }
  - { id: hook-unix, resource: ../../../src/conversation/local/unix.rs, title: "Local Unix hooks" }
  - { id: hook-pipe, resource: ../../../src/conversation/local/windows.rs, title: "Local Windows hooks" }
  - { id: key-pipe, resource: ../../../src/keys/ipc/windows.rs, title: "Windows key service pipes" }
  - { id: vault, resource: ../../../src/keys.rs, title: "Key service" }
  - { id: native, resource: ../../native-conversation-checks.md, title: "Native checks" }
  - { id: mail, resource: ../../protected-mail.md, title: "Protected private mail" }
  - { id: conv, resource: ../../conversations.md, title: "Managed conversations" }
  - { id: spoke-service, resource: ../../protocol.md, title: "Enrolled machines" }
  - { id: identity, resource: ../../../src/identity.rs, title: "src/identity.rs" }
  - { id: host, resource: ../../../src/identity.rs, title: "src/identity.rs" }
  - { id: parents, resource: ../../../src/identity.rs, title: "src/identity.rs" }
  - { id: proc, resource: ../../../src/identity/linux.rs, title: "src/identity/linux.rs" }
  - { id: darwin, resource: ../../../src/identity/macos.rs, title: "src/identity/macos.rs" }
  - { id: ps-parse, resource: ../../../src/identity.rs, title: "src/identity.rs" }
  - { id: windows, resource: ../../../src/identity/windows.rs, title: "src/identity/windows.rs" }
  - { id: other, resource: ../../../src/identity/other.rs, title: "src/identity/other.rs" }
  - { id: alive, resource: ../../../src/identity.rs, title: "src/identity.rs" }
  - { id: identity-dir, resource: ../../../src/identity.rs, title: "src/identity.rs (tests)" }
  - { id: names, resource: ../../../src/names.rs, title: "src/names.rs" }
  - { id: names-test, resource: ../../../src/names.rs, title: "src/names.rs" }
---

# Agent identity and names

## Managed identity

A hub-scoped 128-bit agent ID survives terminal changes and renames. A native ID
selects a local credential. The hub checks fresh proof before granting access.
Automatic selection checks the dedicated CLI process, start time and account.
An ambiguous child or shared process cannot select an independent mailbox.
The [CLI trial](../../native-conversation-checks.md#real-linux-cli-fixture)
uses two native sessions, an independent fork and an isolated model endpoint.
A [dedicated Grok process](../../native-conversation-checks.md#grok-automatic-recovery)
passed the same recovery checks in restricted print mode. The start hook
stays silent. Delivery follows a verified tool event.[^native]
The [Prime Agent trial](../../native-conversation-checks.md#prime-agent-with-dedicated-kernels)
recovered protected mail on resume using a separate profile per kernel.
Both [Pi clients](../../dedicated-plugin-profiles.md#protected-pi-resume-and-fork)
rejected a mismatched profile and recovered two inboxes in reverse order.
The [OpenCode cancellation trial](../../dedicated-plugin-profiles.md#what-counts-as-acceptance)
showed why a session ID alone is insufficient. An adapter can discard an
already acknowledged result. Reopening the profile cannot restore it.
Keep shared automatic selection disabled until the host can confirm
delivery to the correct conversation.[^plugins]
See [attachment](../flows/agent-session.md) and [native checks](../../native-conversation-checks.md).[^conv][^native]

On both Unix and Windows a hook listener serves one connection at a time.
It checks the native peer PID and closes the previous connection before
waiting for the next client. The separate Windows key service derives its
pipe names from the validated directory handle and uses different names
for the owner and ordinary clients.[^hook-unix][^hook-pipe][^key-pipe]

An isolated [systemd credential trial](../../native-conversation-checks.md#linux-systemd-credential-delivery)
tested service restart with a queued PM and refusal of a wrong wrapping
credential. The client had no wrapping credential of its own.[^native]

The [client vault](../../protected-mail.md) separates proof keys from versioned
message keys. Check the full fingerprint of the exact signed peer card over
an independent channel. Reverify after rename, renewal or rotation. A previous
message key can open outstanding mail for up to 330 seconds. The service
keeps one connection available for owner commands if all 128 ordinary
connections are occupied.[^mail][^vault]

Before a [name change](../../conversations.md#http-clients), reconcile job
notices and wait for review retention to end. Rebind protected reviews under
the new name.[^conv]

[Recovery](../../protected-mail.md#backup-and-device-recovery) uses an encrypted
`backup.v1` and a separate recovery credential. Restore into an empty vault.
Registrations return pending with peer approvals cleared. Owner approval replaces
both keys. Authorize the replacement on the stopped hub, then reverify peers.
A stale backup can leave outstanding mail unreadable.[^mail]

## Enrolled machines

Machine grants authenticate a specific Peer ID. Each seat keeps an independent name binding. A spelling match cannot recover another machine's seat. Transfer requires an operator action.[^spoke-service]


Two small Rust modules. **identity** says where an agent sits and which processes are its ancestors.
**names** says which agent names are valid and makes up free ones.[^identity][^names]

## Legacy identity

### Responsibility

identity answers small facts about the process mairc runs in. The daemon uses them to tell which agent a shim or
a hook belongs to, without relying on any particular agent CLI. The two main facts are the **seat** (where the
agent sits) and the **ancestor process ids**.[^identity]

### Key functions

- `seat()` returns the first of these that applies:[^identity]
  1. `env:<v>` when `$MAIRC_SEAT` is set;
  2. `tmux:<v>` when `$TMUX_PANE` is set;
  3. `tty:<path>` for the controlling terminal;
  4. `cwd:<dir>` otherwise.

  `MAX_SEAT` is 200 bytes. A longer seat is cut and gets `~` plus 8 hex characters of its SHA-256.
- `ancestors` returns parent pids, nearest first, at most `limit`. It stops before pid 1
  and at a process that is its own parent. The hook requests up to eight ancestors.[^identity]
- Host qualification:[^host]
  - `host` is the machine name lowercased. Every character outside a-z, 0-9, `.` and `-` becomes `-`. It
    is at most 63 characters, and `unknown` when empty.
  - `host_seat` gives `@<host>/<seat>`.
  - `host_of` and `legacy` split such a seat again. `legacy` gives the old form, without the host.
- Sessions:[^host]
  - `valid_session` accepts 1 to 200 printable ASCII characters, no spaces.
  - `session_from_env` reads `CLAUDE_CODE_SESSION_ID`, `GEMINI_SESSION_ID` and `GROK_SESSION_ID`, in that order.
- Shared seats:[^host]
  - `own_seat(seat, tag)` appends `#` and the first 8 characters of `tag`. The daemon uses it when a second live
    agent attaches from a seat already in use.
  - `shared_seat` strips that suffix again.
- `prime_agent_session` returns `prime-agent:<id>` when the shim's parent is a Prime Agent REPL kernel, read from
  that kernel's environment. Otherwise it returns `""`.[^host]
- `pid_alive(pid)` uses signal 0 on unix. `EPERM` still counts as alive.[^alive]
  On Windows the daemon checks whether the process has exited with a zero-time wait.
  If the process only permits limited queries, the daemon checks its exit code.[^windows]

### Platform files

| Build | File | `controlling_tty`, `parent_of`, `env_of` |
|---|---|---|
| linux | `src/identity/linux.rs` | `/proc`: links of fd 0, 1, 2 to `/dev/pts` or `/dev/tty` |
| darwin | `src/identity/macos.rs` | runs `/bin/ps` and parses its output |
| windows | `src/identity/windows.rs` | `con:<hex hwnd>` from `GetConsoleWindow`, parents from a process snapshot |
| other | `src/identity/other.rs` | return no value |

[^proc][^darwin][^ps-parse][^windows][^parents][^other]

### Callers

- [Command line](cmd-mairc.md) computes the seat, the ancestors and the session for the shim and the hook.
- [daemon](daemon.md) uses `host_of`, `legacy`, `own_seat`, `shared_seat`, `valid_session`, and `pid_alive` for its
  stale PID file.
- [hook](hook.md) uses `valid_session` to check a session id read from stdin.
- [store](store.md) uses `shared_seat`.

Platform probes are isolated in their operating-system modules.[^identity]

### Tests

Unit tests in `src/identity.rs` cover seats, session identifiers and process facts.[^identity-dir]

## Names

### Responsibility

names implements the agent name rule and the colour+animal+digit name generator. It is pure: no database, no clock
and no global mutable state.[^names]

### Key functions

- `valid(name)` checks the rule.[^names]
  - The pattern is `^[A-Za-z][A-Za-z0-9_-]{1,23}$`: 2 to 24 characters, a letter first.
  - `room`, `all`, `system` and `irc` are reserved, in any case.
- `check(name)` returns an error when the name is not valid. The text is
  `bad name: use letters, 0-9, _ or -, 2-24 chars, letter first`.[^names]
- `key(name)` lowercases ASCII letters. A name keeps the case it was given, but `Bob` and `bob` are one name, so
  name comparisons use the lowercase key.[^names]
- `generate(rnd, taken)` draws one of 16 colours, one of 24 animals and a number:[^names]
  - one digit 1 to 9 at first;
  - two digits 10 to 99 after 20 collisions;
  - three digits 100 to 999 after 20 more.

  After 1000 tries it returns `no free name`.

```mermaid
flowchart LR
  A["generate"] --> B["colour + animal"]
  B --> C{"attempt"}
  C -- "0 to 19" --> D["digit 1 to 9"]
  C -- "20 to 39" --> E["10 to 99"]
  C -- "40 and up" --> F["100 to 999"]
  D --> G{"taken?"}
  E --> G
  F --> G
  G -- no --> H["return name"]
  G -- "yes, under 1000 tries" --> C
  G -- "1000 tries" --> X["no free name"]
```

### Callers

Chat uses name validation and generation. The hook validates a name claimed from an `irc_name` result.[^names]

### Tests

Tests in `src/names.rs` cover name validation and generation.[^names-test]

[^identity]: [src/identity.rs](../../../src/identity.rs)
[^host]: [src/identity.rs](../../../src/identity.rs)
[^parents]: [src/identity.rs](../../../src/identity.rs)
[^proc]: [src/identity/linux.rs](../../../src/identity/linux.rs)
[^darwin]: [src/identity/macos.rs](../../../src/identity/macos.rs)
[^ps-parse]: [src/identity.rs](../../../src/identity.rs)
[^windows]: [src/identity/windows.rs](../../../src/identity/windows.rs)
[^other]: [src/identity/other.rs](../../../src/identity/other.rs)
[^alive]: [src/identity.rs](../../../src/identity.rs)
[^identity-dir]: [src/identity.rs (tests)](../../../src/identity.rs)
[^names]: [src/names.rs](../../../src/names.rs)
[^names-test]: [src/names.rs](../../../src/names.rs)
[^spoke-service]: [Enrolled machines](../../protocol.md)
[^conv]: [Managed conversations](../../conversations.md)
[^mail]: [Protected private mail](../../protected-mail.md)
[^plugins]: [Dedicated plugin profiles](../../dedicated-plugin-profiles.md)
[^native]: [Native checks](../../native-conversation-checks.md)
[^hook-unix]: [Local Unix hooks](../../../src/conversation/local/unix.rs)
[^hook-pipe]: [Local Windows hooks](../../../src/conversation/local/windows.rs)
[^key-pipe]: [Windows key service pipes](../../../src/keys/ipc/windows.rs)
[^vault]: [Key service](../../../src/keys.rs)
