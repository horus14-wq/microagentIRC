-- An authenticated machine seat has one independently named hub binding.
-- Retain only the seat digest, not the agent machine's original path or seat.
CREATE TABLE IF NOT EXISTS federation_agent_binding (
    peer_id TEXT NOT NULL REFERENCES federation_machine_grant(peer_id),
    seat_key TEXT NOT NULL,
    binding_id TEXT NOT NULL UNIQUE,
    audit_id TEXT NOT NULL UNIQUE,
    agent_name TEXT NOT NULL COLLATE NOCASE UNIQUE
        REFERENCES agent(name) ON UPDATE CASCADE ON DELETE CASCADE,
    hub_seat TEXT NOT NULL UNIQUE,
    PRIMARY KEY (peer_id, seat_key)
) WITHOUT ROWID;

-- Legacy release/assignment of a seat immediately invalidates any old binding.
CREATE TRIGGER IF NOT EXISTS federation_agent_binding_seat_changed
AFTER UPDATE OF seat ON agent
WHEN NEW.seat IS NOT OLD.seat
BEGIN
    DELETE FROM federation_agent_binding
    WHERE agent_name = OLD.name AND hub_seat IS NOT NEW.seat;
END;
