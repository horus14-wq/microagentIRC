-- Origin and freshness travel with the local PM. The receipt deliberately
-- has a separate lifetime and survives deletion of the message and delivery.
CREATE TABLE IF NOT EXISTS federation_message (
    message_id INTEGER PRIMARY KEY REFERENCES message(id) ON DELETE CASCADE,
    origin_hub_id TEXT NOT NULL,
    origin_handle TEXT NOT NULL,
    expires_ms INTEGER NOT NULL,
    size_bytes INTEGER NOT NULL CHECK (size_bytes > 0)
);

CREATE INDEX IF NOT EXISTS federation_message_expiry ON federation_message(expires_ms);
CREATE INDEX IF NOT EXISTS federation_message_origin
ON federation_message(origin_hub_id, expires_ms);

CREATE TABLE IF NOT EXISTS federation_inbox_receipt (
    origin_hub_id TEXT NOT NULL,
    wire_id TEXT NOT NULL,
    digest BLOB NOT NULL CHECK (length(digest) = 32),
    outcome TEXT NOT NULL CHECK (outcome IN ('accepted', 'rejected')),
    message_id INTEGER,
    retain_until_ms INTEGER NOT NULL,
    CHECK ((outcome = 'accepted') = (message_id IS NOT NULL)),
    PRIMARY KEY (origin_hub_id, wire_id)
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS federation_inbox_receipt_expiry
ON federation_inbox_receipt(retain_until_ms);

CREATE TABLE IF NOT EXISTS federation_ingress_budget (
    origin_hub_id TEXT PRIMARY KEY REFERENCES federation_pair(hub_id),
    credit INTEGER NOT NULL CHECK (credit >= 0),
    updated_ms INTEGER NOT NULL
) WITHOUT ROWID;

-- Aggregate credit bounds ingress even when each approved pair has credit.
CREATE TABLE IF NOT EXISTS federation_hub_budget (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    credit INTEGER NOT NULL CHECK (credit >= 0),
    updated_ms INTEGER NOT NULL
);
