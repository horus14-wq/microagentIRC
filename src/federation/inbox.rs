//! Authenticated ingress, delivery expiry, and durable retry receipts.

use super::{
    outbox::{HORIZON_MS, valid_text},
    pairs::{self, DbResult, sql},
};
use crate::core::{FederatedDm, Settings};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

const SCHEMA: &str = include_str!("../../assets/sql/federation-inbox.sql");
// A reload cannot shorten the supported retry horizon or the in-flight
// application deadline. The dispatcher checks this against its own limits.
pub(crate) const RECEIPT_KEEP_MS: i64 = HORIZON_MS + 30_000 + 2_000;
const RECEIPTS_PER_PAIR: i64 = 4096;
const RECEIPTS_PER_HUB: i64 = 32_768;
const PEER_UNREAD_BYTES: i64 = 256 * 1024;
const HUB_UNREAD_BYTES: i64 = 1024 * 1024;
const MAX_RECIPIENT_UNREAD: i64 = 500;
const TOKEN: i64 = 60_000;

/// Internal ingress outcome. Wire mapping may deliberately combine errors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InboxOutcome {
    Accepted,
    Rejected,
    Retry,
    Conflict,
}

/// Result returned only after committing any corresponding newly stored state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Ingest {
    pub outcome: InboxOutcome,
    pub message_id: Option<i64>,
    pub new_message: bool,
    pub durable: bool,
}

impl Ingest {
    fn unrecorded(outcome: InboxOutcome) -> Self {
        Self {
            outcome,
            message_id: None,
            new_message: false,
            durable: false,
        }
    }

    fn recorded(message_id: Option<i64>, new_message: bool) -> Self {
        Self {
            outcome: if message_id.is_some() {
                InboxOutcome::Accepted
            } else {
                InboxOutcome::Rejected
            },
            message_id,
            new_message,
            durable: true,
        }
    }
}

/// Apply the incoming schema after the chat and federation registry migrations.
pub(crate) fn migrate(db: &Connection) -> DbResult<()> {
    db.execute_batch(SCHEMA).map_err(sql)
}

struct InboundPair {
    handle: String,
    rate: i64,
    burst: i64,
}

fn verified_pair(
    tx: &Transaction<'_>,
    origin: &str,
    destination: &str,
    peer_id: &str,
    generation: i64,
) -> DbResult<Option<InboundPair>> {
    tx.query_row(
        "SELECT p.handle, p.ingress_per_minute, p.ingress_burst
        FROM federation_pair p, federation_hub h
        WHERE p.hub_id = ?1 AND h.hub_id = ?2 AND p.peer_id = ?3
            AND p.generation = ?4 AND p.active = 1",
        params![origin, destination, peer_id, generation],
        |row| {
            Ok(InboundPair {
                handle: row.get(0)?,
                rate: row.get(1)?,
                burst: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(sql)
}

pub(super) fn take_token(
    tx: &Transaction<'_>,
    origin: Option<&str>,
    rate: i64,
    burst: i64,
    now: i64,
) -> DbResult<bool> {
    let stored: Option<(i64, i64)> = if let Some(origin) = origin {
        tx.query_row(
            "SELECT credit, updated_ms FROM federation_ingress_budget WHERE origin_hub_id = ?1",
            [origin],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(sql)?
    } else {
        tx.query_row(
            "SELECT credit, updated_ms FROM federation_hub_budget WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(sql)?
    };
    let capacity = burst * TOKEN;
    let (credit, last) = stored.unwrap_or((capacity, now));
    // Fractional token credit prevents a steady stream of subinterval
    // attempts from losing the remainder of each refill.
    let elapsed = now.saturating_sub(last).max(0);
    let available = credit
        .saturating_add(elapsed.saturating_mul(rate))
        .min(capacity);
    if available < TOKEN {
        return Ok(false);
    }
    if let Some(origin) = origin {
        tx.execute(
        "INSERT INTO federation_ingress_budget(origin_hub_id, credit, updated_ms) VALUES(?1, ?2, ?3)
        ON CONFLICT(origin_hub_id) DO UPDATE SET credit = excluded.credit, updated_ms = excluded.updated_ms",
        params![origin, available - TOKEN, now.max(last)],
    ).map_err(sql)?;
    } else {
        tx.execute("INSERT INTO federation_hub_budget(singleton,credit,updated_ms) VALUES(1,?1,?2)
            ON CONFLICT(singleton) DO UPDATE SET credit=excluded.credit, updated_ms=excluded.updated_ms",
            params![available-TOKEN,now.max(last)]).map_err(sql)?;
    }
    Ok(true)
}

fn receipt_space(tx: &Transaction<'_>, origin: &str, now: i64) -> DbResult<bool> {
    tx.execute(
        "DELETE FROM federation_inbox_receipt WHERE retain_until_ms <= ?1",
        [now],
    )
    .map_err(sql)?;
    let (per_pair, total): (i64, i64) = tx.query_row(
        "SELECT count(*) FILTER (WHERE origin_hub_id = ?1), count(*) FROM federation_inbox_receipt",
        [origin],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(sql)?;
    Ok(per_pair < RECEIPTS_PER_PAIR && total < RECEIPTS_PER_HUB)
}

fn recipient(
    tx: &Transaction<'_>,
    dm: &FederatedDm,
    max_private_chars: usize,
) -> DbResult<Option<String>> {
    if dm.text.chars().count() > max_private_chars {
        return Ok(None);
    }
    tx.query_row(
        "SELECT a.name FROM agent a JOIN federation_recipient r
            ON r.recipient = a.name AND r.hub_id = ?1
        WHERE a.name = ?2",
        params![dm.origin, dm.recipient],
        |row| row.get(0),
    )
    .optional()
    .map_err(sql)
}

fn inbox_space(
    tx: &Transaction<'_>,
    origin: &str,
    recipient: &str,
    bytes: i64,
    now: i64,
) -> DbResult<bool> {
    let (peer, total): (i64, i64) = tx
        .query_row(
            "SELECT coalesce(sum(f.size_bytes) FILTER (WHERE f.origin_hub_id = ?1), 0),
            coalesce(sum(f.size_bytes), 0)
        FROM federation_message f JOIN delivery d ON d.message_id = f.message_id
        WHERE f.expires_ms > ?2 AND d.delivered_ms IS NULL",
            params![origin, now],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(sql)?;
    if peer + bytes > PEER_UNREAD_BYTES || total + bytes > HUB_UNREAD_BYTES {
        return Ok(false);
    }
    let unread: i64 = tx.query_row(
        "SELECT count(*) FROM delivery d LEFT JOIN federation_message f ON f.message_id = d.message_id
        WHERE d.recipient = ?1 AND d.delivered_ms IS NULL
            AND (f.expires_ms IS NULL OR f.expires_ms > ?2)",
        params![recipient, now],
        |row| row.get(0),
    ).map_err(sql)?;
    Ok(unread < MAX_RECIPIENT_UNREAD)
}

fn insert_message(
    tx: &Transaction<'_>,
    dm: &FederatedDm,
    recipient: &str,
    handle: &str,
    now: i64,
    bytes: i64,
    ttl_ms: i64,
) -> DbResult<i64> {
    tx.execute(
        "INSERT INTO message(at_ms, sender, kind, body, machine, room)
        VALUES(?1, ?2, 'pm', ?3, '', '')",
        params![now, dm.sender, dm.text],
    )
    .map_err(sql)?;
    let message_id = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO delivery(message_id, recipient) VALUES(?1, ?2)",
        params![message_id, recipient],
    )
    .map_err(sql)?;
    let expires = now.saturating_add((dm.remaining_ms as i64).min(ttl_ms));
    tx.execute(
        "INSERT INTO federation_message(message_id, origin_hub_id, origin_handle, expires_ms, size_bytes)
        VALUES(?1, ?2, ?3, ?4, ?5)",
        params![message_id, dm.origin, handle, expires, bytes],
    ).map_err(sql)?;
    Ok(message_id)
}

/// Check the currently authorized Noise context and atomically settle one
/// request. Load an existing receipt before checking mutable grants and
/// budgets, and never extend the message expiry on replay.
pub(crate) fn ingest(
    db: &mut Connection,
    now: i64,
    peer_id: &str,
    generation: i64,
    dm: &FederatedDm,
    max_private_chars: usize,
    settings: &Settings,
) -> DbResult<Ingest> {
    if !pairs::valid_id(&dm.origin)
        || !pairs::valid_id(&dm.destination)
        || !pairs::valid_id(&dm.id)
        || !crate::names::valid(&dm.sender)
        || !crate::names::valid(&dm.recipient)
        || dm.recipient.bytes().any(|byte| byte.is_ascii_uppercase())
        || !valid_text(&dm.text)
        || !(1..=HORIZON_MS as u64).contains(&dm.remaining_ms)
    {
        return Ok(Ingest::unrecorded(InboxOutcome::Rejected));
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let Some(pair) = verified_pair(&tx, &dm.origin, &dm.destination, peer_id, generation)? else {
        return Ok(Ingest::unrecorded(InboxOutcome::Rejected));
    };
    let digest = dm.digest();
    let recorded: Option<(Vec<u8>, Option<i64>)> = tx
        .query_row(
            "SELECT digest, message_id FROM federation_inbox_receipt
        WHERE origin_hub_id = ?1 AND wire_id = ?2 AND retain_until_ms > ?3",
            params![dm.origin, dm.id, now],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(sql)?;
    if let Some((previous, message_id)) = recorded {
        return Ok(if previous.as_slice() == digest.as_slice() {
            Ingest::recorded(message_id, false)
        } else {
            Ingest::unrecorded(InboxOutcome::Conflict)
        });
    }
    // Either both reservations commit or neither does. A depleted peer
    // cannot spend shared credit and a full hub cannot spend peer credit.
    if !take_token(
        &tx,
        Some(&dm.origin),
        pair.rate.min(settings.federation_peer_per_minute),
        pair.burst.min(settings.federation_peer_burst),
        now,
    )? || !take_token(
        &tx,
        None,
        settings.federation_hub_per_minute,
        settings.federation_hub_burst,
        now,
    )? {
        return Ok(Ingest::unrecorded(InboxOutcome::Retry));
    }
    if !receipt_space(&tx, &dm.origin, now)? {
        tx.commit().map_err(sql)?;
        return Ok(Ingest::unrecorded(InboxOutcome::Retry));
    }
    let mut message_id = None;
    if let Some(recipient) = recipient(&tx, dm, max_private_chars)? {
        let bytes = dm.immutable_bytes().len() as i64;
        if !inbox_space(&tx, &dm.origin, &recipient, bytes, now)? {
            tx.commit().map_err(sql)?;
            return Ok(Ingest::unrecorded(InboxOutcome::Retry));
        }
        message_id = Some(insert_message(
            &tx,
            dm,
            &recipient,
            &pair.handle,
            now,
            bytes,
            settings
                .federation_ttl_s
                .saturating_mul(1000)
                .min(HORIZON_MS),
        )?);
    }
    tx.execute(
        "INSERT INTO federation_inbox_receipt(origin_hub_id, wire_id, digest, outcome, message_id,
            retain_until_ms) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            dm.origin,
            dm.id,
            digest.as_slice(),
            if message_id.is_some() {
                "accepted"
            } else {
                "rejected"
            },
            message_id,
            now.saturating_add(RECEIPT_KEEP_MS)
        ],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(Ingest::recorded(message_id, message_id.is_some()))
}

/// Delete expired bodies and receipts on their independent clocks. Origin
/// metadata and delivery rows cascade when the base message is removed.
pub(crate) fn prune(db: &mut Connection, now: i64) -> DbResult<()> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    tx.execute(
        "DELETE FROM message WHERE id IN (
            SELECT message_id FROM federation_message WHERE expires_ms <= ?1
        )",
        [now],
    )
    .map_err(sql)?;
    tx.execute(
        "DELETE FROM federation_inbox_receipt WHERE retain_until_ms <= ?1",
        [now],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::{
        outbox,
        pairs::{
            PairApproval,
            tests::{add_agent, approval, fixture, migrate_fixture},
        },
        wire,
    };

    const NOW: i64 = 1_700_900_000_000;

    fn request(db: &Connection, number: u64) -> FederatedDm {
        FederatedDm {
            id: format!("{number:032x}"),
            origin: approval(1).hub_id,
            destination: pairs::local(db).unwrap().unwrap().hub_id,
            sender: "Alice".into(),
            recipient: "bob".into(),
            text: "hello".into(),
            remaining_ms: 5000,
        }
    }

    fn deliver(db: &mut Connection, when: i64, dm: &FederatedDm) -> Ingest {
        let pair = pairs::get(db, &dm.origin).unwrap().unwrap();
        ingest(
            db,
            when,
            &pair.peer_id,
            pair.generation,
            dm,
            512,
            &Settings::default(),
        )
        .unwrap()
    }

    fn rows(db: &Connection, table: &str) -> i64 {
        db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
    }

    // Seed actual attributed, unread deliveries with the protocol's byte
    // accounting. Avoid hundreds of unrelated rate-limit reservations.
    fn seed_unread(db: &mut Connection, index: usize, bytes: usize) {
        let pair = pairs::approve(db, &approval(index)).unwrap();
        let tx = db.transaction().unwrap();
        let mut left = bytes;
        let mut n = 100;
        while left > 0 {
            let size = left.min(4096);
            let mut dm = request(&tx, n);
            dm.origin.clone_from(&pair.hub_id);
            dm.text.clear();
            dm.text = "x".repeat(size - dm.immutable_bytes().len());
            assert_eq!(dm.immutable_bytes().len(), size);
            insert_message(&tx, &dm, "Bob", &pair.handle, NOW, size as i64, 5000).unwrap();
            left -= size;
            n += 1;
        }
        tx.commit().unwrap();
    }

    #[test]
    fn unread_byte_limits_admit_exact_fit_and_release_only_consumed_or_expired_bytes() {
        assert_eq!((PEER_UNREAD_BYTES, HUB_UNREAD_BYTES), (262_144, 1_048_576));
        for global in [false, true] {
            let mut db = fixture();
            add_agent(&db, "Bob");
            let exact = request(&db, 1);
            let charge = exact.immutable_bytes().len();
            if global {
                pairs::approve(&mut db, &approval(1)).unwrap();
                for index in 2..=4 {
                    seed_unread(&mut db, index, PEER_UNREAD_BYTES as usize);
                }
            }
            seed_unread(
                &mut db,
                if global { 5 } else { 1 },
                PEER_UNREAD_BYTES as usize - charge,
            );
            let mut over = request(&db, 2);
            over.text.push('!');
            let prior = rows(&db, "delivery");
            assert_eq!(
                deliver(&mut db, NOW, &over),
                Ingest::unrecorded(InboxOutcome::Retry)
            );
            assert_eq!(rows(&db, "delivery"), prior);
            assert_eq!(rows(&db, "federation_inbox_receipt"), 0);
            let accepted = deliver(&mut db, NOW, &exact);
            assert!(accepted.new_message);
            assert_eq!(rows(&db, "delivery"), prior + 1);
            assert_eq!(
                deliver(&mut db, NOW, &exact).message_id,
                accepted.message_id
            );
            assert_eq!(rows(&db, "federation_inbox_receipt"), 1);
            let mut another = request(&db, 3);
            another.origin = approval(6).hub_id;
            pairs::approve(&mut db, &approval(6)).unwrap();
            assert_eq!(deliver(&mut db, NOW, &another).new_message, !global);
            if global {
                // The delivery need not be physically pruned before it stops
                // consuming the shared budget.
                assert_eq!(
                    deliver(&mut db, NOW + 4999, &over).outcome,
                    InboxOutcome::Retry
                );
                assert!(deliver(&mut db, NOW + 5000, &over).new_message);
            } else {
                db.execute(
                    "UPDATE delivery SET delivered_ms=?1 WHERE message_id=(SELECT min(message_id) FROM delivery)",
                    [NOW],
                ).unwrap();
                assert!(deliver(&mut db, NOW, &over).new_message);
            }
        }
    }

    #[test]
    fn recipient_ceiling_counts_local_and_remote_unread_without_displacing_either() {
        let mut db = fixture();
        add_agent(&db, "Bob");
        pairs::approve(&mut db, &approval(1)).unwrap();
        db.execute_batch(
            "WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<499)
             INSERT INTO message(at_ms,sender,kind,body) SELECT 1,'Alice','pm','local' FROM ids;
             INSERT INTO delivery(message_id,recipient) SELECT id,'Bob' FROM message;",
        )
        .unwrap();
        let first = request(&db, 1);
        let next = request(&db, 2);
        assert!(deliver(&mut db, NOW, &first).new_message);
        assert_eq!(
            deliver(&mut db, NOW, &next),
            Ingest::unrecorded(InboxOutcome::Retry)
        );
        assert_eq!(rows(&db, "delivery"), 500);
        assert_eq!(rows(&db, "federation_inbox_receipt"), 1);
        db.execute(
            "UPDATE delivery SET delivered_ms=?1 WHERE message_id=1",
            [NOW],
        )
        .unwrap();
        assert!(deliver(&mut db, NOW, &next).new_message);
        assert_eq!(rows(&db, "delivery"), 501);
    }

    #[test]
    fn accepted_replay_survives_restart_and_message_pruning() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hub.db");
        let mut db = Connection::open(&path).unwrap();
        migrate_fixture(&db);
        pairs::initialize(&mut db, "LocalHub").unwrap();
        add_agent(&db, "Bob");
        add_agent(&db, "Alice");
        pairs::approve(&mut db, &approval(1)).unwrap();
        let mut dm = request(&db, 42);
        let first = deliver(&mut db, NOW, &dm);
        assert!(first.new_message && first.durable);
        assert_eq!(first.outcome, InboxOutcome::Accepted);
        let (expiry, peer, machine): (i64, String, String) = db
            .query_row(
                "SELECT f.expires_ms, f.origin_handle, m.machine FROM federation_message f
             JOIN message m ON m.id = f.message_id",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(expiry, NOW + 5000);
        assert_eq!(peer, "DemoHub-1");
        assert_eq!(machine, "");
        drop(db);

        let mut db = Connection::open(&path).unwrap();
        migrate_fixture(&db);
        dm.remaining_ms = 2000;
        let repeat = deliver(&mut db, NOW + 100, &dm);
        assert_eq!(repeat.message_id, first.message_id);
        assert!(!repeat.new_message);
        let unchanged: i64 = db
            .query_row("SELECT expires_ms FROM federation_message", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(unchanged, expiry);
        dm.text = "different".into();
        assert_eq!(
            deliver(&mut db, NOW + 200, &dm).outcome,
            InboxOutcome::Conflict
        );
        dm.text = "hello".into();
        prune(&mut db, expiry).unwrap();
        assert_eq!(rows(&db, "message"), 0);
        assert_eq!(rows(&db, "federation_message"), 0);
        assert_eq!(rows(&db, "delivery"), 0);
        assert_eq!(deliver(&mut db, expiry, &dm).message_id, first.message_id);
        assert_eq!(rows(&db, "message"), 0);
        prune(&mut db, NOW + RECEIPT_KEEP_MS).unwrap();
        assert_eq!(rows(&db, "federation_inbox_receipt"), 0);
    }

    #[test]
    fn paired_clock_offsets_do_not_extend_or_recreate_delivery_on_replay() {
        const DAY_MS: i64 = 86_400_000;
        let receiver_policy = Settings {
            federation_ttl_s: 10,
            ..Settings::default()
        };
        for offset in [-17 * DAY_MS, 42 * DAY_MS] {
            let receiver_start = NOW + offset;
            let mut sender = fixture();
            let mut receiver = fixture();
            add_agent(&sender, "Alice");
            add_agent(&receiver, "Bob");

            let sender_id = pairs::local(&sender).unwrap().unwrap().hub_id;
            let receiver_id = pairs::local(&receiver).unwrap().unwrap().hub_id;
            let destination = pairs::approve(
                &mut sender,
                &PairApproval {
                    hub_id: receiver_id.clone(),
                    ..approval(2)
                },
            )
            .unwrap();
            let origin = pairs::approve(
                &mut receiver,
                &PairApproval {
                    hub_id: sender_id.clone(),
                    ..approval(1)
                },
            )
            .unwrap();
            let id = outbox::enqueue(&mut sender, NOW, &receiver_id, "Alice", "Bob", "hello", 0)
                .unwrap();

            let mut attempt = |db: &mut Connection, elapsed| {
                let send_at = NOW + elapsed;
                let pending = outbox::mark_attempt(
                    &mut sender,
                    &id,
                    destination.generation,
                    send_at,
                    send_at + 1000,
                )
                .unwrap()
                .unwrap();
                let payload = wire::request(&pending.dm).unwrap();
                let dm = wire::receive(&payload, &sender_id, &receiver_id, 0).unwrap();
                assert_eq!(dm.remaining_ms, (HORIZON_MS - elapsed) as u64);
                ingest(
                    db,
                    receiver_start + elapsed,
                    &origin.peer_id,
                    origin.generation,
                    &dm,
                    512,
                    &receiver_policy,
                )
                .unwrap()
            };
            let delivery_times = |db: &Connection| {
                db.query_row(
                    "SELECT m.at_ms, f.expires_ms FROM message m
                     JOIN federation_message f ON f.message_id = m.id",
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                )
                .unwrap()
            };
            let receipt_deadline = |db: &Connection| {
                db.query_row(
                    "SELECT retain_until_ms FROM federation_inbox_receipt",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap()
            };

            let first = attempt(&mut receiver, 1000);
            assert_eq!(first.outcome, InboxOutcome::Accepted);
            assert!(first.durable && first.new_message && first.message_id.is_some());
            let expires = receiver_start + 11_000;
            let times = (receiver_start + 1000, expires);
            let retain_until = receiver_start + 1000 + RECEIPT_KEEP_MS;
            assert_eq!(delivery_times(&receiver), times);
            assert_eq!(receipt_deadline(&receiver), retain_until);

            let original_receipt = Ingest {
                new_message: false,
                ..first
            };
            assert_eq!(attempt(&mut receiver, 3000), original_receipt);
            assert_eq!(delivery_times(&receiver), times);
            assert_eq!(rows(&receiver, "delivery"), 1);
            assert_eq!(rows(&receiver, "federation_inbox_receipt"), 1);
            assert_eq!(receipt_deadline(&receiver), retain_until);

            prune(&mut receiver, expires).unwrap();
            assert_eq!(attempt(&mut receiver, 12_000), original_receipt);
            assert_eq!(rows(&receiver, "message"), 0);
            assert_eq!(rows(&receiver, "delivery"), 0);
            assert_eq!(rows(&receiver, "federation_inbox_receipt"), 1);
            assert_eq!(receipt_deadline(&receiver), retain_until);
        }
    }

    #[test]
    fn durable_denial_survives_a_later_grant_and_wrong_context_stores_nothing() {
        let mut db = fixture();
        add_agent(&db, "Bob");
        add_agent(&db, "Carla");
        let approval = approval(1);
        let pair = pairs::approve(&mut db, &approval).unwrap();
        let mut dm = request(&db, 1);
        assert!(
            !ingest(
                &mut db,
                NOW,
                "WrongPeer",
                pair.generation,
                &dm,
                512,
                &Settings::default()
            )
            .unwrap()
            .durable
        );
        let destination = std::mem::replace(&mut dm.destination, format!("{:032x}", 999));
        assert!(!deliver(&mut db, NOW, &dm).durable);
        dm.destination = destination;
        let oversized = std::mem::replace(&mut dm.text, "a".repeat(4097));
        assert!(!deliver(&mut db, NOW, &dm).durable);
        dm.text = oversized;
        assert_eq!(rows(&db, "federation_inbox_receipt"), 0);

        dm.recipient = "carla".into();
        let denied = deliver(&mut db, NOW, &dm);
        assert!(denied.durable);
        assert_eq!(denied.outcome, InboxOutcome::Rejected);
        let mut unknown = request(&db, 2);
        unknown.recipient = "unknown".into();
        assert_eq!(deliver(&mut db, NOW, &unknown), denied);
        let mut expanded = approval;
        expanded.recipients.push("Carla".into());
        pairs::approve(&mut db, &expanded).unwrap();
        assert!(
            !ingest(
                &mut db,
                NOW,
                &pair.peer_id,
                pair.generation,
                &dm,
                512,
                &Settings::default()
            )
            .unwrap()
            .durable
        );
        assert_eq!(deliver(&mut db, NOW, &dm), denied);
        assert_eq!(rows(&db, "message"), 0);
    }

    #[test]
    fn shared_and_pair_budgets_leave_replays_intact_after_reload() {
        let mut db = fixture();
        add_agent(&db, "Bob");
        for index in 1..=3 {
            pairs::approve(&mut db, &approval(index)).unwrap();
        }
        let policy = Settings {
            federation_ttl_s: 2,
            federation_peer_burst: 1,
            federation_hub_burst: 2,
            federation_hub_per_minute: 60,
            ..Settings::default()
        };
        let first = request(&db, 1);
        let second = request(&db, 2);
        let mut other = request(&db, 3);
        other.origin = approval(2).hub_id;
        let mut third = request(&db, 4);
        third.origin = approval(3).hub_id;
        let apply = |db: &mut Connection, now, dm: &FederatedDm, s: &Settings| {
            let p = pairs::get(db, &dm.origin).unwrap().unwrap();
            ingest(db, now, &p.peer_id, p.generation, dm, 512, s).unwrap()
        };
        assert!(apply(&mut db, NOW, &first, &policy).new_message);
        assert_eq!(
            apply(&mut db, NOW, &second, &policy).outcome,
            InboxOutcome::Retry
        );
        assert!(apply(&mut db, NOW, &other, &policy).new_message);
        assert_eq!(
            apply(&mut db, NOW, &third, &policy).outcome,
            InboxOutcome::Retry
        );
        assert!(apply(&mut db, NOW + 1000, &third, &policy).new_message);
        let expires: i64 = db
            .query_row(
                "SELECT min(expires_ms) FROM federation_message",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(expires, NOW + 2000);
        let replay = apply(&mut db, NOW + HORIZON_MS, &first, &Settings::default());
        assert!(replay.durable && !replay.new_message);
        assert_eq!(replay.outcome, InboxOutcome::Accepted);
        assert_eq!(rows(&db, "federation_inbox_receipt"), 3);
    }

    #[test]
    fn rate_refill_admits_fresh_work_and_transaction_rolls_back_with_receipt() {
        let mut db = fixture();
        add_agent(&db, "Bob");
        pairs::approve(&mut db, &approval(1)).unwrap();
        for index in 1..=10 {
            let dm = request(&db, index);
            assert!(deliver(&mut db, NOW, &dm).new_message);
        }
        let next = request(&db, 11);
        assert_eq!(
            deliver(&mut db, NOW + 1999, &next).outcome,
            InboxOutcome::Retry
        );
        let earlier = request(&db, 1);
        assert_eq!(
            deliver(&mut db, NOW + 1999, &earlier).outcome,
            InboxOutcome::Accepted
        );
        db.execute_batch(
            "CREATE TRIGGER reject_receipt BEFORE INSERT ON federation_inbox_receipt
            BEGIN SELECT RAISE(ABORT, 'fixture receipt failure'); END;",
        )
        .unwrap();
        let pair = pairs::get(&db, &next.origin).unwrap().unwrap();
        assert!(
            ingest(
                &mut db,
                NOW + 2000,
                &pair.peer_id,
                pair.generation,
                &next,
                512,
                &Settings::default()
            )
            .is_err()
        );
        assert_eq!(rows(&db, "message"), 10);
        assert_eq!(rows(&db, "delivery"), 10);
        assert_eq!(rows(&db, "federation_message"), 10);
        db.execute_batch("DROP TRIGGER reject_receipt;").unwrap();
        assert!(deliver(&mut db, NOW + 2000, &next).new_message);
    }

    #[test]
    fn full_receipts_retry_without_evicting_any_live_record() {
        let mut db = fixture();
        add_agent(&db, "Bob");
        let pair = pairs::approve(&mut db, &approval(1)).unwrap();
        db.execute(
            "WITH RECURSIVE attempts(n) AS (
                SELECT 1 UNION ALL SELECT n+1 FROM attempts WHERE n < ?1
            )
            INSERT INTO federation_inbox_receipt(origin_hub_id, wire_id, digest, outcome, retain_until_ms)
            SELECT ?2, printf('%032x', n), zeroblob(32), 'rejected', ?3 FROM attempts",
            params![RECEIPTS_PER_PAIR, pair.hub_id, NOW + RECEIPT_KEEP_MS],
        ).unwrap();
        let dm = request(&db, 9001);
        assert_eq!(deliver(&mut db, NOW, &dm).outcome, InboxOutcome::Retry);
        assert_eq!(rows(&db, "federation_inbox_receipt"), RECEIPTS_PER_PAIR);
        assert_eq!(rows(&db, "message"), 0);
        assert!(deliver(&mut db, NOW + RECEIPT_KEEP_MS, &dm).new_message);
    }
}
