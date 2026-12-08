---
type: Flow
title: Daemon lifecycle
description: Who starts the daemon, how the listen address acts as its lock and daemon.pid records it, what a restart keeps (names, seats, hook bindings, cursors, messages) and loses (sessions, claim windows, counters), and how it stops.
tags: [daemon, lifecycle, start, restart, stop, pidfile]
status: draft
last_checked_commit: ab34a1366bb3d1d421fa7bfc393f00998fdf4e06
last_checked_scope: cmd/mairc/main.go (runDaemon, runStdio, startDaemon, runStatus), cmd/mairc/platform_unix.go, cmd/mairc/platform_windows.go, internal/daemon/daemon.go, internal/daemon/pidfile.go, internal/daemon/handler.go (useBindings, stop, serveWatch, stream, dropIdle, newSession, identify), internal/shim/shim.go (Run, forward), internal/chat/chat.go (load, HookEvent), internal/store/store.go, internal/store/sql/schema.sql, internal/config/config.go (Paths), e2e/e2e_test.go, e2e/seat_test.go, docs/multi-machine.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:40:00Z }
sources:
  - { id: main, resource: ../../../cmd/mairc/main.go, title: "cmd/mairc/main.go" }
  - { id: unix, resource: ../../../cmd/mairc/platform_unix.go, title: "cmd/mairc/platform_unix.go" }
  - { id: windows, resource: ../../../cmd/mairc/platform_windows.go, title: "cmd/mairc/platform_windows.go" }
  - { id: daemon, resource: ../../../internal/daemon/daemon.go, title: "internal/daemon/daemon.go" }
  - { id: pidfile, resource: ../../../internal/daemon/pidfile.go, title: "internal/daemon/pidfile.go" }
  - { id: handler, resource: ../../../internal/daemon/handler.go, title: "internal/daemon/handler.go" }
  - { id: bridge, resource: ../../../internal/daemon/bridge.go, title: "internal/daemon/bridge.go" }
  - { id: shim, resource: ../../../internal/shim/shim.go, title: "internal/shim/shim.go" }
  - { id: chat, resource: ../../../internal/chat/chat.go, title: "internal/chat/chat.go" }
  - { id: store, resource: ../../../internal/store/store.go, title: "internal/store/store.go" }
  - { id: schema, resource: ../../../internal/store/sql/schema.sql, title: "internal/store/sql/schema.sql" }
  - { id: config, resource: ../../../internal/config/config.go, title: "internal/config/config.go" }
  - { id: e2e, resource: ../../../e2e/e2e_test.go, title: "e2e/e2e_test.go" }
  - { id: seattest, resource: ../../../e2e/seat_test.go, title: "e2e/seat_test.go" }
  - { id: daemontest, resource: ../../../internal/daemon/daemon_test.go, title: "internal/daemon/daemon_test.go" }
  - { id: multi, resource: ../../../docs/multi-machine.md, title: "docs/multi-machine.md" }
---

# Daemon lifecycle

The daemon is one process per machine (per hub, with [several machines](hub-over-https.md)). It owns the SQLite
database and serves every agent. This page covers how it starts, what a restart keeps, and how it stops. The first
start after install is in [install and first run](install-and-first-run.md).

```mermaid
sequenceDiagram
    autonumber
    participant S as mairc_stdio
    participant D as daemon
    participant F as data_dir
    participant DB as sqlite
    participant O as os_signal
    S->>D: GET /healthz, no answer
    S->>D: start mairc daemon detached
    D->>F: remove a stale daemon.pid
    D->>F: load config.json, refuse when hub is set
    D->>F: create the token if missing
    D->>D: listen on 127.0.0.1:4747
    alt address in use and healthz says ok
        D->>D: log already running, exit 0
    else address free
        D->>DB: open, WAL
        D->>F: load tokens and machines.json
        D->>DB: load hook_session bindings
        D->>F: write daemon.pid
        D->>D: serve, start the bridge if prime-agent is on PATH
    end
    loop every minute
        D->>DB: prune messages, drop idle sessions, prune bindings and agents
        D->>F: reload tokens
    end
    O->>D: SIGINT or SIGTERM
    D->>D: close every watch and stream, shut down within 2 s
    D->>F: remove daemon.pid
    D->>DB: close
    Note over S,D: after a restart the shim gets 404 and initializes again with its seat
```

## Start

1. **Who starts it.** Usually `mairc stdio`: the shim checks `GET /healthz` (500 ms) when it starts, and when it
   gets no answer it starts a daemon and polls for up to 3 s.[^shim] (Run)[^main] (runStdio) A person can also run
   `mairc daemon`.[^main] (runDaemon) The hook never starts one; the end-to-end test
   `TestWithoutADaemonTheHookIsSilentAndFast` checks that.[^e2e] On a spoke (with `hub` set) nothing
   does.[^main] (runStdio)
2. **Detached.** `startDaemon` runs the binary as `mairc daemon`, stdin from `/dev/null`, output appended to
   `daemon.log`, and releases it.[^main] (startDaemon) On unix the child gets its own session (`Setsid`).[^unix]
   (detach) On Windows it gets no console, its own process group and, when allowed, leaves the CLI's job
   object.[^windows] (detach, startDetached)
3. **Files.** Everything lives in the data directory: `config.json`, `mairc.db`, `token`, `daemon.log` and
   `daemon.pid`. `$MAIRC_HOME` overrides the per-OS default. The directory is made with mode 0700.[^config]
   (ResolvePaths, EnsureHome)
4. **A stale pid file.** The daemon first removes `daemon.pid` when it does not parse or names a dead process. It
   logs `removed stale daemon.pid` or `removed stale daemon.pid (pid N)`.[^pidfile] (removeStalePIDFile) Test:
   `TestStalePIDFileIsRemovedOnStart`.[^daemontest]
5. **Settings and token.** It loads `config.json`. With `hub` set it stops with
   `hub is set: this machine uses the daemon at <hub>; unset hub to run one here`. It creates the token if missing:
   32 random bytes as 64 hex characters, written with exclusive create and mode 0600.[^daemon] (run, ensureToken)
6. **The lock is the address.** There is no lock file. The daemon listens on `listen` (default
   `127.0.0.1:4747`). When the address is in use and `/healthz` answers `ok`, it logs `already running` and exits
   0. When the address is in use by something else, the listen error is fatal.[^daemon] (run)
7. **Open and load.** It opens the database (WAL journal, file mode 0600)[^store] (Open), makes the chat service
   and the MCP server, loads the hub token and machine tokens, and loads the stored hook-session bindings into
   memory.[^daemon] (run)[^handler] (useBindings)
8. **The pid file.** Only then does it write `daemon.pid`: the process id and a newline, mode 0600.[^daemon] (run)
9. **Serving.** It serves HTTP with read-header 2 s, read 5 s, write 5 s and idle 60 s, and logs
   `start <version> <listen>`. When `prime-agent` is on `PATH` it starts the delivery bridge.[^daemon]
   (run)[^bridge] (runBridge)
10. **Every minute.** Prune messages (an error logs `error: prune: <err>`), drop idle sessions, bindings and
    agents, and reload the tokens so expired ones stop working.[^daemon] (run)[^handler] (dropIdle)

## Restart: what survives

| Kept in the database | Lost with the process |
|---|---|
| Agent rows: name, seat, `last_seen_ms`, `last_public_ms`, `last_private_ms`, `pm_dropped`; each agent's rooms and room cursors | MCP sessions and their ids |
| Messages and their delivery rows (read or unread) | Watches and event streams |
| `hook_session`: which name each CLI session's hook runs for | 60 s claim windows of `irc_name` |
| `config.json`, `token`, `machines.json` (files) | The pid index, the per-name machine cache and hook depths |
| | Hook event counters, `who_calls`, uptime |

Sources: the schema and the stored bindings[^schema][^handler] (useBindings), the in-memory server
state[^handler] (dropIdle, index), and the chat service's per-agent state, reloaded from the store on the first
hook.[^chat] (load, HookEvent)

11. **The shim comes back.** After a restart the shim's next request gets `404`. It re-sends its stored
    `initialize` with the seat the daemon last gave it, takes the new session id, opens a new watch, and retries
    once.[^shim] (forward, takeSession, watch)
12. **The name comes back.** The new session finds the name remembered for that seat.[^handler] (identify) Test:
    `TestADaemonRestartIsSurvived`.[^e2e]
13. **Hooks keep working.** A hook with a bound CLI session resolves by the stored binding, even before any shim
    has attached again. Test: `TestASessionSurvivesAMovedSeatAndADaemonRestart`.[^seattest]
14. **Cursors and unread messages.** Room cursors and unread private messages are in the database, so nothing is
    delivered twice and nothing unread is lost. The hook's event counters start from zero, so the first room
    delivery after a restart can come up to `check_room_every` events later.[^chat] (load, HookEvent)

## Stop

15. **Signals.** `mairc daemon` stops on SIGINT or SIGTERM on unix, and on Ctrl+C (`os.Interrupt`) on
    Windows.[^unix] (shutdownSignals)[^windows] (shutdownSignals)[^main] (runDaemon) There is no `mairc stop`
    command: the subcommands are `daemon`, `stdio`, `hook`, `config`, `install`, `status`, `doctor`, `token`,
    `release` and `version`.[^main] (run) To stop a stray daemon by hand, use the pid in
    `daemon.pid`.[^multi]
16. **Shutdown.** The server ends every watch and every event stream at once, then shuts down with a 2 s grace
    and closes outright if that fails. It logs `stop`, removes `daemon.pid` and closes the database.[^daemon]
    (run)[^handler] (stop, serveWatch, stream)
17. **Killed outright.** A daemon killed without a signal leaves `daemon.pid` behind. The next start removes it
    (step 4).[^pidfile]

## Limits and failure cases

- **The shim starts a daemon only once.** The health check and start happen when the shim starts. A daemon that
  dies later is not started again by a running shim: its requests answer `-32000` `mairc daemon unavailable`
  until something starts a daemon.[^shim] (Run, forward)
- **A fatal start.** `daemon.Run` logs `fatal: <err>` to `daemon.log`. `mairc daemon` prints the error to stderr
  and exits 1.[^daemon] (Run)[^main] (runDaemon)
- **A stray daemon on a spoke** (SSH forward setups) holds the port and chats alone. The repair steps are in the
  multi-machine document.[^multi]
- **Status.** `mairc status` prints `running <version>, N agents, N sessions, up <duration>` or `not running`
  (exit 1).[^main] (runStatus)
- **Windows jobs.** When the CLI's job object forbids breaking away, the daemon is started inside it and can exit
  with the CLI.[^windows] (startDetached)[^multi]
- **Service managers.** The repository tracks no systemd or launchd file (checked with `git ls-files`). The only
  mention in the code is the Windows note that a service manager's stop reaches the daemon as Ctrl+C.[^windows]
  (shutdownSignals) Keeping an SSH forward up as a system service is listed as not yet run.[^multi]

[^main]: [cmd/mairc/main.go](../../../cmd/mairc/main.go)
[^unix]: [cmd/mairc/platform_unix.go](../../../cmd/mairc/platform_unix.go)
[^windows]: [cmd/mairc/platform_windows.go](../../../cmd/mairc/platform_windows.go)
[^daemon]: [internal/daemon/daemon.go](../../../internal/daemon/daemon.go)
[^pidfile]: [internal/daemon/pidfile.go](../../../internal/daemon/pidfile.go)
[^handler]: [internal/daemon/handler.go](../../../internal/daemon/handler.go)
[^bridge]: [internal/daemon/bridge.go](../../../internal/daemon/bridge.go)
[^shim]: [internal/shim/shim.go](../../../internal/shim/shim.go)
[^chat]: [internal/chat/chat.go](../../../internal/chat/chat.go)
[^store]: [internal/store/store.go](../../../internal/store/store.go)
[^schema]: [internal/store/sql/schema.sql](../../../internal/store/sql/schema.sql)
[^config]: [internal/config/config.go](../../../internal/config/config.go)
[^e2e]: [e2e/e2e_test.go](../../../e2e/e2e_test.go)
[^seattest]: [e2e/seat_test.go](../../../e2e/seat_test.go)
[^daemontest]: [internal/daemon/daemon_test.go](../../../internal/daemon/daemon_test.go)
[^multi]: [docs/multi-machine.md](../../../docs/multi-machine.md)
