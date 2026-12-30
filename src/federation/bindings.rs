//! Machine-scoped seats and explicit operator migration of an existing agent.

use super::{
    pairs::{DbResult, random_id, sql, valid_id},
    status,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};

const SCHEMA: &str = include_str!("../../assets/sql/federation-bindings.sql");
const SCOPED_PREFIX: &str = "@fedspoke-";
const MAX_LOCAL_SEAT: usize = 512;

mod return_seat;
pub(crate) use return_seat::{LegacyReturn, restore_legacy};

/// The named agent currently attached to one authenticated machine seat.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BoundAgent {
    pub binding_id: String,
    pub audit_id: String,
    pub name: String,
    pub hub_seat: String,
}

/// A scoped seat and its remembered agent, if it has previously been named.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Seat {
    pub hub_seat: String,
    pub agent: Option<BoundAgent>,
}

/// Apply the additive binding schema after chat and machine grant migrations.
pub(crate) fn migrate(db: &Connection) -> DbResult<()> {
    db.execute_batch(SCHEMA).map_err(sql)
}

/// Whether a supplied hub seat belongs to the reserved federation namespace.
/// External HTTP clients must not be permitted to present these seats.
pub(crate) fn is_scoped_seat(seat: &str) -> bool {
    seat.strip_prefix(SCOPED_PREFIX)
        .and_then(|suffix| suffix.split_once('/'))
        .is_some_and(|(machine, _)| valid_id(machine))
}

fn seat_key(local_seat: &str) -> DbResult<String> {
    if local_seat.is_empty()
        || local_seat.len() > MAX_LOCAL_SEAT
        || local_seat.chars().any(char::is_control)
    {
        return Err("invalid spoke seat".into());
    }
    let mut hash = Sha256::new();
    hash.update(b"mairc spoke seat v1\0");
    hash.update(local_seat);
    Ok(hex::encode(hash.finalize()))
}

fn scoped_seat(peer: &str, key: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"mairc spoke machine v1\0");
    hash.update(peer);
    let machine = hex::encode(&hash.finalize()[..16]);
    format!("{SCOPED_PREFIX}{machine}/{key}")
}

fn open_key(db: &Connection, peer: &str, generation: i64, key: &str) -> DbResult<Seat> {
    // A single query resolves live grant state and the current agent row.
    // The coordinator can also run it inside its own DB transaction.
    let found = db
        .query_row(
            "SELECT b.binding_id, b.audit_id, a.name, b.hub_seat
        FROM federation_machine_grant g
        LEFT JOIN federation_agent_binding b ON b.peer_id = g.peer_id AND b.seat_key = ?3
        LEFT JOIN agent a ON a.name = b.agent_name AND a.seat = b.hub_seat
        WHERE g.peer_id = ?1 AND g.generation = ?2 AND g.state = 'active'",
            params![peer, generation, key],
            |row| {
                let Some(name) = row.get::<_, Option<String>>(2)? else {
                    return Ok(None);
                };
                Ok(Some(BoundAgent {
                    binding_id: row.get(0)?,
                    audit_id: row.get(1)?,
                    name,
                    hub_seat: row.get(3)?,
                }))
            },
        )
        .optional()
        .map_err(sql)?;
    let agent = found.ok_or("spoke grant not active")?;
    Ok(Seat {
        hub_seat: scoped_seat(peer, key),
        agent,
    })
}

/// Resolve a local machine seat using the authenticated peer and grant epoch.
/// An unbound seat does not look up an agent by any caller-provided name.
pub(crate) fn open(
    db: &Connection,
    peer: &str,
    generation: i64,
    local_seat: &str,
) -> DbResult<Seat> {
    open_key(db, peer, generation, &seat_key(local_seat)?)
}

/// Require an existing named seat on the verified active connection.
pub(crate) fn require(
    db: &Connection,
    peer: &str,
    generation: i64,
    local_seat: &str,
) -> DbResult<BoundAgent> {
    open(db, peer, generation, local_seat)?
        .agent
        .ok_or_else(|| "no name: call irc_name".into())
}

fn join_all(tx: &Transaction<'_>, name: &str) -> DbResult<()> {
    tx.execute(
        "INSERT OR IGNORE INTO agent_room(name, room, cursor) VALUES(?1, 'all', 0)",
        [name],
    )
    .map(|_| ())
    .map_err(sql)
}

fn attach(
    tx: &Transaction<'_>,
    peer: &str,
    key: &str,
    name: String,
    hub_seat: String,
) -> DbResult<BoundAgent> {
    let agent = BoundAgent {
        binding_id: random_id(),
        audit_id: random_id(),
        name,
        hub_seat,
    };
    tx.execute(
        "INSERT INTO federation_agent_binding(peer_id, seat_key, binding_id, audit_id, agent_name, hub_seat)
        VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        params![peer, key, agent.binding_id, agent.audit_id, agent.name, agent.hub_seat],
    ).map_err(sql)?;
    join_all(tx, &agent.name)?;
    Ok(agent)
}

/// Bind a new agent name to a machine seat. An existing name may be reused
/// only by the exact previously recorded machine seat.
pub(crate) fn claim(
    db: &mut Connection,
    now: i64,
    peer: &str,
    generation: i64,
    local_seat: &str,
    name: &str,
) -> DbResult<BoundAgent> {
    crate::names::check(name)?;
    let key = seat_key(local_seat)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let seat = open_key(&tx, peer, generation, &key)?;
    if let Some(agent) = seat.agent {
        if !agent.name.eq_ignore_ascii_case(name) {
            return Err("name taken".into());
        }
        return Ok(agent);
    }
    let created = tx
        .execute(
            "INSERT INTO agent(name, seat, last_seen_ms) VALUES(?1, ?2, ?3)
         ON CONFLICT(name) DO NOTHING",
            params![name, seat.hub_seat, now],
        )
        .map_err(sql)?;
    if created == 0 {
        return Err("name taken".into());
    }
    let agent = attach(&tx, peer, &key, name.into(), seat.hub_seat)?;
    tx.commit().map_err(sql)?;
    Ok(agent)
}

/// Recover a known agent following an operator's exact old-seat verification.
/// The grant and seat checks, durable bind, and ownership change are atomic.
/// Pending mail and existing room cursors stay attached to the original agent.
pub(crate) fn recover(
    db: &mut Connection,
    now: i64,
    peer: &str,
    generation: i64,
    local_seat: &str,
    name: &str,
    old_hub_seat: &str,
) -> DbResult<BoundAgent> {
    crate::names::check(name)?;
    if old_hub_seat.is_empty() || old_hub_seat.len() > MAX_LOCAL_SEAT {
        return Err("seat recovery refused".into());
    }
    let key = seat_key(local_seat)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let seat = open_key(&tx, peer, generation, &key)?;
    if let Some(agent) = seat.agent {
        if agent.name.eq_ignore_ascii_case(name) {
            return Ok(agent);
        }
        return Err("seat recovery refused".into());
    }
    let stored: Option<String> = tx
        .query_row(
            "SELECT name FROM agent WHERE name = ?1 AND seat = ?2",
            params![name, old_hub_seat],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?;
    let stored = stored.ok_or("seat recovery refused")?;
    let occupied: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM agent WHERE seat = ?1)",
            [&seat.hub_seat],
            |row| row.get(0),
        )
        .map_err(sql)?;
    if occupied {
        return Err("seat recovery refused".into());
    }
    tx.execute(
        "UPDATE agent SET seat = ?2, last_seen_ms = ?3 WHERE name = ?1",
        params![stored, seat.hub_seat, now],
    )
    .map_err(sql)?;
    tx.execute(
        "DELETE FROM hook_session WHERE name = ?1 COLLATE NOCASE",
        [&stored],
    )
    .map_err(sql)?;
    status::invalidate_owner(&tx, &stored)?;
    let agent = attach(&tx, peer, &key, stored, seat.hub_seat)?;
    if !is_scoped_seat(old_hub_seat) {
        let request = LegacyReturn {
            peer,
            generation,
            seat: local_seat,
            name: &agent.name,
            old_seat: old_hub_seat,
            audit_id: &agent.audit_id,
        };
        request.remember(&tx, false)?;
    }
    tx.commit().map_err(sql)?;
    Ok(agent)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::federation::{
        grants::{self, Grant, JoinRequest},
        pairs::tests::{add_agent, fixture, migrate_fixture},
    };

    pub(in crate::federation) const NOW: i64 = 1_700_000_000_000;

    pub(in crate::federation) fn setup(db: &mut Connection) {
        grants::migrate(db).unwrap();
        migrate(db).unwrap();
        grants::configure_endpoint(db, &format!("{}.onion:4242", "b".repeat(56)), "HubPin99")
            .unwrap();
    }

    pub(in crate::federation) fn request(index: usize) -> JoinRequest {
        JoinRequest {
            v: 1,
            peer: format!("Machine{}", index + 1),
            auth: char::from(b'A' + index as u8).to_string().repeat(52),
            label: String::new(),
        }
    }

    pub(in crate::federation) fn machine(db: &mut Connection, index: usize) -> Grant {
        let request = request(index);
        grants::approve(db, NOW, &request).unwrap();
        grants::activate(db, NOW, &request.peer).unwrap().unwrap()
    }

    #[test]
    fn identical_local_seats_stay_separate_and_cannot_recover_names_by_text() {
        let mut db = fixture();
        setup(&mut db);
        add_agent(&db, "Alice");
        let first = machine(&mut db, 0);
        let second = machine(&mut db, 1);
        let one = open(&db, &first.peer, first.generation, "seat-Alice").unwrap();
        let two = open(&db, &second.peer, second.generation, "seat-Alice").unwrap();
        assert_ne!(one.hub_seat, two.hub_seat);
        assert!(is_scoped_seat(&one.hub_seat));
        assert!(!is_scoped_seat("@fedspoke-laptop/ordinary"));
        assert!(one.agent.is_none());
        assert_eq!(
            claim(
                &mut db,
                NOW,
                &first.peer,
                first.generation,
                "seat-Alice",
                "Alice"
            )
            .unwrap_err(),
            "name taken",
        );
        let alice = recover(
            &mut db,
            NOW,
            &first.peer,
            first.generation,
            "seat-Alice",
            "Alice",
            "seat-Alice",
        )
        .unwrap();
        assert_eq!(alice.hub_seat, one.hub_seat);
        assert_eq!(
            require(&db, &first.peer, first.generation, "seat-Alice").unwrap(),
            alice
        );
        assert!(require(&db, &second.peer, second.generation, "seat-Alice").is_err());
        assert!(
            claim(
                &mut db,
                NOW,
                &second.peer,
                second.generation,
                "seat-Alice",
                "Alice"
            )
            .is_err()
        );
    }

    #[test]
    fn recovery_and_restart_preserve_room_cursors_and_pending_mail() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hub.db");
        let mut db = Connection::open(&path).unwrap();
        migrate_fixture(&db);
        crate::federation::pairs::initialize(&mut db, "LocalHub").unwrap();
        setup(&mut db);
        add_agent(&db, "Alice");
        db.execute_batch(
            "INSERT INTO hook_session VALUES('prior','Alice',1);
             INSERT INTO agent_room VALUES('Alice','work',101);
             INSERT INTO message(at_ms,sender,kind,body) VALUES(1,'Bob','pm','pending');
             INSERT INTO delivery(message_id,recipient) VALUES(1,'Alice');",
        )
        .unwrap();
        let machine = machine(&mut db, 0);
        assert!(
            recover(
                &mut db,
                NOW,
                &machine.peer,
                machine.generation,
                "seat-Alice",
                "Alice",
                "wrong-old-seat"
            )
            .is_err()
        );
        let alice = recover(
            &mut db,
            NOW,
            &machine.peer,
            machine.generation,
            "seat-Alice",
            "Alice",
            "seat-Alice",
        )
        .unwrap();
        let other = claim(
            &mut db,
            NOW,
            &machine.peer,
            machine.generation,
            "seat-Bob",
            "Bob",
        )
        .unwrap();
        assert_ne!(alice.binding_id, other.binding_id);
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM hook_session WHERE session='prior'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        drop(db);

        let mut db = Connection::open(&path).unwrap();
        migrate_fixture(&db);
        setup(&mut db);
        assert_eq!(
            require(&db, &machine.peer, machine.generation, "seat-Alice").unwrap(),
            alice
        );
        let (rooms, cursor, mail): (i64, i64, i64) = db
            .query_row(
                "SELECT (SELECT count(*) FROM agent_room WHERE name='Alice'),
                (SELECT cursor FROM agent_room WHERE name='Alice' AND room='work'),
                (SELECT count(*) FROM delivery WHERE recipient='Alice' AND delivered_ms IS NULL)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!((rooms, cursor, mail), (2, 101, 1));
        grants::revoke(&mut db, &machine.peer).unwrap();
        assert!(require(&db, &machine.peer, machine.generation, "seat-Alice").is_err());
    }

    #[test]
    fn revoked_machine_cannot_move_a_legacy_seat_with_the_old_generation() {
        let mut db = fixture();
        setup(&mut db);
        add_agent(&db, "Alice");
        let grant = machine(&mut db, 0);
        let revoked = grants::revoke(&mut db, &grant.peer).unwrap().unwrap();
        for generation in [grant.generation, revoked.generation] {
            assert!(
                recover(
                    &mut db,
                    NOW + 1,
                    &grant.peer,
                    generation,
                    "claimed",
                    "Alice",
                    "seat-Alice",
                )
                .is_err()
            );
        }
        // The original seat is still eligible for a distinct, approved recovery.
        let next = machine(&mut db, 1);
        let recovered = recover(
            &mut db,
            NOW + 2,
            &next.peer,
            next.generation,
            "claimed",
            "Alice",
            "seat-Alice",
        )
        .unwrap();
        assert_eq!(recovered.name, "Alice");
    }

    #[test]
    fn expired_and_unverified_grants_cannot_recover_even_with_exact_old_seat() {
        let mut db = fixture();
        setup(&mut db);
        add_agent(&db, "Alice");
        let request = request(0);
        let approval = grants::approve(&mut db, NOW, &request).unwrap();
        assert!(
            grants::activate(&mut db, approval.expires_ms, &request.peer)
                .unwrap()
                .is_none()
        );
        assert!(
            recover(
                &mut db,
                approval.expires_ms,
                &request.peer,
                1,
                "claimed",
                "Alice",
                "seat-Alice"
            )
            .is_err()
        );
        assert!(
            recover(
                &mut db,
                NOW,
                "WrongPeer",
                1,
                "claimed",
                "Alice",
                "seat-Alice"
            )
            .is_err()
        );
    }
}
