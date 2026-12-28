---
type: Module
title: internal/daemon
description: The one long-running process - owns the database, serves MCP over Streamable HTTP and the hook, watch, reload, release and status endpoints, resolves who a caller is, prunes, and bridges to Prime Agent.
tags: [daemon, http, mcp, hook, identity, tokens]
status: draft
last_checked_commit: 7267630de1cda770e42502180277824e87f007f8
last_checked_scope: internal/daemon/*.go
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: reviews, resource: ../../../internal/daemon/reviews.go, title: "internal/daemon/reviews.go" }
  - { id: policy, resource: ../../../internal/daemon/policy.go, title: "internal/daemon/policy.go" }
  - { id: daemon, resource: ../../../internal/daemon/daemon.go, title: "internal/daemon/daemon.go" }
  - { id: handler, resource: ../../../internal/daemon/handler.go, title: "internal/daemon/handler.go" }
  - { id: notices, resource: ../../../internal/daemon/notices.go, title: "internal/daemon/notices.go" }
  - { id: audit, resource: ../../../internal/daemon/audit.go, title: "internal/daemon/audit.go" }
  - { id: bridge, resource: ../../../internal/daemon/bridge.go, title: "internal/daemon/bridge.go" }
  - { id: pidfile, resource: ../../../internal/daemon/pidfile.go, title: "internal/daemon/pidfile.go" }
  - { id: addr, resource: ../../../internal/daemon/addr.go, title: "internal/daemon/addr.go" }
  - { id: main, resource: ../../../cmd/mairc/main.go, title: "cmd/mairc/main.go" }
  - { id: protocol, resource: ../../../docs/protocol.md, title: "docs/protocol.md" }
  - { id: daemon-dir, resource: ../../../internal/daemon, title: "internal/daemon (tests)" }
---

# internal/daemon

## Responsibility

`internal/daemon` is `mairc daemon`, the one long-running process.[^daemon] It:

- owns the database;
- serves MCP over Streamable HTTP;
- answers the hook endpoint;
- reloads settings and prunes old messages.

It also decides who each caller is, from the seat, process ids and agent CLI sessions. It enforces the hub and
machine tokens. When `prime-agent` is on `PATH`, it delivers chat to Prime Agent agents itself.[^handler][^bridge]
The wire protocol is documented in `docs/protocol.md`.[^protocol]

## Files

| File | Holds |
|---|---|
| `daemon.go` | `Options`, `Run`, the startup sequence, the prune ticker, `ensureToken`, `loadTokens`, the reloader |
| `handler.go` | the HTTP `server`, routing, auth, MCP sessions, the hook resolver, watches, release, status |
| `bridge.go` | the Prime Agent bridge |
| `pidfile.go` | `removeStalePIDFile` |
| `addr.go`, `addr_unix.go`, `addr_windows.go` | `isAddrInUse`, one per platform |

[^daemon][^handler][^bridge][^pidfile][^addr]

## Exported API

- `Options` has `Paths`, `Version`, `Clock` and `Logf`. Zero values mean production defaults.[^daemon]
- `Run(ctx, o)` starts the daemon and blocks until `ctx` is cancelled or a fatal error occurs. It returns `nil` on
  a clean stop. With no `Logf` it appends to `daemon.log`, and a fatal error is logged as `fatal: ...`.[^daemon]
- `Handler(chat, mcpServer, token, version, reload, ...)` builds the HTTP handler without a listener. Tests and
  e2e use it.[^handler]

## Startup and life cycle

```mermaid
flowchart TD
  A["removeStalePIDFile"] --> B["config.Load"]
  B --> C{"hub set?"}
  C -- yes --> X["error: hub is set"]
  C -- no --> D["ensureToken, mode 0600, O_EXCL"]
  D --> E["listen on settings.Listen"]
  E -- "address in use and /healthz says ok" --> Y["log already running, return nil"]
  E -- ok --> F["store.Open, chat.New"]
  F --> G["mcp.New with tools.All, WithEvents"]
  G --> H["loadTokens, useBindings"]
  H --> I["write daemon.pid"]
  I --> J["http.Server.Serve"]
  J --> K{"prime-agent on PATH?"}
  K -- yes --> L["go runBridge"]
  K -- no --> M
  L --> M["every minute: Prune, dropIdle, reload tokens"]
  M -- "ctx done" --> N["Shutdown with 2 s grace, log stop"]
```

- A spoke never runs its own daemon. With `hub` set, `Run` fails with
  `hub is set: this machine uses the daemon at %s; unset hub to run one here`.[^daemon]
- A second daemon finds the address held by a healthy one, logs `already running` and exits 0.[^daemon]
- Log lines include `start %s %s` (version and listen address), `stop`, `reload` and `reload failed: %v`.[^daemon]
- HTTP timeouts are: read header 2 s, read 5 s, write 5 s, idle 60 s. `pruneEvery` is 1 minute and
  `shutdownGrace` is 2 s.[^daemon]
- `RegisterOnShutdown(srv.stop)` closes `stopping`, which ends the open watches and event streams.[^daemon]

The whole life cycle is in the [daemon lifecycle flow](../flows/daemon-lifecycle.md).

## Routes

`ServeHTTP` routes by path. Authenticated calls use `Authorization: Bearer <token>`, except for
a producer presenting its scoped grant to `/v1/notices`. The health probe is public.[^handler][^notices]

| Method and path | Purpose | Answers |
|---|---|---|
| GET `/healthz` | liveness | `ok` |
| POST `/v1/notices` | Private job reports | JSON page for a single inbox or producer grant. |
| POST `/v1/reviews` | Directed peer reviews | JSON page for one registered participant. |
| POST `/mcp` | MCP, legacy and modern | JSON-RPC, or SSE for `events/stream`. A request with an `Origin` header gets 403. |
| POST `/v1/hook` | hook delivery | 200 with lines, or 204 |
| POST `/v1/reload` | re-read settings and tokens | 204, or 400 with the error text. Hub token only, else 403. |
| POST `/v1/release` | `mairc release <name>` | 204, 404 unknown, 409 held, 400, 503 without bindings. Hub token only. |
| GET `/v1/status` | `mairc status` and doctor | JSON with `version`, `uptime_s`, `agents`, `sessions`, `who_calls`; with `?who=1` also `who`, `who_more` and `topic`, for `mairc tail --screen`; `room=<key>` gives that room's members and topic (400 for a bad key). Hub token only, else 403. |
| GET `/v1/watch` | a shim holds this open so its session stays live | held until close |
| GET `/v1/tail` | `mairc tail` | NDJSON room lines, each with its `room` and its sender's `machine`, held until close; `since_ms` sends the backlog first; `room` keeps one room (`queryRoom`); 400 bad `since_ms` or `room`. Hub token only. |

Any other path gets 404. A wrong method gets 405. A body over `maxBody` (64 KiB) gets 413.[^handler]

Headers the daemon reads: `Mcp-Session-Id`, `X-Mairc-Seat`, `X-Mairc-Pid`, `X-Mairc-Session`,
`X-Mairc-Watch`, `X-Mairc-Pids`, `MCP-Protocol-Version`, `Mcp-Method` and `Mcp-Name`.[^handler]

### Private peer reviews

The daemon validates a named, non-acting session when binding a key to a review participant.
Each operation requires that key and the same bearer. New invitations and responses spend
the machine send budget once after retry lookup. The daemon checks private messaging and
both participants' permissions. Reading the inbox has no effect on chat.[^reviews]

On modern MCP requests, a valid review header gives the adapter a callback scoped to that
request. The handler supplies the owner digest, current bearer verifier, clock and policy
checks. No credential is carried forward in the chat session. Responses to those calls use
`Cache-Control: no-store`.[^handler][^reviews]

### Private notices

The dry run from `mairc doctor --notices` checks the token mode and machine role without registering
a job. It returns 403 if this bearer cannot issue grants. Registration
requires a live named session on the issuing connection, an inbox secret in `X-Mairc-Inbox` and a
separate producer grant. A route lasts 1 to 86,400 seconds. The producer uses `Authorization: Notice <grant>`
for `report` and `status`. The daemon rechecks the issuing token and its permissions.[^notices]
When a named session renames itself, the daemon moves only routes registered to its session digest.
Reconnecting from a previously occupied seat cannot claim those routes.[^handler]

The inbox owner can poll with a cursor and optional `wait_ms` from 0 through 3000, request hook delivery,
acknowledge an update or revoke a job. A report wakes waiting readers. Their next query still selects
only their own updates. Private reports never enter the room tail or MCP Events.[^notices][^handler]

## Tokens

With `policy.json`, only assigned machines authenticate. Each request gets the role and token
mode together. On reload a bad policy keeps the last valid roles while token revocations still
take effect. Role changes wake streams to recheck access. The daemon shares a fixed UTC minute
send budget across sessions of one machine. The current hub token stays unrestricted.[^policy][^handler]

- The hub token may do everything.[^handler]
- A machine token is stored only as its SHA-256. It may act only for seats on its own machine: a hook that names
  a name, or asks for a seat on another machine, gets 403.[^handler]
- With no hub token, every protected request is refused.[^handler]
- Each machine token carries its mode's `core.SendLimit` (`tokens.limits`, by machine name). `serveMCP` puts the
  limit in force on the session at every request, so `mairc token mode` counts from the next one without a
  restart; the hub token is never limited. A mode that does not parse fails the load, and the tokens in force
  stay.[^handler][^daemon]
- Tokens are re-read on `/v1/reload` and every minute, so an expired machine token stops working within a
  minute.[^daemon]
- `audit.go` audits the tokens. `unauthorized` (401) and `forbid` (403) answer and log
  `audit refused <endpoint> <status> token=<none|unknown|hub|machine:<name>>`, the endpoint being one of the
  daemon's paths or `other`; past 60 an hour they only count. `noteUse` counts each machine token's requests,
  and `flushAudit`, on the minute ticker once the hour is up and when the daemon stops, logs
  `audit used machine:<name> <n> requests` per machine and the refusals not logged one by one. `noteUse` also
  records the token's last use in `machines-used.json` at most once an hour (`recordUse` loads it at
  start).[^audit][^daemon]
- See the [hub over HTTPS flow](../flows/hub-over-https.md).

## MCP sessions and identity

- **Legacy initialize** (`2025-06-18`): `newSession` and `identify` create a session with a fresh
  `Mcp-Session-Id`.[^handler]
  - If a second live agent asks from the same seat, it gets its own seat (`identity.OwnSeat`) and no name.
  - A code-mode client is detected as **acting** through `X-Mairc-Pids`, the parent process chain, at most
    16 pids. It gets the name of the agent whose process started it. See [code-mode acting](../flows/code-mode-acting.md).
- **Known session id:** it must belong to the same machine as the token. Otherwise the answer is 404, and the
  shim re-initializes.[^handler]
- **Modern request** (`2026-07-28`) without a session: `requestSession` builds one for the request and does not
  store it. If the `Mcp-Method` or `Mcp-Name` header does not match the body, the answer is 400 with JSON-RPC
  error `-32020`.[^handler]
- **After a tool call:**[^handler]
  - `irc_name` runs `noteNamed`, which opens the claim window;
  - `irc_who` increments `whoCalls`;
  - `irc_send` rings the `bell`, which wakes the event streams.

## The hook resolver

`serveHook` reads `{pids, seat, name, event, session, claimed}`. Every error is answered with 204, so the hook
stays silent.[^handler] `resolve` picks the name in this order:

1. an explicit `name` (`--name` or `MAIRC_NAME`);
2. a fresh `irc_name` result (`claimed`) inside the 60 s claim window;
3. the agent CLI session already bound to a name;
4. the process chain (`nameForPids`). A child process whose chain reaches the agent's process from deeper than the
   agent's own hooks do is not given the name (`inferable`);
5. the live sessions attached from the seat. If they hold different names, the seat is ambiguous and skipped;
6. the name stored for the seat.

A name learned with a session id is bound to that session, so the next hook resolves by session id.[^handler] An
unnamed agent on `SessionStart` gets the line `irc: call irc_name to join`, after the room's topic line when there
is one. Otherwise `chat.HookEvent` runs, told whether the event is `SessionStart`, and the
lines are joined with a newline.[^handler] The end-to-end path is in [agent session](../flows/agent-session.md).

## State and locking

The `server` struct's comments state its locking rules:[^handler]

- `authMu` (RWMutex) guards the hub token and the machine map. `setTokens` replaces them as a whole.
- `mu` guards `sessions`, `pids`, `whoCalls`, `bound`, `named`, `nameHost` and `reach`. These are keyed by
  `names.Key`, so case does not matter.
- `attach` serializes `newSession`. It is taken before `mu`, never while holding it.
- `bindings` (`core.Bindings`, the store) makes session-to-name bindings survive a restart. When it is `nil`,
  bindings live in memory only.

| Constant | Value |
|---|---|
| `maxBody` | 64 KiB |
| `sessionIdle` | 24 h |
| `watchGrace` | 10 s |
| `claimWindow` | 60 s |
| `bindingIdle` | 7 days |
| `agentKeep` | 30 days |
| `bindingSave` | 1 h |
| `maxPids` | 16 |

[^handler]

`dropIdle` runs every minute.[^handler] It:

- drops idle sessions, bindings and claim windows;
- calls `PruneHookSessions`;
- calls `PruneAgents` for agents unseen for 30 days, keeping live names.

## Prime Agent bridge

Prime Agent has no hooks. Every `bridgeEvery` (5 s), `bridgeOnce` finds the live sessions whose hook session
starts with `prime-agent:`.[^bridge] For each, it runs one counted `HookEvent`. If lines are due, it sends them
with `prime-agent send <id> -- "irc:\n<lines>"` (`primeAgentArgs`), within `bridgeSendLimit` (10 s). Lines are
delivered at most once: a failed send is logged, not retried.[^bridge]

## Who calls it, what it calls

- Imports: [chat](chat.md), [config](config.md), [core](core.md), [identity and names](identity-and-names.md),
  [mcp](mcp.md), [store](store.md) and [tools](tools.md).[^daemon]
- Importers: [cmd/mairc](cmd-mairc.md) (`mairc daemon`), which runs it with signal handling.[^main]
- The hook binary, the shim and the SDKs reach it only over HTTP. See [hook](hook.md), [shim](shim.md) and
  [sdks](sdks.md).

## Tests

There are 49 test functions and 1 benchmark, counted with `grep -cE '^func (Test|Benchmark)'` per file:[^daemon-dir]

| File | Tests |
|---|---|
| `seat_test.go` | 22 |
| `handler_test.go` | 16, plus `BenchmarkHookEmpty` |
| `tokens_test.go` | 4 |
| `daemon_test.go` | 3 |
| `events_test.go` | 3 |
| `bridge_test.go` | 1 |

[^daemon]: [internal/daemon/daemon.go](../../../internal/daemon/daemon.go)
[^policy]: [internal/daemon/policy.go](../../../internal/daemon/policy.go)
[^handler]: [internal/daemon/handler.go](../../../internal/daemon/handler.go)
[^notices]: [internal/daemon/notices.go](../../../internal/daemon/notices.go)
[^reviews]: [internal/daemon/reviews.go](../../../internal/daemon/reviews.go)
[^audit]: [internal/daemon/audit.go](../../../internal/daemon/audit.go)
[^bridge]: [internal/daemon/bridge.go](../../../internal/daemon/bridge.go)
[^pidfile]: [internal/daemon/pidfile.go](../../../internal/daemon/pidfile.go)
[^addr]: [internal/daemon/addr.go](../../../internal/daemon/addr.go)
[^main]: [cmd/mairc/main.go](../../../cmd/mairc/main.go)
[^protocol]: [docs/protocol.md](../../../docs/protocol.md)
[^daemon-dir]: [internal/daemon (tests)](../../../internal/daemon)
