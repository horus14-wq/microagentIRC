-- Every statement the store runs, by name. The loader splits this file at the "-- name:" markers and prepares
-- each statement once. Parameters are positional, in the order the Go code binds them.

-- name: AgentSeat
SELECT seat FROM agent WHERE name = ?;

-- name: ReleaseSeat
UPDATE agent SET seat = NULL WHERE seat = ? AND name <> ?;

-- name: InsertAgent
INSERT INTO agent (name, seat, last_seen_ms) VALUES (?, NULLIF(?, ''), ?);

-- name: UpdateAgent
UPDATE agent SET name = ?, last_seen_ms = ?, seat = COALESCE(NULLIF(?, ''), seat) WHERE name = ?;

-- name: AgentByName
SELECT name, seat, last_seen_ms, last_public_ms, last_private_ms, doing, doing_ms FROM agent WHERE name = ?;

-- name: AgentBySeat
SELECT name, seat, last_seen_ms, last_public_ms, last_private_ms, doing, doing_ms FROM agent WHERE seat = ?;

-- name: Agents
SELECT name, seat, last_seen_ms, last_public_ms, last_private_ms, doing, doing_ms FROM agent
WHERE last_seen_ms >= ?1 AND name LIKE ?2 ESCAPE '\'
  AND (?3 = '' OR EXISTS (SELECT 1 FROM agent_room r WHERE r.name = agent.name AND r.room = ?3))
ORDER BY last_seen_ms DESC, name LIMIT ?4;

-- name: AgentsPage
SELECT name, seat, last_seen_ms, last_public_ms, last_private_ms, doing, doing_ms FROM agent
WHERE last_seen_ms >= ?1
  AND EXISTS (SELECT 1 FROM agent_room r WHERE r.name = agent.name AND r.room = ?2)
ORDER BY last_seen_ms DESC, name LIMIT ?3 OFFSET ?4;

-- name: AgentCount
SELECT COUNT(*) FROM agent WHERE last_seen_ms >= ?1 AND name LIKE ?2 ESCAPE '\'
  AND (?3 = '' OR EXISTS (SELECT 1 FROM agent_room r WHERE r.name = agent.name AND r.room = ?3));

-- name: Touch
UPDATE agent SET last_seen_ms = ? WHERE name = ?;

-- name: SetDoing
UPDATE agent SET doing = ?, doing_ms = ? WHERE name = ?;

-- name: Topic
SELECT text, setter, at_ms, machine FROM room_topic WHERE room = ?;

-- name: SetTopic
INSERT INTO room_topic (room, text, setter, at_ms, machine) VALUES (?, ?, ?, ?, ?)
ON CONFLICT (room) DO UPDATE SET text = excluded.text, setter = excluded.setter, at_ms = excluded.at_ms,
  machine = excluded.machine;

-- name: ClearTopic
DELETE FROM room_topic WHERE room = ?;

-- name: PruneTopics
DELETE FROM room_topic
WHERE room <> 'all'
  AND NOT EXISTS (SELECT 1 FROM agent_room r WHERE r.room = room_topic.room)
  AND NOT EXISTS (SELECT 1 FROM message m WHERE m.kind = 'room' AND m.room = room_topic.room);

-- name: JoinAll
INSERT OR IGNORE INTO agent_room (name, room, cursor) VALUES (?, 'all', 0);

-- name: Rooms
SELECT room, cursor FROM agent_room WHERE name = ? ORDER BY room <> 'all', room;

-- name: Join
INSERT OR IGNORE INTO agent_room (name, room, cursor)
SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM agent WHERE name = ?1);

-- name: Leave
DELETE FROM agent_room WHERE name = ? AND room = ?;

-- name: RoomList
SELECT r.room, COUNT(*) FROM agent_room r JOIN agent a ON a.name = r.name
WHERE a.last_seen_ms >= ? GROUP BY r.room ORDER BY r.room <> 'all', COUNT(*) DESC, r.room;

-- name: RoomCount
SELECT COUNT(*) FROM (
  SELECT 'all' COLLATE NOCASE AS room UNION SELECT room FROM agent_room UNION SELECT room FROM message WHERE kind = 'room'
);

-- name: DropAgentRooms
DELETE FROM agent_room WHERE name = ?;

-- name: InsertMessage
INSERT INTO message (at_ms, sender, kind, body, machine, room) VALUES (?, ?, ?, ?, ?, ?);

-- name: SetLastPublic
UPDATE agent SET last_public_ms = ? WHERE name = ?;

-- name: SetLastPrivate
UPDATE agent SET last_private_ms = ? WHERE name = ?;

-- name: InsertDelivery
INSERT OR IGNORE INTO delivery (message_id, recipient) VALUES (?, ?);

-- name: UnreadPMs
SELECT m.id, m.at_ms, m.sender, m.kind, m.body, m.machine, m.room, f.origin_hub_id, f.origin_handle
FROM delivery d JOIN message m ON m.id = d.message_id
LEFT JOIN federation_message f ON f.message_id = m.id
WHERE d.recipient = ? AND d.delivered_ms IS NULL AND (f.expires_ms IS NULL OR f.expires_ms > ?) ORDER BY m.id;

-- name: MarkDelivered
UPDATE delivery SET delivered_ms = ? WHERE recipient = ? AND delivered_ms IS NULL AND message_id = ?;

-- name: UnreadCount
SELECT COUNT(*) FROM delivery d LEFT JOIN federation_message f ON f.message_id = d.message_id
WHERE recipient = ? AND delivered_ms IS NULL AND (f.expires_ms IS NULL OR f.expires_ms > ?);

-- name: HasUnreadPM
SELECT EXISTS (SELECT 1 FROM delivery d LEFT JOIN federation_message f ON f.message_id = d.message_id
WHERE recipient = ? AND delivered_ms IS NULL AND (f.expires_ms IS NULL OR f.expires_ms > ?));

-- name: RoomTail
SELECT id, at_ms, sender, kind, body, machine, room FROM (
  SELECT id, at_ms, sender, kind, body, machine, room FROM message WHERE kind = 'room' AND room = ?
  ORDER BY id DESC LIMIT ? OFFSET ?
) ORDER BY id;

-- name: RoomSince
SELECT id, at_ms, sender, kind, body, machine, room FROM (
  SELECT id, at_ms, sender, kind, body, machine, room FROM message
  WHERE kind = 'room' AND room = ? AND id > ? AND sender <> ? ORDER BY id DESC LIMIT ?
) ORDER BY id;

-- name: RoomCountSince
SELECT COUNT(*) FROM message WHERE kind = 'room' AND room = ? AND id > ? AND sender <> ?;

-- name: RoomBetween
SELECT id, at_ms, sender, kind, body, machine, room FROM message
WHERE kind = 'room' AND room = ? AND id > ? AND id < ? AND sender <> ? ORDER BY id DESC LIMIT ?;

-- name: SetRoomCursor
UPDATE agent_room SET cursor = ? WHERE name = ? AND room = ?;

-- name: MaxRoomID
SELECT COALESCE(MAX(id), 0) FROM message WHERE kind = 'room' AND room = ?;

-- name: PruneByAge
DELETE FROM message WHERE at_ms < ?;

-- name: PruneByCount
-- cut holds, for each room and for the private messages (room ''), the id of the ?1-th newest settled message;
-- older settled ones go. Numbering every message with ROW_NUMBER() instead sorted them all on every send
-- (mairc-zou: 4.8 ms with 1000 kept). A room line has no delivery rows, so it is always settled and its cut is a
-- walk down the covering index message_in_room; `kind = 'room'` is spelled out so that SQLite may use that partial
-- index. The bound on MAX(id) lets the delete visit only the rows below the newest cut, not every kept one.
WITH cut AS MATERIALIZED (
  SELECT r.room AS room, (
    SELECT x.id FROM message x
    WHERE x.kind = 'room' AND x.room = r.room
    ORDER BY x.id DESC LIMIT 1 OFFSET ?1 - 1
  ) AS id
  FROM (SELECT DISTINCT room FROM message WHERE kind = 'room') r
  UNION ALL
  SELECT '', (
    SELECT x.id FROM message x
    WHERE x.kind = 'pm'
      AND NOT EXISTS (SELECT 1 FROM delivery d WHERE d.message_id = x.id AND d.delivered_ms IS NULL)
    ORDER BY x.id DESC LIMIT 1 OFFSET ?1 - 1
  )
)
DELETE FROM message
WHERE id < (SELECT MAX(id) FROM cut)
  AND id < (SELECT c.id FROM cut c WHERE c.room = message.room)
  AND NOT EXISTS (SELECT 1 FROM delivery d WHERE d.message_id = message.id AND d.delivered_ms IS NULL);

-- name: UnreadOverflow
SELECT recipient, COUNT(*) - ? FROM delivery WHERE delivered_ms IS NULL GROUP BY recipient HAVING COUNT(*) > ?;

-- name: DropOldestUnread
DELETE FROM delivery WHERE recipient = ? AND delivered_ms IS NULL AND message_id IN (
  SELECT message_id FROM delivery WHERE recipient = ? AND delivered_ms IS NULL ORDER BY message_id LIMIT ?
);

-- name: AddPMDropped
UPDATE agent SET pm_dropped = pm_dropped + ? WHERE name = ?;

-- name: PMDropped
SELECT COALESCE((SELECT pm_dropped FROM agent WHERE name = ?), 0);

-- name: ClearPMDropped
UPDATE agent SET pm_dropped = 0 WHERE name = ? AND pm_dropped <> 0;

-- name: PruneOrphanPMs
DELETE FROM message WHERE kind = 'pm' AND NOT EXISTS (SELECT 1 FROM delivery d WHERE d.message_id = message.id);

-- name: BindHookSession
INSERT INTO hook_session (session, name, last_used_ms) VALUES (?, ?, ?)
ON CONFLICT (session) DO UPDATE SET name = excluded.name, last_used_ms = excluded.last_used_ms;

-- name: HookSessions
SELECT session, name FROM hook_session;

-- name: PruneHookSessions
DELETE FROM hook_session WHERE last_used_ms < ?;

-- name: PruneAgents
DELETE FROM agent
WHERE last_seen_ms < ?
  AND name NOT IN (SELECT value FROM json_each(?))
  AND NOT EXISTS (SELECT 1 FROM delivery d WHERE d.recipient = agent.name AND d.delivered_ms IS NULL)
RETURNING name;

-- name: DropNameBindings
DELETE FROM hook_session WHERE name = ? COLLATE NOCASE;

-- name: ReleaseName
UPDATE agent SET seat = NULL WHERE name = ?;

-- name: MoveSeat
UPDATE agent SET seat = ? WHERE name = ? AND seat = ?;

-- name: PrivateSince
SELECT d.recipient, MAX(m.at_ms) FROM message m JOIN delivery d ON d.message_id = m.id
WHERE m.kind = 'pm' AND m.sender = ? AND m.at_ms >= ?
  AND NOT EXISTS (SELECT 1 FROM federation_message WHERE message_id = m.id) GROUP BY d.recipient;

-- name: PMsAfter
SELECT m.id, m.at_ms, m.sender, m.kind, m.body, m.machine, m.room, f.origin_hub_id, f.origin_handle
FROM delivery d JOIN message m ON m.id = d.message_id
LEFT JOIN federation_message f ON f.message_id = m.id
WHERE d.recipient = ? AND m.id > ? AND (f.expires_ms IS NULL OR f.expires_ms > ?) ORDER BY m.id LIMIT ?;

-- name: RoomAfter
SELECT id, at_ms, sender, kind, body, machine, room FROM message
WHERE kind = 'room' AND id > ?2 AND sender <> ?1
  AND (?1 = '' OR room IN (SELECT room FROM agent_room WHERE name = ?1))
ORDER BY id LIMIT ?3;

-- name: MessageIDs
SELECT COALESCE((SELECT MIN(id) FROM message), 0),
       COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'message'), 0);

-- name: EventWindow
SELECT ids.id, COALESCE(m.at_ms, 0), COALESCE(m.sender, ''), COALESCE(m.kind, ''),
       COALESCE(m.body, ''), COALESCE(m.machine, ''), COALESCE(m.room, ''), f.origin_hub_id, f.origin_handle
FROM message ids LEFT JOIN federation_message f ON f.message_id = ids.id
LEFT JOIN message m ON m.id = ids.id AND m.kind = ?1 AND (f.expires_ms IS NULL OR f.expires_ms > ?5) AND (
    (m.kind = 'pm' AND EXISTS (SELECT 1 FROM delivery WHERE message_id = m.id AND recipient = ?2))
    OR (m.kind = 'room' AND m.sender <> ?2 AND EXISTS
        (SELECT 1 FROM agent_room WHERE name = ?2 AND room = m.room)))
WHERE ids.id > ?3 AND ids.id <= ?4 ORDER BY ids.id;
