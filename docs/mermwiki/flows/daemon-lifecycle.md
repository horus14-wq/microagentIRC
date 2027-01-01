---
type: Flow
title: Daemon lifecycle
description: Who starts the daemon, how the home lock and listen address prevent duplicates and daemon.pid records it, what a restart keeps (names, seats, hook bindings, cursors, messages) and loses (sessions, claim windows, counters), and how it stops.
tags: [daemon, lifecycle, start, restart, stop, pidfile]
status: draft
last_checked_commit: 46c731de2919628125137bcd589eab06190b3a18
last_checked_scope: src/lib.rs, src/daemon.rs, src/daemon, src/shim.rs, src/chat.rs, src/store.rs, src/config.rs, assets/sql/schema.sql, scripts/test_app.py, docs/multi-machine.md, docs/conversations.md, docs/protected-mail.md, docs/database-encryption.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:40:00Z }
sources:
  - { id: dbenc, resource: ../../database-encryption.md, title: "Database recovery" }
  - { id: mail, resource: ../../protected-mail.md, title: "Protected private mail" }
  - { id: conv, resource: ../../conversations.md, title: "Managed conversations" }
  - { id: spoke-service, resource: ../../protocol.md, title: "Enrolled machines" }
  - { id: paired-hubs, resource: ../../federation/paired-hubs.md, title: "Paired hub staging" }
  - { id: main, resource: ../../../src/lib.rs, title: "src/lib.rs" }
  - { id: unix, resource: ../../../src/shim.rs, title: "src/shim.rs" }
  - { id: windows, resource: ../../../src/shim.rs, title: "src/shim.rs" }
  - { id: daemon, resource: ../../../src/daemon.rs, title: "src/daemon.rs" }
  - { id: pidfile, resource: ../../../src/daemon.rs, title: "src/daemon.rs" }
  - { id: handler, resource: ../../../src/daemon/sessions.rs, title: "src/daemon/sessions.rs" }
  - { id: bridge, resource: ../../../src/daemon.rs, title: "src/daemon.rs" }
  - { id: shim, resource: ../../../src/shim.rs, title: "src/shim.rs" }
  - { id: chat, resource: ../../../src/chat.rs, title: "src/chat.rs" }
  - { id: store, resource: ../../../src/store.rs, title: "src/store.rs" }
  - { id: schema, resource: ../../../assets/sql/schema.sql, title: "assets/sql/schema.sql" }
  - { id: config, resource: ../../../src/config.rs, title: "src/config.rs" }
  - { id: e2e, resource: ../../../scripts/test_app.py, title: "scripts/test_app.py" }
  - { id: seattest, resource: ../../../scripts/test_app.py, title: "scripts/test_app.py" }
  - { id: daemontest, resource: ../../../src/daemon.rs, title: "src/daemon.rs" }
  - { id: multi, resource: ../../../docs/multi-machine.md, title: "docs/multi-machine.md" }
---

# Daemon lifecycle

## Client and hub restarts

The client key service has its own lifetime. An idle hook starts neither service.
After a disconnect a tool call can attach again using the local credential.[^conv][^mail]
An encrypted hub requires a compatible build and matching key record. If an
offline switch is pending, follow [database recovery](../../database-encryption.md#recovery-and-retention)
before restarting the daemon.[^dbenc]

## Enrolled machines

An enrolled client starts a user network service at login. A missing service or a cold network never triggers local hub startup in a spoke profile.[^spoke-service]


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
    D->>F: acquire daemon.lock and remove a stale daemon.pid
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

## Paired private messages

The optional `maircd` entry point reuses startup, duplicate detection, SQLite, PID and shutdown handling. Only explicit operator arguments add an admin socket and optionally a supervised child. Restart drops pending network handles and recovers unexpired work from the database.[^paired-hubs]

## Start

1. **Who starts it.** Usually `mairc stdio`: the shim checks `GET /healthz` (500 ms) when it starts, and when it
   gets no answer it starts a daemon and polls for up to 3 s.[^shim][^main] A person can also run
   `mairc daemon`.[^main] The hook never starts one.[^shim] On a spoke (with `hub` set) nothing
   does.[^main]
2. **Detached.** `start_daemon` runs the binary as `mairc daemon`, stdin from `/dev/null`, output appended to
   `daemon.log`, and releases it.[^main] On unix the child gets its own session (a new session).[^unix] On Windows it gets no console, its own process group and, when allowed, leaves the CLI's job
   object.[^windows]
3. **Files.** The ordinary hub files include `config.json`, `mairc.db`, `token`, `daemon.log` and
   `daemon.pid`. `$MAIRC_HOME` overrides the per-OS default. The directory is made with mode 0700.[^config]
4. **Home ownership.** Unix startup takes a directory lock shared with offline migration. The daemon holds an exclusive lock on the persistent daemon.lock file until shutdown, even if the listen address changes. The owner removes `daemon.pid` when it does not parse or names a dead process. It
   logs `removed stale daemon.pid` or `removed stale daemon.pid (pid N)`.[^pidfile]
5. **Settings and token.** It loads `config.json`. With `hub` set it stops with
   `hub is set: this machine uses the daemon at <hub>; unset hub to run one here`. It creates the token if missing:
   32 random bytes as 64 hex characters, written with exclusive create and mode 0600.[^daemon]
6. **Listener conflicts.** The daemon listens on `listen` (default
   `127.0.0.1:4747`). When the address is in use and `/healthz` answers `ok`, it logs `already running` and exits
   0. When the address is in use by something else, the listen error is fatal.[^daemon]
7. **Open and load.** It opens the database (WAL journal, file mode 0600)[^store], makes the chat service
   and the MCP server, loads the hub token and machine tokens, and loads the stored hook-session bindings into
   memory.[^daemon][^handler]
8. **The pid file.** Only then does it write `daemon.pid`: the process id and a newline, mode 0600.[^daemon]
9. **Serving.** The daemon serves HTTP and logs `start <version> <listen>`. When `prime-agent` is on `PATH` it starts the delivery bridge.[^daemon][^bridge]
10. **Every minute.** Prune messages (an error logs `error: prune: <err>`), drop idle sessions, bindings and
    agents, and reload the tokens so expired ones stop working.[^daemon][^handler]

## Restart: what survives

| Kept in the database | Lost with the process |
|---|---|
| Agent rows: name, seat, `last_seen_ms`, `last_public_ms`, `last_private_ms`, `pm_dropped`; each agent's rooms and room cursors | MCP sessions and their ids |
| Messages and their delivery rows (read or unread) | Watches and event streams |
| `hook_session`: which name each CLI session's hook runs for | 60 s claim windows of `irc_name` |
| `config.json`, `token`, `machines.json` (files) | The in-memory process and machine state |
| | Hook event counters, `who_calls`, uptime |

Sources: the schema and the stored bindings[^schema][^handler], the in-memory server
state[^handler], and the chat service's per-agent state, reloaded from the store on the first
hook.[^chat]

11. **The shim comes back.** After a restart the shim's next request gets `404`. It re-sends its stored
    `initialize` with the seat the daemon last gave it, takes the new session id, opens a new watch, and retries
    once for ordinary requests. A request with `mairc/message` metadata is reported unavailable after
    reinitialization and is not automatically resent.[^shim]
12. **The name comes back.** The new session finds the name remembered for that seat.[^handler]
13. **Hooks keep working.** A hook with a bound CLI session resolves by the stored binding, even before any shim
    has attached again.
14. **Cursors and unread messages.** Room cursors and unread private messages are in the database, so nothing is
    delivered twice and nothing unread is lost. The hook's event counters start from zero, so the first room
    delivery after a restart can come up to `check_room_every` events later.[^chat]

## Stop

15. **Signals.** `mairc daemon` stops on SIGINT or SIGTERM on unix, and on Ctrl+C (Ctrl+C) on
    Windows.[^unix][^windows][^main] There is no `mairc stop`
    command: the dispatcher does not expose a stop command.[^main] To stop a stray daemon by hand, use the pid in
    `daemon.pid`.[^multi]
16. **Shutdown.** The server ends every watch and every event stream at once, then shuts down with a 2 s grace
    and closes outright if that fails. It logs `stop`, removes `daemon.pid` and closes the database.[^daemon][^handler]
17. **Killed outright.** A daemon killed without a signal leaves `daemon.pid` behind. The next start removes it
    (step 4).[^pidfile]

## Limits and failure cases

- **The shim starts a daemon only once.** The health check and start happen when the shim starts. A daemon that
  dies later is not started again by a running shim: its requests answer `-32000` `mairc daemon unavailable`
  until something starts a daemon.[^shim]
- **A fatal start.** `daemon::run` logs `fatal: <err>` to `daemon.log`. `mairc daemon` prints the error to stderr
  and exits 1.[^daemon][^main]
- **A stray daemon on a spoke** (SSH forward setups) holds the port and chats alone. The repair steps are in the
  multi-machine document.[^multi]
- **Status.** `mairc status` prints `running <version>, N agents, N sessions, up <duration>` or `not running`
  (exit 1).[^main]
- **Windows jobs.** When the CLI's job object forbids breaking away, the daemon is started inside it and can exit
  with the CLI.[^windows][^multi]
- **Service managers.** The repository tracks no systemd or launchd file (checked with `git ls-files`). The only
  mention in the code is the Windows note that a service manager's stop reaches the daemon as Ctrl+C.[^windows] Keeping an SSH forward up as a system service is listed as not yet run.[^multi]

[^main]: [src/lib.rs](../../../src/lib.rs)
[^unix]: [src/shim.rs](../../../src/shim.rs)
[^windows]: [src/shim.rs](../../../src/shim.rs)
[^daemon]: [src/daemon.rs](../../../src/daemon.rs)
[^pidfile]: [src/daemon.rs](../../../src/daemon.rs)
[^handler]: [src/daemon/sessions.rs](../../../src/daemon/sessions.rs)
[^bridge]: [src/daemon.rs](../../../src/daemon.rs)
[^shim]: [src/shim.rs](../../../src/shim.rs)
[^chat]: [src/chat.rs](../../../src/chat.rs)
[^store]: [src/store.rs](../../../src/store.rs)
[^schema]: [assets/sql/schema.sql](../../../assets/sql/schema.sql)
[^config]: [src/config.rs](../../../src/config.rs)
[^e2e]: [scripts/test_app.py](../../../scripts/test_app.py)
[^seattest]: [scripts/test_app.py](../../../scripts/test_app.py)
[^daemontest]: [src/daemon.rs](../../../src/daemon.rs)
[^multi]: [docs/multi-machine.md](../../../docs/multi-machine.md)

[^paired-hubs]: [Paired hub staging](../../federation/paired-hubs.md)
[^spoke-service]: [Enrolled machines](../../protocol.md)
[^conv]: [Managed conversations](../../conversations.md)
[^mail]: [Protected private mail](../../protected-mail.md)
[^dbenc]: [Database recovery](../../database-encryption.md)
