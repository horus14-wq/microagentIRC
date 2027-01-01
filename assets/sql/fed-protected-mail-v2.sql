CREATE TABLE IF NOT EXISTS fed_protected_mail_v2 (
    seq INTEGER PRIMARY KEY REFERENCES protected_mail_v1(seq) ON DELETE CASCADE,
    origin TEXT NOT NULL REFERENCES federation_pair(hub_id),
    consent TEXT NOT NULL,
    deadline_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS fed_protected_mail_origin_v2 ON fed_protected_mail_v2(origin);
