//! Transactional outbound queue, quota accounting, and delivery reconciliation.

use super::{
    pairs::{self, DbResult, random_id, sql},
    status::{self, State},
};
use crate::core::{FederatedDm, Settings};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

const SCHEMA: &str = include_str!("../../assets/sql/federation-outbox.sql");
const PENDING_COLUMNS: &str =
    "o.id, o.origin, o.destination, o.sender, o.recipient, o.body, o.deadline_ms,
     o.attempts, o.possible_delivery, p.generation";

pub(crate) const HORIZON_MS: i64 = 300_000;
pub(crate) const MAX_TEXT_BYTES: usize = 4096;
const MAX_AGENT_PENDING: i64 = 8;
const MAX_PEER_PENDING: i64 = 128;
const MAX_HUB_PENDING: i64 = 512;
const MAX_PEER_BYTES: i64 = 256 * 1024;
const MAX_HUB_BYTES: i64 = 1024 * 1024;
const MAX_PRIVATE_COOLDOWN_MS: i64 = 86_400_000;

/// A queue entry addressed to the currently selected pairing generation.
/// Only `mark_attempt` allows the worker to expose immutable bytes to transport.
#[derive(Debug)]
pub(crate) struct Pending {
    pub dm: FederatedDm,
    pub deadline_ms: i64,
    pub attempts: i64,
    pub possible_delivery: bool,
    pub generation: i64,
}

/// Result of a particular attempt for the identified pairing generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Settlement {
    Accepted,
    Rejected,
    /// This attempt sent no application bytes.
    NotSent(i64),
    RetryAt(i64),
    DefinitivelyRejected,
}

/// Apply the outgoing storage schema after the normal chat and pair migrations.
pub(crate) fn migrate(db: &Connection) -> DbResult<()> {
    db.execute_batch(SCHEMA).map_err(sql)
}

pub(super) fn valid_text(text: &str) -> bool {
    !text.trim().is_empty()
        && text.len() <= MAX_TEXT_BYTES
        && !text
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
}

/// Fixture helper for the default policy with whole-second sender cooldowns.
#[cfg(test)]
pub(crate) fn enqueue(
    db: &mut Connection,
    now: i64,
    destination: &str,
    sender: &str,
    recipient: &str,
    text: &str,
    cooldown_ms: i64,
) -> DbResult<String> {
    let settings = Settings {
        private_cooldown_s: cooldown_ms / 1000,
        ..Settings::default()
    };
    enqueue_with_settings(db, now, destination, sender, recipient, text, &settings)
}

/// Charge quota and cooldown exactly once under the current hub settings.
/// Previously queued work keeps its committed deadline when quotas shrink.
pub(crate) fn enqueue_with_settings(
    db: &mut Connection,
    now: i64,
    destination: &str,
    sender: &str,
    recipient: &str,
    text: &str,
    settings: &Settings,
) -> DbResult<String> {
    let horizon = settings
        .federation_ttl_s
        .saturating_mul(1000)
        .min(HORIZON_MS);
    let cooldown_ms = settings.private_cooldown_s.saturating_mul(1000);
    if !crate::names::valid(recipient) {
        return Err("bad recipients".into());
    }
    if !valid_text(text) {
        return Err("invalid federation message text".into());
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let hub = pairs::local(&tx)?.ok_or("federation disabled")?;
    let pair = pairs::get(&tx, destination)?
        .filter(|pair| pair.active)
        .ok_or("unknown hub")?;
    let (sender, owner_generation) = status::ensure_owner(&tx, sender)?;
    let recipient = crate::names::key(recipient);
    let cooldown_ms = cooldown_ms.clamp(0, MAX_PRIVATE_COOLDOWN_MS);
    if cooldown_ms > 0 {
        let last: Option<i64> = tx
            .query_row(
                "SELECT sent_ms FROM federation_cooldown
            WHERE sender = ?1 AND destination = ?2 AND recipient = ?3",
                params![sender, destination, recipient],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql)?;
        if let Some(last) = last {
            let wait = last.saturating_add(cooldown_ms).saturating_sub(now);
            if wait > 0 {
                let seconds = wait.saturating_add(999) / 1000;
                return Err(format!("cooldown {seconds}s: {recipient}@{}", pair.alias));
            }
        }
    }
    let mut dm = FederatedDm {
        id: random_id(),
        origin: hub.hub_id,
        destination: pair.hub_id,
        sender,
        recipient,
        text: text.into(),
        remaining_ms: horizon as u64,
    };
    if super::wire::request(&dm).is_none() {
        return Err("invalid federation message text".into());
    }
    let bytes = dm.immutable_bytes().len() as i64;
    let (agent_count, peer_count, hub_count, peer_bytes, hub_bytes): (i64, i64, i64, i64, i64) = tx
        .query_row(
            "SELECT count(*) FILTER (WHERE sender = ?1), count(*) FILTER (WHERE destination = ?2),
                count(*), coalesce(sum(size_bytes) FILTER (WHERE destination = ?2), 0),
                coalesce(sum(size_bytes), 0)
            FROM federation_outbox WHERE state = 'queued' AND deadline_ms > ?3",
            params![dm.sender, dm.destination, now],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .map_err(sql)?;
    if agent_count >= settings.federation_queue_agent.min(MAX_AGENT_PENDING)
        || peer_count >= settings.federation_queue_peer.min(MAX_PEER_PENDING)
        || hub_count >= settings.federation_queue_hub.min(MAX_HUB_PENDING)
        || peer_bytes + bytes > MAX_PEER_BYTES
        || hub_bytes + bytes > MAX_HUB_BYTES
    {
        return Err("outbound queue full".into());
    }
    let mut inserted = false;
    // A collision never replaces an existing row or consumes cooldown. The
    // outbox and still-visible failure notices both expose their stable IDs.
    for _ in 0..4 {
        let changed = tx
            .execute(
                "INSERT INTO federation_outbox(id, origin, destination, sender, owner_generation,
                recipient, body, size_bytes, created_ms, deadline_ms, next_attempt_ms)
            SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?9
            WHERE NOT EXISTS (SELECT 1 FROM federation_notice WHERE id = ?1)
            ON CONFLICT(id) DO NOTHING",
                params![
                    dm.id,
                    dm.origin,
                    dm.destination,
                    dm.sender,
                    owner_generation,
                    dm.recipient,
                    dm.text,
                    bytes,
                    now,
                    now.saturating_add(horizon)
                ],
            )
            .map_err(sql)?;
        if changed != 0 {
            inserted = true;
            break;
        }
        dm.id = random_id();
    }
    if !inserted {
        return Err("could not allocate message ID".into());
    }
    tx.execute(
        "INSERT INTO federation_cooldown(sender, destination, recipient, sent_ms) VALUES(?1, ?2, ?3, ?4)
        ON CONFLICT(sender, destination, recipient) DO UPDATE SET sent_ms = excluded.sent_ms",
        params![dm.sender, dm.destination, dm.recipient, now],
    ).map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(dm.id)
}

fn read_pending(row: &Row<'_>, now: i64) -> rusqlite::Result<Pending> {
    let deadline_ms: i64 = row.get(6)?;
    Ok(Pending {
        dm: FederatedDm {
            id: row.get(0)?,
            origin: row.get(1)?,
            destination: row.get(2)?,
            sender: row.get(3)?,
            recipient: row.get(4)?,
            text: row.get(5)?,
            remaining_ms: deadline_ms.saturating_sub(now).max(0) as u64,
        },
        deadline_ms,
        attempts: row.get(7)?,
        possible_delivery: row.get(8)?,
        generation: row.get(9)?,
    })
}

/// Return a bounded set of due entries for active, compatible pairings.
/// Callers must claim an entry with `mark_attempt` before passing bytes onward.
pub(crate) fn due(db: &Connection, now: i64, limit: usize) -> DbResult<Vec<Pending>> {
    let mut stmt = db
        .prepare_cached(&format!(
            "SELECT {PENDING_COLUMNS} FROM federation_outbox o JOIN federation_pair p
            ON p.hub_id = o.destination
        WHERE o.state = 'queued' AND o.deadline_ms > ?1 AND o.next_attempt_ms <= ?1
            AND p.active = 1 AND p.incompatible = 0
        ORDER BY o.next_attempt_ms, o.created_ms, o.id LIMIT ?2"
        ))
        .map_err(sql)?;
    stmt.query_map(
        params![now, limit.min(MAX_HUB_PENDING as usize) as i64],
        |row| read_pending(row, now),
    )
    .map_err(sql)?
    .collect::<Result<_, _>>()
    .map_err(sql)
}

/// Atomically reserve the attempt and record that delivery becomes possible
/// before returning a live entry. Recalculates remaining lifetime at this step.
pub(crate) fn mark_attempt(
    db: &mut Connection,
    id: &str,
    generation: i64,
    now: i64,
    next_attempt_ms: i64,
) -> DbResult<Option<Pending>> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let changed = tx
        .execute(
            "UPDATE federation_outbox AS o SET attempts = attempts + 1,
            prior_possible_delivery = possible_delivery, possible_delivery = 1,
            attempt_generation = ?2, next_attempt_ms = min(deadline_ms, ?4)
        WHERE o.id = ?1 AND o.state = 'queued' AND o.deadline_ms > ?3 AND o.next_attempt_ms <= ?3
            AND EXISTS (SELECT 1 FROM federation_pair WHERE hub_id = o.destination
                AND generation = ?2 AND active = 1 AND incompatible = 0)",
            params![
                id,
                generation,
                now,
                next_attempt_ms.max(now.saturating_add(1))
            ],
        )
        .map_err(sql)?;
    if changed == 0 {
        return Ok(None);
    }
    let pending = tx
        .query_row(
            &format!(
                "SELECT {PENDING_COLUMNS} FROM federation_outbox o JOIN federation_pair p
            ON p.hub_id = o.destination WHERE o.id = ?1"
            ),
            [id],
            |row| read_pending(row, now),
        )
        .map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(Some(pending))
}

/// Apply a correlated attempt result only while its pairing generation and
/// deadline are live. An ambiguous refusal on a later attempt preserves
/// uncertainty until the original deadline.
pub(crate) fn settle(
    db: &mut Connection,
    id: &str,
    generation: i64,
    now: i64,
    settlement: Settlement,
) -> DbResult<bool> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let live: Option<(String, bool, i64)> = tx
        .query_row(
            "SELECT o.owner_generation, o.prior_possible_delivery, o.deadline_ms
        FROM federation_outbox o JOIN federation_pair p ON p.hub_id = o.destination
        WHERE o.id = ?1 AND o.state = 'queued' AND o.attempt_generation = ?2
            AND o.deadline_ms > ?3 AND p.generation = ?2 AND p.active = 1",
            params![id, generation, now],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(sql)?;
    let Some((owner, prior_possible, deadline)) = live else {
        return Ok(false);
    };
    match settlement {
        Settlement::Accepted => status::settle_terminal(&tx, id, &owner, State::Accepted, now)?,
        Settlement::DefinitivelyRejected => {
            status::settle_terminal(&tx, id, &owner, State::Rejected, now)?;
        }
        Settlement::Rejected if !prior_possible => {
            status::settle_terminal(&tx, id, &owner, State::Rejected, now)?;
        }
        Settlement::Rejected | Settlement::RetryAt(_) | Settlement::NotSent(_) => {
            let next = match settlement {
                Settlement::RetryAt(next) | Settlement::NotSent(next) => {
                    next.max(now.saturating_add(1)).min(deadline)
                }
                _ => deadline,
            };
            tx.execute(
                "UPDATE federation_outbox SET next_attempt_ms = ?2, attempt_generation = NULL,
                    possible_delivery = CASE WHEN ?3 THEN prior_possible_delivery ELSE possible_delivery END
                WHERE id = ?1",
                params![id, next, matches!(settlement, Settlement::NotSent(_))],
            )
            .map_err(sql)?;
        }
    }
    status::prune(&tx, now)?;
    tx.commit().map_err(sql)?;
    Ok(true)
}

/// Finalize expired work independently of route availability, releasing its
/// payload and quota. Preserve the original deadline as the settlement clock.
pub(crate) fn expire(db: &mut Connection, now: i64) -> DbResult<usize> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let expired =
        {
            let mut stmt = tx.prepare_cached(
            "SELECT id, owner_generation, possible_delivery, deadline_ms FROM federation_outbox
            WHERE state = 'queued' AND deadline_ms <= ?1 ORDER BY deadline_ms, id",
        ).map_err(sql)?;
            stmt.query_map([now], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, bool>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?
        };
    for (id, owner, possible, deadline) in &expired {
        let state = if *possible {
            State::Unconfirmed
        } else {
            State::Expired
        };
        status::settle_terminal(&tx, id, owner, state, *deadline)?;
    }
    status::prune(&tx, now)?;
    tx.execute(
        "DELETE FROM federation_cooldown WHERE sent_ms <= ?1",
        [now.saturating_sub(MAX_PRIVATE_COOLDOWN_MS)],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(expired.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::pairs::tests::{add_agent, approval, fixture, migrate_fixture};
    use std::sync::Barrier;

    const NOW: i64 = 1_700_000_000_000;

    fn seed(
        db: &mut Connection,
        peer: &str,
        group: usize,
        count: usize,
        body: &str,
    ) -> Vec<String> {
        (0..count)
            .map(|index| {
                let sender = format!("Agent{group}x{}", index / MAX_AGENT_PENDING as usize);
                if index % MAX_AGENT_PENDING as usize == 0 {
                    add_agent(db, &sender);
                }
                enqueue(db, NOW, peer, &sender, "Bob", body, 0).unwrap()
            })
            .collect()
    }

    #[test]
    fn quota_shrink_blocks_admission_without_rewriting_deadlines() {
        let mut db = fixture();
        let peer = pairs::approve(&mut db, &approval(1)).unwrap().hub_id;
        add_agent(&db, "Alice");
        for _ in 0..2 {
            enqueue(&mut db, NOW, &peer, "Alice", "Bob", "one", 0).unwrap();
        }
        let settings = Settings {
            federation_queue_agent: 1,
            federation_queue_peer: 1,
            federation_queue_hub: 1,
            federation_ttl_s: 2,
            private_cooldown_s: 0,
            ..Settings::default()
        };
        let send = |db: &mut Connection, now| {
            enqueue_with_settings(db, now, &peer, "Alice", "Bob", "two", &settings)
        };
        assert_eq!(
            send(&mut db, NOW + 3000).unwrap_err(),
            "outbound queue full"
        );
        let pending = due(&db, NOW + 3000, 10).unwrap();
        assert_eq!(pending.len(), 2);
        assert!(pending.iter().all(|p| p.deadline_ms == NOW + HORIZON_MS));
        let next = NOW + HORIZON_MS;
        expire(&mut db, next).unwrap();
        send(&mut db, next).unwrap();
        assert_eq!(due(&db, next, 10).unwrap()[0].deadline_ms, next + 2000);
    }

    #[test]
    fn entry_quotas_are_independent_and_expiry_releases_them() {
        let mut db = fixture();
        let peers: Vec<_> = (1..=5)
            .map(|index| pairs::approve(&mut db, &approval(index)).unwrap().hub_id)
            .collect();
        add_agent(&db, "Alice");
        for index in 0..MAX_AGENT_PENDING as usize {
            enqueue(&mut db, NOW, &peers[index % 4], "Alice", "Bob", "hi", 0).unwrap();
        }
        assert_eq!(
            enqueue(&mut db, NOW, &peers[4], "Alice", "Bob", "hi", 0).unwrap_err(),
            "outbound queue full"
        );
        add_agent(&db, "Carla");
        assert!(enqueue(&mut db, NOW, &peers[4], "Carla", "Bob", "hi", 0).is_ok());
        expire(&mut db, NOW + HORIZON_MS).unwrap();

        for (index, peer) in peers[..4].iter().enumerate() {
            seed(&mut db, peer, index, MAX_PEER_PENDING as usize, "hi");
        }
        assert_eq!(due(&db, NOW, 1000).unwrap().len(), MAX_HUB_PENDING as usize);
        assert_eq!(
            enqueue(&mut db, NOW, &peers[4], "Carla", "Bob", "hi", 0).unwrap_err(),
            "outbound queue full"
        );
        assert!(
            enqueue(
                &mut db,
                NOW + HORIZON_MS,
                &peers[4],
                "Carla",
                "Bob",
                "hi",
                0
            )
            .is_ok()
        );

        let mut db = fixture();
        let peer = pairs::approve(&mut db, &approval(1)).unwrap().hub_id;
        let other = pairs::approve(&mut db, &approval(2)).unwrap().hub_id;
        seed(&mut db, &peer, 1, MAX_PEER_PENDING as usize, "hi");
        add_agent(&db, "Alice");
        assert_eq!(
            enqueue(&mut db, NOW, &peer, "Alice", "Bob", "hi", 0).unwrap_err(),
            "outbound queue full"
        );
        assert!(enqueue(&mut db, NOW, &other, "Alice", "Bob", "hi", 0).is_ok());
    }

    #[test]
    fn pending_bytes_and_encoded_frame_capacity_are_enforced() {
        let mut db = fixture();
        let peers: Vec<_> = (1..=6)
            .map(|index| pairs::approve(&mut db, &approval(index)).unwrap().hub_id)
            .collect();
        add_agent(&db, "Alice");
        let escaped = char::from(92).to_string().repeat(4096);
        assert_eq!(
            enqueue(&mut db, NOW, &peers[0], "Alice", "Bob", &escaped, 0).unwrap_err(),
            "invalid federation message text",
        );
        let body = "a".repeat(4096);
        seed(&mut db, &peers[0], 0, 62, &body);
        let (_, bytes): (i64, i64) = db
            .query_row(
                "SELECT count(*), sum(size_bytes) FROM federation_outbox WHERE destination = ?1",
                [&peers[0]],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(bytes <= MAX_PEER_BYTES);
        assert_eq!(
            enqueue(&mut db, NOW, &peers[0], "Alice", "Bob", &body, 0).unwrap_err(),
            "outbound queue full"
        );
        for (index, peer) in peers[1..4].iter().enumerate() {
            seed(&mut db, peer, index + 1, 62, &body);
        }
        let mut admitted = 0;
        while enqueue(&mut db, NOW, &peers[4], "Alice", "Bob", &body, 0).is_ok() {
            admitted += 1;
        }
        assert!(admitted < MAX_AGENT_PENDING);
        add_agent(&db, "Carla");
        assert_eq!(
            enqueue(&mut db, NOW, &peers[5], "Carla", "Bob", &body, 0).unwrap_err(),
            "outbound queue full"
        );
        assert!(enqueue(&mut db, NOW, &peers[5], "Carla", "Bob", "hi", 0).is_ok());
    }

    #[test]
    fn concurrent_enqueue_does_not_exceed_a_senders_limit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hub.db");
        let mut db = Connection::open(&path).unwrap();
        // Use the hub's journal mode for all twelve independent connections.
        db.pragma_update(None, "journal_mode", "WAL").unwrap();
        migrate_fixture(&db);
        pairs::initialize(&mut db, "LocalHub").unwrap();
        add_agent(&db, "Alice");
        let peer = pairs::approve(&mut db, &approval(1)).unwrap().hub_id;
        let barrier = Barrier::new(12);
        let accepted = std::thread::scope(|scope| {
            let workers = (0..12)
                .map(|_| {
                    scope.spawn(|| {
                        let mut db = Connection::open(&path).unwrap();
                        // Test the admission decision after SQLite grants the write lock.
                        // All eleven competing writers can run before this worker resumes.
                        db.busy_timeout(std::time::Duration::from_secs(60)).unwrap();
                        barrier.wait();
                        match enqueue(&mut db, NOW, &peer, "Alice", "Bob", "hi", 0) {
                            Ok(_) => 1,
                            Err(error) if error == "outbound queue full" => 0,
                            Err(error) => panic!("{error}"),
                        }
                    })
                })
                .collect::<Vec<_>>();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .sum::<i64>()
        });
        assert_eq!(accepted, MAX_AGENT_PENDING);
        assert_eq!(
            due(&db, NOW, 100).unwrap().len(),
            MAX_AGENT_PENDING as usize
        );
    }

    #[test]
    fn federated_connection_requires_full_commits_after_each_open() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("durability.db");
        for _ in 0..2 {
            let db = Connection::open(&path).unwrap();
            db.pragma_update(None, "journal_mode", "WAL").unwrap();
            migrate_fixture(&db);
            db.pragma_update(None, "synchronous", "NORMAL").unwrap();
            crate::federation::migrate(&db).unwrap();
            let mode: i32 = db
                .pragma_query_value(None, "synchronous", |row| row.get(0))
                .unwrap();
            assert_eq!(mode, 2);
        }
    }

    #[test]
    fn cooldown_stays_with_the_owner_and_ends_on_transfer_release_or_deletion() {
        for change in ["transfer", "release", "delete"] {
            let mut db = fixture();
            let peer = pairs::approve(&mut db, &approval(1)).unwrap().hub_id;
            for sender in ["Alice", "Carla"] {
                add_agent(&db, sender);
                enqueue(&mut db, NOW, &peer, sender, "Bob", "first", 1000).unwrap();
            }
            // Reapplying the schema must preserve active cooldowns.
            migrate(&db).unwrap();
            let again =
                |db: &mut Connection, name| enqueue(db, NOW, &peer, name, "bOb", "second", 1000);
            assert_eq!(
                again(&mut db, "Alice").unwrap_err(),
                "cooldown 1s: bob@Hub1"
            );
            match change {
                "transfer" => {
                    let tx = db.transaction().unwrap();
                    status::invalidate_owner(&tx, "Alice").unwrap();
                    tx.execute("UPDATE agent SET seat='other' WHERE name='Alice'", [])
                        .unwrap();
                    tx.commit().unwrap();
                }
                "release" => {
                    db.execute("UPDATE agent SET seat=NULL WHERE name='Alice'", [])
                        .unwrap();
                    db.execute("UPDATE agent SET seat='other' WHERE name='Alice'", [])
                        .unwrap();
                }
                _ => {
                    db.execute("DELETE FROM agent WHERE name='Alice'", [])
                        .unwrap();
                    add_agent(&db, "Alice");
                }
            }
            again(&mut db, "Alice").unwrap();
            assert_eq!(
                again(&mut db, "Carla").unwrap_err(),
                "cooldown 1s: bob@Hub1"
            );
            assert_eq!(due(&db, NOW, 10).unwrap().len(), 3);
        }
    }

    #[test]
    fn settlement_and_notice_keep_uncertainty_across_restart_and_owner_reuse() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hub.db");
        let mut db = Connection::open(&path).unwrap();
        migrate_fixture(&db);
        pairs::initialize(&mut db, "LocalHub").unwrap();
        add_agent(&db, "Alice");
        add_agent(&db, "Carla");
        let pair = pairs::approve(&mut db, &approval(1)).unwrap();
        let ambiguous = enqueue(&mut db, NOW, &pair.hub_id, "Alice", "Bob", "hello", 1000).unwrap();
        assert_eq!(
            enqueue(&mut db, NOW, &pair.hub_id, "Alice", "bOB", "again", 1000).unwrap_err(),
            "cooldown 1s: bob@Hub1"
        );
        let unsent = enqueue(&mut db, NOW, &pair.hub_id, "Carla", "Bob", "hello", 1000).unwrap();
        for id in [&ambiguous, &unsent] {
            assert!(
                mark_attempt(&mut db, id, pair.generation, NOW, NOW + 1000)
                    .unwrap()
                    .is_some()
            );
        }
        assert!(
            settle(
                &mut db,
                &unsent,
                pair.generation,
                NOW + 1,
                Settlement::NotSent(NOW + 1000)
            )
            .unwrap()
        );
        drop(db);

        let mut db = Connection::open(&path).unwrap();
        migrate_fixture(&db);
        let due = due(&db, NOW + 1000, 100).unwrap();
        assert!(
            due.iter()
                .any(|entry| entry.dm.id == ambiguous && entry.possible_delivery)
        );
        assert!(
            due.iter()
                .any(|entry| entry.dm.id == unsent && !entry.possible_delivery)
        );
        pairs::set_incompatible(&mut db, &pair.hub_id, pair.generation, true).unwrap();
        expire(&mut db, NOW + HORIZON_MS).unwrap();
        assert_eq!(
            status::get(&db, NOW + HORIZON_MS, "Alice", &ambiguous).unwrap(),
            Some(State::Unconfirmed)
        );
        assert_eq!(
            status::get(&db, NOW + HORIZON_MS, "Carla", &unsent).unwrap(),
            Some(State::Expired)
        );
        assert_eq!(
            status::get(&db, NOW + HORIZON_MS, "Carla", &ambiguous).unwrap(),
            None
        );
        assert!(
            status::pending_notices(&db, NOW + HORIZON_MS, "Carla", 5)
                .unwrap()
                .is_empty()
        );
        let notices = status::pending_notices(&db, NOW + HORIZON_MS, "Alice", 5).unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(
            status::consume_notices(&mut db, "Alice", std::slice::from_ref(&ambiguous)).unwrap(),
            1
        );
        assert_eq!(
            status::consume_notices(&mut db, "Alice", std::slice::from_ref(&ambiguous)).unwrap(),
            0
        );
        db.execute_batch(
            "UPDATE agent SET seat = NULL WHERE name = 'Alice';
            UPDATE agent SET seat = 'another-place' WHERE name = 'Alice';",
        )
        .unwrap();
        assert_eq!(
            status::get(&db, NOW + HORIZON_MS, "Alice", &ambiguous).unwrap(),
            None
        );
    }
}
