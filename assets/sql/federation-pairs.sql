-- The hub identity is initialized by an operator. Opening an existing hub leaves it disabled.
CREATE TABLE IF NOT EXISTS federation_hub (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    hub_id TEXT NOT NULL UNIQUE,
    display TEXT NOT NULL,
    handle TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS federation_pair (
    hub_id TEXT PRIMARY KEY,
    alias TEXT NOT NULL COLLATE NOCASE UNIQUE,
    handle TEXT NOT NULL,
    peer_id TEXT NOT NULL UNIQUE,
    onion TEXT NOT NULL,
    auth_public_key TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK (generation > 0),
    active INTEGER NOT NULL CHECK (active IN (0, 1)),
    incompatible INTEGER NOT NULL CHECK (incompatible IN (0, 1)),
    ingress_per_minute INTEGER NOT NULL CHECK (ingress_per_minute > 0),
    ingress_burst INTEGER NOT NULL CHECK (ingress_burst > 0)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS federation_recipient (
    hub_id TEXT NOT NULL REFERENCES federation_pair(hub_id) ON DELETE CASCADE,
    recipient TEXT NOT NULL COLLATE NOCASE,
    PRIMARY KEY (hub_id, recipient)
) WITHOUT ROWID;
