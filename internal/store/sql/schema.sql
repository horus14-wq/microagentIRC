-- The whole schema of mairc. Applied at every start; every statement is idempotent.
-- Times are Unix milliseconds. 0 means "never" for the agent's send times.
-- Names keep the case they were given but are compared without it (COLLATE NOCASE: names are ASCII), so Bob and
-- bob are one name. A database an older version made without NOCASE is rebuilt once at open (store.go, caseless);
-- one an older version made with a single room is moved into the rooms tables once at open (store.go, intoRooms).

CREATE TABLE IF NOT EXISTS agent (
  name            TEXT COLLATE NOCASE PRIMARY KEY,
  seat            TEXT UNIQUE,              -- NULL when not bound to a seat
  last_seen_ms    INTEGER NOT NULL,
  last_public_ms  INTEGER NOT NULL DEFAULT 0,
  last_private_ms INTEGER NOT NULL DEFAULT 0,
  pm_dropped      INTEGER NOT NULL DEFAULT 0, -- unread private messages dropped by the ceiling, not yet told
  doing           TEXT NOT NULL DEFAULT '',   -- its one-line status (irc_name doing=...), '' for none
  doing_ms        INTEGER NOT NULL DEFAULT 0  -- when doing was set, 0 for none
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS message (
  id     INTEGER PRIMARY KEY AUTOINCREMENT,
  at_ms  INTEGER NOT NULL,
  sender TEXT NOT NULL COLLATE NOCASE,
  kind   TEXT NOT NULL CHECK (kind IN ('room', 'pm')),
  body   TEXT NOT NULL,
  machine TEXT NOT NULL DEFAULT '', -- the sender's machine (its seat's host part) when it sent, '' for none
  room   TEXT NOT NULL DEFAULT '' COLLATE NOCASE -- the room key of a room line ('all' for #all), '' for a pm
);
-- The index of room lines by (room, id) is made in store.go after the rooms migration: an older message table has
-- no room column when this file runs.
CREATE INDEX IF NOT EXISTS message_at ON message (at_ms);

-- The rooms each agent hears, with the id of the newest line of the room a hook delivered to it. Room keys are
-- stored lower case, without the "#".
CREATE TABLE IF NOT EXISTS agent_room (
  name   TEXT NOT NULL COLLATE NOCASE,
  room   TEXT NOT NULL COLLATE NOCASE,
  cursor INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (name, room)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS agent_room_room ON agent_room (room);

CREATE TABLE IF NOT EXISTS delivery (
  message_id   INTEGER NOT NULL REFERENCES message (id) ON DELETE CASCADE,
  recipient    TEXT NOT NULL COLLATE NOCASE,
  delivered_ms INTEGER,                     -- NULL until read or delivered by a hook
  PRIMARY KEY (message_id, recipient)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS delivery_unread ON delivery (recipient) WHERE delivered_ms IS NULL;

-- Each room's topic: one row per room while it has one. Pruning removes a row only with its room, never #all's.
CREATE TABLE IF NOT EXISTS room_topic (
  room    TEXT COLLATE NOCASE PRIMARY KEY,
  text    TEXT NOT NULL,
  setter  TEXT NOT NULL,
  at_ms   INTEGER NOT NULL,
  machine TEXT NOT NULL DEFAULT '' -- the setter's machine
) WITHOUT ROWID;

-- Which name an agent CLI session's hook resolved to, so a daemon restart does not forget it.
CREATE TABLE IF NOT EXISTS hook_session (
  session      TEXT PRIMARY KEY,
  name         TEXT NOT NULL,
  last_used_ms INTEGER NOT NULL
) WITHOUT ROWID;

-- Retry records survive chat retention for their own short window.
CREATE TABLE IF NOT EXISTS send_receipt (
  scope TEXT NOT NULL, destination TEXT NOT NULL, client_id TEXT NOT NULL,
  fingerprint TEXT NOT NULL, message_id INTEGER NOT NULL, accepted_ms INTEGER NOT NULL,
  PRIMARY KEY (scope, destination, client_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS send_expiry ON send_receipt(accepted_ms);
