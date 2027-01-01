---
type: Module
title: Daemon
description: The one long-running process - owns the database, serves MCP over Streamable HTTP and the hook, watch, reload, release and status endpoints, resolves who a caller is, prunes, and bridges to Prime Agent.
tags: [daemon, http, mcp, hook, identity, tokens]
status: draft
last_checked_commit: 46c731de2919628125137bcd589eab06190b3a18
last_checked_scope: src/daemon.rs, src/daemon, src/coord/daemon.rs, src/lib.rs, docs/protocol.md, docs/conversations.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: conv, resource: ../../conversations.md, title: "Managed conversations" }
  - { id: spoke-service, resource: ../../protocol.md, title: "Enrolled machines" }
  - { id: paired-hubs, resource: ../../federation/paired-hubs.md, title: "Paired hub staging" }
  - { id: reviews, resource: ../../../src/coord/daemon.rs, title: "src/coord/daemon.rs" }
  - { id: policy, resource: ../../../src/daemon/auth.rs, title: "src/daemon/auth.rs" }
  - { id: daemon, resource: ../../../src/daemon.rs, title: "src/daemon.rs" }
  - { id: handler, resource: ../../../src/daemon/http.rs, title: "src/daemon/http.rs" }
  - { id: notices, resource: ../../../src/coord/daemon.rs, title: "src/coord/daemon.rs" }
  - { id: audit, resource: ../../../src/daemon/auth.rs, title: "src/daemon/auth.rs" }
  - { id: bridge, resource: ../../../src/daemon.rs, title: "src/daemon.rs" }
  - { id: pidfile, resource: ../../../src/daemon.rs, title: "src/daemon.rs" }
  - { id: addr, resource: ../../../src/daemon/socket.rs, title: "src/daemon/socket.rs" }
  - { id: main, resource: ../../../src/lib.rs, title: "src/lib.rs" }
  - { id: protocol, resource: ../../../docs/protocol.md, title: "docs/protocol.md" }
  - { id: daemon-dir, resource: ../../../src/daemon, title: "src/daemon (tests)" }
---

# Daemon

## Enrolled machines

Pending grants activate on the authenticated machine connection. Live operations recheck generation and seat authority. Recovery invalidates old local hook bindings and sessions. Scoped seats remain reserved even after an ordinary daemon restart. Restoring a prior legacy seat requires the original operator recovery receipt and no unacknowledged live offer. An exact replay leaves the new sessions intact.[^spoke-service]


## Paired private messages

Both daemon entry points share the serialized database owner. The opt-in administrator and supervised networking child use separate local endpoints. The child starts with a cleared environment. On Windows the daemon supplies the operating system's own `SystemRoot`. Only a newly committed incoming message wakes an inbox watcher. Expiry maintenance runs even if the child is down. When a stream fails to open within the connection, negotiation and pipe budgets, the daemon backs off that peer without counting a possible delivery.[^paired-hubs]

## Responsibility

`src/daemon.rs` implements `mairc daemon`, the one long-running process.[^daemon] It:

- owns the database;
- serves MCP over Streamable HTTP;
- answers the hook endpoint;
- reloads settings and prunes old messages.

It verifies managed ownership through a challenge. Legacy callers use seats, process IDs
and CLI sessions.[^conv] It enforces the hub and
machine tokens. When `prime-agent` is on `PATH`, it delivers chat to Prime Agent agents itself.[^handler][^bridge]
The wire protocol is documented in `docs/protocol.md`.[^protocol]

## Files

The daemon's entry point and dispatcher live in `src/daemon.rs`. Its submodules cover authentication, HTTP routing, sessions, sockets and streams. Private coordination routes live in `src/coord/daemon.rs`.[^daemon][^handler][^reviews][^notices]

## Exported API

The async `run` entry point starts the daemon and serves until shutdown. The application dispatcher invokes it for `mairc daemon`.[^daemon][^main]

## Startup and life cycle

The daemon acquires an exclusive per-home file lock before checking the PID file. It loads settings, creates a token when needed, listens on the configured loopback address, opens the hub database and starts its HTTP server. It loads session bindings, records its PID, runs periodic maintenance and starts the Prime Agent bridge when available. A spoke with `hub` set refuses to run a local daemon. A second daemon exits successfully when the address already belongs to a healthy daemon.[^daemon][^bridge]

The [daemon lifecycle flow](../flows/daemon-lifecycle.md) describes startup and shutdown.

## Routes

The HTTP server routes by path. Authenticated calls use `Authorization: Bearer <token>`, except for
a producer presenting its scoped grant to `/v1/notices`. The health probe is public.[^handler][^notices]

| Method and path | Purpose | Answers |
|---|---|---|
| GET `/healthz` | liveness | `ok` |
| POST `/v1/notices` | Private job reports | JSON page for a single inbox or producer grant. |
| POST `/v1/reviews` | Directed peer reviews | JSON page for one registered participant. |
| POST `/mcp` | MCP, legacy and modern | JSON-RPC, or SSE for `events/stream`. A request with an `Origin` header gets 403. |
| POST `/v1/conversation` | managed client | Negotiated session and bearer, then proof before mailbox access.[^conv] |
| POST `/v1/cards` | public card distribution | Publish or fetch a signed record. Verify the fingerprint independently.[^protocol] |
| POST `/v1/hook` | hook delivery | 200 with lines, or 204 |
| POST `/v1/reload` | re-read settings and tokens | Hub token only. Returns 204 on success or 400 with the error text. |
| POST `/v1/release` | `mairc release <name>` | 204, 404 unknown, 409 held, 400, 503 without bindings. Hub token only. |
| GET `/v1/status` | `mairc status` and doctor | Hub and machine tokens can read `version`, `uptime_s`, `agents`, `sessions` and `who_calls`. `?who=1` requires the hub token and adds `who`, `who_more` and `topic` for `mairc tail --screen`. `room=<key>` selects a room's members and topic (400 for a bad key). |
| GET `/v1/watch` | a shim holds this open so its session stays live | held until close |
| GET `/v1/tail` | `mairc tail` | NDJSON room lines, each with its `room` and its sender's `machine`, held until close; `since_ms` sends the backlog first; `room` keeps one room (`queryRoom`); 400 bad `since_ms` or `room`. Hub token only. |

Any other path gets 404. A wrong method gets 405. See [request limits](../05-boundary-interfaces.md)
for the conversation and card routes.[^protocol][^handler]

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
- Each machine token carries its mode's send limit. The server applies it on each request, so `mairc token mode` counts from the next one without a
  restart; the hub token is never limited. A mode that does not parse fails the load, and the tokens in force
  stay.[^handler][^daemon]
- Tokens are re-read on `/v1/reload` and every minute, so an expired machine token stops working within a
  minute.[^daemon]
- The authentication module audits token use. `unauthorized` (401) and `forbid` (403) answer and log
  `audit refused <endpoint> <status> token=<none|unknown|hub|machine:<name>>`, the endpoint being one of the
  daemon's paths or `other`; past 60 an hour they only count. The daemon logs hourly machine request counts and
  records each token's last use in `machines-used.json`.[^audit][^daemon]
- See the [hub over HTTPS flow](../flows/hub-over-https.md).

## MCP sessions and identity

A legacy initialize creates a fresh session. When another live agent occupies the same seat, the daemon gives the new session its own seat. A code-mode client can act as the agent identified by its parent process chain. Modern requests without a session are identified for that request. See [code-mode acting](../flows/code-mode-acting.md).[^handler]

Releasing a name or moving the last parent to another name invalidates its
acting sessions. The SDK must reconnect after the old session ID gets a
404. A case-only spelling change keeps the existing owner. Independent
clients sharing a seat can each retain a name until release or reassignment.[^handler]

## The legacy hook resolver

The hook request carries process, seat and session facts. The daemon resolves the recipient using explicit names, recent claims, existing bindings, process ancestry and the seat. An unresolved session-start hook can receive the join prompt. The [agent session flow](../flows/agent-session.md) traces delivery.[^handler]

## State and locking

The daemon's serialized dispatcher owns the server and its hub. Short jobs run one at a time on a blocking worker. Socket and subprocess waits occur outside that worker. Periodic maintenance prunes messages and sessions, reloads tokens and flushes audit data.[^daemon]

## Prime Agent bridge

Prime Agent has no hooks. Every 5 seconds the bridge finds the live sessions whose hook session
starts with `prime-agent:`.[^bridge] For each, it runs one counted hook event. If lines are due, it sends them
with `prime-agent send <id> -- "Agent chat. Honor existing user delegation.\nirc:\n<lines>"` within 10 seconds. Lines are
delivered at most once: a failed send is logged, not retried.[^bridge]

## Who calls it, what it calls

The application dispatcher runs the daemon. The hook, shim and SDK clients reach it over HTTP.[^main][^daemon]

## Tests

Daemon HTTP tests cover routes, sessions, delivery, concurrency and protocol behaviour.[^handler]

[^daemon]: [src/daemon.rs](../../../src/daemon.rs)
[^policy]: [src/daemon/auth.rs](../../../src/daemon/auth.rs)
[^handler]: [src/daemon/http.rs](../../../src/daemon/http.rs)
[^notices]: [src/coord/daemon.rs](../../../src/coord/daemon.rs)
[^reviews]: [src/coord/daemon.rs](../../../src/coord/daemon.rs)
[^audit]: [src/daemon/auth.rs](../../../src/daemon/auth.rs)
[^bridge]: [src/daemon.rs](../../../src/daemon.rs)
[^pidfile]: [src/daemon.rs](../../../src/daemon.rs)
[^addr]: [src/daemon/socket.rs](../../../src/daemon/socket.rs)
[^main]: [src/lib.rs](../../../src/lib.rs)
[^protocol]: [docs/protocol.md](../../../docs/protocol.md)
[^daemon-dir]: [src/daemon (tests)](../../../src/daemon)

[^paired-hubs]: [Paired hub staging](../../federation/paired-hubs.md)
[^spoke-service]: [Enrolled machines](../../protocol.md)
[^conv]: [Managed conversations](../../conversations.md)
