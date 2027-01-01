-- Applied in one transaction on the first managed handshake. No legacy adoption.
CREATE TABLE IF NOT EXISTS conversation_hub_v1 (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    hub TEXT NOT NULL UNIQUE CHECK(length(hub)=32)
);
CREATE TABLE IF NOT EXISTS conversation_v1 (
    agent TEXT PRIMARY KEY CHECK(length(agent)=32),
    public TEXT NOT NULL UNIQUE CHECK(length(public)=64),
    machine TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK(generation>0),
    attached_ms INTEGER NOT NULL,
    seat TEXT NOT NULL UNIQUE,
    retired INTEGER NOT NULL DEFAULT 0 CHECK(retired IN (0,1))
) WITHOUT ROWID;

-- An old binary must not prune or unbind these agents, even while offline.
CREATE TRIGGER IF NOT EXISTS conversation_keep BEFORE DELETE ON agent
WHEN EXISTS(SELECT 1 FROM conversation_v1 WHERE seat=OLD.seat)
BEGIN SELECT RAISE(IGNORE); END;
CREATE TRIGGER IF NOT EXISTS conversation_hold BEFORE UPDATE OF seat ON agent
WHEN OLD.seat IS NOT NEW.seat AND EXISTS(SELECT 1 FROM conversation_v1 WHERE seat=OLD.seat)
BEGIN SELECT RAISE(ABORT,'managed conversation'); END;

-- Keep the legacy names as compatibility projections. Allocate IDs once, including
-- legacy rows that have been released but still have an unread mailbox.
CREATE TABLE IF NOT EXISTS conversation_identity_v1 (
    name TEXT COLLATE NOCASE PRIMARY KEY REFERENCES agent(name) ON UPDATE CASCADE ON DELETE CASCADE,
    id TEXT NOT NULL UNIQUE CHECK(length(id)=32)
) WITHOUT ROWID;
INSERT INTO conversation_identity_v1(name,id)
SELECT a.name,coalesce(c.agent,lower(hex(randomblob(16)))) FROM agent a
LEFT JOIN conversation_v1 c ON c.seat=a.seat
WHERE NOT EXISTS(SELECT 1 FROM conversation_identity_v1 i WHERE i.name=a.name);
CREATE TRIGGER IF NOT EXISTS conversation_new_agent AFTER INSERT ON agent
BEGIN
    INSERT INTO conversation_identity_v1(name,id) VALUES(
        NEW.name,coalesce((SELECT agent FROM conversation_v1 WHERE seat=NEW.seat),lower(hex(randomblob(16)))));
END;

-- Record the original display spelling in message. The owner index follows
-- adoption, and survives a rename without changing the displayed sender.
CREATE TABLE IF NOT EXISTS conversation_sender_v1 (
    message_id INTEGER PRIMARY KEY REFERENCES message(id) ON DELETE CASCADE,
    agent TEXT NOT NULL REFERENCES conversation_identity_v1(id) ON UPDATE CASCADE ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS conversation_sent_v1 ON conversation_sender_v1(agent,message_id);
-- Message expiry can be earlier than the configured per-recipient cooldown.
-- Share the latest protected send time across modes without retaining content.
CREATE TABLE IF NOT EXISTS conversation_cooldown_v1 (
    sender TEXT NOT NULL REFERENCES conversation_v1(agent),
    recipient TEXT NOT NULL REFERENCES conversation_v1(agent),
    accepted_ms INTEGER NOT NULL,
    PRIMARY KEY(sender,recipient)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS conversation_cooling_v1 ON conversation_cooldown_v1(accepted_ms);
INSERT OR IGNORE INTO conversation_sender_v1(message_id,agent)
SELECT m.id,i.id FROM message m JOIN conversation_identity_v1 i ON i.name=m.sender
WHERE m.kind='pm';
CREATE TRIGGER IF NOT EXISTS conversation_record_sender AFTER INSERT ON message
WHEN NEW.kind='pm'
BEGIN
    INSERT INTO conversation_sender_v1(message_id,agent)
    SELECT NEW.id,id FROM conversation_identity_v1 WHERE name=NEW.sender;
END;

-- Recipient ownership follows the same FK through rename, while the original
-- delivery primary key and timestamp stay readable by existing clients.
CREATE TABLE IF NOT EXISTS conversation_mail_v1 (
    message_id INTEGER NOT NULL,
    recipient TEXT NOT NULL COLLATE NOCASE,
    owner TEXT NOT NULL REFERENCES conversation_identity_v1(id) ON UPDATE CASCADE ON DELETE CASCADE,
    PRIMARY KEY(message_id,owner),
    FOREIGN KEY(message_id,recipient) REFERENCES delivery(message_id,recipient) ON UPDATE CASCADE ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS conversation_inbox_v1 ON conversation_mail_v1(owner,message_id);
INSERT OR IGNORE INTO conversation_mail_v1(message_id,recipient,owner)
SELECT d.message_id,d.recipient,i.id FROM delivery d JOIN conversation_identity_v1 i ON i.name=d.recipient;
CREATE TRIGGER IF NOT EXISTS conversation_record_mail AFTER INSERT ON delivery
BEGIN
    INSERT INTO conversation_mail_v1(message_id,recipient,owner)
    SELECT NEW.message_id,NEW.recipient,id FROM conversation_identity_v1 WHERE name=NEW.recipient;
END;
