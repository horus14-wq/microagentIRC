-- Commit file-identity continuity with the hub ID before publishing the completion marker.
CREATE TABLE IF NOT EXISTS federation_migration (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    hub_id TEXT NOT NULL UNIQUE REFERENCES federation_hub(hub_id),
    hub_display TEXT NOT NULL,
    peer_id TEXT NOT NULL,
    key_digest TEXT NOT NULL CHECK (length(key_digest) = 64),
    snapshot_digest TEXT NOT NULL CHECK (length(snapshot_digest) = 64)
);
