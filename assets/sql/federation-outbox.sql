CREATE TABLE IF NOT EXISTS federation_owner (
    sender TEXT PRIMARY KEY COLLATE NOCASE,
    generation TEXT NOT NULL UNIQUE
) WITHOUT ROWID;

-- The store can move seats within the same place without releasing the name.
-- A move to a different place explicitly invalidates ownership in Rust.
CREATE TRIGGER IF NOT EXISTS federation_owner_release
AFTER UPDATE OF seat ON agent
WHEN OLD.seat IS NOT NULL AND NEW.seat IS NULL
BEGIN
    DELETE FROM federation_owner WHERE sender = OLD.name;
END;

CREATE TRIGGER IF NOT EXISTS federation_owner_delete
AFTER DELETE ON agent
BEGIN
    DELETE FROM federation_owner WHERE sender = OLD.name;
END;

CREATE TABLE IF NOT EXISTS federation_outbox (
    id TEXT PRIMARY KEY,
    origin TEXT NOT NULL,
    destination TEXT NOT NULL REFERENCES federation_pair(hub_id),
    sender TEXT NOT NULL COLLATE NOCASE,
    owner_generation TEXT NOT NULL,
    recipient TEXT NOT NULL COLLATE NOCASE,
    body TEXT,
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    created_ms INTEGER NOT NULL,
    deadline_ms INTEGER NOT NULL,
    next_attempt_ms INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    possible_delivery INTEGER NOT NULL DEFAULT 0 CHECK (possible_delivery IN (0, 1)),
    prior_possible_delivery INTEGER NOT NULL DEFAULT 0 CHECK (prior_possible_delivery IN (0, 1)),
    attempt_generation INTEGER,
    state TEXT NOT NULL DEFAULT 'queued'
        CHECK (state IN ('queued', 'accepted', 'rejected', 'expired', 'unconfirmed')),
    settled_ms INTEGER,
    CHECK ((state = 'queued' AND body IS NOT NULL AND settled_ms IS NULL)
        OR (state <> 'queued' AND body IS NULL AND size_bytes = 0 AND settled_ms IS NOT NULL))
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS federation_outbox_due
ON federation_outbox(next_attempt_ms, id) WHERE state = 'queued';

CREATE INDEX IF NOT EXISTS federation_outbox_deadline
ON federation_outbox(deadline_ms, id) WHERE state = 'queued';

CREATE INDEX IF NOT EXISTS federation_outbox_sender_pending
ON federation_outbox(sender, deadline_ms) WHERE state = 'queued';

CREATE INDEX IF NOT EXISTS federation_outbox_peer_pending
ON federation_outbox(destination, deadline_ms) WHERE state = 'queued';

CREATE INDEX IF NOT EXISTS federation_outbox_outcomes
ON federation_outbox(owner_generation, settled_ms, id) WHERE state <> 'queued';

CREATE INDEX IF NOT EXISTS federation_outbox_outcome_expiry
ON federation_outbox(settled_ms, id) WHERE state <> 'queued';

CREATE TABLE IF NOT EXISTS federation_cooldown (
    sender TEXT NOT NULL COLLATE NOCASE,
    destination TEXT NOT NULL,
    recipient TEXT NOT NULL COLLATE NOCASE,
    sent_ms INTEGER NOT NULL,
    PRIMARY KEY (sender, destination, recipient)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS federation_cooldown_expiry ON federation_cooldown(sent_ms);

-- A released name can pass to a new owner before the previous cooldown ends.
-- Transfer, release and deletion all invalidate the owner in the same transaction.
CREATE TRIGGER IF NOT EXISTS federation_cooldown_owner_end
AFTER DELETE ON federation_owner
BEGIN
    DELETE FROM federation_cooldown WHERE sender = OLD.sender;
END;

CREATE TABLE IF NOT EXISTS federation_notice (
    id TEXT PRIMARY KEY,
    owner_generation TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('rejected', 'unconfirmed')),
    settled_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS federation_notice_owner
ON federation_notice(owner_generation, settled_ms, id);

CREATE INDEX IF NOT EXISTS federation_notice_expiry
ON federation_notice(settled_ms, id);
