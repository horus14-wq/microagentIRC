-- The worker gets only its own delegation. Route revocation and pruning
-- remove the capability and all associated updates in the same transaction.
CREATE TABLE IF NOT EXISTS protected_workflow_v1 (
    route TEXT PRIMARY KEY REFERENCES notice_route(grant_hash) ON DELETE CASCADE,
    worker TEXT NOT NULL,
    delegation TEXT NOT NULL
) WITHOUT ROWID;

-- Keep only a non-secret ciphertext digest after revoke. A lost response
-- cannot accidentally bring back a worker's authority on a later retry.
CREATE TABLE IF NOT EXISTS protected_workflow_spent_v1 (
    route TEXT PRIMARY KEY,
    expires_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS protected_workflow_expiry_v1
    ON protected_workflow_spent_v1(expires_ms);
