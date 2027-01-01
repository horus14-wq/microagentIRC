---
type: Reference
title: The SQLite database
description: The mairc.db schema as an ER diagram, every named query grouped by purpose, the pruning rules and limits, and which process touches which table.
tags: [database, sqlite, store, retention]
status: draft
last_checked_commit: be8ac41084a695883ddd3f87c9db1b9012b56c5b
last_checked_scope: src/store.rs, src/coord/store.rs, assets/sql, src/core.rs, src/chat.rs, src/daemon, docs/protocol.md, docs/conversations.md, docs/protected-workflows.md, assets/sql/identity-v1.sql, assets/sql/protected-v1.sql, docs/database-encryption.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:37:15Z }
sources:
  - { id: db-safety, resource: ../database-encryption.md, title: "Database conversion and recovery" }
  - { id: pmsql, resource: ../../assets/sql/protected-v1.sql, title: "Envelope schema" }
  - { id: idsql, resource: ../../assets/sql/identity-v1.sql, title: "Identity schema" }
  - { id: work, resource: ../protected-workflows.md, title: "Protected reviews and notices" }
  - { id: conv, resource: ../conversations.md, title: "Managed conversations" }
  - { id: spoke-service, resource: ../protocol.md, title: "Enrolled machines" }
  - { id: paired-hubs, resource: ../federation/paired-hubs.md, title: "Paired hub staging" }
  - { id: reviews, resource: ../../src/coord/store.rs, title: "src/coord/store.rs" }
  - { id: schema, resource: ../../assets/sql/schema.sql, title: "assets/sql/schema.sql" }
  - { id: queries, resource: ../../assets/sql/queries.sql, title: "assets/sql/queries.sql" }
  - { id: store, resource: ../../src/store.rs, title: "src/store.rs" }
  - { id: receipts, resource: ../../src/store.rs, title: "src/store.rs" }
  - { id: notices, resource: ../../src/coord/store.rs, title: "src/coord/store.rs" }
  - { id: core, resource: ../../src/core.rs, title: "src/core.rs" }
  - { id: chat, resource: ../../src/chat.rs, title: "src/chat.rs" }
  - { id: daemon, resource: ../../src/daemon.rs, title: "src/daemon.rs" }
  - { id: handler, resource: ../../src/daemon/http.rs, title: "src/daemon/http.rs" }
  - { id: config, resource: ../../src/config.rs, title: "src/config.rs" }
  - { id: main, resource: ../../src/lib.rs, title: "src/lib.rs" }
  - { id: hook, resource: ../../src/hook.rs, title: "src/hook.rs" }
  - { id: doctor, resource: ../../src/doctor.rs, title: "src/doctor.rs" }
  - { id: protocol, resource: ../../docs/protocol.md, title: "docs/protocol.md" }
---

# The SQLite database

## Managed ownership and protected queues

First managed initialization creates `conversation_hub_v1` for the hub ID and
`conversation_v1` for proof registrations.
`conversation_identity_v1` maps names to stable IDs, including legacy rows.
Sender and recipient indexes track ordinary PM ownership across renames.
Triggers guard managed seats. Adoption requires [offline approval](../conversations.md#migrate-a-local-legacy-name).[^idsql][^conv]

The base diagram below omits `protected_mail_v1`. Its unique source hub, sender and
message ID identify a retry. A digest survives acknowledgment. The recipient
references a registration, and the row tracks expiry, lease and delivery state.
Protected workflows instead store sealed fields in coordination records.[^pmsql][^work]

## Optional encrypted storage

The [database open path](../../src/database.rs) checks the database header,
key record, sidecars and interrupted switch marker before SQLite can create
a file. On macOS the opener resolves only the expected `/tmp` and `/var`
root aliases before asking SQLite to reject links in the remaining path.
[Offline conversion](../database-encryption.md) makes a protected
backup, verifies the new copy and journals the switch. The daemon and the
offline commands share one home lock. Encryption at rest covers the database
and its WAL. It leaves bearer files, logs and client-side material outside
that protection.[^db-safety]

In the [Linux low-space trial](../database-encryption.md#linux-low-space-and-interrupted-backup-trial),
interruption during the backup left a partial directory and no switch
marker. Status still selected the previous database. Check the outcome and
rehearse restore before treating any export as complete.[^db-safety]

## Enrolled machines

Machine grants, scoped seat bindings and delivery offers have their own additive tables. SQLite stays on the hub. A spoke retains keys and its verified address locally, plus a volatile delivery cache.[^spoke-service]


The retention ticker also removes expired routes and send receipts once per minute using the
`notice_expiry` and `send_expiry` indexes. Removing a route cascades to its updates.

The hub keeps chat state in one SQLite file, `mairc.db`, in the mairc home directory (`$MAIRC_HOME`, else the per-OS
data directory).[^config] Additional tables depend on enabled features. The store prepares named statements
and runs separate receipt, notice and review queries.[^schema][^queries][^receipts][^notices][^reviews]
Chat clients reach data through the daemon. Offline owner operations open a stopped home directly.[^daemon]

The [store module](modules/store.md) owns persistence. Chat limits and names live in
[chat](modules/chat.md). The store checks review transitions inside each transaction.[^store][^core][^reviews]

## Paired private messages

The optional pair registry, owner-bound outbox, failure notices and receipt tables are additive. `federation_message` gives an inbound PM its verified origin and receiver-local expiry. A receipt survives PM deletion to prevent replay. An empty side table lets older local profiles keep their existing PM rows.[^paired-hubs]

## How the file is opened

- The file is created with mode 0600 before SQLite opens it. An older `0644` database and its `-wal` and `-shm`
  files are tightened to 0600.[^store]
- The connection sets `journal_mode(WAL)`, `synchronous(NORMAL)`, `foreign_keys(ON)` and
  `busy_timeout(2000)`.[^store]
- The hub owns one SQLite connection. The daemon dispatcher serializes short hub operations.[^store]
- At every open it runs the whole of `schema.sql`. Every statement there is `IF NOT EXISTS`, so this is
  idempotent.[^schema][^store]
- One-time upgrades run after that, in this order:[^store]
  1. `into_rooms` moves a database that an older version made with one room into the rooms tables, in one
     transaction. Every room line becomes a line of `#all`. Each `agent.room_cursor` becomes the agent's `#all`
     row in `agent_room`, and the column is dropped. The one-row `topic` table becomes `#all`'s row in
     `room_topic`, and is dropped.
  2. `caseless` rebuilds `agent`, `message` and `delivery` once when the stored `agent` table has no
     `COLLATE NOCASE`, keeping the message id sequence.
  3. `add_column` adds `agent.pm_dropped`, `agent.doing`, `agent.doing_ms` and `message.machine` to a table made
     without them.
  4. `ROOM_INDEX_SQL` drops the older index `message_room` and makes `message_in_room`, which needs the `room`
     column, so `schema.sql` cannot make it.
- The named statements in `queries.sql` are parsed at the `-- name:` markers and cached. An empty or duplicate statement is rejected.[^store]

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

- `message_in_room` on `message (room, id) WHERE kind = 'room'`: one room's lines. The store migration makes it.
- `agent_room_room` on `agent_room (room)`: a room's members.
- `message_at` on `message (at_ms)`: pruning by age.
- `delivery_unread` on `delivery (recipient) WHERE delivered_ms IS NULL`: unread lookups.

### Relations: enforced or only implied

| Relation | How it holds |
|---|---|
| `delivery.message_id` to `message.id` | **FOREIGN KEY** with `ON DELETE CASCADE`. Deleting a message deletes its delivery rows. It is enforced because every connection sets `foreign_keys(ON)`.[^schema][^store] |
| `delivery.recipient` to `agent.name` | Query only. The chat service checks each recipient and refuses unknown ones (`unknown: a,b`) before storing a private message. `PruneAgents` keeps any agent with an unread delivery.[^chat][^queries] |
| `message.sender` to `agent.name` | Query only. The store writes what it is given; the chat layer requires a name before a send (`no name: call irc_name`).[^store][^core] |
| `hook_session.name` to `agent.name` | Query only. `DropNameBindings` (case-insensitive by an explicit `COLLATE NOCASE`) removes the bindings when a name is released or pruned. The column itself has no NOCASE.[^queries][^schema] |
| `agent_room.cursor` to a room `message.id` | A plain number, not a key. It may point at a message that retention already deleted.[^schema][^store] |
| `agent_room.name` to `agent.name` | Query only. `Join` adds a row only for an existing agent; `PruneAgents` drops a pruned name's rows (`DropAgentRooms`).[^queries][^store] |
| `agent.seat` | `UNIQUE`: a seat holds at most one name. `ReleaseSeat` frees the seat from any other name before a name takes it.[^schema][^store] |

## Base queries by purpose

`grep -c '^-- name:' assets/sql/queries.sql` gives **56**.[^queries][^store]

### Names and seats (13)

| Query | What it does |
|---|---|
| `AgentSeat` | the seat a name holds |
| `ReleaseSeat` | unbinds a seat from every other name |
| `InsertAgent` | creates a name, seat optional |
| `UpdateAgent` | sets the spelling, last-seen time and (if given) seat |
| `AgentByName` | one agent by name |
| `AgentBySeat` | one agent by seat |
| `Agents` | names seen since a time, in one room or in any, by prefix, newest first, with a limit |
| `AgentsPage` | recent room members with an offset and limit |
| `AgentCount` | how many such names, with the same filters |
| `Touch` | sets last-seen time |
| `SetDoing` | sets or clears the status and its time |
| `ReleaseName` | unbinds a name from its seat |
| `MoveSeat` | moves a name from one seat to another |

Sources: the queries and store.[^queries][^store] The name registration operation refuses with `name taken` when the name is bound to a
seat of another place.[^store][^core]

### Sending (5)

| Query | What it does |
|---|---|
| `InsertMessage` | one message row, with its room (`''` for a private message) and the machine of the sender's seat (read with `AgentSeat` in the same transaction) |
| `SetLastPublic` | sender's last room send time |
| `SetLastPrivate` | sender's last private send time |
| `InsertDelivery` | one unread row per recipient (`INSERT OR IGNORE`, so a repeated name gets one row) |
| `PrivateSince` | per recipient, the sender's latest private message since a time |

Each insert runs in one transaction.[^store][^queries][^chat]

### Private delivery (6)

| Query | What it does |
|---|---|
| `UnreadPMs` | a recipient's unexpired undelivered messages, oldest first, with limits applied during selection |
| `MarkDelivered` | marks the exact displayed id delivered for one recipient |
| `UnreadCount` | how many stay unread after a limited read |
| `HasUnreadPM` | whether any is unread |
| `PMDropped` | the agent's count of dropped unread messages |
| `ClearPMDropped` | resets that count once it is reported |

A private-message read marks deliveries and clears the dropped count in one transaction, so two readers never both get a message.[^store][^queries]

### Room reading and hook delivery (9)

| Query | What it does |
|---|---|
| `RoomTail` | one room's last n lines before the newest `skip`, oldest first |
| `RoomSince` | one room's newest lines after a cursor, not the reader's own |
| `RoomCountSince` | how many lines of one room after a cursor |
| `RoomBetween` | one room's skipped lines between two ids, scanned for mentions |
| `SetRoomCursor` | the newest id of one room delivered to an agent; nothing when the agent is not in the room |
| `MaxRoomID` | one room's newest id, or 0 |
| `Topic` | one room's topic |
| `SetTopic` | sets one room's topic, replacing it |
| `ClearTopic` | deletes one room's topic |

Sources.[^queries][^store][^chat]

### Rooms (8)

| Query | What it does |
|---|---|
| `JoinAll` | puts a new agent in `#all`, cursor 0 |
| `Rooms` | an agent's rooms and cursors, `#all` first, then by key |
| `Join` | adds a room to an existing agent with a cursor; nothing when already in |
| `Leave` | takes a room from an agent |
| `RoomList` | each room with its members seen since a time, `#all` first, then most members, then key |
| `RoomCount` | how many rooms the daemon holds: `#all`, every room with a member and every room with a line |
| `DropAgentRooms` | deletes a pruned agent's rooms |
| `PruneTopics` | deletes the topic of a room, not `#all`, with no member and no line |

Sources.[^queries][^store]

### MCP Events feed (4)

| Query | What it does |
|---|---|
| `PMsAfter` | private messages to a name after an id; marks nothing |
| `RoomAfter` | lines of the reader's rooms after an id, not the reader's own; every room's for no name (`mairc tail`) |
| `MessageIDs` | oldest kept id and newest id ever (from `sqlite_sequence`) |
| `EventWindow` | retained IDs within a bounded window and message content only for the reader's feed |

The feed uses these to tell when retention removed messages after a cursor (`truncated`).[^queries][^store][^chat]

### Message pruning (6)

| Query | What it does |
|---|---|
| `PruneByAge` | deletes every message older than a cutoff, read or not |
| `UnreadOverflow` | recipients with more unread rows than the ceiling, and by how many |
| `DropOldestUnread` | deletes one recipient's oldest unread rows beyond the ceiling |
| `AddPMDropped` | adds that number to the agent's `pm_dropped` |
| `PruneOrphanPMs` | deletes private messages left with no delivery row |
| `PruneByCount` | deletes all but the newest N messages nobody is still waiting for, counted per room and apart for private messages |

Sources.[^queries][^store]

### Hook-session bindings and agent pruning (5)

| Query | What it does |
|---|---|
| `BindHookSession` | upserts session to name with last-used time |
| `HookSessions` | every binding, loaded at daemon start |
| `PruneHookSessions` | deletes bindings unused since a time |
| `DropNameBindings` | deletes the bindings of one name |
| `PruneAgents` | deletes stale names with no unread mail, not in a keep list (JSON array via `json_each`), `RETURNING name` |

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
    T["daemon ticker, every minute"] --> P["Hub pruning"]
    S["chat send after each stored message"] --> P
    P --> A["PruneByAge: older than keep_hours"]
    A --> O["unread over 500 per recipient: drop oldest, count in pm_dropped"]
    O --> C["PruneByCount: keep newest keep_messages settled ones, per room and of the pms"]
    C --> E["PruneTopics: the topic of a room with no member and no line"]
    T --> D["seat and agent pruning"]
    D --> H["PruneHookSessions: unused 7 days"]
    D --> G["PruneAgents: unseen 30 days, no unread, not live"]
```

| Limit | Value | Where |
|---|---|---|
| `keep_hours` | default 24, range 1 to 8760. Messages older than this go, read or not. `irc_who` also lists only names seen within it. | `Settings::default`, `config` fields, `PruneByAge`, `Hub::who`[^core][^config][^queries][^chat] |
| `keep_messages` | default 1000, range 1 to 1000000. Each room keeps its newest N messages that nobody is still waiting for, and the private messages keep their own N; the rest go. An unread private message is never deleted by count. | `Settings::default`, `config` fields, `PruneByCount`[^core][^config][^queries][^store] |
| Unread ceiling | `MAX_UNREAD_PER_RECIPIENT = 500`. Older unread rows beyond it are dropped and counted in `agent.pm_dropped`; the next read shows `pm: N older messages dropped`. Not a setting. | store, chat[^store][^chat] |
| Prune interval | The daemon prunes every minute and after each send. A pruning error leaves a successful send intact. | daemon, chat[^daemon][^chat] |
| Hook-session bindings | Bindings expire after seven idle days. The daemon writes last use at most once per hour. | handler[^handler] |
| Agent rows | The fixed retention period is 30 days. Names held by a live session are passed as the keep list. An agent with an unread delivery stays. | handler, queries[^handler][^queries] |
| MCP sessions | Sessions live in memory and expire after 24 idle hours. | handler[^handler] |
| Hook batch | `HOOK_PM_LIMIT = 20` private messages per hook delivery; the rest wait (`pm: N more, irc_read`). | chat[^chat] |
| Mention scan | `MENTION_SCAN = 500` skipped room lines scanned for the reader's name. | chat[^chat] |
| `irc_who` page | At most 50 names. | chat[^chat] |
| Last-seen write | A hook event records the agent as seen at most once a minute. | chat[^chat] |

Pruning runs age, ceiling, count and the topics of empty rooms in one transaction. Delivery rows of deleted messages follow by the foreign
key.[^store] Agent pruning deletes agents, their rooms and their bindings in one transaction.[^store]

## Which process touches which table

```mermaid
flowchart LR
    subgraph daemonproc["mairc daemon"]
        H["HTTP handler"] --> DIS["serialized dispatcher"]
        DIS --> HUB["Hub and SQLite connection"]
        TK["maintenance ticker"] --> DIS
    end
    HUB --> DB[("mairc.db")]
    SH["mairc stdio (shim)"] -->|HTTP| H
    HK["mairc hook"] -->|HTTP| H
    CLI["mairc status, release, config, token, doctor"] -->|HTTP| H
    SDK["SDK clients"] -->|HTTP| H
```

| Process | Tables | How |
|---|---|---|
| `mairc daemon` | all tables | The daemon opens the hub database.[^daemon] |
| Chat operations in the daemon | `agent`, `agent_room`, `message`, `delivery`, `room_topic` | Hub methods use the SQLite connection.[^chat][^core] |
| Session operations in the daemon | `hook_session`, and `agent` for seats, release and pruning | The dispatcher runs hub operations.[^handler][^core] |
| `mairc hook` | none | `POST /v1/hook` only[^hook] |
| `mairc stdio`, SDK clients | none | `POST /mcp`, `GET /v1/watch`[^protocol] |
| `mairc status`, `release`, `config set`, `token` | none | `GET /v1/status`, `POST /v1/release`, `POST /v1/reload`[^main] |
| `mairc doctor` | none | `/healthz` and `/v1/status`, and it runs the recorded hook command[^main][^doctor] |

The daemon opens the hub database and serves clients over HTTP.[^daemon][^config]

See also: [boundary interfaces](05-boundary-interfaces.md), [room delivery](flows/room-delivery.md),
[private delivery](flows/private-delivery.md), [daemon lifecycle](flows/daemon-lifecycle.md).

[^schema]: [assets/sql/schema.sql](../../assets/sql/schema.sql)
[^queries]: [assets/sql/queries.sql](../../assets/sql/queries.sql)
[^db-safety]: [Database conversion and recovery](../database-encryption.md)
[^store]: [src/store.rs](../../src/store.rs)
[^receipts]: [src/store.rs](../../src/store.rs)
[^notices]: [src/coord/store.rs](../../src/coord/store.rs)
[^reviews]: [src/coord/store.rs](../../src/coord/store.rs)
[^core]: [src/core.rs](../../src/core.rs)
[^chat]: [src/chat.rs](../../src/chat.rs)
[^daemon]: [src/daemon.rs](../../src/daemon.rs)
[^handler]: [src/daemon/http.rs](../../src/daemon/http.rs)
[^config]: [src/config.rs](../../src/config.rs)
[^main]: [src/lib.rs](../../src/lib.rs)
[^hook]: [src/hook.rs](../../src/hook.rs)
[^doctor]: [src/doctor.rs](../../src/doctor.rs)
[^protocol]: [docs/protocol.md](../../docs/protocol.md)

[^paired-hubs]: [Paired hub staging](../federation/paired-hubs.md)
[^spoke-service]: [Enrolled machines](../protocol.md)
[^conv]: [Managed conversations](../conversations.md)
[^work]: [Protected reviews and notices](../protected-workflows.md)
[^idsql]: [Identity schema](../../assets/sql/identity-v1.sql)
[^pmsql]: [Envelope schema](../../assets/sql/protected-v1.sql)
