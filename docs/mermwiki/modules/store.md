---
type: Module
title: SQLite store
description: The SQLite store for chat, room membership, retry receipts, private notices and peer reviews.
tags: [store, sqlite, persistence, retention]
status: draft
last_checked_commit: 72eb9cd561733b192eed742edb5c443164f440a9
last_checked_scope: src/store.rs, src/coord/store.rs, src/core.rs, assets/sql, docs/protected-mail.md, docs/database-encryption.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: dbenc, resource: ../../database-encryption.md, title: "Database recovery" }
  - { id: mail, resource: ../../protected-mail.md, title: "Protected private mail" }
  - { id: fed-controls, resource: ../../federation/controls.md, title: "Federation limits" }
  - { id: paired-hubs, resource: ../../federation/paired-hubs.md, title: "Paired hub staging" }
  - { id: store, resource: ../../../src/store.rs, title: "src/store.rs" }
  - { id: receipts, resource: ../../../src/store.rs, title: "src/store.rs" }
  - { id: notices, resource: ../../../src/coord/store.rs, title: "src/coord/store.rs" }
  - { id: reviews, resource: ../../../src/coord/store.rs, title: "src/coord/store.rs" }
  - { id: review-test, resource: ../../../src/coord/store.rs, title: "src/coord/store.rs" }
  - { id: return-seat, resource: ../../../assets/sql/federation-bindings.sql, title: "Machine seat recovery" }
  - { id: schema, resource: ../../../assets/sql/schema.sql, title: "assets/sql/schema.sql" }
  - { id: queries, resource: ../../../assets/sql/queries.sql, title: "assets/sql/queries.sql" }
  - { id: core, resource: ../../../src/core.rs, title: "src/core.rs" }
  - { id: store-test, resource: ../../../src/store.rs, title: "src/store.rs" }
  - { id: private-test, resource: ../../../src/store.rs, title: "src/store.rs" }
  - { id: daemon, resource: ../../../src/daemon.rs, title: "src/daemon.rs" }
---

# SQLite store

## Database open and conversion

The rc14 client and daemon include SQLCipher. A new hub still creates a
plaintext database. The owner enables encryption separately while the
hub is stopped.[^dbenc]

The [format gate](../../../src/database.rs) runs before normal WAL configuration.
The macOS opener checks the expected system mapping for `/var` and `/tmp`
when they are links. SQLite still rejects a linked subdirectory inside a
profile. The optional codec supplies the data key before it reads the schema. A
missing or inconsistent key record fails closed. The [offline migration](../../../src/database/migration.rs)
verifies the complete schema, sequence counters and typed rows before
switching files. The size estimate reads an integer page size on plaintext
SQLite and parses decimal text on a keyed SQLCipher session. Preview a
rotation on an encrypted database to exercise the latter path. Use [the recovery guide](../../database-encryption.md)
if a conversion was interrupted. The [federation migration adapter](../../federation/recovery.md)
accepts complete optional schemas on plaintext databases. It refuses
SQLCipher key records and unresolved switch markers.
Unix tests check recovery from returned
errors and abrupt process exit at seven conversion boundaries for each
of enable, rotate and restore.[^store-test][^dbenc]

## Recovering a stopped hub

Keep `mairc.db` and its matching `mairc.db.cipher` together. `database export`
makes a verified, separately encrypted snapshot. `database restore` rekeys the
current database with the recovery credential. An interrupted switch with
`mairc.db.switch` requires `database resume`. Preserve side files and rehearse
on an isolated copy. Back up configuration and federation state separately.[^dbenc]

The [client vault backup](../../protected-mail.md#backup-and-device-recovery)
has its own recovery credential and restore approvals. The [database
rehearsal](../../database-encryption.md#verification-scope) also checks
that rekeying preserves two queued protected messages independently of
client vault recovery.[^mail][^dbenc]

## Legacy seat recovery

A recovery from an existing legacy seat stores a digest of the approved move. Changing that seat deletes the proof. A successful return writes a replay receipt in the same transaction. Agent inbox rows and room cursors keep their original owner.[^return-seat]

## Federation limits

The configured attribution budget applies to remote lines and sender notices together. The legacy local private batch limit remains unchanged.[^fed-controls]


## Paired private messages

Remote entries retain a verified origin and receiver-local expiry in a side table. Selecting exact IDs preserves skipped remote mail when a later local PM fits. Moving ownership invalidates the original owner’s access to outgoing status.[^paired-hubs]

## Responsibility

`src/store.rs` manages SQLite persistence for the hub. The bundled `rusqlite` driver opens the database and the store embeds the schema and named SQL assets. Coordination operations have additional statements in `src/coord/store.rs`.[^store][^notices][^reviews]

The daemon opens a file-backed hub at startup. The [database page](../04-database.md) contains the schema and query reference.[^daemon]

## Key types and functions

`Hub::open` opens the database, configures WAL, synchronous NORMAL, foreign keys and a two-second busy timeout, then applies chat and coordination migrations. A federation-enabled connection switches to synchronous FULL before serving requests.[^paired-hubs] On Unix the database and WAL side files are made private. Tests can create an in-memory hub.[^store]

Migrations move older single-room data, rebuild case-insensitive tables when needed, add missing columns, install the room index and migrate coordination tables. The named queries are parsed at their `-- name:` markers and cached.[^store][^queries]

## Concurrency and limits

The hub owns one SQLite connection. The daemon dispatcher serializes short hub operations and keeps socket waits outside the database worker. Undelivered private messages have a ceiling of 500 per recipient.[^core][^daemon][^store]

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
- **Private delivery:** UnreadPMs, MarkDelivered, UnreadCount, HasUnreadPM.
- **Room lines and topics**, each for one room: RoomTail, RoomSince, RoomCountSince, RoomBetween, SetRoomCursor,
  MaxRoomID, Topic, SetTopic, ClearTopic.
- **Rooms:** JoinAll, Rooms, Join, Leave, RoomList, RoomCount, DropAgentRooms, PruneTopics.
- **Retention:** PruneByAge, PruneByCount, UnreadOverflow, DropOldestUnread, AddPMDropped, PMDropped,
  ClearPMDropped, PruneOrphanPMs.
- **Bindings:** BindHookSession, HookSessions, PruneHookSessions, PruneAgents, DropNameBindings, ReleaseName,
  MoveSeat.
- **Events and cooldown** include PrivateSince, PMsAfter, RoomAfter, MessageIDs and EventWindow.
  EventWindow returns just the ID for invisible messages so gaps can be distinguished from filtered traffic.

## Reassigning a name

When an owner takes a previously unbound name, the same transaction drops
its old hook bindings. The dispatcher clears stale in-memory holders only
after commit. This keeps the previous owner's hook from consuming the next
owner's mail after a restart.[^queries]

## Transactions

An explicit structured send records the accepted ID and fingerprint in the delivery transaction.
The retry window is one hour and the receipt table is capped at 10,000 rows.[^store][^receipts]

Private notices have their own transactions. Registration binds a job to an inbox. A poll returns
the latest update per job, up to eight jobs per page. Hook delivery marks each offered item once.
Reassigning a seat preserves the route for its original inbox key and bearer. Explicit name release
and agent deletion remove the route and its updates in the same transaction.[^notices][^store]

### Private reviews

`apply_review` checks a binding against the agent's name and seat inside the transaction. Only the same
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
  subgraph U["db_upsert_agent"]
    U1["AgentSeat: the name's current seat"] --> U2{"existing seat, shared part differs?"}
    U2 -- yes --> U3["return ErrNameTaken"]
    U2 -- no --> U4["ReleaseSeat"] --> U5["InsertAgent and JoinAll, or UpdateAgent"]
  end
  subgraph R["db_unread_pms"]
    R1["PMDropped"] --> R2["UnreadPMs select"] --> R3["ClearPMDropped"] --> R4["MarkDelivered"] --> R5["UnreadCount gives more"]
  end
  subgraph P["prune"]
    P1["PruneByAge"] --> P2["drop_overflow"] --> P3["PruneByCount"] --> P5["PruneTopics"]
    P2 -.-> P4["UnreadOverflow, DropOldestUnread, AddPMDropped, PruneOrphanPMs"]
  end
```

- **db_upsert_agent.** A name already bound to a seat may move only within the same shared seat, compared with
  `shared_seat`. Otherwise the call returns `name taken`. A seat has one name, so taking a name
  in a seat first releases the seat's previous name (ReleaseSeat). The spelling given replaces the stored
  one.[^store]
- **db_unread_pms.** It reads the dropped counter, selects the unread messages, clears the counter, marks the
  messages delivered and counts what is left.[^store]
- **prune.** It runs in this order:[^store]
  1. Messages older than `keepHours` go.
  2. `drop_overflow` deletes the oldest unread private messages above the 500 ceiling. It adds their number to
     each recipient's `pm_dropped` and removes private messages left with no delivery.
  3. `PruneByCount` keeps the newest `keepMessages` settled messages of each room, and as many private
     messages. It finds each room's cut by walking the index `message_in_room` from the newest line down (a room
     line has no delivery rows), the private messages' cut by offset, and deletes the settled messages below
     them; numbering every message with `ROW_NUMBER()` cost 4.8 ms a send (`mairc-zou`). A message is
     settled when it has no undelivered delivery row. A message someone has not yet read is never deleted by count.[^queries]
  4. `PruneTopics` deletes the topic of a room, never `#all`, that has no member and no line left.[^queries]

Other details:
- `prune_agents` passes its `keep` list to SQL as a JSON array, and drops each pruned name's rooms.[^store]
- Reading room messages without a name gives every room's lines, for `mairc tail`.[^queries]
- Releasing a name returns `unknown` when no agent has it.[^store]

## Who calls it, what it calls

The [daemon](daemon.md) opens and owns the hub. Chat and coordination operations use its connection.[^daemon][^store][^notices]

## Tests

The store tests use temporary or in-memory databases and cover migrations, delivery, retention and receipts. Coordination tests cover notices and review transitions.[^store-test][^private-test][^review-test]

[^store]: [src/store.rs](../../../src/store.rs)
[^receipts]: [src/store.rs](../../../src/store.rs)
[^notices]: [src/coord/store.rs](../../../src/coord/store.rs)
[^reviews]: [src/coord/store.rs](../../../src/coord/store.rs)
[^review-test]: [src/coord/store.rs](../../../src/coord/store.rs)
[^schema]: [assets/sql/schema.sql](../../../assets/sql/schema.sql)
[^queries]: [assets/sql/queries.sql](../../../assets/sql/queries.sql)
[^core]: [src/core.rs](../../../src/core.rs)
[^store-test]: [src/store.rs](../../../src/store.rs)
[^private-test]: [src/store.rs](../../../src/store.rs)
[^daemon]: [src/daemon.rs](../../../src/daemon.rs)

[^paired-hubs]: [Paired hub staging](../../federation/paired-hubs.md)
[^fed-controls]: [Federation limits](../../federation/controls.md)
[^return-seat]: [Machine seat recovery](../../../assets/sql/federation-bindings.sql)
[^mail]: [Protected private mail](../../protected-mail.md)
[^dbenc]: [Database recovery](../../database-encryption.md)
