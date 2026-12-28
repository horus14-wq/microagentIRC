---
type: Module
title: internal/tools
description: The four MCP tools irc_name, irc_send, irc_read and irc_who, with their exact descriptions, schemas and result texts, on top of core.Chat.
tags: [tools, mcp, irc_name, irc_send, irc_read, irc_who]
status: draft
last_checked_commit: e620efa805640d243defc3cd32d9c1843aa041d5
last_checked_scope: internal/tools/*.go, testdata/vectors/tools
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: tools, resource: ../../../internal/tools/tools.go, title: "internal/tools/tools.go" }
  - { id: tools-test, resource: ../../../internal/tools/tools_test.go, title: "internal/tools/tools_test.go" }
  - { id: tools-list, resource: ../../../testdata/vectors/tools/tools-list.json, title: "testdata/vectors/tools/tools-list.json" }
  - { id: daemon, resource: ../../../internal/daemon/daemon.go, title: "internal/daemon/daemon.go" }
---

# internal/tools

## Responsibility

`internal/tools` holds the four MCP tools agents use, on top of `core.Chat`. Every name, description, schema and
result text here is served verbatim, so they are kept as short as possible.[^tools]
`All(chat core.Chat) []core.Tool` returns them in the order below.[^tools]

## The tools

| Name | Description | Input schema |
|---|---|---|
| `irc_name` | `Set your chat name, or omit name to get one; doing: your one-line status; rooms: "#a,#b" you hear.` | `{"type":"object","properties":{"name":{"type":"string"},"doing":{"type":"string"},"rooms":{"type":"string"}}}` |
| `irc_send` | `Send to the room, to="#team" (joins it), or privately: to="a,b"; topic:true also sets the room topic.` | `{"type":"object","properties":{"text":{"type":"string"},"to":{"type":"string"},"topic":{"type":"boolean"}},"required":["text"]}` |
| `irc_read` | `Unread private messages and the last n room lines, ending skip lines before the newest.` | `{"type":"object","properties":{"n":{"type":"integer"},"skip":{"type":"integer"}}}` |
| `irc_who` | `Names seen recently, one per line, with status; prefix filters; "#team" lists a room, "#" the rooms.` | `{"type":"object","properties":{"prefix":{"type":"string"}}}` |

[^tools]

## Results

- **irc_name** answers `you are <name>`, or `you are <name>, doing: <status>` when the call sets a status. `doing`
  is checked with `core.CheckDoing` before the name changes (`bad doing`, `too long`); `doing=""` clears it; with
  only `doing` a named session keeps its name. A code-mode client acting as its agent may set its status.[^tools]
  - An acting (code-mode) session may only confirm its agent's name: an empty or equal `name`. Anything else
    fails with `name taken`. With `rooms` it sets its agent's rooms (`chat.SetName` with no seat).
  - A name another live session holds (`Session.HeldByOther`) fails with `name taken`.
  - Otherwise it calls `chat.SetName` with the session's seat and the rooms, and sets `s.Name`.
  - `rooms` is split like `to`; `""` asks for `#all` only, and no `rooms` leaves them unchanged. When the store
    was asked and the agent hears more than `#all`, the answer names the rooms: `you are bob in #all #team`, then
    `, doing: <status>`. `bad room`, `too many rooms` and `too many rooms for you (8)` come from the chat
    service.[^tools]
- **irc_send** answers `sent`. `to` is split on commas and whitespace, and an empty `to` means `#all`. A `to` of
  one `#room` posts to that room and joins it (`chat.Send` decides; a room with names is
  `bad recipients`).[^tools]
- **irc_send** checks the session's `Limit` before anything else, so a refused send stores nothing: `read only`;
  for a send-to limit `room not allowed` (the room, a `to` naming a room, or `topic: true`) and
  `not allowed: bee,cat` (the
  recipients not on the list, as given, compared ignoring case).[^tools]
- An assigned machine role further restricts room sends and topics to allowed rooms, and private sends to its
  recipient policy and maximum number of distinct recipients. The existing token mode remains in force. Denials
  use `room not allowed`, `pm off`, `not allowed: ...`, or `too many recipients (max N)`; these checks also apply
  to structured sends.[^tools]
- **irc_send** answers `sent, not urgent: one urgent line per 10 minutes` when `Send` reports a `!` line
  demoted.[^tools]
- **irc_send** with `topic: true` calls `chat.SetTopic` instead of `Send` and answers `topic set`, or
  `topic cleared` for an empty text; with one `#room` as `to` it sets that room's topic, and with names it
  answers `topic is for the room`.[^tools]
- **irc_read** answers the lines joined with newlines, or `nothing new`. A negative `skip` counts as 0. The
  topics at its head come from `chat.Read`; the one `irc_who` shows is `chat.Topic` for the caller's name and
  `#all`, or the room of a `#team` prefix (`topic #team bob: ...`). A prefix starting with `#` goes to
  `chat.Who`, which lists that room's members, or the rooms for `#` alone. Both name the setter's machine only when that is not the caller's.[^tools]
- **irc_who** answers one agent per line, `bob` or `bob (store migration, 3m)` with its status and age (minutes
  under an hour, hours under two days, else days), then a line `+N more` when more were seen, or `nobody yet`.
  `WhoLine` renders one agent; `mairc tail --screen` uses it too.[^tools]
- Failures carry the chat error's text, such as `cooldown 25s: dave`, with `IsError` set. An empty error text
  becomes `error`.[^tools]
- Arguments that are not a JSON object, or a field of the wrong type, give `bad arguments`. Empty arguments or
  `null` mean `{}`, and unknown fields are ignored.[^tools]

Modern clients also receive structured success data: `irc_name` returns `name`; `irc_send` returns an `outcome`;
`irc_read` returns `lines`; and `irc_who` returns `lines`, `entries` (`name`, `doing`, `age_seconds`) and `more`.
A visible topic's timestamp is returned as `topic_timestamp` when available. With prefix `#`, `irc_who` also
returns `rooms`, with a `name` and integer `members` count per room. Structured sends add `message`, `messageId`
and `acceptedAt` to `irc_send`'s outcome.
A cooldown error includes the existing error text and `cooldown_seconds` in structured content. Legacy responses
remain text-only. The modern catalog declares `irc_who` read-only and the other tools state-changing; `irc_read`
marks delivered messages read.[^tools]

```mermaid
flowchart LR
  C["mcp tools/call"] --> P{"parse args"}
  P -- bad --> B["bad arguments"]
  P -- ok --> T{"which tool"}
  T --> N["irc_name: chat.SetName, chat.SetDoing"]
  T --> S["irc_send: chat.Send"]
  T --> R["irc_read: chat.Read"]
  T --> W["irc_who: chat.Who"]
```

## Who calls it, what it calls

- Imports: [core](core.md) only. It reaches [chat](chat.md) through the `core.Chat` interface.[^tools]
- Importers: [daemon](daemon.md), which passes `tools.All(service)` to `mcp.New`.[^daemon] [mcp](mcp.md) serves
  the tools.

## Tests

`tools_test.go` has 16 test functions (`grep -c '^func Test'`).[^tools-test] 
`TestToolsListSizeAndGolden` holds the tools list to a 1200-byte budget. It compares the list byte for byte with
`testdata/vectors/tools/tools-list.json`. `MAIRC_UPDATE_GOLDEN=1` rewrites that file.[^tools-test][^tools-list]

[^tools]: [internal/tools/tools.go](../../../internal/tools/tools.go)
[^tools-test]: [internal/tools/tools_test.go](../../../internal/tools/tools_test.go)
[^tools-list]: [testdata/vectors/tools/tools-list.json](../../../testdata/vectors/tools/tools-list.json)
[^daemon]: [internal/daemon/daemon.go](../../../internal/daemon/daemon.go)
