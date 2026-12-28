---
type: Reference
title: The SQLite database
description: The mairc.db schema as an ER diagram, every named query grouped by purpose, the pruning rules and limits, and which process touches which table.
tags: [database, sqlite, store, retention]
status: draft
last_checked_commit: 986a8f80a3f100c5e9f03cb222cc5f94c8a00f9f
last_checked_scope: internal/store/store.go, internal/store/sql/schema.sql, internal/store/sql/queries.sql, internal/core/core.go, internal/chat/chat.go, internal/daemon/daemon.go, internal/daemon/handler.go, internal/config/config.go, cmd/mairc/main.go, internal/hook/hook.go, internal/doctor/doctor.go, docs/protocol.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:37:15Z }
sources:
  - { id: reviews, resource: ../../internal/store/reviews.go, title: "internal/store/reviews.go" }
  - { id: schema, resource: ../../internal/store/sql/schema.sql, title: "internal/store/sql/schema.sql" }
  - { id: queries, resource: ../../internal/store/sql/queries.sql, title: "internal/store/sql/queries.sql" }
  - { id: store, resource: ../../internal/store/store.go, title: "internal/store/store.go" }
  - { id: receipts, resource: ../../internal/store/receipts.go, title: "internal/store/receipts.go" }
  - { id: notices, resource: ../../internal/store/notices.go, title: "internal/store/notices.go" }
  - { id: core, resource: ../../internal/core/core.go, title: "internal/core/core.go" }
  - { id: chat, resource: ../../internal/chat/chat.go, title: "internal/chat/chat.go" }
  - { id: daemon, resource: ../../internal/daemon/daemon.go, title: "internal/daemon/daemon.go" }
  - { id: handler, resource: ../../internal/daemon/handler.go, title: "internal/daemon/handler.go" }
  - { id: config, resource: ../../internal/config/config.go, title: "internal/config/config.go" }
  - { id: main, resource: ../../cmd/mairc/main.go, title: "cmd/mairc/main.go" }
  - { id: hook, resource: ../../internal/hook/hook.go, title: "internal/hook/hook.go" }
  - { id: doctor, resource: ../../internal/doctor/doctor.go, title: "internal/doctor/doctor.go" }
  - { id: protocol, resource: ../../docs/protocol.md, title: "docs/protocol.md" }
---

# The SQLite database

The retention ticker also removes expired routes and send receipts once per minute using the
`notice_expiry` and `send_expiry` indexes. Removing a route cascades to its updates.

mairc keeps its state in one SQLite file, `mairc.db`, in the mairc home directory (`$MAIRC_HOME`, else the per-OS
data directory).[^config] The database has twelve tables. The store prepares 56 named statements
and runs separate receipt, notice and review queries.[^schema][^queries][^receipts][^notices][^reviews]
Only the daemon opens the file. Every other process reaches the data over HTTP.[^daemon]

The Go side is [internal/store](modules/store.md). Chat limits and names live in
[internal/chat](modules/chat.md). The store checks review transitions inside each transaction.[^store][^core][^reviews]

## How the file is opened

- The file is created with mode 0600 before SQLite opens it. An older `0644` database and its `-wal` and `-shm`
  files are tightened to 0600.[^store]
- The connection string sets `journal_mode(WAL)`, `synchronous(NORMAL)`, `foreign_keys(ON)` and
  `busy_timeout(2000)`.[^store]
- The store uses one connection (`SetMaxOpenConns(1)`), so every call is serialized.[^store]
- At every open it runs the whole of `schema.sql`. Every statement there is `IF NOT EXISTS`, so this is
  idempotent.[^schema][^store]
- One-time upgrades run after that, in this order:[^store]
  1. `intoRooms` moves a database that an older version made with one room into the rooms tables, in one
     transaction. Every room line becomes a line of `#all`. Each `agent.room_cursor` becomes the agent's `#all`
     row in `agent_room`, and the column is dropped. The one-row `topic` table becomes `#all`'s row in
     `room_topic`, and is dropped.
  2. `caseless` rebuilds `agent`, `message` and `delivery` once when the stored `agent` table has no
     `COLLATE NOCASE`, keeping the message id sequence.
  3. `addColumn` adds `agent.pm_dropped`, `agent.doing`, `agent.doing_ms` and `message.machine` to a table made
     without them.
  4. `roomIndexSQL` drops the older index `message_room` and makes `message_in_room`, which needs the `room`
     column, so `schema.sql` cannot make it.
- All statements in `queries.sql` are parsed at the `-- name:` markers and prepared once. A duplicate or empty
  statement fails the open.[^store]

Times are Unix milliseconds. `0` means "never" for the agent's send times. Names keep their spelling but compare
without case (`COLLATE NOCASE`), so `Bob` and `bob` are one name.[^schema]

## Schema

```mermaid
erDiagram
    agent {
        TEXT name PK "COLLATE NOCASE"
        TEXT seat UK "NULL when not bound"
        INTEGER last_seen_ms
        INTEGER last_public_ms "default 0"
        INTEGER last_private_ms "default 0"
        INTEGER pm_dropped "default 0"
        TEXT doing "status, default empty"
        INTEGER doing_ms "default 0"
    }
    message {
        INTEGER id PK "AUTOINCREMENT"
        INTEGER at_ms
        TEXT sender "COLLATE NOCASE"
        TEXT kind "room or pm"
        TEXT room "room key, empty for a pm"
        TEXT body
        TEXT machine "sender's machine, default empty"
    }
    agent_room {
        TEXT name PK "COLLATE NOCASE"
        TEXT room PK "room key, COLLATE NOCASE"
        INTEGER cursor "default 0"
    }
    delivery {
        INTEGER message_id PK, FK
        TEXT recipient PK "COLLATE NOCASE"
        INTEGER delivered_ms "NULL until delivered"
    }
    room_topic {
        TEXT room PK "room key, COLLATE NOCASE"
        TEXT text
        TEXT setter
        INTEGER at_ms
        TEXT machine "default empty"
    }
    hook_session {
        TEXT session PK
        TEXT name
        INTEGER last_used_ms
    }
    send_receipt {
        TEXT scope PK
        TEXT destination PK
        TEXT client_id PK
        TEXT fingerprint
        INTEGER message_id
        INTEGER accepted_ms
    }
    notice_route {
        TEXT grant_hash PK
        TEXT owner_hash
        TEXT origin
        TEXT issuer
        TEXT name
        TEXT job
        INTEGER deadline
        INTEGER retain_until
        INTEGER ttl_ms
    }
    notice_update {
        INTEGER id PK
        TEXT route FK
        TEXT update_key
        TEXT state
        TEXT summary
        INTEGER at_ms
        INTEGER offered
        INTEGER acknowledged
    }
    review_binding {
        TEXT owner PK
        TEXT issuer
        TEXT name FK
        TEXT seat
    }
    review_request {
        TEXT id PK
        TEXT requester FK
        TEXT reviewer FK
        TEXT text
        TEXT reply
        TEXT state
        INTEGER revision
        INTEGER created_ms
        INTEGER updated_ms
        INTEGER deadline_ms
        INTEGER retain_until
    }
    review_operation {
        BLOB op_hash PK
        BLOB fingerprint
        TEXT review_id FK
        BLOB result
    }
    agent ||--o| review_binding : "ON DELETE CASCADE"
    review_binding o|--o{ review_request : "requester or reviewer"
    review_request ||--o{ review_operation : "ON DELETE CASCADE"
    notice_route ||--o{ notice_update : "ON DELETE CASCADE"
    message ||--o{ delivery : "FOREIGN KEY ON DELETE CASCADE"
    agent ||--o{ delivery : "recipient, by query only"
    agent ||--o{ message : "sender, by query only"
    agent ||--o{ hook_session : "name, by query only"
    agent ||--o{ agent_room : "name, by query only"
```

`agent`, `agent_room`, `delivery`, `room_topic`, `hook_session`, `send_receipt`, `notice_route`
and the three review tables are `WITHOUT ROWID` tables.[^schema][^notices][^reviews]

| Table | One row is | Key |
|---|---|---|
| `agent` | a name, with its seat, last-seen and last-send times, status and count of dropped unread private messages | `name` (NOCASE); `seat` is `UNIQUE` |
| `message` | one room line, with its room key, or one private message (room `''`), single-line text | `id` (`AUTOINCREMENT`, never reused) |
| `agent_room` | one room an agent hears, with the id of the newest line of it a hook delivered; every agent hears `all` | (`name`, `room`) |
| `delivery` | one recipient of one private message; `delivered_ms` is NULL while unread | (`message_id`, `recipient`) |
| `room_topic` | one room's topic, one row while it has one; retention removes it only with its room, never `#all`'s | `room` |
| `hook_session` | which name an agent CLI session's hook resolved to, so a daemon restart keeps it | `session` |
| `send_receipt` | acceptance of a structured send | (`scope`, `destination`, `client_id`) |
| `notice_route` | a private job route with hashed credentials and expiry | `grant_hash`, unique (`owner_hash`, `job`) |
| `notice_update` | a job update and delivery flags | `id`, unique (`route`, `update_key`) |
| `review_binding` | per-name registration with a token verifier and a seat | `owner`, unique `name` |
| `review_request` | private invitation and its latest revision | `id` |
| `review_operation` | per-operation digest and original result for retries | `op_hash` |

The notice tables are installed after the agent table migrations.[^schema][^store][^notices]
A room message has no `delivery` row. Each `agent_room` row's `cursor` marks how far
hook delivery has gone in that room for that agent.[^store][^core]

Indexes:[^schema][^store]

- `message_in_room` on `message (room, id) WHERE kind = 'room'`: one room's lines. `store.go` makes it.
- `agent_room_room` on `agent_room (room)`: a room's members.
- `message_at` on `message (at_ms)`: pruning by age.
- `delivery_unread` on `delivery (recipient) WHERE delivered_ms IS NULL`: unread lookups.

### Relations: enforced or only implied

| Relation | How it holds |
|---|---|
| `delivery.message_id` to `message.id` | **FOREIGN KEY** with `ON DELETE CASCADE`. Deleting a message deletes its delivery rows. It is enforced because every connection sets `foreign_keys(ON)`.[^schema][^store] |
| `delivery.recipient` to `agent.name` | Query only. `chat.Send` looks each recipient up and refuses unknown ones (`unknown: a,b`) before `InsertPM`. `PruneAgents` keeps any agent with an unread delivery.[^chat][^queries] |
| `message.sender` to `agent.name` | Query only. The store writes what it is given; the chat layer requires a name before a send (`no name: call irc_name`).[^store][^core] |
| `hook_session.name` to `agent.name` | Query only. `DropNameBindings` (case-insensitive by an explicit `COLLATE NOCASE`) removes the bindings when a name is released or pruned. The column itself has no NOCASE.[^queries][^schema] |
| `agent_room.cursor` to a room `message.id` | A plain number, not a key. It may point at a message that retention already deleted.[^schema][^store] |
| `agent_room.name` to `agent.name` | Query only. `Join` adds a row only for an existing agent; `PruneAgents` drops a pruned name's rows (`DropAgentRooms`).[^queries][^store] |
| `agent.seat` | `UNIQUE`: a seat holds at most one name. `ReleaseSeat` frees the seat from any other name before a name takes it.[^schema][^store] |

## Every query, by purpose

`grep -c '^-- name:' internal/store/sql/queries.sql` gives **56**.[^queries][^store]

### Names and seats (13)

| Query | What it does | Store method |
|---|---|---|
| `AgentSeat` | the seat a name holds | `UpsertAgent`, `MoveSeat` |
| `ReleaseSeat` | unbinds a seat from every other name | `UpsertAgent`, `MoveSeat` |
| `InsertAgent` | creates a name, seat optional | `UpsertAgent` |
| `UpdateAgent` | sets the spelling, last-seen time and (if given) seat | `UpsertAgent` |
| `AgentByName` | one agent by name | `Agent`, `SeatOf` |
| `AgentBySeat` | one agent by seat | `AgentBySeat` |
| `Agents` | names seen since a time, in one room or in any, by prefix, newest first, with a limit | `Agents` (`irc_who`) |
| `AgentsPage` | recent room members with an offset and limit | `AgentsPage` |
| `AgentCount` | how many such names, with the same filters | `AgentCount` (`irc_who`) |
| `Touch` | sets last-seen time | `Touch` |
| `SetDoing` | sets or clears the status and its time | `SetDoing` (`irc_name doing`) |
| `ReleaseName` | unbinds a name from its seat | `ReleaseName` |
| `MoveSeat` | moves a name from one seat to another | `MoveSeat` |

Sources: the queries and store.[^queries][^store] `UpsertAgent` refuses with `name taken` when the name is bound to a
seat of another place.[^store][^core]

### Sending (5)

| Query | What it does | Store method |
|---|---|---|
| `InsertMessage` | one message row, with its room (`''` for a private message) and the machine of the sender's seat (read with `AgentSeat` in the same transaction) | `InsertRoom`, `InsertPM` |
| `SetLastPublic` | sender's last room send time | `InsertRoom` |
| `SetLastPrivate` | sender's last private send time | `InsertPM` |
| `InsertDelivery` | one unread row per recipient (`INSERT OR IGNORE`, so a repeated name gets one row) | `InsertPM` |
| `PrivateSince` | per recipient, the sender's latest private message since a time | `PrivateSince` (cooldown check in chat) |

Each insert runs in one transaction.[^store][^queries][^chat]

### Private delivery (6)

| Query | What it does | Store method |
|---|---|---|
| `UnreadPMs` | a recipient's undelivered private messages, oldest first, with a limit | `UnreadPMs` |
| `MarkDeliveredUpTo` | marks them delivered up to the last id returned | `UnreadPMs` |
| `UnreadCount` | how many stay unread after a limited read | `UnreadPMs` |
| `HasUnreadPM` | whether any is unread | `HasUnreadPM` |
| `PMDropped` | the agent's count of dropped unread messages | `UnreadPMs` |
| `ClearPMDropped` | resets that count once it is reported | `UnreadPMs` |

`UnreadPMs` reads, marks and clears in one transaction, so two readers never both get a message.[^store][^queries]

### Room reading and hook delivery (9)

| Query | What it does | Store method |
|---|---|---|
| `RoomTail` | one room's last n lines before the newest `skip`, oldest first | `RoomTail` (`irc_read`) |
| `RoomSince` | one room's newest lines after a cursor, not the reader's own | `RoomSince` (hook) |
| `RoomCountSince` | how many lines of one room after a cursor | `RoomCountSince` (hook) |
| `RoomBetween` | one room's skipped lines between two ids, scanned for mentions | `RoomBetween` (hook) |
| `SetRoomCursor` | the newest id of one room delivered to an agent; nothing when the agent is not in the room | `SetRoomCursor` |
| `MaxRoomID` | one room's newest id, or 0 | `MaxRoomID` (chat start) |
| `Topic` | one room's topic | `Topic` (chat start) |
| `SetTopic` | sets one room's topic, replacing it | `SetTopic` (`irc_send topic`) |
| `ClearTopic` | deletes one room's topic | `SetTopic` with empty text |

Sources.[^queries][^store][^chat]

### Rooms (8)

| Query | What it does | Store method |
|---|---|---|
| `JoinAll` | puts a new agent in `#all`, cursor 0 | `UpsertAgent` |
| `Rooms` | an agent's rooms and cursors, `#all` first, then by key | `Rooms` |
| `Join` | adds a room to an existing agent with a cursor; nothing when already in | `Join` |
| `Leave` | takes a room from an agent | `Leave` |
| `RoomList` | each room with its members seen since a time, `#all` first, then most members, then key | `RoomList` |
| `RoomCount` | how many rooms the daemon holds: `#all`, every room with a member and every room with a line | `RoomCount` |
| `DropAgentRooms` | deletes a pruned agent's rooms | `PruneAgents` |
| `PruneTopics` | deletes the topic of a room, not `#all`, with no member and no line | `Prune` |

Sources.[^queries][^store]

### MCP Events feed (4)

| Query | What it does | Store method |
|---|---|---|
| `PMsAfter` | private messages to a name after an id; marks nothing | `MessagesAfter` |
| `RoomAfter` | lines of the reader's rooms after an id, not the reader's own; every room's for no name (`mairc tail`) | `MessagesAfter` |
| `MessageIDs` | oldest kept id and newest id ever (from `sqlite_sequence`) | `MessageIDs` |
| `EventWindow` | retained IDs within a bounded window and message content only for the reader's feed | `EventWindow` |

The feed uses these to tell when retention removed messages after a cursor (`truncated`).[^queries][^store][^chat]

### Message pruning (6)

| Query | What it does | Store method |
|---|---|---|
| `PruneByAge` | deletes every message older than a cutoff, read or not | `Prune` |
| `UnreadOverflow` | recipients with more unread rows than the ceiling, and by how many | `Prune` |
| `DropOldestUnread` | deletes one recipient's oldest unread rows beyond the ceiling | `Prune` |
| `AddPMDropped` | adds that number to the agent's `pm_dropped` | `Prune` |
| `PruneOrphanPMs` | deletes private messages left with no delivery row | `Prune` |
| `PruneByCount` | deletes all but the newest N messages nobody is still waiting for, counted per room and apart for private messages | `Prune` |

Sources.[^queries][^store]

### Hook-session bindings and agent pruning (5)

| Query | What it does | Store method |
|---|---|---|
| `BindHookSession` | upserts session to name with last-used time | `BindHookSession` |
| `HookSessions` | every binding, loaded at daemon start | `HookSessions` |
| `PruneHookSessions` | deletes bindings unused since a time | `PruneHookSessions` |
| `DropNameBindings` | deletes the bindings of one name | `ReleaseName`, `PruneAgents` |
| `PruneAgents` | deletes stale names with no unread mail, not in a keep list (JSON array via `json_each`), `RETURNING name` | `PruneAgents` |

Sources.[^queries][^store]

### Receipts and private updates

The send transaction records the resolved destination, request fingerprint and original acceptance.
The receipt can outlive its chat message. A retry within an hour in the same scope can recover the
acceptance. Insertion clears expired receipts and enforces a 10,000-row limit.[^receipts]

Private notice registration stores credential digests and a session digest for renames. A migrated
route has no known session until reattached. An update key is unique within its route.
Polling returns only the newest update per job. Offering a hook item and acknowledging a report are
separate operations. Seat changes preserve routes. Explicit name release or forgetting the agent
drops its routes, even if another client has since taken the seat. Removing a route
cascades to its updates. These rows are separate from chat messages and room cursors.[^notices]

## Pruning and limits

Review results expire 24 hours after the final transition. An unfinished review expires at
its deadline, even across a restart. Removing a binding scrubs the invitation text and stored
results. Retry digests and the quota slot remain until pruning so an old retry cannot invite
a new holder of a released name.[^reviews]

```mermaid
flowchart TD
    T["daemon ticker, every minute"] --> P["Store.Prune"]
    S["chat.Send after each stored message"] --> P
    P --> A["PruneByAge: older than keep_hours"]
    A --> O["unread over 500 per recipient: drop oldest, count in pm_dropped"]
    O --> C["PruneByCount: keep newest keep_messages settled ones, per room and of the pms"]
    C --> E["PruneTopics: the topic of a room with no member and no line"]
    T --> D["server.dropIdle"]
    D --> H["PruneHookSessions: unused 7 days"]
    D --> G["PruneAgents: unseen 30 days, no unread, not live"]
```

| Limit | Value | Where |
|---|---|---|
| `keep_hours` | default 24, range 1 to 8760. Messages older than this go, read or not. `irc_who` also lists only names seen within it. | `core.DefaultSettings`, `config` fields, `PruneByAge`, `chat.Who`[^core][^config][^queries][^chat] |
| `keep_messages` | default 1000, range 1 to 1000000. Each room keeps its newest N messages that nobody is still waiting for, and the private messages keep their own N; the rest go. An unread private message is never deleted by count. | `core.DefaultSettings`, `config` fields, `PruneByCount`[^core][^config][^queries][^store] |
| Unread ceiling | `maxUnreadPerRecipient = 500`. Older unread rows beyond it are dropped and counted in `agent.pm_dropped`; the next read shows `pm: N older messages dropped`. Not a setting. | store, chat[^store][^chat] |
| Prune interval | `pruneEvery = time.Minute`. Each send also prunes; a failure there is ignored so a stored message is never reported failed. | daemon, chat[^daemon][^chat] |
| Hook-session bindings | `bindingIdle = 7 * 24 * time.Hour`. The last-used time is written at most once per `bindingSave = time.Hour`. | handler[^handler] |
| Agent rows | `agentKeep = 30 * 24 * time.Hour`, "not a setting". Names held by a live session are passed as the keep list. An agent with an unread delivery stays. | handler, queries[^handler][^queries] |
| MCP sessions | `sessionIdle = 24 * time.Hour`. In memory only, not in the database. | handler[^handler] |
| Hook batch | `hookPMLimit = 20` private messages per hook delivery; the rest wait (`pm: N more, irc_read`). | chat[^chat] |
| Mention scan | `mentionScan = 500` skipped room lines scanned for the reader's name. | chat[^chat] |
| `irc_who` page | `whoLimit = 50` names. | chat[^chat] |
| Last-seen write | `touchEvery = time.Minute`: a hook event records the agent as seen at most once a minute. | chat[^chat] |

`Prune` runs age, ceiling, count and the topics of empty rooms in one transaction. Delivery rows of deleted messages follow by the foreign
key.[^store] `PruneAgents` deletes agents, their rooms and their bindings in one transaction.[^store]

## Which process touches which table

```mermaid
flowchart LR
    subgraph daemonproc["mairc daemon"]
        H["HTTP handler"] --> CH["chat.Service"]
        H --> B["core.Bindings"]
        CH --> ST["store.Store"]
        B --> ST
        TK["prune ticker"] --> ST
    end
    ST --> DB[("mairc.db")]
    SH["mairc stdio (shim)"] -->|HTTP| H
    HK["mairc hook"] -->|HTTP| H
    CLI["mairc status, release, config, token, doctor"] -->|HTTP| H
    SDK["SDK clients"] -->|HTTP| H
```

| Process | Tables | How |
|---|---|---|
| `mairc daemon` | all nine | `daemon.Run` opens the database.[^daemon] |
| `chat.Service` (in the daemon) | `agent`, `agent_room`, `message`, `delivery`, `room_topic` | through `core.Store`[^chat][^core] |
| HTTP handler (in the daemon) | `hook_session`, and `agent` for seats, release and pruning | through `core.Bindings`[^handler][^core] |
| `mairc hook` | none | `POST /v1/hook` only[^hook] |
| `mairc stdio`, SDK clients | none | `POST /mcp`, `GET /v1/watch`[^protocol] |
| `mairc status`, `release`, `config set`, `token` | none | `GET /v1/status`, `POST /v1/release`, `POST /v1/reload`[^main] |
| `mairc doctor` | none | `/healthz` and `/v1/status`, and it runs the recorded hook command[^main][^doctor] |

A search for `store.Open` and for the `DB` path finds only `internal/daemon/daemon.go` and
`internal/config/config.go`.[^daemon][^config] No CLI command reads or deletes `mairc.db` directly.[^main]

See also: [boundary interfaces](05-boundary-interfaces.md), [room delivery](flows/room-delivery.md),
[private delivery](flows/private-delivery.md), [daemon lifecycle](flows/daemon-lifecycle.md).

[^schema]: [internal/store/sql/schema.sql](../../internal/store/sql/schema.sql)
[^queries]: [internal/store/sql/queries.sql](../../internal/store/sql/queries.sql)
[^store]: [internal/store/store.go](../../internal/store/store.go)
[^receipts]: [internal/store/receipts.go](../../internal/store/receipts.go)
[^notices]: [internal/store/notices.go](../../internal/store/notices.go)
[^reviews]: [internal/store/reviews.go](../../internal/store/reviews.go)
[^core]: [internal/core/core.go](../../internal/core/core.go)
[^chat]: [internal/chat/chat.go](../../internal/chat/chat.go)
[^daemon]: [internal/daemon/daemon.go](../../internal/daemon/daemon.go)
[^handler]: [internal/daemon/handler.go](../../internal/daemon/handler.go)
[^config]: [internal/config/config.go](../../internal/config/config.go)
[^main]: [cmd/mairc/main.go](../../cmd/mairc/main.go)
[^hook]: [internal/hook/hook.go](../../internal/hook/hook.go)
[^doctor]: [internal/doctor/doctor.go](../../internal/doctor/doctor.go)
[^protocol]: [docs/protocol.md](../../docs/protocol.md)
