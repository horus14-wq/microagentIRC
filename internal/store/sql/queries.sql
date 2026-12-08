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
SELECT name, seat, last_seen_ms, last_public_ms, last_private_ms, room_cursor, doing, doing_ms FROM agent WHERE name = ?;

-- name: AgentBySeat
SELECT name, seat, last_seen_ms, last_public_ms, last_private_ms, room_cursor, doing, doing_ms FROM agent WHERE seat = ?;

-- name: Agents
SELECT name, seat, last_seen_ms, last_public_ms, last_private_ms, room_cursor, doing, doing_ms FROM agent
WHERE last_seen_ms >= ? AND name LIKE ? ESCAPE '\' ORDER BY last_seen_ms DESC, name LIMIT ?;

-- name: AgentCount
SELECT COUNT(*) FROM agent WHERE last_seen_ms >= ? AND name LIKE ? ESCAPE '\';

-- name: Touch
UPDATE agent SET last_seen_ms = ? WHERE name = ?;

-- name: SetDoing
UPDATE agent SET doing = ?, doing_ms = ? WHERE name = ?;

-- name: Topic
SELECT text, setter, at_ms, machine FROM topic WHERE id = 1;

-- name: SetTopic
INSERT INTO topic (id, text, setter, at_ms, machine) VALUES (1, ?, ?, ?, ?)
ON CONFLICT (id) DO UPDATE SET text = excluded.text, setter = excluded.setter, at_ms = excluded.at_ms,
  machine = excluded.machine;

-- name: ClearTopic
DELETE FROM topic;

-- name: InsertMessage
INSERT INTO message (at_ms, sender, kind, body, machine) VALUES (?, ?, ?, ?, ?);

-- name: SetLastPublic
UPDATE agent SET last_public_ms = ? WHERE name = ?;

-- name: SetLastPrivate
UPDATE agent SET last_private_ms = ? WHERE name = ?;

-- name: InsertDelivery
INSERT OR IGNORE INTO delivery (message_id, recipient) VALUES (?, ?);

-- name: UnreadPMs
SELECT m.id, m.at_ms, m.sender, m.kind, m.body, m.machine FROM delivery d JOIN message m ON m.id = d.message_id
WHERE d.recipient = ? AND d.delivered_ms IS NULL ORDER BY m.id LIMIT ?;

-- name: MarkDeliveredUpTo
UPDATE delivery SET delivered_ms = ? WHERE recipient = ? AND delivered_ms IS NULL AND message_id <= ?;

-- name: UnreadCount
SELECT COUNT(*) FROM delivery WHERE recipient = ? AND delivered_ms IS NULL;

-- name: HasUnreadPM
SELECT EXISTS (SELECT 1 FROM delivery WHERE recipient = ? AND delivered_ms IS NULL);

-- name: RoomTail
SELECT id, at_ms, sender, kind, body, machine FROM (
  SELECT id, at_ms, sender, kind, body, machine FROM message WHERE kind = 'room' ORDER BY id DESC LIMIT ? OFFSET ?
) ORDER BY id;

-- name: RoomSince
SELECT id, at_ms, sender, kind, body, machine FROM (
  SELECT id, at_ms, sender, kind, body, machine FROM message
  WHERE kind = 'room' AND id > ? AND sender <> ? ORDER BY id DESC LIMIT ?
) ORDER BY id;

-- name: RoomCountSince
SELECT COUNT(*) FROM message WHERE kind = 'room' AND id > ? AND sender <> ?;

-- name: RoomBetween
SELECT id, at_ms, sender, kind, body, machine FROM message
WHERE kind = 'room' AND id > ? AND id < ? AND sender <> ? ORDER BY id DESC LIMIT ?;

-- name: SetRoomCursor
UPDATE agent SET room_cursor = ? WHERE name = ?;

-- name: MaxRoomID
SELECT COALESCE(MAX(id), 0) FROM message WHERE kind = 'room';

-- name: PruneByAge
DELETE FROM message WHERE at_ms < ?;

-- name: PruneByCount
DELETE FROM message
WHERE NOT EXISTS (SELECT 1 FROM delivery d WHERE d.message_id = message.id AND d.delivered_ms IS NULL)
  AND id < (
    SELECT m.id FROM message m
    WHERE NOT EXISTS (SELECT 1 FROM delivery d WHERE d.message_id = m.id AND d.delivered_ms IS NULL)
    ORDER BY m.id DESC LIMIT 1 OFFSET ?
  );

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
WHERE m.kind = 'pm' AND m.sender = ? AND m.at_ms >= ? GROUP BY d.recipient;

-- name: PMsAfter
SELECT m.id, m.at_ms, m.sender, m.kind, m.body, m.machine FROM delivery d JOIN message m ON m.id = d.message_id
WHERE d.recipient = ? AND m.id > ? ORDER BY m.id LIMIT ?;

-- name: RoomAfter
SELECT id, at_ms, sender, kind, body, machine FROM message WHERE kind = 'room' AND id > ? AND sender <> ? ORDER BY id LIMIT ?;

-- name: MessageIDs
SELECT COALESCE((SELECT MIN(id) FROM message), 0),
       COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'message'), 0);
