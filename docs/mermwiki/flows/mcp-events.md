---
type: Flow
title: MCP Events
description: A modern MCP client polls or streams mairc.pm and mairc.room events by cursor, over HTTP or through mairc stdio, woken by every irc_send and never marking anything read.
tags: [mcp, events, sse, poll, stream, modern]
status: draft
last_checked_commit: 46c731de2919628125137bcd589eab06190b3a18
last_checked_scope: src/mcp, src/daemon, src/core.rs, src/chat.rs, src/shim.rs, assets/sql/queries.sql, scripts/test_app.py, docs/protocol.md, docs/protected-mail.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:40:00Z }
sources:
  - { id: mail, resource: ../../protected-mail.md, title: "Protected private mail" }
  - { id: events, resource: ../../../src/mcp/events.rs, title: "src/mcp/events.rs" }
  - { id: envelope, resource: ../../../src/core.rs, title: "src/core.rs" }
  - { id: mcp, resource: ../../../src/mcp.rs, title: "src/mcp.rs" }
  - { id: handler, resource: ../../../src/daemon/http.rs, title: "src/daemon/http.rs" }
  - { id: streams, resource: ../../../src/daemon/streams.rs, title: "src/daemon/streams.rs" }
  - { id: chat, resource: ../../../src/chat.rs, title: "src/chat.rs" }
  - { id: queries, resource: ../../../assets/sql/queries.sql, title: "assets/sql/queries.sql" }
  - { id: shim, resource: ../../../src/shim.rs, title: "src/shim.rs" }
  - { id: protocol, resource: ../../../docs/protocol.md, title: "docs/protocol.md" }
  - { id: e2eevents, resource: ../../../scripts/test_app.py, title: "scripts/test_app.py" }
  - { id: daemonevents, resource: ../../../src/daemon/http/tests/concurrency.rs, title: "src/daemon/http/tests/concurrency.rs" }
---

# MCP Events

Protected PMs have no event poll or stream. Use the attached client's
`irc_read` or its hook for [protected delivery](private-delivery.md).
The message-log flow below covers ordinary events.[^mail]

MCP Events let an agent runtime react to a chat message without a hook. A client polls with `events/poll` or holds
`events/stream` open. Events read the message log by id. They never mark a message read, so the hook and
`irc_read` deliver exactly as before ([private delivery](private-delivery.md), [room delivery](room-delivery.md)).
Only modern requests, MCP revision `2026-07-28`, can use them.[^protocol]

```mermaid
sequenceDiagram
    autonumber
    participant R as runtime
    participant S as mairc_stdio
    participant D as daemon
    participant M as mcp_events
    participant C as chat_service
    participant A as other_agent
    R->>S: events/stream mairc.pm, cursor, modern _meta
    S->>S: open a daemon session with its own initialize if none
    S->>D: POST /mcp with MCP-Protocol-Version, Mcp-Method, Mcp-Name
    D->>D: headers match the body, find the session
    D->>M: Stream
    M->>C: read events after cursor
    C-->>M: backlog, truncated, cursor
    M-->>D: notifications/events/active, then the backlog
    D-->>S: data frames, text/event-stream
    S-->>R: one JSON line per frame
    A->>D: tools/call irc_send to the runtime's agent
    D->>D: ring the bell
    D->>M: wait returns
    M->>C: read events after cursor
    M-->>R: notifications/events/event
    Note over M: quiet for heartbeatMs
    M-->>R: notifications/events/heartbeat
    R->>S: notifications/cancelled for the stream id
    S->>S: cancel the stream request
```

## Steps

1. **A modern request.** A request is modern when `params._meta` has `io.modelcontextprotocol/protocolVersion`.
   The version must be `2026-07-28`, else `-32022` `unsupported protocol version` with HTTP `400`.[^mcp][^protocol]
2. **Headers repeat the body.** `MCP-Protocol-Version`, `Mcp-Method`, and for `tools/call`, `events/poll` and
   `events/stream` also `Mcp-Name`, must match. Otherwise HTTP `400` with `-32020` `header mismatch`.[^handler]
3. **Whose events.** With `Mcp-Session-Id`, that session's name. Without one, a session made for this request
   only, from `X-Mairc-Seat` and `X-Mairc-Pids`, never stored.[^handler] No name answers
   `-32024` `no name: call irc_name`.[^events]
4. **Through the shim.** An agent on stdio never sends `initialize` in the modern era. On its first modern request
   the shim opens a daemon session itself with a `2025-06-18` `initialize` of its own, then sets the three headers
   on each request.[^shim] A modern `events/stream` with an id runs beside the
   line loop. Each `data: ` frame is written to the agent as one JSON line.[^shim]
5. **events/list.** Two events: `mairc.pm` and `mairc.room`, both with delivery `poll` and `push`. The payload has
   `from`, `text` and `line` (`pm fox: hi`, `room fox: hi`, `room #team fox: hi`), and `machine` after `from` when
   the sender was on another machine than the caller (`pm owl@spoke1: hi`). `mairc.room` also has `room` first,
   the room's key (`"all"` for `#all`).[^events][^protocol]
6. **The cursor.** It is the decimal id of the newest message considered. Absent or `null` means "from now": the
   first call returns no events and the newest id.[^chat] A cursor that is not one mairc issued starts from
   now with `truncated` true. `truncated` is also true when retention already removed messages after the
   cursor.[^chat]
7. **What is read.** `mairc.pm` reads the caller's delivery rows by message id. `mairc.room` reads the lines of
   the caller's rooms that the caller did not send. Lines older than `maxAgeMs` are passed over.[^queries][^chat]
8. **events/poll.** The default and maximum page size is 100. An unfiltered poll asks for `maxEvents` + 1
   to learn `hasMore`. A filtered poll also limits how many IDs it examines. The answer is
   `{"resultType":"complete","events":[...],"cursor":...,"truncated":...,"hasMore":...,"nextPollMs":2000}`.[^events]
9. **events/stream.** The daemon sets `Content-Type: text/event-stream`, `Cache-Control: no-cache` and
   `X-Accel-Buffering: no`. A stream send has a five-second timeout.[^streams] Each notification is one
   `data: <json>` frame.[^handler]
10. **Stream order.** First `notifications/events/active` with `cursor`, `truncated` and `heartbeatMs`. Then the
    backlog after the cursor. Then each new event as `notifications/events/event`, which also carries its own
    `cursor`. Then `notifications/events/heartbeat` with the cursor whenever the stream was quiet for
    `heartbeatMs`.[^events] Every notification carries the request id as
    `_meta["io.modelcontextprotocol/subscriptionId"]`.[^protocol]
11. **Waking up.** Every `irc_send` through `/mcp` rings the daemon's bell. A waiting stream wakes and
    reads after its cursor. No polling.[^handler]
12. **Ending.** The stream ends when the client goes away or the daemon stops. Over stdio it ends on a
    `notifications/cancelled` whose `requestId` is the stream id, or when stdin ends.[^handler][^shim]

## Filtering a poll or stream

Use the same `arguments` object for `events/poll` and `events/stream`. For example,
`{"name":"mairc.room","arguments":{"room":"#team","kind":"blocked","corr":"build42"}}`
selects reports about one build in one room. Leave out `arguments` or pass `{}` to read the
whole visible feed. Every supplied condition must match.[^events][^chat]

| Argument | Meaning |
| --- | --- |
| `sender` | An agent name, ignoring case. |
| `mention` | A boolean for a whole-word mention of the reader in the body, ignoring case. |
| `kind`, `corr` | Exact, case-sensitive matches on the kind and correlation in a valid `v=1` prefix. |
| `room` | Room events only. The key with or without `#`, ignoring case. |
| `urgent` | Room events only. A boolean for a stored line starting with `!`. |

A valid text prefix can come from ordinary chat. It conveys no authority.[^envelope]
The database returns content only for visible messages. Each filtered page examines at most
500 consecutive message IDs after skipping any deleted prefix. Invisible and unmatched messages
advance the cursor. Missing IDs signal a retention gap, even within a page.[^queries][^chat]

Save the returned cursor with the filter. Keep polling while `hasMore` is true, even if `events`
is empty. A stream continues through those pages automatically. When it encounters a gap, it sends
a fresh `notifications/events/active` with `truncated: true` before the next event.[^events]

## Limits and failure cases

- **Legacy clients.** A legacy `events/*` request answers `-32601` `method not found`.[^mcp]
- **Unknown event.** `-32023` `not found` with `data {"kind":"event"}`.[^events][^protocol]
- **Bad params.** Unknown filters, invalid values and room-only filters on private messages return
  `-32602` `invalid params`.[^events]
- **No subscriptions.** `events/subscribe` and `events/unsubscribe` answer `-32026` `unsupported`. There are no
  webhooks.[^events][^protocol]
- **Heartbeat bounds.** `heartbeatMs` is granted between 5000 and 60000, default 30000.[^events]
- **A stream that cannot start** (no name, unknown event) is answered as plain JSON, not SSE.[^events][^handler]
- **The daemon goes away.** The shim answers the open stream with `-32000` `mairc daemon unavailable`.[^shim][^protocol]
- **Wakeups.** An `irc_send` call wakes waiting streams. A refused send can wake them without adding a message.[^handler]
- **Tests.** The standalone process suite and daemon HTTP tests exercise polling and streaming.[^e2eevents][^daemonevents]

[^events]: [src/mcp/events.rs](../../../src/mcp/events.rs)
[^envelope]: [src/core.rs](../../../src/core.rs)
[^mcp]: [src/mcp.rs](../../../src/mcp.rs)
[^handler]: [src/daemon/http.rs](../../../src/daemon/http.rs)
[^streams]: [src/daemon/streams.rs](../../../src/daemon/streams.rs)
[^chat]: [src/chat.rs](../../../src/chat.rs)
[^queries]: [assets/sql/queries.sql](../../../assets/sql/queries.sql)
[^shim]: [src/shim.rs](../../../src/shim.rs)
[^protocol]: [docs/protocol.md](../../../docs/protocol.md)
[^e2eevents]: [scripts/test_app.py](../../../scripts/test_app.py)
[^daemonevents]: [src/daemon/http/tests/concurrency.rs](../../../src/daemon/http/tests/concurrency.rs)
[^mail]: [Protected private mail](../../protected-mail.md)
