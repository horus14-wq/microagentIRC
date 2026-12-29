---
type: Module
title: internal/identity and internal/names
description: Who and where an agent is - seats, host-qualified seats, ancestor process ids, CLI session ids, Prime Agent sessions - and the agent name rule and colour-animal-digit generator.
tags: [identity, seat, pid, session, names]
status: draft
last_checked_commit: fd1f5ba3e5b9eadf700752f0cfc41220030a5d51
last_checked_scope: internal/identity/*.go, internal/names/*.go, src/identity/windows.rs
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: identity, resource: ../../../internal/identity/identity.go, title: "internal/identity/identity.go" }
  - { id: host, resource: ../../../internal/identity/host.go, title: "internal/identity/host.go" }
  - { id: parents, resource: ../../../internal/identity/parents.go, title: "internal/identity/parents.go" }
  - { id: proc, resource: ../../../internal/identity/identity_proc.go, title: "internal/identity/identity_proc.go" }
  - { id: darwin, resource: ../../../internal/identity/identity_darwin.go, title: "internal/identity/identity_darwin.go" }
  - { id: ps-parse, resource: ../../../internal/identity/ps_parse.go, title: "internal/identity/ps_parse.go" }
  - { id: rustwin, resource: ../../../src/identity/windows.rs, title: "Windows process checks" }
  - { id: windows, resource: ../../../internal/identity/identity_windows.go, title: "internal/identity/identity_windows.go" }
  - { id: other, resource: ../../../internal/identity/identity_other.go, title: "internal/identity/identity_other.go" }
  - { id: alive, resource: ../../../internal/identity/identity_alive.go, title: "internal/identity/identity_alive.go" }
  - { id: identity-dir, resource: ../../../internal/identity, title: "internal/identity (tests)" }
  - { id: names, resource: ../../../internal/names/names.go, title: "internal/names/names.go" }
  - { id: names-test, resource: ../../../internal/names/names_test.go, title: "internal/names/names_test.go" }
---

# internal/identity and internal/names

Two small, stateless packages. **identity** says where an agent sits and which processes are its ancestors.
**names** says which agent names are valid and makes up free ones.[^identity][^names]

## internal/identity

### Responsibility

identity answers small facts about the process mairc runs in. The daemon uses them to tell which agent a shim or
a hook belongs to, without relying on any particular agent CLI. The two main facts are the **seat** (where the
agent sits) and the **ancestor process ids**.[^identity]

### Key functions

- `Seat(getenv, tty, cwd)` returns the first of these that applies:[^identity]
  1. `env:<v>` when `$MAIRC_SEAT` is set;
  2. `tmux:<v>` when `$TMUX_PANE` is set;
  3. `tty:<path>` for the controlling terminal;
  4. `cwd:<dir>` otherwise.

  `maxSeat` is 200 bytes. A longer seat is cut and gets `~` plus 8 hex characters of its SHA-256.
- `Ancestors(self, limit, parentOf)` returns parent pids, nearest first, at most `limit`. It stops before pid 1
  and at a process that is its own parent. `cmd/mairc` asks for 8.[^identity]
- Host qualification:[^host]
  - `HostName` is the machine name lowercased. Every character outside a-z, 0-9, `.` and `-` becomes `-`. It
    is at most 63 characters, and `unknown` when empty.
  - `HostSeat` gives `@<host>/<seat>`.
  - `HostOf` and `Legacy` split such a seat again. `Legacy` gives the old form, without the host.
- Sessions:[^host]
  - `ValidSession` accepts 1 to 200 printable ASCII characters, no spaces.
  - `SessionFromEnv` reads `CLAUDE_CODE_SESSION_ID`, `GEMINI_SESSION_ID` and `GROK_SESSION_ID`, in that order.
- Shared seats:[^host]
  - `OwnSeat(seat, tag)` appends `#` and the first 8 characters of `tag`. The daemon uses it when a second live
    agent attaches from a seat already in use.
  - `SharedSeat` strips that suffix again.
- `PrimeAgentSession` returns `prime-agent:<id>` when the shim's parent is a Prime Agent REPL kernel, read from
  that kernel's environment. Otherwise it returns `""`.[^host]
- `PIDAlive(pid)` uses signal 0 on unix. `EPERM` still counts as alive.[^alive]
  On Windows the Rust daemon checks whether the process has exited with a zero-time wait.
  If the process only permits limited queries, the daemon checks its exit code.[^rustwin]

### Platform files

| Build | File | `ControllingTTY`, `ParentOf`, `EnvOf` |
|---|---|---|
| linux | `identity_proc.go` | `/proc`: links of fd 0, 1, 2 to `/dev/pts` or `/dev/tty` |
| darwin | `identity_darwin.go` with `ps_parse.go` | runs `/bin/ps` and parses its output |
| windows | `identity_windows.go` with `parents.go` | `con:<hex hwnd>` from `GetConsoleWindow`, parents from a process snapshot |
| other | `identity_other.go` | report `ok=false` |

[^proc][^darwin][^ps-parse][^windows][^parents][^other]

### Callers

- [cmd/mairc](cmd-mairc.md) computes the seat, the ancestors and the session for the shim and the hook.
- [daemon](daemon.md) uses `HostOf`, `Legacy`, `OwnSeat`, `SharedSeat`, `ValidSession`, and `PIDAlive` for its
  stale PID file.
- [hook](hook.md) uses `ValidSession` to check a session id read from stdin.
- [store](store.md) uses `SharedSeat`.

identity imports only the standard library.[^identity]

### Tests

There are 19 test functions (`grep -c '^func Test'`):[^identity-dir]

| File | Tests |
|---|---|
| `host_test.go` | 5 |
| `identity_test.go` | 5 |
| `ps_parse_test.go` | 4 |
| `parents_test.go` | 2 |
| `identity_proc_test.go` | 2 |
| `identity_alive_test.go` | 1 |

## internal/names

### Responsibility

names implements the agent name rule and the colour+animal+digit name generator. It is pure: no database, no clock
and no global mutable state.[^names]

### Key functions

- `Valid(name)` checks the rule.[^names]
  - The pattern is `^[A-Za-z][A-Za-z0-9_-]{1,23}$`: 2 to 24 characters, a letter first.
  - `room`, `all`, `system` and `irc` are reserved, in any case.
- `Check(name)` returns `core.ErrNameInvalid` when the name is not valid. The text is
  `bad name: use letters, 0-9, _ or -, 2-24 chars, letter first`.[^names]
- `Key(name)` lowercases ASCII letters. A name keeps the case it was given, but `Bob` and `bob` are one name, so
  every map and comparison of names uses `Key`.[^names]
- `Generate(rnd, taken)` draws one of 16 colours, one of 24 animals and a number:[^names]
  - one digit 1 to 9 at first;
  - two digits 10 to 99 after 20 collisions;
  - three digits 100 to 999 after 20 more.

  After 1000 tries it returns `no free name`.

```mermaid
flowchart LR
  A["Generate"] --> B["colour + animal"]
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

- names imports [core](core.md).[^names]
- [chat](chat.md), [daemon](daemon.md) and [hook](hook.md) import it. The daemon uses `Key` and `Valid`. The
  hook uses `Valid` to accept a name claimed from an `irc_name` result.

### Tests

`names_test.go` has 6 test functions (`grep -c '^func Test'`).[^names-test]

[^identity]: [internal/identity/identity.go](../../../internal/identity/identity.go)
[^host]: [internal/identity/host.go](../../../internal/identity/host.go)
[^parents]: [internal/identity/parents.go](../../../internal/identity/parents.go)
[^proc]: [internal/identity/identity_proc.go](../../../internal/identity/identity_proc.go)
[^darwin]: [internal/identity/identity_darwin.go](../../../internal/identity/identity_darwin.go)
[^ps-parse]: [internal/identity/ps_parse.go](../../../internal/identity/ps_parse.go)
[^rustwin]: [Windows process checks](../../../src/identity/windows.rs)
[^windows]: [internal/identity/identity_windows.go](../../../internal/identity/identity_windows.go)
[^other]: [internal/identity/identity_other.go](../../../internal/identity/identity_other.go)
[^alive]: [internal/identity/identity_alive.go](../../../internal/identity/identity_alive.go)
[^identity-dir]: [internal/identity (tests)](../../../internal/identity)
[^names]: [internal/names/names.go](../../../internal/names/names.go)
[^names-test]: [internal/names/names_test.go](../../../internal/names/names_test.go)
