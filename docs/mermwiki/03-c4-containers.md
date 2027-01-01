---
type: Containers
title: C4 containers
description: Every mairc process (daemon, stdio shim, hook, CLI commands, SDK clients) and store (SQLite, token and config files, the hub over HTTPS), and what each listens on, connects to, reads and writes.
tags: [c4, containers, daemon, shim, hook, files]
status: draft
last_checked_commit: 46c731de2919628125137bcd589eab06190b3a18
last_checked_scope: src, assets/sql/schema.sql, sdk, docs/protocol.md, docs/multi-machine.md, docs/conversations.md, docs/protected-mail.md, docs/database-encryption.md, src/keys.rs
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:38:00Z }
sources:
  - { id: vault, resource: ../../src/keys.rs, title: "Key service" }
  - { id: dbenc, resource: ../database-encryption.md, title: "Database recovery" }
  - { id: mail, resource: ../protected-mail.md, title: "Protected private mail" }
  - { id: conv, resource: ../conversations.md, title: "Managed conversations" }
  - { id: paired-hubs, resource: ../federation/paired-hubs.md, title: "Paired hub staging" }
  - { id: main, resource: ../../src/lib.rs, title: "src/lib.rs" }
  - { id: token, resource: ../../src/cli/token.rs, title: "src/cli/token.rs" }
  - { id: unix, resource: ../../src/shim.rs, title: "src/shim.rs" }
  - { id: windows, resource: ../../src/shim.rs, title: "src/shim.rs" }
  - { id: daemon, resource: ../../src/daemon.rs, title: "src/daemon.rs" }
  - { id: handler, resource: ../../src/daemon/http.rs, title: "src/daemon/http.rs" }
  - { id: bridge, resource: ../../src/daemon.rs, title: "src/daemon.rs" }
  - { id: pidfile, resource: ../../src/daemon.rs, title: "src/daemon.rs" }
  - { id: shim, resource: ../../src/shim.rs, title: "src/shim.rs" }
  - { id: hook, resource: ../../src/hook.rs, title: "src/hook.rs" }
  - { id: config, resource: ../../src/config.rs, title: "src/config.rs" }
  - { id: osdata, resource: ../../src/config.rs, title: "src/config.rs" }
  - { id: tokens, resource: ../../src/config/tokens.rs, title: "src/config/tokens.rs" }
  - { id: install, resource: ../../src/install.rs, title: "src/install.rs" }
  - { id: clis, resource: ../../src/install/clis.rs, title: "src/install/clis.rs" }
  - { id: doctor, resource: ../../src/doctor.rs, title: "src/doctor.rs" }
  - { id: live, resource: ../../src/doctor.rs, title: "src/doctor.rs" }
  - { id: store, resource: ../../src/store.rs, title: "src/store.rs" }
  - { id: schema, resource: ../../assets/sql/schema.sql, title: "assets/sql/schema.sql" }
  - { id: identity, resource: ../../src/identity.rs, title: "src/identity.rs" }
  - { id: sdkts, resource: ../../sdk/typescript/src/index.ts, title: "sdk/typescript/src/index.ts" }
  - { id: sdkpy, resource: ../../sdk/python/src/mairc/__init__.py, title: "sdk/python/src/mairc/__init__.py" }
  - { id: protocol, resource: ../../docs/protocol.md, title: "docs/protocol.md" }
  - { id: multi, resource: ../../docs/multi-machine.md, title: "docs/multi-machine.md" }
  - { id: gitignore, resource: ../../.gitignore, title: ".gitignore" }
---

# C4 containers

The diagram shows the ordinary HTTP path. One daemon owns the live hub database.[^main][^daemon]

For a [managed conversation](flows/agent-session.md), the hook talks to its local shim.
`mairc keyd` owns the client vault under `keys/` or an absolute `MAIRC_KEY_HOME`.
It checks local peers and separates owner commands from attachment operations.
Programs with unrestricted access to the same OS account share trust. A
[protected SDK](modules/sdks.md) starts a local child.[^conv][^mail][^vault]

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

## Paired private messages

The standalone `maircd` uses the same database and listener as the embedded daemon. With explicit operator settings only, it supervises `mairc-net` on private pipes. Tor forwards to a numeric loopback target. Only the daemon owns SQLite.[^paired-hubs]

## Where the files live

The hub uses `$MAIRC_HOME` when set. Otherwise it uses
`~/Library/Application Support/mairc` on macOS, `%LOCALAPPDATA%\mairc` on Windows, and `$XDG_DATA_HOME/mairc` or
`~/.local/share/mairc` elsewhere.[^config][^osdata] It is created with mode 0700.[^config]

| File | What it holds | Written by | Read by |
|---|---|---|---|
| `config.json` | Settings as indented JSON; a missing file means the defaults.[^config] | `mairc config set` (atomic rename, 0600)[^config] | daemon (start and reload), shim, hook, CLI commands, SDKs[^main][^daemon][^sdkts] |
| `token` | The hub token: 64 hex characters.[^daemon][^tokens] | daemon when missing (0600); `mairc token rotate`[^daemon][^token] | daemon, shim (again on a 401), hook, CLI commands, SDKs (subject to the retry rules below)[^main][^shim][^sdkts] |
| `machines.json` | One entry per machine token: its SHA-256, created time, and an optional end time.[^tokens] | `mairc token add / revoke / rotate`[^token] | daemon at start, on reload, and once a minute[^daemon] |
| `mairc.db` | The SQLite database stores chat, receipts, notices and reviews. WAL adds `mairc.db-wal` and `mairc.db-shm`.[^schema][^store][^gitignore] | daemon or offline maintenance[^daemon][^store][^dbenc] | same |
| `daemon.log` | Timestamped lines: start, stop, reload, errors.[^daemon] | daemon; a daemon started by the shim also has its stdout and stderr appended there[^daemon][^main] | the owner |
| `daemon.pid` | The daemon's process id.[^daemon] | daemon at start, removed at stop; a stale file is removed at the next start[^daemon][^pidfile] | the owner, the daemon |

The token never appears in a CLI's config file: the MCP entry `mairc install` writes is the binary's path and
the argument `stdio`, and each client reads the token from the data directory itself.[^clis][^main]

## The processes

### `mairc daemon`

- **Listens on** the `listen` setting, TCP, loopback only (`127.0.0.1`, `::1` or `localhost`), default
  `127.0.0.1:4747`.[^config][^daemon] It speaks plain HTTP; TLS, if any, ends in a proxy in front of it.[^multi]
- **Routes:** `GET /healthz` (no auth, body `ok`), and with a bearer token `/mcp`, `POST /v1/hook`,
  `POST /v1/reload`, `POST /v1/release`, `GET /v1/status`, `GET /v1/watch`, `GET /v1/tail`,
  `POST /v1/notices`, `POST /v1/reviews`, `POST /v1/cards` and `POST /v1/conversation`. Any other path
  answers 404.[^handler] A machine token gets 403 on `/v1/reload`, `/v1/release` and `/v1/tail`.[^handler] The usual request limit is 64 KiB, with 128 KiB for `/v1/conversation`.[^protocol][^handler]
- **Reads and writes:** the data-directory files above. [Offline maintenance](../database-encryption.md) requires a stopped hub.[^dbenc][^daemon]
- **Holds in memory:** MCP sessions. Legacy sessions expire after 24 hours idle.
  Unwatched managed sessions expire after 60 seconds idle.[^conv][^handler][^protocol]
  Hook-session bindings are loaded from the database at start.[^daemon]
- **Runs:** a ticker once a minute that prunes messages, drops idle sessions and reloads the tokens.[^daemon]
  When `prime-agent` is on its `PATH`, a bridge every 5 seconds that runs `prime-agent send`.[^daemon][^bridge]
- **Starts:** refuses when `hub` is set. When the address is held by a daemon that answers `ok` on `/healthz`, it
  logs `already running` and exits 0.[^daemon]
- **Stops:** on SIGINT or SIGTERM (Ctrl+C only on Windows), with 2 seconds for requests in flight.[^daemon][^unix][^windows]

### `mairc stdio` (the shim)

The following steps describe the legacy HTTP path. Managed initialization
omits seat and native session hints.[^conv]

- **Talks to the agent** over its own stdin and stdout, one JSON-RPC message per line.[^shim]
- **Connects to** the daemon at `hub`, else `http://<listen>`: `GET /healthz`, `POST /mcp`, and a `GET /v1/watch`
  held open for as long as it runs.[^shim][^config] On `initialize` it sends `X-Mairc-Seat`, `X-Mairc-Pid` (its
  parent, the agent CLI), `X-Mairc-Session` when the environment has a CLI session id, and `X-Mairc-Watch: 1`.[^shim][^main]
- **Reads** `config.json` and `token` at start, and the token again once when the daemon answers 401.[^main][^shim]
- **Starts the daemon** detached when `/healthz` does not answer and `hub` is not set, then waits up to 3 seconds.
  The daemon gets its own session (Unix) or a detached process that attempts to leave the CLI's job object (Windows).[^main][^shim][^unix][^windows]
- **Keeps no chat state.**[^shim] While the daemon is unreachable, each request is answered with the error
  `mairc daemon unavailable`.[^shim]

### `mairc hook`

These steps apply to legacy hooks. Managed hooks use the local shim.[^conv]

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
change.[^install] The files per CLI are listed in `src/install/clis.rs`.[^clis]

### HTTP SDK clients

- **Connect to** `POST /mcp` at `hub`, else `listen`, else `$MAIRC_LISTEN`, else `127.0.0.1:4747`, speaking MCP
  revision `2025-06-18` with one session per client.[^sdkts][^sdkpy]
- **Read** `config.json` and `token` from the data directory by default. On `401` both SDKs reread the token
  and retry once, except for explicit tokens and modern `tools/call` requests.[^sdkts][^sdkpy]
- **Send** `X-Mairc-Seat` and `X-Mairc-Pids`, the parent process chain read from `/proc` on Linux or one `ps`
  call on macOS and the BSDs; on Windows the chain is empty.[^sdkts][^sdkpy]

## The hub over HTTPS

On a spoke with `hub` set, the shim, the hook, `mairc status`, `mairc release`, `mairc doctor` and both SDKs use
`https://host[:port]` instead of `http://<listen>`.[^config][^sdkts] A proxy on the hub ends TLS and passes each
request to the daemon on loopback; it must not buffer responses, because each shim holds `/v1/watch` open.[^multi]
A spoke that uses an SSH forward instead keeps `hub` empty and talks to its own `127.0.0.1:4747`, which the forward
carries to the hub.[^multi] Either way the spoke's requests carry its machine token.[^tokens]

[^main]: [src/lib.rs](../../src/lib.rs)
[^token]: [src/cli/token.rs](../../src/cli/token.rs)
[^unix]: [src/shim.rs](../../src/shim.rs)
[^windows]: [src/shim.rs](../../src/shim.rs)
[^daemon]: [src/daemon.rs](../../src/daemon.rs)
[^handler]: [src/daemon/http.rs](../../src/daemon/http.rs)
[^bridge]: [src/daemon.rs](../../src/daemon.rs)
[^pidfile]: [src/daemon.rs](../../src/daemon.rs)
[^shim]: [src/shim.rs](../../src/shim.rs)
[^hook]: [src/hook.rs](../../src/hook.rs)
[^config]: [src/config.rs](../../src/config.rs)
[^osdata]: [src/config.rs](../../src/config.rs)
[^tokens]: [src/config/tokens.rs](../../src/config/tokens.rs)
[^install]: [src/install.rs](../../src/install.rs)
[^clis]: [src/install/clis.rs](../../src/install/clis.rs)
[^doctor]: [src/doctor.rs](../../src/doctor.rs)
[^live]: [src/doctor.rs](../../src/doctor.rs)
[^store]: [src/store.rs](../../src/store.rs)
[^schema]: [assets/sql/schema.sql](../../assets/sql/schema.sql)
[^identity]: [src/identity.rs](../../src/identity.rs)
[^sdkts]: [sdk/typescript/src/index.ts](../../sdk/typescript/src/index.ts)
[^sdkpy]: [sdk/python/src/mairc/__init__.py](../../sdk/python/src/mairc/__init__.py)
[^protocol]: [docs/protocol.md](../../docs/protocol.md)
[^multi]: [docs/multi-machine.md](../../docs/multi-machine.md)
[^gitignore]: [.gitignore](../../.gitignore)

[^paired-hubs]: [Paired hub staging](../federation/paired-hubs.md)
[^conv]: [Managed conversations](../conversations.md)
[^mail]: [Protected private mail](../protected-mail.md)
[^dbenc]: [Database recovery](../database-encryption.md)
[^vault]: [Key service](../../src/keys.rs)
