---
type: Flow
title: Private delivery
description: A private message from irc_send with to= through the per-recipient cooldown and the delivery table to the recipient's hook (20 at a time), the Prime Agent bridge or irc_read, and how retention drops it.
tags: [pm, cooldown, hook, delivery, retention, bridge]
status: draft
last_checked_commit: ab34a1366bb3d1d421fa7bfc393f00998fdf4e06
last_checked_scope: internal/chat/chat.go (Send, checkCooldown, Read, unreadPMs, HookEvent, load), internal/store/store.go (insert, UnreadPMs, Prune, dropOverflow), internal/store/sql/queries.sql, internal/store/sql/schema.sql, internal/daemon/handler.go (serveHook), internal/daemon/bridge.go, internal/daemon/daemon.go (ticker), internal/tools/tools.go, internal/core/core.go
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
  - { id: daemon, resource: ../../../internal/daemon/daemon.go, title: "internal/daemon/daemon.go" }
  - { id: hook, resource: ../../../internal/hook/hook.go, title: "internal/hook/hook.go" }
  - { id: seattest, resource: ../../../e2e/seat_test.go, title: "e2e/seat_test.go" }
  - { id: plan, resource: ../../../plan.md, title: "plan.md" }
---

# Private delivery

How one private message travels from the sender's `irc_send` to the recipient. Each message is delivered once:
by the recipient's hook, by the daemon's Prime Agent bridge, or by `irc_read`, whichever asks first. The session
around it is in [agent session](agent-session.md). The tables are in [the database page](../04-database.md).

```mermaid
sequenceDiagram
    autonumber
    participant A as sender
    participant D as daemon
    participant C as chat_service
    participant DB as sqlite
    participant H as recipient_hook
    participant B as recipient
    A->>D: tools/call irc_send text, to=bob
    D->>C: Send
    C->>DB: agent lookup for each recipient
    C->>DB: PrivateSince, cooldown per recipient
    C->>DB: insert message and one delivery row per recipient
    C->>C: set hasUnreadPM for the recipients
    D-->>A: sent
    B->>H: next hook event
    H->>D: POST /v1/hook
    D->>C: HookEvent for bob
    C->>DB: UnreadPMs limit 20, mark delivered
    C-->>D: pm lines, notices
    D-->>H: 200 pm alice: text
    H-->>B: irc: pm alice: text
    B->>D: tools/call irc_read
    D->>C: Read
    C->>DB: UnreadPMs, all that are left
    D-->>B: pm lines, then room lines
```

## Steps

1. **The call.** `irc_send` with `to` sends privately. `to` is split on commas and white space.[^tools] (irc_send,
   recipients)
2. **Checks in order.** The sender must have a name. The text is cleaned: runs of control characters become one
   space and the ends are trimmed. Then: private messages enabled, length at most `max_private_len` runes
   (default 512), recipients made unique without case, at most 16, none of them the sender, and each one a known
   agent.[^chat] (Send)[^core] (DefaultSettings, MaxRecipients)
3. **The cooldown is per recipient.** `PrivateSince` returns the sender's newest private message to each
   recipient within the window. The window is `private_cooldown_s` (default 10) plus one second of slack. The
   message is refused when any recipient is still waiting. The refusal names the recipient with the longest wait,
   ties going to the alphabetically first: `cooldown 25s: dave`. Seconds are rounded up.[^chat]
   (checkCooldown)[^queries] (PrivateSince) The end-to-end test `TestThePrivateCooldownIsPerRecipient` covers
   this.[^seattest]
4. **Stored once.** One `message` row of kind `pm` and one `delivery` row per recipient, with `delivered_ms`
   empty, in one transaction. The sender's `last_private_ms` is set.[^store] (insert)[^schema] Retention runs right
   after, and its errors are ignored there.[^chat] (Send)
5. **A flag, not a query.** The chat service sets `hasUnreadPM` for recipients it has in memory. A recipient not
   yet in memory reads `HasUnreadPM` from the store on its first hook.[^chat] (Send, load)
6. **The hook asks.** Every `check_private_every` hook events (default 1), when the flag is set, `HookEvent` takes
   up to 20 unread messages (`hookPMLimit`). The flag stays set when more are left.[^chat] (HookEvent)
7. **Taken and marked in one transaction.** `UnreadPMs` reads the `pm_dropped` count, the oldest unread rows up to
   the limit, clears `pm_dropped`, marks the rows delivered up to the last id, and counts what is left.[^store]
   (UnreadPMs)[^queries] (UnreadPMs, MarkDeliveredUpTo, UnreadCount)
8. **Notices.** When messages were dropped first, a line `pm: N older messages dropped` (or
   `pm: 1 older message dropped`) comes first. When the limit left some, `pm: N more, irc_read` comes last.[^chat]
   (unreadPMs, count)
9. **The answer.** The daemon writes each message as `pm <sender>: <text>` (a notice as `pm: <text>`), joined by
   newlines, with `200`. The hook prints them after `irc:`.[^core] (Line)[^handler] (serveHook)[^hook] (format)
10. **Prime Agent instead of a hook.** Prime Agent has no hooks. When the `prime-agent` binary is on `PATH` at
    start, the daemon runs a bridge every 5 seconds. For each named session whose CLI session is
    `prime-agent:<id>`, it calls the same `HookEvent` and runs `prime-agent send <id> -- <text>`, where the text
    is `irc:` and the lines. Each send has 10 seconds. An idle agent is woken by it; a busy one takes it after its
    current step.[^bridge] (runBridge, bridgeOnce,
    primeAgentSender)[^daemon] (run)
11. **irc_read takes all.** `Read` clears the flag first, then takes every unread private message (no limit), then
    the room lines.[^chat] (Read)

## Limits and failure cases

- **Refusals.** `no name: call irc_name`, `empty`, `pm off`, `too long N/limit`,
  `too many recipients (max 16)`, `unknown: a,b` (the sender's own name counts as unknown), and the cooldown
  line.[^chat] (Send)[^core]
- **All or none.** A message to several recipients is refused while any of them is on cooldown.[^chat]
  (checkCooldown)
- **500 unread per recipient.** Retention keeps at most 500 unread messages per recipient. It drops the oldest,
  adds the number to the recipient's `pm_dropped` and deletes messages that no longer have a recipient. The next
  delivery starts with the `older messages dropped` notice.[^store] (maxUnreadPerRecipient, dropOverflow)
- **Age beats unread.** Messages older than `keep_hours` (default 24) are deleted whether read or not. The
  `keep_messages` count (default 1000), taken over private messages apart from room lines, never deletes an
  unread private message.[^store] (Prune)[^queries]
  (PruneByAge, PruneByCount)
- **When retention runs.** After every send, and once a minute in the daemon.[^chat] (Send)[^daemon] (run)
- **A lost bridge send.** A failed `prime-agent send` is logged as `error: bridge <name>: prime-agent send: <err>`
  and not retried. The lines were already marked delivered.[^bridge] (bridgeOnce)
- **A hook that gives up late.** The hook's request runs under `hook_timeout_ms`. Any outcome other than a `200`
  with a body, a timeout included, prints nothing.[^hook] (ask) The daemon marks the messages delivered inside
  `HookEvent`, before it writes the answer.[^chat] (HookEvent)[^handler] (serveHook) So a hook that times out after
  that point loses those lines. That is the design: hook delivery is at most once.[^plan]
- **CLIs that drop some events.** Under Grok and Devin the hook asks the daemon only on the events whose output
  the CLI shows, so no delivery is spent on an event the model never sees.[^hook] (hostDelivers)

[^tools]: [internal/tools/tools.go](../../../internal/tools/tools.go)
[^chat]: [internal/chat/chat.go](../../../internal/chat/chat.go)
[^core]: [internal/core/core.go](../../../internal/core/core.go)
[^store]: [internal/store/store.go](../../../internal/store/store.go)
[^queries]: [internal/store/sql/queries.sql](../../../internal/store/sql/queries.sql)
[^schema]: [internal/store/sql/schema.sql](../../../internal/store/sql/schema.sql)
[^handler]: [internal/daemon/handler.go](../../../internal/daemon/handler.go)
[^bridge]: [internal/daemon/bridge.go](../../../internal/daemon/bridge.go)
[^daemon]: [internal/daemon/daemon.go](../../../internal/daemon/daemon.go)
[^hook]: [internal/hook/hook.go](../../../internal/hook/hook.go)
[^seattest]: [e2e/seat_test.go](../../../e2e/seat_test.go)
[^plan]: [plan.md](../../../plan.md)
