-- A position is an opaque receipt for issued IDs, separate from the inbox.
-- A grant generation binds every position to the authorization that issued it.
CREATE TABLE IF NOT EXISTS federation_delivery_batch (
    position TEXT PRIMARY KEY,
    binding_id TEXT NOT NULL REFERENCES federation_agent_binding(binding_id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    expires_ms INTEGER NOT NULL,
    retain_until_ms INTEGER NOT NULL,
    has_more INTEGER NOT NULL CHECK (has_more IN (0, 1)),
    finished INTEGER NOT NULL DEFAULT 0 CHECK (finished IN (0, 1))
) WITHOUT ROWID;

CREATE UNIQUE INDEX IF NOT EXISTS federation_delivery_batch_outstanding
ON federation_delivery_batch(binding_id, generation) WHERE finished = 0;

CREATE INDEX IF NOT EXISTS federation_delivery_batch_expiry
ON federation_delivery_batch(retain_until_ms);

CREATE INDEX IF NOT EXISTS federation_delivery_batch_binding
ON federation_delivery_batch(binding_id, expires_ms);

CREATE TABLE IF NOT EXISTS federation_delivery_item (
    position TEXT NOT NULL REFERENCES federation_delivery_batch(position) ON DELETE CASCADE,
    delivery_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    expires_ms INTEGER NOT NULL,
    acknowledged INTEGER NOT NULL DEFAULT 0 CHECK (acknowledged IN (0, 1)),
    PRIMARY KEY (position, delivery_id),
    UNIQUE (position, ordinal)
) WITHOUT ROWID;
