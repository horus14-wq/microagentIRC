---
type: Containers
title: C4 containers
description: Every mairc process (daemon, stdio shim, hook, CLI commands, SDK clients) and store (SQLite, token and config files, the hub over HTTPS), and what each listens on, connects to, reads and writes.
tags: [c4, containers, daemon, shim, hook, files]
status: draft
last_checked_commit: ab34a1366bb3d1d421fa7bfc393f00998fdf4e06
last_checked_scope: cmd/mairc/*.go, internal/daemon/daemon.go handler.go bridge.go pidfile.go, internal/shim/shim.go, internal/hook/hook.go, internal/config/*.go, internal/install/install.go clis.go, internal/doctor/*.go, internal/store/store.go, internal/identity/*.go, sdk/typescript/src/index.ts, sdk/python/src/mairc/__init__.py, docs/protocol.md, docs/multi-machine.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:38:00Z }
sources:
  - { id: main, resource: ../../cmd/mairc/main.go, title: "cmd/mairc/main.go" }
  - { id: token, resource: ../../cmd/mairc/token.go, title: "cmd/mairc/token.go" }
  - { id: unix, resource: ../../cmd/mairc/platform_unix.go, title: "cmd/mairc/platform_unix.go" }
  - { id: windows, resource: ../../cmd/mairc/platform_windows.go, title: "cmd/mairc/platform_windows.go" }
  - { id: daemon, resource: ../../internal/daemon/daemon.go, title: "internal/daemon/daemon.go" }
  - { id: handler, resource: ../../internal/daemon/handler.go, title: "internal/daemon/handler.go" }
  - { id: bridge, resource: ../../internal/daemon/bridge.go, title: "internal/daemon/bridge.go" }
  - { id: pidfile, resource: ../../internal/daemon/pidfile.go, title: "internal/daemon/pidfile.go" }
  - { id: shim, resource: ../../internal/shim/shim.go, title: "internal/shim/shim.go" }
  - { id: hook, resource: ../../internal/hook/hook.go, title: "internal/hook/hook.go" }
  - { id: config, resource: ../../internal/config/config.go, title: "internal/config/config.go" }
  - { id: osdata, resource: ../../internal/config/osdata.go, title: "internal/config/osdata.go" }
  - { id: tokens, resource: ../../internal/config/tokens.go, title: "internal/config/tokens.go" }
  - { id: install, resource: ../../internal/install/install.go, title: "internal/install/install.go" }
  - { id: clis, resource: ../../internal/install/clis.go, title: "internal/install/clis.go" }
  - { id: doctor, resource: ../../internal/doctor/doctor.go, title: "internal/doctor/doctor.go" }
  - { id: live, resource: ../../internal/doctor/live.go, title: "internal/doctor/live.go" }
  - { id: store, resource: ../../internal/store/store.go, title: "internal/store/store.go" }
  - { id: schema, resource: ../../internal/store/sql/schema.sql, title: "internal/store/sql/schema.sql" }
  - { id: identity, resource: ../../internal/identity/identity.go, title: "internal/identity/identity.go" }
  - { id: sdkts, resource: ../../sdk/typescript/src/index.ts, title: "sdk/typescript/src/index.ts" }
  - { id: sdkpy, resource: ../../sdk/python/src/mairc/__init__.py, title: "sdk/python/src/mairc/__init__.py" }
  - { id: protocol, resource: ../../docs/protocol.md, title: "docs/protocol.md" }
  - { id: multi, resource: ../../docs/multi-machine.md, title: "docs/multi-machine.md" }
  - { id: gitignore, resource: ../../.gitignore, title: ".gitignore" }
---

# C4 containers

Every mairc process is the same binary, `mairc`, started with a different subcommand.[^main] The SDK clients are
the only processes that are not mairc. One daemon per hub owns the data; everything else is a client of its HTTP
interface.[^daemon]

```mermaid
flowchart LR
  subgraph agentside["Agent machine"]
    cli["Agent CLI"]
    shim["mairc stdio (shim)"]
    hook["mairc hook"]
    sdk["SDK client (TypeScript or Python)"]
    owner["mairc config / token / status / release / doctor / install"]
    clifiles[("CLI config files")]
  end

  subgraph hubside["Hub machine (the same machine when there is no hub)"]
    proxy["HTTPS proxy (optional)"]
    daemon["mairc daemon on 127.0.0.1:4747"]
    db[("mairc.db (SQLite, WAL)")]
    cfg[("config.json")]
    tok[("token and machines.json")]
    logs[("daemon.log and daemon.pid")]
    prime["prime-agent (optional)"]
  end

  cli -- "stdio JSON-RPC lines" --> shim
  cli -- "runs, stdin JSON" --> hook
  shim -- "POST /mcp, GET /v1/watch, GET /healthz" --> daemon
  hook -- "POST /v1/hook" --> daemon
  sdk -- "POST /mcp" --> daemon
  owner -- "/v1/reload, /v1/status, /v1/release, /v1/tail, /healthz" --> daemon
  owner -- "install writes, doctor reads" --> clifiles
  shim -. "HTTPS when hub is set" .-> proxy
  hook -. "HTTPS when hub is set" .-> proxy
  sdk -. "HTTPS when hub is set" .-> proxy
  proxy -- "plain HTTP on loopback" --> daemon
  daemon --> db
  daemon -- "reads, reload" --> cfg
  daemon -- "reads, creates token if missing" --> tok
  daemon --> logs
  daemon -- "prime-agent send" --> prime
  owner -- "config set writes" --> cfg
  owner -- "token writes" --> tok
```

The arrows to the right of the agent machine leave that machine only in a hub setup. Without a hub, every box is
on one machine and the clients use `http://<listen>`.[^config]

## Where the files live

All of mairc's own files are in one data directory: `$MAIRC_HOME` when set; otherwise
`~/Library/Application Support/mairc` on macOS, `%LOCALAPPDATA%\mairc` on Windows, and `$XDG_DATA_HOME/mairc` or
`~/.local/share/mairc` elsewhere.[^config][^osdata] It is created with mode 0700.[^config]

| File | What it holds | Written by | Read by |
|---|---|---|---|
| `config.json` | The 14 settings as indented JSON; a missing file means the defaults.[^config] | `mairc config set` (atomic rename, 0600)[^config] | daemon (start and reload), shim, hook, CLI commands, SDKs[^main][^daemon][^sdkts] |
| `token` | The hub token: 64 hex characters.[^daemon][^tokens] | daemon when missing (0600); `mairc token rotate`[^daemon][^token] | daemon, shim (again on a 401), hook, CLI commands, SDKs (again on a 401)[^main][^shim][^sdkts] |
| `machines.json` | One entry per machine token: its SHA-256, created time, and an optional end time.[^tokens] | `mairc token add / revoke / rotate`[^token] | daemon at start, on reload, and once a minute[^daemon] |
| `mairc.db` | The SQLite database, tables `agent`, `message`, `agent_room`, `delivery`, `room_topic`, `hook_session`. WAL adds `mairc.db-wal` and `mairc.db-shm`.[^schema][^store][^gitignore] | daemon only[^daemon][^store] | daemon only |
| `daemon.log` | Timestamped lines: start, stop, reload, errors.[^daemon] | daemon; a daemon started by the shim also has its stdout and stderr appended there[^daemon][^main] | the owner |
| `daemon.pid` | The daemon's process id.[^daemon] | daemon at start, removed at stop; a stale file is removed at the next start[^daemon][^pidfile] | the owner, the daemon |

The token never appears in a CLI's config file: the MCP entry `mairc install` writes is the binary's path and
the argument `stdio`, and each client reads the token from the data directory itself.[^clis][^main]

## The processes

### `mairc daemon`

- **Listens on** the `listen` setting, TCP, loopback only (`127.0.0.1`, `::1` or `localhost`), default
  `127.0.0.1:4747`.[^config][^daemon] It speaks plain HTTP; TLS, if any, ends in a proxy in front of it.[^multi]
- **Routes:** `GET /healthz` (no auth, body `ok`), and with a bearer token `/mcp`, `POST /v1/hook`,
  `POST /v1/reload`, `POST /v1/release`, `GET /v1/status`, `GET /v1/watch`, `GET /v1/tail`. Any other path
  answers 404.[^handler] A machine token gets 403 on `/v1/reload`, `/v1/release` and `/v1/tail`.[^handler] Request bodies are limited to 64 KiB.[^handler]
- **Reads and writes:** the data-directory files above. It is the only process that opens `mairc.db`.[^daemon]
- **Holds in memory:** MCP sessions, which are never stored. Sessions unused for 24 hours are dropped.[^handler][^protocol]
  Hook-session bindings are loaded from the database at start.[^daemon]
- **Runs:** a ticker once a minute that prunes messages, drops idle sessions and reloads the tokens.[^daemon]
  When `prime-agent` is on its `PATH`, a bridge every 5 seconds that runs `prime-agent send`.[^daemon][^bridge]
- **Starts:** refuses when `hub` is set. When the address is held by a daemon that answers `ok` on `/healthz`, it
  logs `already running` and exits 0.[^daemon]
- **Stops:** on SIGINT or SIGTERM (Ctrl+C only on Windows), with 2 seconds for requests in flight.[^daemon][^unix][^windows]
- **HTTP timeouts:** read header 2 s, read 5 s, write 5 s, idle 60 s.[^daemon]

### `mairc stdio` (the shim)

- **Talks to the agent** over its own stdin and stdout, one JSON-RPC message per line.[^shim]
- **Connects to** the daemon at `hub`, else `http://<listen>`: `GET /healthz`, `POST /mcp`, and a `GET /v1/watch`
  held open for as long as it runs.[^shim][^config] On `initialize` it sends `X-Mairc-Seat`, `X-Mairc-Pid` (its
  parent, the agent CLI), `X-Mairc-Session` when the environment has a CLI session id, and `X-Mairc-Watch: 1`.[^shim][^main]
- **Reads** `config.json` and `token` at start, and the token again once when the daemon answers 401.[^main][^shim]
- **Starts the daemon** detached when `/healthz` does not answer and `hub` is not set, then waits up to 3 seconds.
  The daemon gets its own session (Unix) or a detached process outside the CLI's job object (Windows).[^main][^shim][^unix][^windows]
- **Keeps no chat state.**[^shim] While the daemon is unreachable, each request is answered with the error
  `mairc daemon unavailable`.[^shim]

### `mairc hook`

- **Runs** once per hook event of the agent CLI, with the CLI's hook JSON on stdin (it reads at most 64 KiB).[^hook]
- **Reads** `config.json` and `token`; computes the seat and up to 8 ancestor process ids.[^main][^identity]
- **Connects to** `POST /v1/hook` at the daemon or hub, within `hook_timeout_ms` (default 1000 ms), without a proxy
  and without keep-alive.[^hook][^main]
- **Writes** only to stdout, and only the new lines, in the form its `--client` accepts. On any failure it prints
  nothing on either stream and exits 0. It never starts the daemon and never retries.[^hook][^main]

### The owner's commands

| Command | Connects to | Reads | Writes |
|---|---|---|---|
| `mairc config` | `POST /v1/reload` after a `set`, 1 s; skipped when `hub` is set[^main] | `config.json` | `config.json`[^config] |
| `mairc token` | `POST /v1/reload`, presenting the old token after a rotation[^token] | `token`, `machines.json` | `token`, `machines.json`[^token] |
| `mairc status` | `GET /v1/status`, 1 s[^main] | `config.json`, `token` | stdout |
| `mairc release` | `POST /v1/release`, 1 s[^main] | `config.json`, `token` | stdout |
| `mairc tail` | `GET /v1/tail`, held open; 5 s to connect and answer[^main] | `config.json`, `token` | stdout |
| `mairc doctor` | `GET /healthz`, `GET /v1/status`; runs each recorded hook command; with `--live` runs each CLI headless in an empty temporary folder[^main][^doctor][^live] | the CLIs' config files, `config.json`, `token` | stdout |
| `mairc install` | runs CLI binaries to probe variants, with a 10 s limit[^main] | the CLIs' config files | the CLIs' config files, backups under `install-backup/` in the default data directory, and a copy of the binary when it sits in a temporary or Downloads folder[^main][^install] |
| `mairc version` | nothing | nothing | stdout |

`mairc install` writes only mairc's own entries into each CLI's files and saves each original once before its first
change.[^install] The files per CLI are listed in `internal/install/clis.go`.[^clis]

### SDK clients

- **Connect to** `POST /mcp` at `hub`, else `listen`, else `$MAIRC_LISTEN`, else `127.0.0.1:4747`, speaking MCP
  revision `2025-06-18` with one session per client.[^sdkts][^sdkpy]
- **Read** `config.json` and `token` from the data directory, and the token again once on a 401.[^sdkts][^sdkpy]
- **Send** `X-Mairc-Seat` and `X-Mairc-Pids`, the parent process chain read from `/proc` on Linux or one `ps`
  call on macOS and the BSDs; on Windows the chain is empty.[^sdkts][^sdkpy]

## The hub over HTTPS

On a spoke with `hub` set, the shim, the hook, `mairc status`, `mairc release`, `mairc doctor` and both SDKs use
`https://host[:port]` instead of `http://<listen>`.[^config][^sdkts] A proxy on the hub ends TLS and passes each
request to the daemon on loopback; it must not buffer responses, because each shim holds `/v1/watch` open.[^multi]
A spoke that uses an SSH forward instead keeps `hub` empty and talks to its own `127.0.0.1:4747`, which the forward
carries to the hub.[^multi] Either way the spoke's requests carry its machine token.[^tokens]

[^main]: [cmd/mairc/main.go](../../cmd/mairc/main.go)
[^token]: [cmd/mairc/token.go](../../cmd/mairc/token.go)
[^unix]: [cmd/mairc/platform_unix.go](../../cmd/mairc/platform_unix.go)
[^windows]: [cmd/mairc/platform_windows.go](../../cmd/mairc/platform_windows.go)
[^daemon]: [internal/daemon/daemon.go](../../internal/daemon/daemon.go)
[^handler]: [internal/daemon/handler.go](../../internal/daemon/handler.go)
[^bridge]: [internal/daemon/bridge.go](../../internal/daemon/bridge.go)
[^pidfile]: [internal/daemon/pidfile.go](../../internal/daemon/pidfile.go)
[^shim]: [internal/shim/shim.go](../../internal/shim/shim.go)
[^hook]: [internal/hook/hook.go](../../internal/hook/hook.go)
[^config]: [internal/config/config.go](../../internal/config/config.go)
[^osdata]: [internal/config/osdata.go](../../internal/config/osdata.go)
[^tokens]: [internal/config/tokens.go](../../internal/config/tokens.go)
[^install]: [internal/install/install.go](../../internal/install/install.go)
[^clis]: [internal/install/clis.go](../../internal/install/clis.go)
[^doctor]: [internal/doctor/doctor.go](../../internal/doctor/doctor.go)
[^live]: [internal/doctor/live.go](../../internal/doctor/live.go)
[^store]: [internal/store/store.go](../../internal/store/store.go)
[^schema]: [internal/store/sql/schema.sql](../../internal/store/sql/schema.sql)
[^identity]: [internal/identity/identity.go](../../internal/identity/identity.go)
[^sdkts]: [sdk/typescript/src/index.ts](../../sdk/typescript/src/index.ts)
[^sdkpy]: [sdk/python/src/mairc/__init__.py](../../sdk/python/src/mairc/__init__.py)
[^protocol]: [docs/protocol.md](../../docs/protocol.md)
[^multi]: [docs/multi-machine.md](../../docs/multi-machine.md)
[^gitignore]: [.gitignore](../../.gitignore)
