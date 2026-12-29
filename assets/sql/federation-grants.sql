-- Spoke enrollment is a separate authorization role. It references the
-- same full hub identity but never creates a hub pairing or an agent seat.
CREATE TABLE IF NOT EXISTS federation_spoke_endpoint (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    hub_id TEXT NOT NULL UNIQUE REFERENCES federation_hub(hub_id),
    onion TEXT NOT NULL,
    pin TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS federation_machine_grant (
    peer_id TEXT PRIMARY KEY,
    auth_public_key TEXT NOT NULL UNIQUE,
    label TEXT NOT NULL,
    hub_id TEXT NOT NULL REFERENCES federation_hub(hub_id),
    generation INTEGER NOT NULL CHECK (generation > 0),
    state TEXT NOT NULL CHECK (state IN ('pending', 'active', 'revoked')),
    expires_ms INTEGER NOT NULL,
    activated_ms INTEGER
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS federation_machine_grant_capacity
ON federation_machine_grant(state, expires_ms);

-- The same credentials cannot bridge the machine and federation capabilities.
-- Guard both directional mutations, including newer pair approvals after
-- provisioning, and retain former credentials with their revoked records.
CREATE TRIGGER IF NOT EXISTS federation_grant_separate_role_on_insert
BEFORE INSERT ON federation_machine_grant
WHEN EXISTS (
    SELECT 1 FROM federation_pair p
    WHERE p.peer_id = NEW.peer_id OR p.auth_public_key = NEW.auth_public_key
)
BEGIN
    SELECT RAISE(ABORT, 'pairing credentials cannot authorize a machine grant');
END;

CREATE TRIGGER IF NOT EXISTS federation_grant_separate_role_on_update
BEFORE UPDATE OF peer_id, auth_public_key ON federation_machine_grant
WHEN EXISTS (
    SELECT 1 FROM federation_pair p
    WHERE p.peer_id = NEW.peer_id OR p.auth_public_key = NEW.auth_public_key
)
BEGIN
    SELECT RAISE(ABORT, 'pairing credentials cannot authorize a machine grant');
END;

CREATE TRIGGER IF NOT EXISTS federation_pair_separate_role_on_insert
BEFORE INSERT ON federation_pair
WHEN EXISTS (
    SELECT 1 FROM federation_machine_grant g
    WHERE g.peer_id = NEW.peer_id OR g.auth_public_key = NEW.auth_public_key
)
BEGIN
    SELECT RAISE(ABORT, 'machine grant credentials cannot authorize a hub pairing');
END;

CREATE TRIGGER IF NOT EXISTS federation_pair_separate_role_on_update
BEFORE UPDATE OF peer_id, auth_public_key ON federation_pair
WHEN EXISTS (
    SELECT 1 FROM federation_machine_grant g
    WHERE g.peer_id = NEW.peer_id OR g.auth_public_key = NEW.auth_public_key
)
BEGIN
    SELECT RAISE(ABORT, 'machine grant credentials cannot authorize a hub pairing');
END;
