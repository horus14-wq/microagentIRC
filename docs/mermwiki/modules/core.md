---
type: Module
title: internal/core
description: Shared types, settings, errors and interfaces for chat, message delivery and private notices.
tags: [core, contract, interfaces, errors]
status: draft
last_checked_commit: 7267630de1cda770e42502180277824e87f007f8
last_checked_scope: internal/core/*.go
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: reviews, resource: ../../../internal/core/reviews.go, title: "internal/core/reviews.go" }
  - { id: policy, resource: ../../../internal/core/policy.go, title: "internal/core/policy.go" }
  - { id: core, resource: ../../../internal/core/core.go, title: "internal/core/core.go" }
  - { id: envelope, resource: ../../../internal/core/envelope.go, title: "internal/core/envelope.go" }
  - { id: notices, resource: ../../../internal/core/notices.go, title: "internal/core/notices.go" }
  - { id: agents, resource: ../../../AGENTS.md, title: "AGENTS.md" }
---

# internal/core

## Responsibility

`internal/core` is the contract between the packages of mairc. It holds the shared types and the interfaces that
each package implements or consumes. Packages depend on core and on the standard library, never on each other's
concrete types, so they can be built and tested against fakes.[^core] The file may change only together with
`plan.md`, and the commit message must say so.[^core][^agents]

The package uses only the standard library. It defines chat and notice types, validates metadata
and renders readable lines.[^core][^envelope][^notices]

Importers: [chat](chat.md), [config](config.md), [daemon](daemon.md), [mcp](mcp.md),
[names](identity-and-names.md), [store](store.md) and [tools](tools.md).

## Settings

`Settings` are the daemon's settings. `DefaultSettings()` returns the values below. The JSON keys are the
snake_case keys of `config.json`.[^core]

| Field | JSON key | Default |
|---|---|---|
| MaxPrivateLen | `max_private_len` | 512 |
| MaxPublicLen | `max_public_len` | 256 |
| MaxRoomLines | `max_room_lines` | 10 |
| PrivateEnabled | `private_enabled` | true |
| PublicEnabled | `public_enabled` | true |
| PrivateCooldownS | `private_cooldown_s` | 10 |
| PublicCooldownS | `public_cooldown_s` | 60 |
| KeepMessages | `keep_messages` | 1000 |
| KeepHours | `keep_hours` | 24 |
| CheckPrivateEvery | `check_private_every` | 1 |
| CheckRoomEvery | `check_room_every` | 10 |
| MaxRooms | `max_rooms` | 64 |
| MaxRoomsPerAgent | `max_rooms_per_agent` | 8 |
| Listen | `listen` | `"127.0.0.1:4747"` |
| HookTimeoutMS | `hook_timeout_ms` | 1000 |
| Hub | `hub` | `""` |

The ranges of these values are checked in [config](config.md), not here.

## Shared types

`ReviewCommand` carries a private party's key digest and token verifier. The daemon supplies
the clock and a live permission check. `ReviewStore.ApplyReview` returns a `ReviewPage` covering
only the authenticated party's requests. Revisions start at one. The `bound` check
confirms registration. The requester alone can use `task_status` and `task_cancel`.
`ReviewRetentionMS` fixes the terminal result window at 24 hours.[^reviews]

`SendLimit.Policy` holds the machine's role when the hub uses a policy file. `WithPolicy` shares
that snapshot with lower layers. The daemon provides the refusal recorder and the reservation
callback in the request context. A new send reserves once after checking its receipt, then
commits or returns the allowance. A nil role leaves the existing token rules in force.[^policy]

- `ToolResult.Structured` carries optional machine-readable output alongside the tool text. A session's
  `SendScope` identifies the retry namespace. Its `Envelope` is local to one explicit send.[^core]
- `Envelope.Render` validates version 1 metadata and renders a single chat line. `ParseEnvelope` reads
  the same convention for display and filtering. Text alone grants no permissions. `StructuredSender`
  and `ReceiptStore` connect an accepted send with its retry receipt.[^envelope]
- `NoticeCommand` carries the authenticated operation, credential digests and session origin digest.
  The origin scopes internal rename operations. `NoticePage` carries
  private `JobNotice` updates, a cursor and optional gap, pagination and delivery flags.[^notices]

- `Kind` is a string. The two constants are `KindRoom = "room"` and `KindPM = "pm"`.[^core]
- `Message` has `ID int64`, `At`, `Sender`, `Machine`, `Kind`, `Room` (the room key of a room line, `""` for a
  private message or a notice) and `Body`.
  - `Line()` renders it as served, for example `pm greenfox1: text`, or `pm owl@spoke1: text` when `Machine` is
    set. A line, topic or notice of a room other than `#all` names it: `room #team bob: text`,
    `topic #team bob: text`, `room #team: 12 earlier lines skipped`.
  - `Machine` is the host part of the sender's seat when it sent. The store fills it; the chat layer clears it
    for a reader on the same machine, so only a line from another machine carries it.[^core]
  - A notice has no sender and renders as `pm: text`.
  - `Notice(kind, body)` builds a notice with ID 0.[^core]
- `Agent` has `Name`, `Seat`, `Machine` (the host part of `Seat`, derived, not stored), `LastSeen`, `LastPublicAt`, `LastPrivateAt`, and `Doing` and `DoingAt`,
  its one-line status and when it was set.[^core]
- Rooms: `AllRoom = "all"` is the key of `#all`, which every agent hears. `ValidRoom(s)` accepts `#` and a name
  of 2 to 24 letters, digits, `_` or `-`, letter first. `RoomKey(s)` is the key a room is stored under: lower
  case, without the `#`. `RoomCursor` is one room an agent hears with its cursor; `RoomCount` is one room with
  its number of members.[^core]
- `Seen` is one agent as `irc_who` lists it: `Name`, `Doing` and `Age`, the time since the status was set.[^core]
- `CheckDoing(doing)` trims a status and refuses a control character (`ErrDoingInvalid`) or more than
  `MaxDoingLen = 60` characters (`ErrTooLong`).[^core]
- `KindTopic = "topic"` marks the room's topic as delivered. `Topic` has `Text`, `Setter`, `Machine` and `At`;
  `Message()` renders it as `topic <setter>: <text>`, or `topic <setter>@<machine>: <text>`. `MaxTopicLen = 200`.[^core]
- `UrgentMark = "!"` starts an urgent room line, `Urgent(body)` tests for it, and `UrgentEvery` (10 minutes) is
  how often one sender may send one.[^core]
- `Session` is what the daemon knows about one caller of a tool:[^core]
  - `Name` is `""` until the agent has a name.
  - `Seat` is where the caller sits.
  - `Acting` is true for a code-mode client that acts as the agent whose process started it. That client has
    the agent's name and may not change it.
  - `HeldByOther func(name) bool` reports whether another live session holds the name. `nil` means no session
    is known to hold it.
  - `Limit SendLimit` is what the session may send, from the mode of the machine token it came with. The daemon
    sets it on every request, so a changed mode counts from the next one.
- `SendLimit` has `ReadOnly` (every send refused) and `To` (private messages to these names only, the room
  refused). The zero value limits nothing; reading is never limited.[^core]
- `ToolResult` has `Text` and `IsError`.[^core]
- `Tool` has `Name`, `Description`, `InputSchema` (compact JSON) and
  `Call func(ctx, *Session, args []byte) ToolResult`. `Call` may change `s.Name`, and `irc_name` does.[^core]

## Sentinel errors

The error texts are user-visible. Tests compare them byte for byte.[^core][^agents]

| Variable | Text |
|---|---|
| `ErrNoName` | `no name: call irc_name` |
| `ErrEmpty` | `empty` |
| `ErrPMOff` | `pm off` |
| `ErrRoomOff` | `room off` |
| `ErrTooManyRecipients` | `too many recipients (max 16)` |
| `ErrBadRecipients` | `bad recipients` |
| `ErrBadRoom` | `bad room` |
| `ErrTooManyRooms` | `too many rooms` (a join past `max_rooms_per_agent` reads `too many rooms for you (8)`) |
| `ErrNameInvalid` | `bad name: use letters, 0-9, _ or -, 2-24 chars, letter first` |
| `ErrNameTaken` | `name taken` |
| `ErrDoingInvalid` | `bad doing` |
| `ErrCooldown` | `cooldown` |
| `ErrTooLong` | `too long` |
| `ErrUnknown` | `unknown` |
| `ErrEnvelope` | `bad message metadata`[^envelope] |
| `ErrNoRoute` | `notice route unavailable`[^notices] |
| `ErrConflict` | `conflicting update`[^notices] |
| `ErrQuota` | `quota reached`[^notices] |

`MaxRecipients = 16` is the most agents one private message may name.[^core]

## Interfaces

The main interfaces use `ctx context.Context` as the first parameter wherever it appears.[^core]

`RosterPager` and `AgentPager` provide offset-based access to room members through chat and the store.
`NoticeStore` looks up issuers and applies private inbox operations. `ReceiptStore` looks up structured
sends and atomically records the delivery and receipt.[^core][^notices][^envelope]

**Clock**
- `Now() time.Time`

**Store** is implemented by [store](store.md). Every method is safe for concurrent use.
- `UpsertAgent(ctx, name, seat string, now time.Time) error`: a new agent hears `#all` with cursor 0.
- `Agent(ctx, name string) (a Agent, ok bool, err error)`
- `AgentBySeat(ctx, seat string) (a Agent, ok bool, err error)`
- `Agents(ctx, room string, since time.Time, prefix string, limit int) ([]Agent, error)`: room `""` for any.
- `AgentCount(ctx, room string, since time.Time, prefix string) (int, error)`
- `Touch(ctx, name string, now time.Time) error`
- `SetDoing(ctx, name, doing string, now time.Time) error`
- `Topic(ctx, room string) (Topic, error)`
- `SetTopic(ctx, room string, t Topic) error`: an empty `Text` clears it.
- `Rooms(ctx, name string) ([]RoomCursor, error)`: `#all` first, then by key.
- `Join(ctx, name, room string, cursor int64) error`: nothing when already in or when the agent is unknown.
- `Leave(ctx, name, room string) error`
- `RoomList(ctx, since time.Time) ([]RoomCount, error)`: members seen since `since`; `#all` first, then most
  members, then key.
- `RoomCount(ctx) (int, error)`: `#all`, rooms with a member and rooms with a line.
- `InsertRoom(ctx, room, sender, body string, now time.Time) (Message, error)`
- `InsertPM(ctx, sender string, recipients []string, body string, now time.Time) (Message, error)`
- `UnreadPMs(ctx, recipient string, now time.Time, limit int) (msgs []Message, more, dropped int, err error)`
- `HasUnreadPM(ctx, recipient string) (bool, error)`
- `RoomTail(ctx, room string, limit, skip int) ([]Message, error)`
- `RoomSince(ctx, room string, after int64, exclude string, limit int) ([]Message, error)`
- `RoomCountSince(ctx, room string, after int64, exclude string) (int, error)`
- `RoomBetween(ctx, room string, after, before int64, exclude string, limit int) ([]Message, error)`
- `SetRoomCursor(ctx, name, room string, id int64) error`: nothing when name is not in the room.
- `MaxRoomID(ctx, room string) (int64, error)`
- `MessagesAfter(ctx, kind Kind, name string, after int64, limit int) ([]Message, error)`: room lines of name's
  rooms, or of every room for name `""`.
- `MessageIDs(ctx) (oldest, newest int64, err error)`
- `EventWindow(ctx, kind Kind, name string, after, through int64) ([]Message, error)` keeps hidden IDs
  without their content so the feed can detect missing IDs.
- `PrivateSince(ctx, sender string, since time.Time) (map[string]time.Time, error)`
- `Prune(ctx, now time.Time, keepHours, keepMessages int) (int, error)`: `keepMessages` counts each room and
  the private messages apart; an empty room other than `#all` loses its topic.
- `Close() error`

`UnreadPMs` returns the oldest `limit` undelivered private messages and marks them delivered. `more` counts the
ones still undelivered. `dropped` counts the older unread ones that Prune deleted since the last delivery, and it
resets to 0 in the same transaction.[^core]

**Bindings** is implemented by [store](store.md). It is kept apart from Store so that fakes of Store are not
touched. Every method is safe for concurrent use.[^core]
- `BindHookSession(ctx, session, name string, now time.Time) error`
- `HookSessions(ctx) (map[string]string, error)`
- `PruneHookSessions(ctx, before time.Time) (int, error)`
- `PruneAgents(ctx, before time.Time, keep []string) (int, error)`
- `MoveSeat(ctx, name, from, to string) error`
- `SeatOf(ctx, name string) (string, error)`
- `ReleaseName(ctx, name string) error` returns `ErrUnknown` when no agent has the name.

**Feed** is implemented by [chat](chat.md). It reads messages for MCP Events without marking anything read.[^core]
- `FilteredAfter` takes an `EventFilter` and returns a bounded page with a continuation flag. Readers
  continue from the returned cursor even when the page has no matches.[^core]
- `After(ctx, name string, kind Kind, after string, maxAge time.Duration, limit int) (msgs []Message, truncated bool, cursor string, err error)`
- An empty cursor means "now", so no messages come back. The returned cursor is the id of the newest message
  considered, in decimal.

**Chat** is implemented by [chat](chat.md). Methods that take a name return `ErrNoName` when the name is
empty.[^core]
- `SetName(ctx, want, seat string, rooms []string) (name string, in []string, err error)`: an empty `want`
  generates a name. `rooms` nil leaves the agent's rooms, an empty list leaves only `#all`, a list replaces them;
  `in` is the rooms in force, `#all` first.
- `NameForSeat(ctx, seat string) (string, error)`
- `Send(ctx, from string, to []string, text string) (demoted bool, err error)`: `to` is names, exactly one room
  (`#team`, joined if need be) or none for `#all`. `demoted` when an urgent room text was sent unmarked inside the
  sender's window.
- `Read(ctx, name string, n, skip int) ([]Message, error)`
- `SetDoing(ctx, name, doing string) (string, error)`
- `SetTopic(ctx, from, room, text string) (string, error)`: `room` `""` is `#all`.
- `Topic(ctx, name, room string) (Topic, error)`: `Machine` cleared when the setter is on name's machine, kept
  for no name; a zero `Topic` for a bad room name.
- `Who(ctx, prefix string) (seen []Seen, more int, err error)`: `#team` lists a room's members, `#` the rooms,
  each as `#team 7`.
- `HookEvent(ctx, name string, start bool) ([]Message, error)`: the topic of each of the agent's rooms comes
  first when `start` is true or it changed since the agent was shown it.
- `Reload(s Settings)`

```mermaid
classDiagram
  class Chat {
    <<interface>>
    +SetName()
    +NameForSeat()
    +Send()
    +Read()
    +SetDoing()
    +SetTopic()
    +Topic()
    +Who()
    +HookEvent()
    +Reload()
  }
  class Feed {
    <<interface>>
    +After()
    +FilteredAfter()
  }
  class Store {
    <<interface>>
    +UpsertAgent()
    +InsertRoom()
    +InsertPM()
    +UnreadPMs()
    +Prune()
    +Close()
  }
  class Bindings {
    <<interface>>
    +BindHookSession()
    +HookSessions()
    +PruneAgents()
    +ReleaseName()
  }
  class Tool {
    +Name
    +Description
    +InputSchema
    +Call()
  }
  class Session {
    +Name
    +Seat
    +Acting
    +HeldByOther()
    +Limit
  }
  Chat ..> Store : "chat.Service uses"
  Tool ..> Chat : "tools.All wraps"
  Tool ..> Session : "Call receives"
```

## Tests

`internal/core` has no test files. `grep -c '^func Test'` finds 0. The contract is exercised by the tests of
the packages that implement it.[^core]

[^core]: [internal/core/core.go](../../../internal/core/core.go)
[^reviews]: [internal/core/reviews.go](../../../internal/core/reviews.go)
[^policy]: [internal/core/policy.go](../../../internal/core/policy.go)
[^envelope]: [internal/core/envelope.go](../../../internal/core/envelope.go)
[^notices]: [internal/core/notices.go](../../../internal/core/notices.go)
[^agents]: [AGENTS.md](../../../AGENTS.md)
