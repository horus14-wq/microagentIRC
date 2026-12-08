---
type: Flow
title: Room delivery
description: A room line from irc_send through the room cooldown to each agent's hook every tenth event, capped at max_room_lines with a skipped-lines notice and mentions kept, and to irc_read.
tags: [room, cooldown, hook, cursor, mentions, retention]
status: draft
last_checked_commit: ab34a1366bb3d1d421fa7bfc393f00998fdf4e06
last_checked_scope: internal/chat/chat.go (Send, checkCooldown, Read, roomSince, mentions, HookEvent, load), internal/store/store.go (insert, Prune), internal/store/sql/queries.sql, internal/store/sql/schema.sql, internal/daemon/handler.go (serveHook), internal/daemon/bridge.go, internal/tools/tools.go, internal/core/core.go
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:40:00Z }
sources:
  - { id: tools, resource: ../../../internal/tools/tools.go, title: "internal/tools/tools.go" }
  - { id: chat, resource: ../../../internal/chat/chat.go, title: "internal/chat/chat.go" }
  - { id: core, resource: ../../../internal/core/core.go, title: "internal/core/core.go" }
  - { id: store, resource: ../../../internal/store/store.go, title: "internal/store/store.go" }
  - { id: queries, resource: ../../../internal/store/sql/queries.sql, title: "internal/store/sql/queries.sql" }
  - { id: schema, resource: ../../../internal/store/sql/schema.sql, title: "internal/store/sql/schema.sql" }
  - { id: handler, resource: ../../../internal/daemon/handler.go, title: "internal/daemon/handler.go" }
  - { id: bridge, resource: ../../../internal/daemon/bridge.go, title: "internal/daemon/bridge.go" }
  - { id: e2e, resource: ../../../e2e/e2e_test.go, title: "e2e/e2e_test.go" }
---

# Room delivery

How one line posted to the room reaches the other agents. The room has one shared log. Each agent has a cursor:
the id of the newest room line it has been given. The hook moves the cursor forward. `irc_read` shows the tail of
the room whatever the cursor says. Private messages are in [private delivery](private-delivery.md).

```mermaid
sequenceDiagram
    autonumber
    participant A as sender
    participant D as daemon
    participant C as chat_service
    participant DB as sqlite
    participant H as reader_hook
    participant R as reader
    A->>D: tools/call irc_send text, no to
    D->>C: Send
    C->>DB: agent row, last_public_ms for the cooldown
    C->>DB: insert message kind room, set last_public_ms
    C->>C: raise maxRoomID
    D-->>A: sent
    loop every hook event of the reader
        R->>H: hook event
        H->>D: POST /v1/hook
        D->>C: HookEvent, count the event
    end
    Note over C: on the tenth event, when maxRoomID is past the cursor
    C->>DB: RoomSince cursor, not the reader's own, newest 11
    C->>DB: RoomCountSince and RoomBetween when over the cap
    C->>DB: SetRoomCursor to maxRoomID
    D-->>H: 200 room lines
    H-->>R: irc: room alice: text
    R->>D: tools/call irc_read n
    D->>C: Read
    C->>DB: RoomTail n, skip
    C->>DB: SetRoomCursor when skip is 0
    D-->>R: pm lines, then room lines
```

## Steps

1. **The call.** `irc_send` with no `to` (or a `to` with only commas and spaces) posts to the room.[^tools]
   (irc_send, recipients)
2. **Checks.** The sender needs a name. The text is cleaned. The room must be on (`public_enabled`) and the text at
   most `max_public_len` runes (default 256).[^chat] (Send)[^core] (DefaultSettings)
3. **The room cooldown is per sender.** It compares the sender's `last_public_ms` with `public_cooldown_s`
   (default 60). The refusal is `cooldown Ns`, seconds rounded up, at least 1.[^chat] (checkCooldown)
4. **Stored once.** One `message` row of kind `room`. No `delivery` rows: room lines are read by cursor. The
   sender's `last_public_ms` is set in the same transaction.[^store] (insert)[^schema] The chat service raises its
   in-memory `maxRoomID`.[^chat] (Send)
5. **Every tenth hook event.** `HookEvent` counts each hook event of an agent. Every `check_room_every` events
   (default 10), when `maxRoomID` is past the agent's cursor, it collects room lines.[^chat] (HookEvent) The
   end-to-end test `TestRoomLinesArriveEveryTenthEvent` covers this.[^e2e] An urgent line, one starting with `!`,
   raises the in-memory `urgentID`; while that is past an agent's cursor, its next hook event collects room lines
   whatever the count. One per sender per 10 minutes; a later one is stored without its `!`.[^chat] (Send,
   takeUrgent, HookEvent) `TestAnUrgentLineArrivesAtTheNextEvent` covers this.[^e2e]
6. **The cap.** `roomSince` asks for the newest `max_room_lines` + 1 lines after the cursor that the reader did
   not send. When there are no more than `max_room_lines` (default 10), all of them are delivered.[^chat]
   (roomSince)[^queries] (RoomSince)
7. **Over the cap.** It drops the oldest of those, counts all lines since the cursor and scans up to 500 of the
   skipped lines, newest first, for ones that mention the reader or are urgent. A mention is the name as a whole
   word, any case.
   Up to `max_room_lines` of those are delivered too, oldest first. The rest are counted in one notice line, first:
   `room: N earlier lines skipped` (or `room: 1 earlier line skipped`).[^chat] (roomSince, mentions,
   mentionScan)[^queries] (RoomCountSince, RoomBetween)
8. **The cursor moves.** The cursor becomes `maxRoomID`, in memory and in the agent's `#all` row of `agent_room`.[^chat]
   (HookEvent)[^queries] (SetRoomCursor)
9. **The answer.** Private lines come first, then room lines, each `room <sender>: <text>` and a notice as
   `room: <text>`.[^core] (Line)[^handler] (serveHook) The Prime Agent bridge gets the same lines through the same
   `HookEvent`.[^bridge] (bridgeOnce)
10. **irc_read.** `Read` returns unread private messages, then the last `n` room lines. `n` of 0 or less, or more
    than `max_room_lines`, means `max_room_lines`. The tail includes the reader's own lines.[^chat] (Read)[^queries]
    (RoomTail)
11. **Reading back with skip.** With `skip` > 0 the tail starts that many lines back and the cursor does not move. With
    `skip` 0 the cursor moves to the newest line shown, so the hook does not repeat it.[^chat] (Read)

## Limits and failure cases

- **Refusals.** `no name: call irc_name`, `empty`, `room off`, `too long N/limit`, `cooldown Ns`.[^chat]
  (Send)[^core]
- **Lost in the middle.** Over the cap, only the newest lines and the mentions among the newest 500 skipped lines
  reach the hook. The others are only counted.[^chat] (roomSince)
- **Own lines.** The hook never delivers the reader's own lines. `irc_read` does show them.[^queries] (RoomSince,
  RoomTail)
- **A new agent.** A new agent hears `#all` with cursor 0: `UpsertAgent` adds the row with
  `JoinAll`.[^schema][^queries] (JoinAll) So, unless an `irc_read` moved the cursor first, the first hook delivery of a
  new name covers the whole kept room log, capped as in step 7.[^chat] (roomSince, Read)
- **Retention.** Room lines older than `keep_hours` (default 24) are deleted, and beyond the newest
  `keep_messages` (default 1000) settled lines of the room: each room is counted apart, and private messages
  apart from them.[^store] (Prune)
- **After a restart.** The cursor is in the database and is read again on the agent's first hook. The hook's event
  counter is in memory and starts again from zero.[^chat] (load, HookEvent)

[^tools]: [internal/tools/tools.go](../../../internal/tools/tools.go)
[^chat]: [internal/chat/chat.go](../../../internal/chat/chat.go)
[^core]: [internal/core/core.go](../../../internal/core/core.go)
[^store]: [internal/store/store.go](../../../internal/store/store.go)
[^queries]: [internal/store/sql/queries.sql](../../../internal/store/sql/queries.sql)
[^schema]: [internal/store/sql/schema.sql](../../../internal/store/sql/schema.sql)
[^handler]: [internal/daemon/handler.go](../../../internal/daemon/handler.go)
[^bridge]: [internal/daemon/bridge.go](../../../internal/daemon/bridge.go)
[^e2e]: [e2e/e2e_test.go](../../../e2e/e2e_test.go)
