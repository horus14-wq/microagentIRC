---
type: Flow
title: MCP Events
description: A modern MCP client polls or streams mairc.pm and mairc.room events by cursor, over HTTP or through mairc stdio, woken by every irc_send and never marking anything read.
tags: [mcp, events, sse, poll, stream, modern]
status: draft
last_checked_commit: 98530da4dcd9023e3f00ab536d7659c5184c5861
last_checked_scope: internal/mcp/events.go, internal/mcp/mcp.go (Inspect, Handle, checkModern), internal/daemon/handler.go (serveMCP, stream, headersMatch, requestSession), internal/core/envelope.go (ParseEnvelope), internal/chat/chat.go (After, FilteredAfter, parseCursor), internal/store/sql/queries.sql (PMsAfter, RoomAfter, EventWindow, MessageIDs), internal/shim/shim.go (forward, stream, cancelStream, initialize), docs/protocol.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:40:00Z }
sources:
  - { id: events, resource: ../../../internal/mcp/events.go, title: "internal/mcp/events.go" }
  - { id: envelope, resource: ../../../internal/core/envelope.go, title: "internal/core/envelope.go" }
  - { id: mcp, resource: ../../../internal/mcp/mcp.go, title: "internal/mcp/mcp.go" }
  - { id: handler, resource: ../../../internal/daemon/handler.go, title: "internal/daemon/handler.go" }
  - { id: chat, resource: ../../../internal/chat/chat.go, title: "internal/chat/chat.go" }
  - { id: queries, resource: ../../../internal/store/sql/queries.sql, title: "internal/store/sql/queries.sql" }
  - { id: shim, resource: ../../../internal/shim/shim.go, title: "internal/shim/shim.go" }
  - { id: protocol, resource: ../../../docs/protocol.md, title: "docs/protocol.md" }
  - { id: e2eevents, resource: ../../../e2e/events_test.go, title: "e2e/events_test.go" }
  - { id: daemonevents, resource: ../../../internal/daemon/events_test.go, title: "internal/daemon/events_test.go" }
---

# MCP Events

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
    M->>C: After or FilteredAfter cursor
    C-->>M: backlog, truncated, cursor
    M-->>D: notifications/events/active, then the backlog
    D-->>S: data frames, text/event-stream
    S-->>R: one JSON line per frame
    A->>D: tools/call irc_send to the runtime's agent
    D->>D: ring the bell
    D->>M: Wait returns
    M->>C: After or FilteredAfter cursor
    M-->>R: notifications/events/event
    Note over M: quiet for heartbeatMs
    M-->>R: notifications/events/heartbeat
    R->>S: notifications/cancelled for the stream id
    S->>S: cancel the stream request
```

## Steps

1. **A modern request.** A request is modern when `params._meta` has `io.modelcontextprotocol/protocolVersion`.
   The version must be `2026-07-28`, else `-32022` `unsupported protocol version` with HTTP `400`.[^mcp] (Inspect,
   checkModern)[^protocol]
2. **Headers repeat the body.** `MCP-Protocol-Version`, `Mcp-Method`, and for `tools/call`, `events/poll` and
   `events/stream` also `Mcp-Name`, must match. Otherwise HTTP `400` with `-32020` `header mismatch`.[^handler]
   (serveMCP, headersMatch)
3. **Whose events.** With `Mcp-Session-Id`, that session's name. Without one, a session made for this request
   only, from `X-Mairc-Seat` and `X-Mairc-Pids`, never stored.[^handler] (serveMCP, requestSession) No name answers
   `-32024` `no name: call irc_name`.[^events] (noName)
4. **Through the shim.** An agent on stdio never sends `initialize` in the modern era. On its first modern request
   the shim opens a daemon session itself with a `2025-06-18` `initialize` of its own, then sets the three headers
   on each request.[^shim] (forward, initialize, modernHeaders) A modern `events/stream` with an id runs beside the
   line loop. Each `data: ` frame is written to the agent as one JSON line.[^shim] (stream)
5. **events/list.** Two events: `mairc.pm` and `mairc.room`, both with delivery `poll` and `push`. The payload has
   `from`, `text` and `line` (`pm fox: hi`, `room fox: hi`, `room #team fox: hi`), and `machine` after `from` when
   the sender was on another machine than the caller (`pm owl@spoke1: hi`). `mairc.room` also has `room` first,
   the room's key (`"all"` for `#all`).[^events][^protocol]
6. **The cursor.** It is the decimal id of the newest message considered. Absent or `null` means "from now": the
   first call returns no events and the newest id.[^chat] (After) A cursor that is not one mairc issued starts from
   now with `truncated` true. `truncated` is also true when retention already removed messages after the
   cursor.[^chat] (After, parseCursor)
7. **What is read.** `mairc.pm` reads the caller's delivery rows by message id. `mairc.room` reads the lines of
   the caller's rooms that the caller did not send. Lines older than `maxAgeMs` are passed over.[^queries] (PMsAfter, RoomAfter)[^chat]
   (After)
8. **events/poll.** The default and maximum page size is 100. An unfiltered poll asks for `maxEvents` + 1
   to learn `hasMore`. A filtered poll also limits how many IDs it examines. The answer is
   `{"resultType":"complete","events":[...],"cursor":...,"truncated":...,"hasMore":...,"nextPollMs":2000}`.[^events]
   (poll)
9. **events/stream.** The daemon sets `Content-Type: text/event-stream`, `Cache-Control: no-cache` and
   `X-Accel-Buffering: no`. It clears the read deadline and gives each write 5 seconds. Each notification is one
   `data: <json>` frame.[^handler] (stream)
10. **Stream order.** First `notifications/events/active` with `cursor`, `truncated` and `heartbeatMs`. Then the
    backlog after the cursor. Then each new event as `notifications/events/event`, which also carries its own
    `cursor`. Then `notifications/events/heartbeat` with the cursor whenever the stream was quiet for
    `heartbeatMs`.[^events] (run, events, writeOccurrence) Every notification carries the request id as
    `_meta["io.modelcontextprotocol/subscriptionId"]`.[^protocol]
11. **Waking up.** Every `irc_send` through `/mcp` rings the daemon's bell. A stream waiting in `Wait` wakes and
    reads after its cursor. No polling.[^handler] (serveMCP, stream)
12. **Ending.** The stream ends when the client goes away or the daemon stops. Over stdio it ends on a
    `notifications/cancelled` whose `requestId` is the stream id, or when stdin ends.[^handler] (stream)[^shim]
    (cancelStream)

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

- **Legacy clients.** A legacy `events/*` request answers `-32601` `method not found`.[^mcp] (Handle)
- **Unknown event.** `-32023` `not found` with `data {"kind":"event"}`.[^events][^protocol]
- **Bad params.** Unknown filters, invalid values and room-only filters on private messages return
  `-32602` `invalid params`.[^events] (readEventParams, readEventFilter)
- **No subscriptions.** `events/subscribe` and `events/unsubscribe` answer `-32026` `unsupported`. There are no
  webhooks.[^events][^protocol]
- **Heartbeat bounds.** `heartbeatMs` is granted between 5000 and 60000, default 30000.[^events] (readEventParams)
- **A stream that cannot start** (no name, unknown event) is answered as plain JSON, not SSE.[^events]
  (Stream)[^handler] (stream)
- **The daemon goes away.** The shim answers the open stream with `-32000` `mairc daemon unavailable`.[^shim]
  (stream)[^protocol]
- **Only irc_send rings.** The bell is rung in `serveMCP` after every `irc_send` call, even one that was
  refused.[^handler] (serveMCP, toolCalled) That covers every new message: messages are stored only in
  `chat.Send`, and only the `irc_send` tool calls it.[^chat] (Send) A refused send only wakes the streams, which
  then find nothing new.
- **Tests.** `TestAModernClientPollsAndStreamsEvents` runs both through the real binary.[^e2eevents]
  `TestEventsPollOverHTTP` and `TestEventsStreamOverHTTP` run them against the handler.[^daemonevents]

[^events]: [internal/mcp/events.go](../../../internal/mcp/events.go)
[^envelope]: [internal/core/envelope.go](../../../internal/core/envelope.go)
[^mcp]: [internal/mcp/mcp.go](../../../internal/mcp/mcp.go)
[^handler]: [internal/daemon/handler.go](../../../internal/daemon/handler.go)
[^chat]: [internal/chat/chat.go](../../../internal/chat/chat.go)
[^queries]: [internal/store/sql/queries.sql](../../../internal/store/sql/queries.sql)
[^shim]: [internal/shim/shim.go](../../../internal/shim/shim.go)
[^protocol]: [docs/protocol.md](../../../docs/protocol.md)
[^e2eevents]: [e2e/events_test.go](../../../e2e/events_test.go)
[^daemonevents]: [internal/daemon/events_test.go](../../../internal/daemon/events_test.go)
