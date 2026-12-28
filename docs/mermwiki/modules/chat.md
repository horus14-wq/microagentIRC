---
type: Module
title: internal/chat
description: The rule layer (core.Chat and core.Feed) - names, sending with limits and cooldowns, reading, hook delivery counters and the MCP Events feed, on top of core.Store.
tags: [chat, rules, delivery, cooldown, hook]
status: draft
last_checked_commit: e620efa805640d243defc3cd32d9c1843aa041d5
last_checked_scope: internal/chat/chat.go, internal/chat/chat_test.go, internal/core/policy.go
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: chat, resource: ../../../internal/chat/chat.go, title: "internal/chat/chat.go" }
  - { id: chat-test, resource: ../../../internal/chat/chat_test.go, title: "internal/chat/chat_test.go" }
  - { id: core, resource: ../../../internal/core/core.go, title: "internal/core/core.go" }
  - { id: policy, resource: ../../../internal/core/policy.go, title: "internal/core/policy.go" }
  - { id: names, resource: ../../../internal/names/names.go, title: "internal/names/names.go" }
  - { id: daemon, resource: ../../../internal/daemon/daemon.go, title: "internal/daemon/daemon.go" }
---

# internal/chat

## Responsibility

`internal/chat` is the rule layer of mairc. It handles naming, sending, reading and hook delivery on top of a
`core.Store`.[^chat] It implements `core.Chat` and `core.Feed`, and both are checked at compile time with
`var _ core.Chat = (*Service)(nil)`.[^chat][^core] Every limit, cooldown and delivery notice an agent sees comes
from here.

## Key types and functions

- `Service` holds:[^chat]
  - the store, a clock, and `rnd func(n int) int` for name generation;
  - under one mutex `mu`: the settings in force, a map of `agentState` keyed by `names.Key`, a map of
    `roomState` keyed by room key, and `urgentAt`, when each sender last sent an urgent line.
- `agentState` is the hot path's memory for one agent: `privateEvents`, `roomEvents`, `hasUnreadPM`, `cursors`
  (each room it hears, with the newest line delivered), `topicAt` (per room, the topic a hook last showed it) and
  `lastTouch`.[^chat]
- `roomState` is the memory for one room: `maxID` (its newest line), `urgentID` (its newest urgent line) and its
  `topic`. It holds `#all` and every room an agent known to the service hears. The service is the database's only
  writer, so it stays true while the daemon runs.[^chat]
- `state(ctx, name)` reads an agent's state the first time it is seen: `HasUnreadPM`, its rooms (`Rooms`), and
  the newest line and topic of each room not yet known (`readRoom`).[^chat]
- `New(ctx, store, clock, settings, rnd)` builds the service and loads `MaxRoomID` and the topic of `#all` from the
  store.[^chat]
- `Reload(settings)` replaces the settings in force. Counters keep their values.[^chat]
- `detailError` is an error whose text is served verbatim while `errors.Is` still matches its sentinel. It
  produces texts such as `too long N/limit`, `unknown: a,b` and `cooldown 25s: dave`.[^chat]
- `clean(text)` collapses each run of control characters to one space and trims the result.[^chat]

### Constants

| Constant | Value | Meaning |
|---|---|---|
| `whoLimit` | 50 | most names `Who` returns. The rest are counted. |
| `hookPMLimit` | 20 | most private messages one hook delivery injects |
| `touchEvery` | 1 minute | how often a hook event may record an agent as seen |
| `nameAttempts` | 64 | bound on the search for a free generated name |
| `mentionScan` | 500 | how many skipped room lines a hook scans for the reader's name |

[^chat]

## Machine roles

The daemon passes the caller's role in the request context. An unrestricted request retains the
usual room access. A role sees only its listed room keys. An empty list grants no rooms, even
`#all`. Ordinary name searches still list contacts for private messages.[^policy][^chat]

- `SetName` refuses a denied room with `room not allowed` before binding. The same check applies
  to an empty list requesting a reset to `#all`. A replacement changes only visible memberships.
  Hidden memberships retain their delivery cursors and count toward the per-agent limit.
- `Read` and `HookEvent` select permitted rooms before merging lines or recording topic delivery.
  A restricted read leaves hidden rooms available when access returns. Private delivery continues.
- `Who("#")` filters before counting remaining rooms. An inaccessible room yields an empty roster
  or topic. This also applies to the default topic in a contact lookup.
- Both event feeds filter before the page limit. Their replay cursor tracks scanned message IDs.
  It never updates room delivery cursors.
- `Send` checks the destination before retry lookup. A fresh send reserves one budget slot after
  validation and cooldown checks, before joining a room or recording urgency. An accepted message
  spends that slot. An earlier receipt costs nothing, and a failed insertion releases the reservation.
  A topic update uses its room line's reservation. Clearing a topic reserves one slot separately.

These checks run on each request, including requests sharing cached state for one name.[^chat][^policy]

## The operations

Three operations support modern MCP clients alongside the four chat tools.[^chat]

- `SendOnce` checks the sender and resolves the destination before looking for a stored receipt.
  An identical retry within the same session and destination returns the earlier acceptance without a
  second delivery or cooldown charge. Reusing that ID with different content is a conflict.
- `RosterPage` returns up to 50 recent members of a room and the count remaining. Offsets refer to the
  live roster, which can change between requests.
- `FilteredAfter` checks sender, room, a whole-word mention of the reader, urgency and the versioned
  message fields `kind` and `corr`. It advances over up to 500 IDs per page without changing delivery
  state. A missing ID signals a gap. See [MCP Events](../flows/mcp-events.md).

- **SetName(want, seat, rooms).**[^chat][^names]
  - The rooms are checked first, so a refused list binds no name. Each must pass `core.ValidRoom` (`bad room`);
    more than `max_rooms_per_agent` is `too many rooms for you (8)`, with the setting's value; new rooms past
    `max_rooms` are `too many rooms` (`roomsFree`: a room exists while it has a member or a line).
  - An empty `want` keeps the seat's name, or generates a free one with `names.Generate`. It retries on
    `ErrNameTaken`. A requested name is checked with `names.Check`.
  - `rooms` nil leaves the agent's rooms as they are. An empty list leaves every room but `#all`. A list replaces
    them: `#all` is left too when the list does not name it. A room joined starts at its newest line, so the
    agent gets none of its backlog.
  - The name and the rooms in force are returned, `#all` first, then by name.
- **Send(from, to, text).** An empty `to` posts to `#all`; a `to` of one room (`#team`) posts to that room;
  otherwise the message is private to every name in `to`. In order:[^chat][^core]
  1. Recipients are split (`target`): a room with anything else, or two rooms, is `bad recipients`; a room
     name that fails `core.ValidRoom` is `bad room`.
  2. Refusals: no name, empty text, the room or pm channel switched off, and text too long. Length is counted
     in runes after `clean`.
  3. Recipients are deduplicated. More than 16 gives `too many recipients (max 16)`. Self or unknown names
     give `unknown: a,b`.
  4. A room the sender is not in must be joinable (`mustJoin`): past `max_rooms_per_agent` it is
     `too many rooms for you (8)`, and a new room past `max_rooms` is `too many rooms`.
  5. `checkCooldown` runs. A room text starting with `!` is urgent if the sender has not sent one, to any room,
     in the last 10 minutes (`takeUrgent`, an in-memory map by sender); otherwise its leading `!` and spaces are
     removed (`unmark`) and `Send` reports it demoted.
  6. Only now does the sender join the room, from its newest line. Then the insert, then `Prune`. Prune's error
     is ignored.
  7. The room's `maxID`, its `urgentID` for an urgent line, or each recipient's `hasUnreadPM` flag is updated.
- **Cooldowns.**[^chat]
  - The room cooldown is per sender, measured from `LastPublicAt`, whichever rooms the two lines went to.
  - The private cooldown is per sender and recipient, from `PrivateSince`, with 1 s of slack.
  - The refusal names the recipient with the longest wait, as in `cooldown 25s: dave`.
- **Read(name, n, skip).**[^chat]
  - Clears `hasUnreadPM` before taking the messages. A private message sent during the read sets the flag
    again, so the next hook still delivers it.
  - Returns the topics of the agent's rooms (`#all` first), then all unread private messages, then the last `n`
    lines of its rooms together, oldest first, ending `skip` lines before the newest. `n` is capped at
    `MaxRoomLines`. With one room it asks the store for that window; with several it asks each room for its last
    `n + skip` lines and merges them by id.
  - With `skip > 0` it pages back and leaves the cursors alone. Otherwise each room's cursor moves to its newest
    line and is stored with `SetRoomCursor` when it moved.
- **Who(prefix).** Returns agents seen since `now - KeepHours`, most recent first, at most 50, as `core.Seen`:
  the name, its status and the time since the status was set. The rest are counted in `more`. A prefix naming a
  room (`#team`) lists that room's members, and one that is not a valid room name lists nobody. `#` alone lists
  the rooms with members seen in the window, `#all` first, then by members, each as a `Seen` named
  `#team 7` (`roomsSeen`).[^chat]
- **SetDoing(name, doing).** Checks the status with `core.CheckDoing` and stores it with the time now; `""`
  clears it.[^chat]
- **SetTopic(from, room, text).** `room` is `""` for `#all`; a bad one is `bad room`. Cleans the text to one
  line; past 200 characters it is `too long N/200`. A text is sent to that room through `Send`, so the room's
  switch, cooldown and joining apply, then stored as its topic. An empty text clears the topic after the same
  switch and cooldown checks and posts nothing. The setter is marked as having seen it.[^chat]
- **Topic(name, room).** The room's topic, from memory for a room the service holds; another room is read from
  the store and not kept. A bad room name has no topic. The setter's machine is cleared when it is name's own;
  for no name it is kept.[^chat]
- **The sender's machine.** Every line the service returns to a named reader goes through `local`: a line from
  the reader's own machine, and every line to a reader whose seat names none, loses its `Machine`, so only a line
  from another machine reads `pm owl@spoke1: ...`. The reader's machine is asked from the store when a hook
  event has something to deliver, not cached, since a seat can move behind the service. `After` with no name
  (`mairc tail`) keeps every machine.[^chat]
- **HookEvent(name, start).** See the next section.
- **After (Feed).** Reads the message log by id for MCP Events and marks nothing read.[^chat]
  - An empty cursor returns no messages and a cursor at "now".
  - A cursor the feed did not issue returns `truncated` and starts from now.
  - `truncated` is also set when the first id after the cursor is no longer kept.
  - Messages older than `maxAge` are passed over.

### Delivery notices

These are lines built with `core.Notice`. They have no sender.[^chat]

- `pm: N older message(s) dropped` appears when the store's 500-message ceiling dropped unread ones since the
  last delivery.
- `pm: N more, irc_read` appears when the hook limit of 20 left some unread.
- `room: N earlier line(s) skipped` appears when more than `MaxRoomLines` lines of the reader's rooms arrived
  together, one notice per room whose lines were cut (`room #team: N earlier lines skipped`), `#all` first.
  Skipped lines that mention the reader as a whole word (case-insensitive), or are urgent, are still delivered,
  at most `MaxRoomLines` of them across the rooms.

## The hook hot path

`HookEvent` holds `mu` for the whole call, store calls included. Each call adds one to both counters.
A delivery is due when a counter reaches `CheckPrivateEvery` or `CheckRoomEvery`.[^chat] When nothing is due, the
only store access is the at-most-once-a-minute `Touch`.

```mermaid
flowchart TD
  A["HookEvent(name)"] --> B{"name empty?"}
  B -- yes --> Z["return nothing"]
  B -- no --> C["lock mu, read agentState if absent"]
  C --> D["privateEvents++ and roomEvents++"]
  D --> T{"for each permitted room, a topic due now?"}
  T -- yes --> U["topic lines first, #all first, remember their times"]
  T -- no --> E
  U --> E{"privateEvents reached CheckPrivateEvery?"}
  E -- yes --> F{"hasUnreadPM?"}
  F -- yes --> G["unreadPMs, at most 20, marks delivered"]
  E -- no --> H
  F -- no --> H
  G --> H{"roomEvents reached CheckRoomEvery, or a room's urgentID past its cursor?"}
  H -- yes --> I{"a room's maxID past its cursor?"}
  I -- yes --> J["roomSince over those rooms plus mentions, SetRoomCursor each"]
  H -- no --> K
  I -- no --> K
  J --> K{"a minute since lastTouch?"}
  K -- yes --> L["store.Touch"]
  K -- no --> M["return lines or nothing"]
  L --> M
```

## Who calls it, what it calls

- Imports: [core](core.md) and [names](identity-and-names.md).[^chat]
- Importers: [daemon](daemon.md), which builds it with `chat.New(..., rand.IntN)` and serves it through the
  [tools](tools.md), the hook endpoint and the MCP Events feed.[^daemon]
- Delivery paths are traced in [private delivery](../flows/private-delivery.md) and
  [room delivery](../flows/room-delivery.md).

## Tests

`chat_test.go` has 44 test functions and 1 benchmark, `BenchmarkHookEventEmpty`, counted with
`grep -cE '^func (Test|Benchmark)'`. They run against the in-file fakes `fakeStore` and `fakeClock`, not the
real store, so the package depends only on the core contract.[^chat-test]

[^chat]: [internal/chat/chat.go](../../../internal/chat/chat.go)
[^chat-test]: [internal/chat/chat_test.go](../../../internal/chat/chat_test.go)
[^core]: [internal/core/core.go](../../../internal/core/core.go)
[^policy]: [internal/core/policy.go](../../../internal/core/policy.go)
[^names]: [internal/names/names.go](../../../internal/names/names.go)
[^daemon]: [internal/daemon/daemon.go](../../../internal/daemon/daemon.go)
