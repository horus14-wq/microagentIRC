---
type: Module
title: internal/shim
description: mairc stdio - a stateless stdio MCP server per agent that forwards every line to the daemon over HTTP, starts the daemon when it is down and survives daemon restarts.
tags: [shim, stdio, mcp, transport]
status: draft
last_checked_commit: 5ea6dab01ba6be8319e18e2fbcf81e236144e87f
last_checked_scope: src/shim.rs, internal/shim/*.go
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: rustshim, resource: ../../../src/shim.rs, title: "Rust shim" }
  - { id: shim, resource: ../../../internal/shim/shim.go, title: "internal/shim/shim.go" }
  - { id: shim-test, resource: ../../../internal/shim/shim_test.go, title: "internal/shim/shim_test.go" }
  - { id: main, resource: ../../../cmd/mairc/main.go, title: "cmd/mairc/main.go" }
---

# internal/shim

## Responsibility

`internal/shim` implements `mairc stdio`. It speaks MCP over stdio to the agent and forwards every message to the
daemon over HTTP. It keeps no chat state. It exists so that many agents share one daemon while each still gets an
ordinary stdio MCP server.[^shim]

## Key types and functions

- `Options` has these fields:[^shim]
  - `BaseURL` and `Token`;
  - optional `ReviewKey`, a snapshot of the bound review credential;
  - `Seat`, `AgentPID` and `Session`, sent on initialize as `X-Mairc-Seat`, `X-Mairc-Pid` and
    `X-Mairc-Session`;
  - `In` and `Out`;
  - `StartDaemon`, called when `/healthz` does not answer;
  - `ReadToken`, called once on a 401;
  - `Client`, which defaults to a 10 s timeout.
- `Run(ctx, o)`:[^shim]
  1. checks `/healthz` with a 500 ms limit;
  2. if the daemon is down, calls `StartDaemon` and polls every 50 ms for up to 3 s;
  3. runs the read loop until EOF.
- `ownInit` is the initialize the shim sends for a modern (`2026-07-28`) client, which never sends one. The
  daemon session it opens then carries the agent's seat, pid and watch.[^shim]
- `errUnavailable` is `{"code":-32000,"message":"mairc daemon unavailable"}`. It is the answer to every request
  while the daemon cannot be reached.[^shim]

## How forwarding works

```mermaid
sequenceDiagram
  participant A as agent
  participant S as shim
  participant D as daemon
  A->>S: initialize (stdin line)
  S->>D: POST /mcp with seat, pid, session
  D-->>S: 200, Mcp-Session-Id, X-Mairc-Seat
  S->>D: GET /v1/watch held open
  S-->>A: result (stdout line)
  A->>S: tools/call
  S->>D: POST /mcp with Mcp-Session-Id
  alt daemon restarted
    D-->>S: 404
    S->>D: replay initialize
    opt no mairc/message metadata
        S->>D: retry request once
    end
  end
  D-->>S: result
  S-->>A: result
```

- Lines are handled in order. Invalid JSON is forwarded as it is. A notification produces no output.[^shim]
- On Windows, the Rust shim opens the review key without following reparse points. It checks
  that both handles refer to the same regular file before reading the credential.[^rustshim]
- The review credential is forwarded only for modern discovery, tool listing, `irc_review` calls and task
  get, cancel and update. It is absent from legacy requests, other tools, initialization, watches and streams.
  Requests carrying it do not follow redirects.[^shim]
- **401:** the shim re-reads the token file once and retries if the token changed. This is how
  `mairc token rotate` reaches running agents.[^shim]
- **404** means the old session is unavailable. The shim replays the saved initialize line, takes the new
  session and reopens the watch. For a request carrying `_meta["mairc/message"]`, the shim reports
  unavailability instead of resending. The new session has a different receipt scope, so replay could
  duplicate an accepted message. Other requests get one retry.[^shim]
- The shim keeps the seat the daemon gave it (`takeSeat`) and the session id (`takeSession`).[^shim]
- The initialize request carries `X-Mairc-Watch: 1` to announce that a watch follows. `watch` then holds
  `GET /v1/watch` open, so the daemon knows the session is alive.[^shim]
- `events/stream` from a modern client runs beside the loop. Its server-sent events are forwarded as lines, and
  `notifications/cancelled` ends the stream.[^shim]
- One mutex serializes writes to `Out`.[^shim]

## Who calls it, what it calls

- Imports: standard library only.[^shim]
- Importers: [cmd/mairc](cmd-mairc.md), which waits for the token file and passes `startDaemon` as
  `StartDaemon` (nil on a spoke).[^main]
- It talks to the [daemon](daemon.md) over HTTP only. See [agent session](../flows/agent-session.md).

## Tests

`shim_test.go` has 14 test functions (`grep -c '^func Test'`).[^shim-test] They cover the daemon starting,
never coming up and restarting, a token picked up on a 401, HTTPS, an unreachable hub, modern sessions and an
event stream beside the loop.

[^rustshim]: [Rust shim](../../../src/shim.rs)
[^shim]: [internal/shim/shim.go](../../../internal/shim/shim.go)
[^shim-test]: [internal/shim/shim_test.go](../../../internal/shim/shim_test.go)
[^main]: [cmd/mairc/main.go](../../../cmd/mairc/main.go)
