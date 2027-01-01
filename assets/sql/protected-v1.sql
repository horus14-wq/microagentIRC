-- Opaque ciphertext never enters the legacy message or delivery tables.
-- The digest and sender/id tuple survive acknowledgment for bounded retries.
CREATE TABLE IF NOT EXISTS protected_mail_v1 (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    src_hub TEXT NOT NULL,
    sender TEXT NOT NULL,
    id TEXT NOT NULL,
    recipient TEXT NOT NULL REFERENCES conversation_v1(agent),
    digest TEXT NOT NULL,
    envelope BLOB,
    accepted_ms INTEGER NOT NULL,
    expires INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','delivered','quarantined')),
    holder TEXT,
    lease TEXT,
    lease_ms INTEGER NOT NULL DEFAULT 0,
    UNIQUE(src_hub,sender,id)
);
CREATE INDEX IF NOT EXISTS protected_inbox_v1 ON protected_mail_v1(recipient,state,seq);
CREATE INDEX IF NOT EXISTS protected_expiry_v1 ON protected_mail_v1(expires);
CREATE INDEX IF NOT EXISTS protected_budget_v1 ON protected_mail_v1(sender,recipient,accepted_ms);
