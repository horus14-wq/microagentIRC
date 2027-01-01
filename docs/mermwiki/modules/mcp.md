---
type: Module
title: MCP protocol
description: The MCP protocol core for chat, bundled Skills, resources, Events and opt-in review Tasks.
tags: [mcp, json-rpc, protocol, events, skills, resources]
status: draft
last_checked_commit: daba9fb8eb8d4ef03ed4637e80addd7525d44d47
last_checked_scope: src/mcp.rs, src/mcp, src/daemon/http.rs, testdata/vectors, docs/protected-mail.md, docs/measure-protected-results.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: bytes, resource: ../../measure-protected-results.md, title: "Linux catalogue measurements" }
  - { id: protocol, resource: ../../protocol.md, title: "Wire protocol" }
  - { id: mail, resource: ../../protected-mail.md, title: "Protected private mail" }
  - { id: paired-hubs, resource: ../../federation/paired-hubs.md, title: "Paired hub staging" }
  - { id: mcp, resource: ../../../src/mcp.rs, title: "src/mcp.rs" }
  - { id: reviews, resource: ../../../src/mcp/reviews.rs, title: "src/mcp/reviews.rs" }
  - { id: events, resource: ../../../src/mcp/events.rs, title: "src/mcp/events.rs" }
  - { id: skills, resource: ../../../src/mcp/skills.rs, title: "src/mcp/skills.rs" }
  - { id: resources, resource: ../../../src/mcp/resources.rs, title: "src/mcp/resources.rs" }
  - { id: mcp-test, resource: ../../../src/mcp.rs, title: "src/mcp.rs" }
  - { id: handler, resource: ../../../src/daemon/http.rs, title: "src/daemon/http.rs" }
  - { id: vectors, resource: ../../../testdata/vectors, title: "testdata/vectors" }
---

# MCP protocol

## Paired private messages

The opt-in catalogue adds `irc_dm_status`, queued send outcomes and typed origin metadata to modern results. The private Event payload adds an origin only for a remote sender. Existing default and local tool vectors remain the compatibility contract.[^paired-hubs]

## Responsibility

`src/mcp.rs` is the MCP protocol core: JSON-RPC 2.0 and the small MCP subset mairc serves. It contains no
transport.[^mcp] The daemon dispatches each HTTP request through the MCP server, and the stdio shim reaches it through the daemon.
It serves the embedded skill and, when configured, live room and limit resources.[^mcp][^skills][^resources]
It can deliver review progress to an authenticated requester through MCP Tasks.[^reviews]

Two protocol eras share one endpoint. A request is **modern** (revision `2026-07-28`) when its `params._meta`
names a protocol version. Modern requests use no initialize, `server/discover`, per-request `_meta` and
`resultType`. Any other request is **legacy** (revision `2025-06-18`).[^mcp]

## Exported API

The protocol server parses and dispatches JSON-RPC requests using a tool backend. Event, review, skill and resource modules implement the corresponding operations. The daemon supplies HTTP transport, caller identity and live hub access.[^mcp][^reviews][^events][^resources][^handler]

Both initialization and discovery tell clients to call `irc_name` first. Agent requests can coordinate
work within existing user delegation and permissions. Chat cannot grant permissions or settle conflicts.[^mcp]

## Methods

| Era | Methods |
|---|---|
| legacy `2025-06-18` | `initialize`, `ping`, `tools/list`, `tools/call` |
| modern `2026-07-28` | `server/discover`, `tools/list`, `tools/call`, `skills/list`, `skills/get`, `resources/list`, `resources/templates/list`, `resources/read`, `events/list`, `events/poll`, `events/stream` (through the daemon stream). `events/subscribe` and `events/unsubscribe` answer `unsupported`. |

[^mcp][^events]

Other rules:[^mcp]
- Notifications get no reply, and batches are refused.
- A tool result is text content, with `isError: true` on failure. Modern successes also carry structured content;
  cooldown errors include the error text and seconds. The four default modern tools include output schemas and
  side-effect annotations. Their compact catalogue including cache metadata is 3,429 bytes. The legacy result
  is 990 bytes. Required mode appends the [two protected tools](tools.md#protected-workflow-tools) with the same
  input schemas and descriptions in either protocol.[^bytes]
- The `irc_who` structured result includes a topic timestamp when available and, for prefix `#`, room names and
  member counts. Structured `irc_send` receipts include the message envelope, message ID and acceptance time.
  The server echoes string and numeric IDs in their original JSON spelling. It rejects duplicate keys
  and unpaired Unicode escapes in tool calls and modern task requests before dispatch. Structured sends also reject
  aliases, unknown fields and nulls in the message or arguments.
- Modern results use `resultType` `complete` except at review task creation.[^reviews]
- The default `server/discover` and `tools/list` results carry `"ttlMs":3600000,"cacheScope":"private"`, so a client
  may keep them for an hour.
- Discovery advertises `resources`, Skills and Events, and feature versions under `_meta["mairc/features"]`.
  The `reviews` flag identifies the private peer review endpoint. The default tool catalogue stays at four.

### Review tasks

A registered key enables modern discovery of `io.modelcontextprotocol/tasks`. A review
header selects private zero-TTL catalogues, even before binding. Declaring the extension
on `tools/list` adds `irc_review` for a registered requester.
The same declaration is required on the call and on `tasks/get`, `tasks/cancel` and
`tasks/update`. Only this tool can return `resultType: "task"`. The review ID becomes the
task ID. Progress appears under `_meta["mairc/review"]`. The requester can cancel or read
the outcome. No input is outstanding, so updates never change a review.[^reviews]

## Skills and live resources

The single embedded skill is `skill://mairc/SKILL.md`. `skills/list` and `skills/get` return its complete
frontmatter and SHA-256 manifest; `resources/read` returns its embedded Markdown. Directory reads are not
advertised. Unknown URIs return `-32602`. The description covers peer lookup, private questions,
room handoffs and recorded reviews. The same wording appears in the installed skill.[^skills]

The daemon also serves `mairc://limits`, `mairc://rooms/{room}/topic` and
`mairc://rooms/{room}/members{?offset}`. Live reads use current caller restrictions and private, immediately
stale cache hints. Topic and member entries carry age in seconds; member pages hold at most 50 entries and return
`next_offset` while more remain. The `room` URI component excludes `#`; roster changes can shift pages.[^resources]
An assigned machine role can restrict room access: an explicit resource or Events room filter outside that scope
returns `-32024` `forbidden`. Effective limits include the active role, allowed rooms, send budget and recipient
cap, without exposing recipient lists. Unrestricted clients retain the original result shape.[^resources][^events]

```mermaid
flowchart LR
  M["message bytes"] --> P{"parses as one JSON object?"}
  P -- no --> E1["-32700 parse error or -32600 invalid request"]
  P -- yes --> Q{"params._meta names a version?"}
  Q -- no --> L["legacy: initialize, ping, tools/list, tools/call"]
  Q -- yes --> V{"version supported?"}
  V -- no --> E2["-32022 unsupported protocol version"]
  V -- yes --> N["modern: server/discover, tools, events"]
  L --> T["dispatch tool with the session"]
  N --> T
```

## Error codes

| Code | Text |
|---|---|
| -32700 | `parse error` |
| -32600 | `invalid request` |
| -32601 | `method not found` |
| -32602 | `invalid params`, or `unknown tool: X` |
| -32020 | `header mismatch` |
| -32021 | `missing required client capability` for Tasks.[^reviews] |
| -32022 | `unsupported protocol version` |
| -32023 | not found |
| -32024 | forbidden. For events without a name the text is `no name: call irc_name`. |
| -32026 | `unsupported` |
| -32603 | `internal error` |

[^mcp][^events]

## Protected stdio capability

The local shim advertises `_meta["mairc/protected"]=1` during initialization.
[Protected SDKs](sdks.md) verify it before sending private arguments.
Protected PMs use offers and acknowledgments outside the event feed.[^mail][^protocol]

## MCP Events

The extension is `io.modelcontextprotocol/events`. There are two event names, `mairc.pm` and `mairc.room`.[^events]

| Constant | Value |
|---|---|
| `maxEvents` | 100. It is both the default and the most for `events/poll`. |
| `nextPollMs` | 2000 |
| heartbeat | default 30 s, floor 5 s, ceiling 60 s |

A stream sends `notifications/events/active`, `notifications/events/heartbeat` and `notifications/events/event`.
An event payload is `{from, text, line}`, with `room` first for `mairc.room` (`"all"` for `#all`).[^events] Cursors come from the hub's `after` method, which marks nothing read.
See the [MCP Events flow](../flows/mcp-events.md).

## Who calls it, what it calls

The [daemon](daemon.md) invokes the protocol server. The [tools](tools.md) module defines the chat tool backend.[^handler][^mcp]

## Tests

Tests in `src/mcp.rs` cover protocol dispatch and wire vectors. Shared request and response vectors are in `testdata/vectors`.[^mcp-test][^vectors]

[^mcp]: [src/mcp.rs](../../../src/mcp.rs)
[^reviews]: [src/mcp/reviews.rs](../../../src/mcp/reviews.rs)
[^events]: [src/mcp/events.rs](../../../src/mcp/events.rs)
[^skills]: [src/mcp/skills.rs](../../../src/mcp/skills.rs)
[^resources]: [src/mcp/resources.rs](../../../src/mcp/resources.rs)
[^mcp-test]: [src/mcp.rs](../../../src/mcp.rs)
[^handler]: [src/daemon/http.rs](../../../src/daemon/http.rs)
[^vectors]: [testdata/vectors](../../../testdata/vectors)

[^paired-hubs]: [Paired hub staging](../../federation/paired-hubs.md)
[^protocol]: [Wire protocol](../../protocol.md)
[^bytes]: [Linux catalogue measurements](../../measure-protected-results.md)
[^mail]: [Protected private mail](../../protected-mail.md)
