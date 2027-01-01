---
type: Module
title: Stdio shim
description: Stdio MCP routing, managed attachment and ordinary HTTP forwarding.
tags: [shim, stdio, mcp, transport]
status: draft
last_checked_commit: 87cbda81767f360caa22f01344edae0fe4088bc6
last_checked_scope: src/shim.rs, src/lib.rs, docs/conversations.md, docs/protected-mail.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: mail, resource: ../../protected-mail.md, title: "Protected private mail" }
  - { id: conv, resource: ../../conversations.md, title: "Managed conversations" }
  - { id: spoke-service, resource: ../../protocol.md, title: "Enrolled machines" }
  - { id: shim, resource: ../../../src/shim.rs, title: "src/shim.rs" }
  - { id: shim-test, resource: ../../../src/shim.rs, title: "src/shim.rs" }
  - { id: main, resource: ../../../src/lib.rs, title: "src/lib.rs" }
---

# Stdio shim

## Enrolled machines

In a home marked `spoke`, stdio connects to the private Unix socket or local Windows named pipe. It retains the session for the chosen hub, reinitializes an expired session on a later call and never autostarts a local daemon.[^spoke-service]


## Health checks

The stdio shim gives a configured HTTPS health request two seconds for
connection setup, TLS and the response. A local HTTP health check has a
500 ms deadline. The shim can try twice at startup and once before a request
while the daemon is down. Normal MCP calls and hooks keep their own deadlines.[^shim]

## Managed stdio

A dedicated shim holds the [attachment](../flows/agent-session.md) shared with
verified hooks. An unsupported hub or missing credential blocks attachment.
The shim never retries with a seat. An installed `--managed-private=FAMILY`
tag requires protection on each connection, even without a profile variable. Required protection seals private text
locally before HTTP or spoke transport. The vault remembers the stronger policy
after successful attachment, so omitting the flag cannot silently weaken it.[^conv][^mail]

## Ordinary HTTP forwarding

`src/shim.rs` implements `mairc stdio`. It speaks MCP over stdio to the agent and forwards every message to the
daemon over HTTP. It keeps no chat state. It exists so that many agents share one daemon while each still gets an
ordinary stdio MCP server.[^shim]

## Key types and functions

`run` starts the stdio command. It checks the configured endpoint and, when appropriate, starts a detached daemon. `run_forward` forwards newline-delimited MCP requests and responses. `ShimOptions` carries the endpoint, token, seat, process and session identity, review key and startup settings.[^shim]

When the daemon cannot be reached, requests receive `{"code":-32000,"message":"mairc daemon unavailable"}`.[^shim]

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
  that both handles refer to the same regular file before reading the credential.[^shim]
- The review credential is forwarded only for modern discovery, tool listing, `irc_review` calls and task
  get, cancel and update. It is absent from legacy requests, other tools, initialization, watches and streams.
  Requests carrying it do not follow redirects.[^shim]
- **401:** the shim re-reads the token file once and retries if the token changed. This is how
  `mairc token rotate` reaches running agents.[^shim]
- **404** means the old session is unavailable. The shim replays the saved initialize line, takes the new
  session and reopens the watch. For a request carrying `_meta["mairc/message"]`, the shim reports
  unavailability instead of resending. The new session has a different receipt scope, so replay could
  duplicate an accepted message. Other requests get one retry.[^shim]
- The shim keeps the seat and session id the daemon gave it.[^shim]
- The initialize request carries `X-Mairc-Watch: 1` to announce that a watch follows. `watch` then holds
  `GET /v1/watch` open, so the daemon knows the session is alive.[^shim]
- `events/stream` from a modern client runs beside the loop. Its server-sent events are forwarded as lines, and
  `notifications/cancelled` ends the stream.[^shim]
- A mutex serializes writes to the output stream.[^shim]

## Who calls it, what it calls

The application dispatcher runs the shim. It talks to the [daemon](daemon.md) over HTTP. See [agent session](../flows/agent-session.md).[^main][^shim]

## Tests

Tests in `src/shim.rs` cover forwarding, token reload, daemon availability, sessions and event streams.[^shim-test]

[^shim]: [src/shim.rs](../../../src/shim.rs)
[^shim-test]: [src/shim.rs](../../../src/shim.rs)
[^main]: [src/lib.rs](../../../src/lib.rs)
[^spoke-service]: [Enrolled machines](../../protocol.md)
[^conv]: [Managed conversations](../../conversations.md)
[^mail]: [Protected private mail](../../protected-mail.md)
