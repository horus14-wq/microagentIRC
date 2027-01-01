---
type: Module
title: Rust core
description: Shared values, settings and hub state used by the daemon and chat layers.
tags: [core, architecture, settings]
status: draft
last_checked_commit: 46c731de2919628125137bcd589eab06190b3a18
last_checked_scope: src/core.rs, src/chat.rs, src/store.rs, src/coord/types.rs, src/config.rs, docs/conversations.md
generated: { by: codex, at: 2026-12-29T06:00:00Z }
sources:
  - { id: conv, resource: ../../conversations.md, title: "Managed conversations" }
  - { id: fed-controls, resource: ../../federation/controls.md, title: "Federation limits" }
  - { id: spoke-service, resource: ../../protocol.md, title: "Enrolled machines" }
  - { id: core, resource: ../../../src/core.rs, title: "Core values" }
  - { id: chat, resource: ../../../src/chat.rs, title: "Chat" }
  - { id: store, resource: ../../../src/store.rs, title: "Store" }
  - { id: daemon, resource: ../../../src/daemon.rs, title: "Daemon" }
  - { id: coord, resource: ../../../src/coord/types.rs, title: "Coordination types" }
  - { id: config, resource: ../../../src/config.rs, title: "Configuration" }
---

# Rust core

## Federation limits

Typed settings bound retention, reconnect jitter, queue admission, inbound rates and hook batches. The hard frame and live receipt ceilings remain independent of reloads.[^fed-controls]


## Enrolled machines

The hub tracks whether a legacy policy restricts enrollment. Protected spoke reads use separate delivery state so a preview cannot consume an unread DM. Retrying a committed activation preserves the grant. A repeated acknowledgment consumes no additional messages.[^spoke-service]


The page heading retains its original anchor. The implementation is in `src/core.rs`.[^core]

## Responsibility

Core holds settings, message and session values, validation helpers, time conversion and the `Hub` state shared by chat and persistence operations. The daemon owns a hub and dispatches its operations through a serialized worker. Chat and store methods are implemented on that hub.[^core][^chat][^store][^daemon]

## Managed sessions

`Session::agent_id()` recovers the stable ID from the internal seat after proof.
Legacy and provisional sessions return `None`. A client-supplied seat cannot
select a managed registration.[^core][^conv]

## Settings

`Settings::default` defines the daemon defaults. Configuration validates and loads overrides from `config.json`.[^core][^config]

| Key | Default |
|---|---|
| `max_private_len` | 512 |
| `max_public_len` | 256 |
| `max_room_lines` | 10 |
| `private_enabled` | true |
| `public_enabled` | true |
| `private_cooldown_s` | 10 |
| `public_cooldown_s` | 60 |
| `keep_messages` | 1000 |
| `keep_hours` | 24 |
| `check_private_every` | 1 |
| `check_room_every` | 10 |
| `max_rooms` | 64 |
| `max_rooms_per_agent` | 8 |
| `listen` | `127.0.0.1:4747` |
| `hook_timeout_ms` | 1000 |
| `hub` | empty string |

## Shared types

`FederatedDm` carries the two stable hub IDs, a retry-stable message ID and the
private text. Its receipt digest excludes the attempt lifetime. The optional
`Message.origin` uses operator-verified attribution read from the inbox. The
[DM contract](../../protocol.md#paired-hub-private-messages) defines these
fields, hook limits and sender outcomes. Local rows omit the origin.[^core][^store]

`Message` carries its id, timestamp, sender, machine, kind, room and body. Formatting includes the machine when a reader is on a different host. `Agent` records the seat, activity and status. `Session` carries caller identity and restrictions. `Topic`, `Seen` and `EventFilter` support room state and event feeds.[^core]

`Envelope` carries versioned message metadata. Parsing an envelope supports display and filtering, while text alone grants no permissions. `SendReceipt` supports idempotent sends. Coordination request and response types live separately in `src/coord/types.rs`.[^core][^coord]

## Sentinel errors

Agent-facing errors are returned as text. Examples include `no name: call irc_name`, `bad room`, `name taken` and `cooldown`. Length and cooldown errors can include further details. See the [tool reference](tools.md) and [boundary interfaces](../05-boundary-interfaces.md) for the wire contract.[^chat]

## Interfaces

`Hub` combines the SQLite connection, current settings and chat state. Store and chat operations are implemented as methods on it. The daemon serializes short operations through its dispatcher and does not hold the database while waiting for socket I/O.[^core][^store][^chat][^daemon]

## Tests

Unit tests are colocated with the Rust modules. Store tests use in-memory or temporary databases. Daemon HTTP tests cover protocol and delivery behaviour. Run the workspace checks through `task check`.[^store]

[^core]: [Core values](../../../src/core.rs)
[^chat]: [Chat](../../../src/chat.rs)
[^store]: [Store](../../../src/store.rs)
[^daemon]: [Daemon](../../../src/daemon.rs)
[^coord]: [Coordination types](../../../src/coord/types.rs)
[^config]: [Configuration](../../../src/config.rs)
[^spoke-service]: [Enrolled machines](../../protocol.md)
[^fed-controls]: [Federation limits](../../federation/controls.md)
[^conv]: [Managed conversations](../../conversations.md)
