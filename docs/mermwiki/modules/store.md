---
type: Module
title: internal/store
description: The SQLite store for chat, room membership, retry receipts, private notices and peer reviews.
tags: [store, sqlite, persistence, retention]
status: draft
last_checked_commit: 7267630de1cda770e42502180277824e87f007f8
last_checked_scope: internal/store/*.go, internal/store/sql/*.sql
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: store, resource: ../../../internal/store/store.go, title: "internal/store/store.go" }
  - { id: receipts, resource: ../../../internal/store/receipts.go, title: "internal/store/receipts.go" }
  - { id: notices, resource: ../../../internal/store/notices.go, title: "internal/store/notices.go" }
  - { id: reviews, resource: ../../../internal/store/reviews.go, title: "internal/store/reviews.go" }
  - { id: review-test, resource: ../../../internal/store/reviews_test.go, title: "internal/store/reviews_test.go" }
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
third-party dependency. The main SQL lives in `sql/schema.sql` and `sql/queries.sql`.
Receipt, notice and review operations include their own statements.[^store][^receipts][^notices][^reviews]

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
  2. `intoRooms()` moves, once, a database made with one room into the rooms tables: lines and cursors go to
     `#all`, the topic to `room_topic`. It runs before `caseless`, whose rebuild would drop `room_cursor`.
  3. `caseless()` rebuilds, once, an older schema whose name columns lacked `NOCASE`.
  4. `addColumn` adds `pm_dropped`, `doing` and `doing_ms` to an older `agent` table, and `machine` to an older
     `message` table.
  5. `roomIndexSQL` replaces the index `message_room` with `message_in_room`.
  6. The store installs private notice and review tables after the agent migrations.[^notices][^reviews]
  7. `parseQueries` splits `queries.sql` at each `-- name:` line, and every statement is prepared.
- `*Store` has the Store and Bindings methods listed on the [core page](core.md).[^core]

## Concurrency and limits

- The pool holds exactly one connection (`SetMaxOpenConns(1)`), so every method is serialized.[^store]
- Because there is only one connection, a `Rows` must be closed before the next statement runs. Otherwise the
  next statement would wait for a connection that never frees.[^store]
- `maxUnreadPerRecipient = 500` is the per-recipient ceiling on undelivered private messages.[^store]

## Schema

The database has twelve tables.[^schema][^store][^notices][^reviews]

| Table | Key columns |
|---|---|
| `agent` | `name` (NOCASE, primary key), `seat` (UNIQUE), `last_seen_ms`, `last_public_ms`, `last_private_ms`, `pm_dropped`, `doing` (the status, `''` for none) and `doing_ms`. It is `WITHOUT ROWID`. |
| `agent_room` | `name` and `room` (both NOCASE, the primary key), `cursor`: the rooms an agent hears and how far its hook got in each. A new agent gets `all`. |
| `message` | `id` (AUTOINCREMENT), `at_ms`, `sender` (NOCASE), `kind` (CHECK room or pm), `room` (the room key, `''` for a private message), `body`, `machine` (the sender's seat's machine when it sent, `''` for none) |
| `delivery` | `message_id` (foreign key, ON DELETE CASCADE), `recipient` (NOCASE), `delivered_ms` (NULL means unread). Primary key is (`message_id`, `recipient`). |
| `room_topic` | `room` (primary key), `text`, `setter`, `at_ms`, `machine`: a room's topic, one row while it has one. Pruning removes it with its room, never `#all`'s. |
| `hook_session` | `session` (primary key), `name`, `last_used_ms` |
| `send_receipt` | Session scope, resolved destination and client ID identify one acceptance. |
| `notice_route` | Grant digest, inbox digest, issuer, name, job and expiry. |
| `notice_update` | Ordered ID and unique pair of route and update key, with offered and acknowledged flags. |
| `review_binding` | Owner key digest, issuer, unique case-insensitive name and verified seat. |
| `review_request` | Random ID, two binding references, request and reply, state, revision, timestamps and retention limit. |
| `review_operation` | Digest of owner, issuer and operation ID, payload fingerprint, review ID and original response. |

Chat uses `message_in_room`, `message_at`, `agent_room_room` and `delivery_unread`. Expiry indexes cover
notices, receipts and reviews. The review tables also index both participants and the operation history
of each request.[^schema][^store][^notices][^reviews]

## Named queries

`queries.sql` holds 56 statements, each under a `-- name:` line.[^queries]

- **Agents:** AgentSeat, ReleaseSeat, InsertAgent, UpdateAgent, AgentByName, AgentBySeat, Agents, AgentCount,
  AgentsPage, Touch, SetDoing.
- **Sending:** InsertMessage, SetLastPublic, SetLastPrivate, InsertDelivery.
- **Private delivery:** UnreadPMs, MarkDeliveredUpTo, UnreadCount, HasUnreadPM.
- **Room lines and topics**, each for one room: RoomTail, RoomSince, RoomCountSince, RoomBetween, SetRoomCursor,
  MaxRoomID, Topic, SetTopic, ClearTopic.
- **Rooms:** JoinAll, Rooms, Join, Leave, RoomList, RoomCount, DropAgentRooms, PruneTopics.
- **Retention:** PruneByAge, PruneByCount, UnreadOverflow, DropOldestUnread, AddPMDropped, PMDropped,
  ClearPMDropped, PruneOrphanPMs.
- **Bindings:** BindHookSession, HookSessions, PruneHookSessions, PruneAgents, DropNameBindings, ReleaseName,
  MoveSeat.
- **Events and cooldown** include PrivateSince, PMsAfter, RoomAfter, MessageIDs and EventWindow.
  EventWindow returns just the ID for invisible messages so gaps can be distinguished from filtered traffic.

## Transactions

An explicit structured send records the accepted ID and fingerprint in the delivery transaction.
The retry window is one hour and the receipt table is capped at 10,000 rows.[^store][^receipts]

Private notices have their own transactions. Registration binds a job to an inbox. A poll returns
the latest update per job, up to eight jobs per page. Hook delivery marks each offered item once.
Reassigning a seat preserves the route for its original inbox key and bearer. Explicit name release
and agent deletion remove the route and its updates in the same transaction.[^notices][^store]

### Private reviews

`ApplyReview` checks a binding against the agent's name and seat inside the transaction. Only the same
owner and issuer can refresh that binding for the same name. A new invitation requires two distinct
bindings with current seats. Reusing a seat gives no access to existing reviews. Each side retains its
original credential requirement. A passive inbox or status check leaves chat delivery untouched.[^reviews]

An invitation starts pending at revision 1. The reviewer may decline or accept it. After accepting,
the reviewer can replace the reply with up to 20 progress updates before completing or failing the
review. The requester can cancel active work. Review endpoint responses and cancellations use the
current revision and check both parties' permissions. Only a newly committed invitation or response
spends send budget.[^reviews]

The task adapter uses a read-only binding check to verify the owner key and issuer. It can read
status and cancel a review as its original requester. Task cancellation checks both parties' current
permissions, updates active work in the same transaction as a review transition, and returns the
current review unchanged if it has already ended. It uses the stored revision and creates no
operation receipt. Task status and cancellation leave ordinary chat delivery untouched.[^reviews]

An identical retry with the same owner, issuer and operation ID returns the original response, even
after later changes. A changed payload conflicts. At the deadline an active review expires. The
store retains a terminal review for another 24 hours, measured from completion, cancellation,
decline, failure or expiry. Periodic pruning removes the request and its operation history.[^reviews][^notices]

Explicit release or deletion of either agent revokes the binding. The database removes both references
and clears the request, reply and saved responses. It keeps the operation digests until retention ends
so an old retry cannot address a new holder of the name. The limits are 4,096 bindings, 4,096 retained
requests including revoked entries, and 100 active reviews per participant across both roles.[^reviews][^store]

### Chat writes

The following diagram covers the chat transactions.[^store]

```mermaid
flowchart TD
  subgraph U["UpsertAgent"]
    U1["AgentSeat: the name's current seat"] --> U2{"existing seat, shared part differs?"}
    U2 -- yes --> U3["return ErrNameTaken"]
    U2 -- no --> U4["ReleaseSeat"] --> U5["InsertAgent and JoinAll, or UpdateAgent"]
  end
  subgraph R["UnreadPMs"]
    R1["PMDropped"] --> R2["UnreadPMs select"] --> R3["ClearPMDropped"] --> R4["MarkDeliveredUpTo"] --> R5["UnreadCount gives more"]
  end
  subgraph P["Prune"]
    P1["PruneByAge"] --> P2["dropOverflow"] --> P3["PruneByCount"] --> P5["PruneTopics"]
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
  3. `PruneByCount` keeps the newest `keepMessages` settled messages of each room, and as many private
     messages. It finds each room's cut by walking the index `message_in_room` from the newest line down (a room
     line has no delivery rows), the private messages' cut by offset, and deletes the settled messages below
     them; numbering every message with `ROW_NUMBER()` cost 4.8 ms a send (`mairc-zou`). A message is
     settled when it has no undelivered delivery row. A message someone has not yet read is never deleted by count.[^queries]
  4. `PruneTopics` deletes the topic of a room, never `#all`, that has no member and no line left.[^queries]

Other details:
- `PruneAgents` passes its `keep` list to SQL as a JSON array, and drops each pruned name's rooms.[^store]
- `MessagesAfter` with kind room and no name gives every room's lines, for `mairc tail`.[^queries]
- `ReleaseName` returns `core.ErrUnknown` when no agent has the name.[^store]

## Who calls it, what it calls

- Imports: [core](core.md), [identity](identity-and-names.md) (for `SharedSeat`) and `modernc.org/sqlite`.[^store]
- Importers: only [daemon](daemon.md). [chat](chat.md) reaches it through the `core.Store` interface.[^daemon]

## Tests

Tests use a temporary database or `OpenMemory`. The store suite covers upgrades, chat delivery
and retention. Unix tests check file modes.[^store-test][^private-test] Review tests cover
restart replay, racing transitions, deadline equality, quotas, budget refunds, policy changes
and revocation on release or deletion. Task tests cover requester authorization, expiry, repeated
cancellation and races with reviewer completion.[^review-test]

[^store]: [internal/store/store.go](../../../internal/store/store.go)
[^receipts]: [internal/store/receipts.go](../../../internal/store/receipts.go)
[^notices]: [internal/store/notices.go](../../../internal/store/notices.go)
[^reviews]: [internal/store/reviews.go](../../../internal/store/reviews.go)
[^review-test]: [internal/store/reviews_test.go](../../../internal/store/reviews_test.go)
[^schema]: [internal/store/sql/schema.sql](../../../internal/store/sql/schema.sql)
[^queries]: [internal/store/sql/queries.sql](../../../internal/store/sql/queries.sql)
[^core]: [internal/core/core.go](../../../internal/core/core.go)
[^store-test]: [internal/store/store_test.go](../../../internal/store/store_test.go)
[^private-test]: [internal/store/private_unix_test.go](../../../internal/store/private_unix_test.go)
[^daemon]: [internal/daemon/daemon.go](../../../internal/daemon/daemon.go)
