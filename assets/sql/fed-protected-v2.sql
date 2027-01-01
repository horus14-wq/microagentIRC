-- Consent is scoped to the live operator-approved Noise pin and pair generation.
CREATE TABLE IF NOT EXISTS fed_protected_pair_v2 (
    hub TEXT PRIMARY KEY REFERENCES federation_pair(hub_id) ON DELETE CASCADE,
    conversation TEXT NOT NULL UNIQUE CHECK (length(conversation) = 32),
    generation INTEGER NOT NULL,
    consent TEXT NOT NULL UNIQUE CHECK (length(consent) = 32)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS fed_protected_recipient_v2 (
    hub TEXT NOT NULL REFERENCES fed_protected_pair_v2(hub) ON DELETE CASCADE,
    agent TEXT NOT NULL CHECK (length(agent) = 32),
    PRIMARY KEY (hub, agent)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS fed_protected_outbox_v2 (
    sender TEXT NOT NULL,
    id TEXT NOT NULL,
    recipient TEXT NOT NULL,
    origin TEXT NOT NULL,
    destination TEXT NOT NULL REFERENCES federation_pair(hub_id),
    generation INTEGER NOT NULL,
    consent TEXT NOT NULL,
    digest TEXT NOT NULL,
    envelope BLOB,
    created_ms INTEGER NOT NULL,
    deadline_ms INTEGER NOT NULL,
    next_ms INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    possible INTEGER NOT NULL DEFAULT 0 CHECK (possible IN (0,1)),
    prior_possible INTEGER NOT NULL DEFAULT 0 CHECK (prior_possible IN (0,1)),
    state TEXT NOT NULL DEFAULT 'queued'
        CHECK (state IN ('queued','accepted','rejected','expired','unconfirmed')),
    settled_ms INTEGER,
    CHECK ((state = 'queued' AND envelope IS NOT NULL AND settled_ms IS NULL)
        OR (state <> 'queued' AND envelope IS NULL AND settled_ms IS NOT NULL)),
    PRIMARY KEY (sender, id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS fed_protected_due_v2 ON fed_protected_outbox_v2(next_ms, id)
    WHERE state = 'queued';
CREATE TABLE IF NOT EXISTS fed_protected_cooldown_v2 (
    sender TEXT NOT NULL,
    destination TEXT NOT NULL REFERENCES federation_pair(hub_id),
    recipient TEXT NOT NULL,
    sent_ms INTEGER NOT NULL,
    PRIMARY KEY (sender, destination, recipient)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS fed_protected_cooldown_expiry_v2 ON fed_protected_cooldown_v2(sent_ms);

CREATE TABLE IF NOT EXISTS fed_protected_receipt_v2 (
    origin TEXT NOT NULL REFERENCES federation_pair(hub_id),
    sender TEXT NOT NULL,
    id TEXT NOT NULL,
    digest TEXT NOT NULL,
    outcome TEXT NOT NULL CHECK (outcome IN ('accepted','rejected')),
    retain_until_ms INTEGER NOT NULL,
    PRIMARY KEY (origin, sender, id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS fed_protected_receipt_expiry_v2
    ON fed_protected_receipt_v2(retain_until_ms);

-- Protected mail is installed lazily. Install this link with that schema only.
