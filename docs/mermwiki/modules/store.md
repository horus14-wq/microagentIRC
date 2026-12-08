---
type: Module
title: internal/store
description: The SQLite implementation of core.Store and core.Bindings - one connection, 4 tables, 42 named queries, pruning with a per-recipient unread ceiling of 500.
tags: [store, sqlite, persistence, retention]
status: draft
last_checked_commit: 7777169a95999e62667214d65c80bab98a873e67
last_checked_scope: internal/store/*.go, internal/store/sql/*.sql
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: store, resource: ../../../internal/store/store.go, title: "internal/store/store.go" }
  - { id: schema, resource: ../../../internal/store/sql/schema.sql, title: "internal/store/sql/schema.sql" }
  - { id: queries, resource: ../../../internal/store/sql/queries.sql, title: "internal/store/sql/queries.sql" }
  - { id: core, resource: ../../../internal/core/core.go, title: "internal/core/core.go" }
  - { id: store-test, resource: ../../../internal/store/store_test.go, title: "internal/store/store_test.go" }
  - { id: private-test, resource: ../../../internal/store/private_unix_test.go, title: "internal/store/private_unix_test.go" }
  - { id: daemon, resource: ../../../internal/daemon/daemon.go, title: "internal/daemon/daemon.go" }
---

# internal/store

## Responsibility

`internal/store` keeps all of mairc's state in one SQLite file, `mairc.db`. It implements `core.Store` and
`core.Bindings`.[^store][^core] The driver is `modernc.org/sqlite`, which is pure Go and is the repository's only
third-party dependency. The SQL lives in two embedded files, `sql/schema.sql` and `sql/queries.sql`.[^store]

Only the daemon opens the store. It calls `store.Open` at startup.[^daemon] The column-level view, with an ER
diagram, is on the [database page](../04-database.md).

## Key types and functions

- `Open(path)` opens the file and turns it into a working store:[^store]
  - The DSN sets WAL journaling, `synchronous` NORMAL, `foreign_keys` ON and `busy_timeout` 2000 ms.
  - `ensurePrivate` makes the database file and its `-wal` and `-shm` files mode 0600.
  - `fileURI` builds the URI, with special handling for Windows paths.
- `OpenMemory()` opens an in-memory store for tests.[^store]
- At open, in this order:[^store]
  1. The schema is applied.
  2. `caseless()` rebuilds, once, an older schema whose name columns lacked `NOCASE`.
  3. `addColumn` adds `pm_dropped`, `doing` and `doing_ms` to an older `agent` table, and `machine` to an older
     `message` and `topic` table.
  4. `parseQueries` splits `queries.sql` at each `-- name:` line, and every statement is prepared.
- `*Store` has the Store and Bindings methods listed on the [core page](core.md).[^core]

## Concurrency and limits

- The pool holds exactly one connection (`SetMaxOpenConns(1)`), so every method is serialized.[^store]
- Because there is only one connection, a `Rows` must be closed before the next statement runs. Otherwise the
  next statement would wait for a connection that never frees.[^store]
- `maxUnreadPerRecipient = 500` is the per-recipient ceiling on undelivered private messages.[^store]

## Schema

There are 4 tables and 3 indexes.[^schema]

| Table | Key columns |
|---|---|
| `agent` | `name` (NOCASE, primary key), `seat` (UNIQUE), `last_seen_ms`, `last_public_ms`, `last_private_ms`, `room_cursor`, `pm_dropped`, `doing` (the status, `''` for none) and `doing_ms`. It is `WITHOUT ROWID`. |
| `message` | `id` (AUTOINCREMENT), `at_ms`, `sender` (NOCASE), `kind` (CHECK room or pm), `body`, `machine` (the sender's seat's machine when it sent, `''` for none) |
| `delivery` | `message_id` (foreign key, ON DELETE CASCADE), `recipient` (NOCASE), `delivered_ms` (NULL means unread). Primary key is (`message_id`, `recipient`). |
| `topic` | `id` (primary key, always 1), `text`, `setter`, `at_ms`, `machine`: the room's topic, one row while it has one. Pruning leaves it. |
| `hook_session` | `session` (primary key), `name`, `last_used_ms` |

The indexes are `message_room` (partial), `message_at` and `delivery_unread` (partial).[^schema]

## Named queries

`queries.sql` holds 42 statements, each under a `-- name:` line. By purpose:[^queries]

- **Agents:** AgentSeat, ReleaseSeat, InsertAgent, UpdateAgent, AgentByName, AgentBySeat, Agents, AgentCount,
  Touch.
- **Sending:** InsertMessage, SetLastPublic, SetLastPrivate, InsertDelivery.
- **Private delivery:** UnreadPMs, MarkDeliveredUpTo, UnreadCount, HasUnreadPM.
- **Room:** RoomTail, RoomSince, RoomCountSince, RoomBetween, SetRoomCursor, MaxRoomID, Topic, SetTopic.
- **Retention:** PruneByAge, PruneByCount, UnreadOverflow, DropOldestUnread, AddPMDropped, PMDropped,
  ClearPMDropped, PruneOrphanPMs.
- **Bindings:** BindHookSession, HookSessions, PruneHookSessions, PruneAgents, DropNameBindings, ReleaseName,
  MoveSeat.
- **Events and cooldown:** PrivateSince, PMsAfter, RoomAfter, MessageIDs.

## Transactions

Three methods run several statements in one transaction.[^store]

```mermaid
flowchart TD
  subgraph U["UpsertAgent"]
    U1["AgentSeat: the name's current seat"] --> U2{"existing seat, shared part differs?"}
    U2 -- yes --> U3["return ErrNameTaken"]
    U2 -- no --> U4["ReleaseSeat"] --> U5["InsertAgent or UpdateAgent"]
  end
  subgraph R["UnreadPMs"]
    R1["PMDropped"] --> R2["UnreadPMs select"] --> R3["ClearPMDropped"] --> R4["MarkDeliveredUpTo"] --> R5["UnreadCount gives more"]
  end
  subgraph P["Prune"]
    P1["PruneByAge"] --> P2["dropOverflow"] --> P3["PruneByCount"]
    P2 -.-> P4["UnreadOverflow, DropOldestUnread, AddPMDropped, PruneOrphanPMs"]
  end
```

- **UpsertAgent.** A name already bound to a seat may move only within the same shared seat, compared with
  `identity.SharedSeat`. Otherwise the call returns `core.ErrNameTaken`. A seat has one name, so taking a name
  in a seat first releases the seat's previous name (ReleaseSeat). The spelling given replaces the stored
  one.[^store]
- **UnreadPMs.** It reads the dropped counter, selects the unread messages, clears the counter, marks the
  messages delivered and counts what is left.[^store]
- **Prune.** It runs in this order:[^store]
  1. Messages older than `keepHours` go.
  2. `dropOverflow` deletes the oldest unread private messages above the 500 ceiling. It adds their number to
     each recipient's `pm_dropped` and removes private messages left with no delivery.
  3. `PruneByCount` keeps the newest `keepMessages` settled messages, using offset `keepMessages-1`. A message is
     settled when it has no undelivered delivery row. A message someone has not yet read is never deleted by
     count.[^queries]

Other details:
- `PruneAgents` passes its `keep` list to SQL as a JSON array.[^store]
- `ReleaseName` returns `core.ErrUnknown` when no agent has the name.[^store]

## Who calls it, what it calls

- Imports: [core](core.md), [identity](identity-and-names.md) (for `SharedSeat`) and `modernc.org/sqlite`.[^store]
- Importers: only [daemon](daemon.md). [chat](chat.md) reaches it through the `core.Store` interface.[^daemon]

## Tests

There are 24 test functions and 2 benchmarks, counted with `grep -cE '^func (Test|Benchmark)'`:[^store-test][^private-test]

- `store_test.go` has 23 tests plus `BenchmarkInsertRoom` and `BenchmarkHasUnreadPM`.
- `private_unix_test.go` has 1 test, built only on unix, that checks the 0600 file modes.

Tests use a temporary database or `OpenMemory`.[^store-test]

[^store]: [internal/store/store.go](../../../internal/store/store.go)
[^schema]: [internal/store/sql/schema.sql](../../../internal/store/sql/schema.sql)
[^queries]: [internal/store/sql/queries.sql](../../../internal/store/sql/queries.sql)
[^core]: [internal/core/core.go](../../../internal/core/core.go)
[^store-test]: [internal/store/store_test.go](../../../internal/store/store_test.go)
[^private-test]: [internal/store/private_unix_test.go](../../../internal/store/private_unix_test.go)
[^daemon]: [internal/daemon/daemon.go](../../../internal/daemon/daemon.go)
