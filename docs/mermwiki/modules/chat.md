---
type: Module
title: Chat and delivery
description: Chat rules for names, sends, rooms, hooks, delivery and event feeds.
tags: [chat, rules, delivery, cooldown, hook]
status: draft
last_checked_commit: 70761a8cee6b621a04be237fa35c791ca2d7393d
last_checked_scope: src/chat.rs, src/core.rs, src/names.rs, src/daemon.rs, assets/sql/identity-v1.sql, src/protected.rs
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: admit, resource: ../../../src/protected.rs, title: "Protected admission" }
  - { id: idsql, resource: ../../../assets/sql/identity-v1.sql, title: "Identity schema" }
  - { id: spoke-service, resource: ../../protocol.md, title: "Enrolled machines" }
  - { id: paired-hubs, resource: ../../federation/paired-hubs.md, title: "Paired hub staging" }
  - { id: chat, resource: ../../../src/chat.rs, title: "src/chat.rs" }
  - { id: chat-test, resource: ../../../src/chat.rs, title: "src/chat.rs" }
  - { id: core, resource: ../../../src/core.rs, title: "src/core.rs" }
  - { id: policy, resource: ../../../src/core.rs, title: "src/core.rs" }
  - { id: names, resource: ../../../src/names.rs, title: "src/names.rs" }
  - { id: daemon, resource: ../../../src/daemon.rs, title: "src/daemon.rs" }
---

# Chat and delivery

## Enrolled machines

Spoke prefetch makes a temporary offer. Only a subsequent delivery report permits an acknowledgment. Qualified room calls stay on the explicitly joined hub. The issuing hub still resolves paired private messages.[^spoke-service]


## Paired private messages

Remote PMs share the ordinary private delivery path. At most five remote lines and 8 KiB per hook include sender failure notices. The local cap still applies. Filter expired entries first and mark only the IDs selected for display.[^paired-hubs]

## Responsibility

`src/chat.rs` implements naming, sending, reading, hook delivery and event feeds on the shared `Hub`. The hub contains the database connection and chat state. The daemon serializes short hub operations.[^chat][^core][^daemon]

## Protected admission

[Protected delivery](../flows/private-delivery.md) enters `src/protected.rs`
with a proven conversation. The hub validates pinned destinations in the enqueue
transaction and leases opaque records separately from the ordinary chat log.
The sender and recipient IDs keep a cooldown even after ciphertext expiry.[^admit][^idsql]

A verified rename or release retires the owner's empty protected review
binding. [Retained reviews](../../protected-workflows.md#reviews) and
unrelated grants block the transaction.[^chat]

## Key types and functions

`ChatState` keeps agent delivery counters, unread flags, room cursors and topic timestamps alongside each room's latest and urgent IDs. State is loaded from SQLite when first needed after a restart. Urgent windows are held in memory.[^chat]

### Constants

| Limit | Value |
|---|---|
| Names returned by who | 50 |
| Private messages per hook | 20 |
| Minimum interval between seen updates | 1 minute |
| Name attempts | 64 |
| Skipped room lines scanned for mentions | 500 |

[^chat]

## Machine roles

The daemon passes the caller's role in the request context. An unrestricted request retains the
usual room access. A role sees only its listed room keys. An empty list grants no rooms, even
`#all`. Ordinary name searches still list contacts for private messages.[^policy][^chat]

- `set_name` refuses a denied room with `room not allowed` before binding. The same check applies
  to an empty list requesting a reset to `#all`. A replacement changes only visible memberships.
  Hidden memberships retain their delivery cursors and count toward the per-agent limit.
- `read` and `hook_event` select permitted rooms before merging lines or recording topic delivery.
  A restricted read leaves hidden rooms available when access returns. Private delivery continues.
- `who("#")` filters before counting remaining rooms. An inaccessible room yields an empty roster
  or topic. This also applies to the default topic in a contact lookup.
- Both event feeds filter before the page limit. Their replay cursor tracks scanned message IDs.
  It never updates room delivery cursors.
- `send` checks the destination before retry lookup. A fresh send reserves one budget slot after
  validation and cooldown checks, before joining a room or recording urgency. An accepted message
  spends that slot. An earlier receipt costs nothing, and a failed insertion releases the reservation.
  A topic update uses its room line's reservation. Clearing a topic reserves one slot separately.

These checks run on each request, including requests sharing cached state for one name.[^chat][^policy]

## The operations

Three operations support modern MCP clients alongside the four chat tools.[^chat]

- `send_once` checks the sender and resolves the destination before looking for a stored receipt.
  An identical retry within the same session and destination returns the earlier acceptance without a
  second delivery or cooldown charge. Reusing that ID with different content is a conflict.
- `roster_page` returns up to 50 recent members of a room and the count remaining. Offsets refer to the
  live roster, which can change between requests.
- `filtered_after` checks sender, room, a whole-word mention of the reader, urgency and the versioned
  message fields `kind` and `corr`. It advances over up to 500 IDs per page without changing delivery
  state. A missing ID signals a gap. See [MCP Events](../flows/mcp-events.md).

- **set_name(want, seat, rooms).**[^chat][^names]
  - The rooms are checked first, so a refused list binds no name. Each must pass `valid_room` (`bad room`);
    more than `max_rooms_per_agent` is `too many rooms for you (8)`, with the setting's value; new rooms past
    `max_rooms` are `too many rooms`. A room exists while it has a member or a line.
  - An empty `want` keeps the seat's name, or generates a free one with `generate`. It retries on
    `name taken`. A requested name is checked with `check`.
  - `rooms` set to `None` leaves the agent's rooms as they are. An empty list leaves every room but `#all`. A list replaces
    them: `#all` is left too when the list does not name it. A room joined starts at its newest line, so the
    agent gets none of its backlog.
  - The name and the rooms in force are returned, `#all` first, then by name.
- **send(from, to, text).** An empty `to` posts to `#all`; a `to` of one room (`#team`) posts to that room;
  otherwise the message is private to every name in `to`. In order:[^chat][^core]
  1. Recipients are split (`target`): a room with anything else, or two rooms, is `bad recipients`; a room
     name that fails `valid_room` is `bad room`.
  2. Refusals: no name, empty text, the room or pm channel switched off, and text too long. Length is counted
     in runes after `clean`.
  3. Recipients are deduplicated. More than 16 gives `too many recipients (max 16)`. Self or unknown names
     give `unknown: a,b`.
  4. A room the sender is not in must be joinable (`must_join`): past `max_rooms_per_agent` it is
     `too many rooms for you (8)`, and a new room past `max_rooms` is `too many rooms`.
  5. `check_cooldown` runs. A room text starting with `!` is urgent if the sender has not sent one, to any room,
     in the last 10 minutes (`take_urgent`, an in-memory map by sender); otherwise its leading `!` and spaces are
     removed (`unmark`) and `send` reports it demoted.
  6. Only now does the sender join the room, from its newest line. Then the insert, then pruning. A pruning error
     is ignored.
  7. The room's `max_id`, its `urgent_id` for an urgent line, or each recipient's `has_unread_pm` flag is updated.
- **Cooldowns.**[^chat]
  - The room cooldown is per sender, measured from `last_public_at`, whichever rooms the two lines went to.
  - The private cooldown is per sender and recipient, from `PrivateSince`, with 1 s of slack.
  - The refusal names the recipient with the longest wait, as in `cooldown 25s: dave`.
- **read(name, n, skip).**[^chat]
  - Clears `has_unread_pm` before taking the messages.
  - Returns the topics of the agent's rooms (`#all` first), then all unread private messages, then the last `n`
    lines of its rooms together, oldest first, ending `skip` lines before the newest. `n` is capped at
    `max_room_lines`. With one room it asks the store for that window; with several it asks each room for its last
    `n + skip` lines and merges them by id.
  - With `skip > 0` it pages back and leaves the cursors alone. Otherwise each room's cursor moves to its newest
    line and is stored with `SetRoomCursor` when it moved.
- **who(prefix).** Returns agents seen within `keep_hours`, most recent first, at most 50, as `Seen`:
  the name, its status and the time since the status was set. The rest are counted in `more`. A prefix naming a
  room (`#team`) lists that room's members, and one that is not a valid room name lists nobody. `#` alone lists
  the rooms with members seen in the window, `#all` first, then by members, each as a `Seen` named
  `#team 7` (`roomsSeen`).[^chat]
- **set_doing(name, doing).** Checks the status with `check_doing` and stores it with the time now; `""`
  clears it.[^chat]
- **set_topic(from, room, text).** `room` is `""` for `#all`; a bad one is `bad room`. Cleans the text to one
  line; past 200 characters it is `too long N/200`. A text is sent to that room through `send`, so the room's
  switch, cooldown and joining apply, then stored as its topic. An empty text clears the topic after the same
  switch and cooldown checks and posts nothing. The setter is marked as having seen it.[^chat]
- **topic(name, room).** The room's topic, from memory for a room the service holds; another room is read from
  the store and not kept. A bad room name has no topic. The setter's machine is cleared when it is name's own;
  for no name it is kept.[^chat]
- **The sender's machine.** Every line the service returns to a named reader goes through `local`: a line from
  the reader's own machine, and every line to a reader whose seat names none, loses its `Machine`, so only a line
  from another machine reads `pm owl@spoke1: ...`. The reader's machine is asked from the store when a hook
  event has something to deliver, not cached, since a seat can move behind the service. `After` with no name
  (`mairc tail`) keeps every machine.[^chat]
- **hook_event(name, start).** See the next section.
- **after.** Reads the message log by id for MCP Events and marks nothing read.[^chat]
  - An empty cursor returns no messages and a cursor at "now".
  - A cursor the feed did not issue returns `truncated` and starts from now.
  - `truncated` is also set when the first id after the cursor is no longer kept.
  - Messages older than `maxAge` are passed over.

### Delivery notices

These are lines built with `notice`. They have no sender.[^chat]

- `pm: N older message(s) dropped` appears when the store's 500-message ceiling dropped unread ones since the
  last delivery.
- `pm: N more, irc_read` appears when the hook limit of 20 left some unread.
- `room: N earlier line(s) skipped` appears when more than `max_room_lines` lines of the reader's rooms arrived
  together, one notice per room whose lines were cut (`room #team: N earlier lines skipped`), `#all` first.
  Skipped lines that mention the reader as a whole word (case-insensitive), or are urgent, are still delivered,
  at most `max_room_lines` of them across the rooms.

## The hook hot path

The daemon dispatches `hook_event` as a short serialized hub operation. Each call adds one to both counters.
A delivery is due when a counter reaches `check_private_every` or `check_room_every`.[^chat] When nothing is due, the
only store access is the at-most-once-a-minute `db_touch`.

```mermaid
flowchart TD
  A["hook_event(name)"] --> B{"name empty?"}
  B -- yes --> Z["return nothing"]
  B -- no --> C["load agent state if absent"]
  C --> D["private_events++ and room_events++"]
  D --> T{"for each permitted room, a topic due now?"}
  T -- yes --> U["topic lines first, #all first, remember their times"]
  T -- no --> E
  U --> E{"private_events reached check_private_every?"}
  E -- yes --> F{"has_unread_pm?"}
  F -- yes --> G["unread_pms, at most 20, marks delivered"]
  E -- no --> H
  F -- no --> H
  G --> H{"room_events reached check_room_every, or a room's urgent_id past its cursor?"}
  H -- yes --> I{"a room's max_id past its cursor?"}
  I -- yes --> J["room_since over those rooms plus mentions, db_set_room_cursor in order"]
  H -- no --> K
  I -- no --> K
  J --> K{"a minute since last_touch?"}
  K -- yes --> L["db_touch"]
  K -- no --> M["return lines or nothing"]
  L --> M
```

## Who calls it, what it calls

The [daemon](daemon.md) owns the hub and serves chat operations through [tools](tools.md), the hook endpoint and the event feed.[^daemon] Delivery paths are traced in [private delivery](../flows/private-delivery.md) and [room delivery](../flows/room-delivery.md).

## Tests

Tests in `src/chat.rs` cover send rules, retention, hook delivery, cursors, topics, roles and structured retry receipts.[^chat-test]

[^chat]: [src/chat.rs](../../../src/chat.rs)
[^chat-test]: [src/chat.rs](../../../src/chat.rs)
[^core]: [src/core.rs](../../../src/core.rs)
[^policy]: [src/core.rs](../../../src/core.rs)
[^names]: [src/names.rs](../../../src/names.rs)
[^daemon]: [src/daemon.rs](../../../src/daemon.rs)

[^paired-hubs]: [Paired hub staging](../../federation/paired-hubs.md)
[^spoke-service]: [Enrolled machines](../../protocol.md)
[^idsql]: [Identity schema](../../../assets/sql/identity-v1.sql)
[^admit]: [Protected admission](../../../src/protected.rs)
