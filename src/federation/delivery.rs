//! Nonconsuming private delivery leases for authenticated spoke agents.

use super::{
    bindings::{self, BoundAgent},
    pairs::{DbResult, random_id, sql, valid_id},
};
use crate::core::{FederationOrigin, Message};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::Serialize;

const SCHEMA: &str = include_str!("../../assets/sql/federation-delivery.sql");
const LEASE_MS: i64 = 30_000;
const BATCH_RETAIN_MS: i64 = 600_000;
const NOTICE_KEEP_MS: i64 = 600_000;
// Keep old position acknowledgments valid while limiting new offers to the
// five-item spoke buffer, including mixed local and federated batches.
const MAX_ACK_IDS: usize = 20;
const MAX_LINES: usize = 5;
const MAX_FEDERATED_LINES: usize = 5;
const MAX_RENDERED_BYTES: usize = 8192;
// Leave room for the wrapper and the independent room preview in the same frame.
const MAX_ENCODED_BYTES: usize = 16_384 - 4300;
// MCP can repeat the same line in text and structured results.
const TARGET_ESCAPED_LINES_BYTES: usize = 6 * 1024;
const MAX_BATCHES_PER_AGENT: i64 = 64;
const MAX_BATCHES_PER_HUB: i64 = 4096;
const PM_FIELDS: &str =
    "m.id, m.at_ms, m.sender, m.body, m.machine, f.origin_hub_id, f.origin_handle, f.expires_ms";

/// One item in a delivery offer, identified independently of its lease.
/// Notice IDs start with `notice:` and are shown by hooks.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Item {
    pub id: String,
    pub line: String,
    pub expires_in_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<FederationOrigin>,
}

/// An independently authorized, bounded delivery offer. Issuing the offer
/// updates neither inbox consumption nor room delivery cursors.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Batch {
    pub position: Option<String>,
    pub expires_in_ms: u64,
    pub items: Vec<Item>,
    pub more: bool,
}

struct Candidate {
    item: Item,
    expires_ms: i64,
}

fn remaining(expires_ms: i64, now: i64) -> u64 {
    expires_ms.saturating_sub(now).clamp(0, LEASE_MS) as u64
}

/// Apply the delivery receipt schema after agent bindings.
pub(crate) fn migrate(db: &Connection) -> DbResult<()> {
    db.execute_batch(SCHEMA).map_err(sql)
}

fn pm(row: &Row<'_>, agent: &BoundAgent, now: i64, lease: i64) -> rusqlite::Result<Candidate> {
    let origin: Option<String> = row.get(5)?;
    let origin = origin
        .map(|hub_id| row.get(6).map(|handle| FederationOrigin { hub_id, handle }))
        .transpose()?;
    let expiry: Option<i64> = row.get(7)?;
    let expires_ms = expiry.unwrap_or(lease).min(lease);
    let mut message = Message {
        id: row.get(0)?,
        at: row.get(1)?,
        sender: row.get(2)?,
        body: row.get(3)?,
        machine: row.get(4)?,
        kind: "pm".into(),
        origin,
        ..Default::default()
    };
    let machine = crate::identity::host_of(&agent.hub_seat);
    if message.machine == machine {
        message.machine.clear();
    }
    Ok(Candidate {
        item: Item {
            id: format!("pm:{}", message.id),
            line: message.line(),
            expires_in_ms: remaining(expires_ms, now),
            origin: message.origin,
        },
        expires_ms,
    })
}

fn notice(row: &Row<'_>, now: i64, lease: i64) -> rusqlite::Result<Candidate> {
    let id: String = row.get(0)?;
    let state: String = row.get(1)?;
    let settled: i64 = row.get(2)?;
    let expires_ms = lease.min(settled.saturating_add(NOTICE_KEEP_MS));
    Ok(Candidate {
        item: Item {
            id: format!("notice:{id}"),
            line: format!("dm {id}: {state}"),
            expires_in_ms: remaining(expires_ms, now),
            origin: None,
        },
        expires_ms,
    })
}

fn candidates(
    tx: &Transaction<'_>,
    agent: &BoundAgent,
    now: i64,
    lease: i64,
) -> DbResult<Vec<Candidate>> {
    let mut private = tx
        .prepare_cached(&format!(
            "SELECT {PM_FIELDS} FROM delivery d JOIN message m ON m.id = d.message_id
        LEFT JOIN federation_message f ON f.message_id = m.id
        WHERE d.recipient = ?1 AND d.delivered_ms IS NULL AND m.kind = 'pm'
            AND (f.expires_ms IS NULL OR f.expires_ms > ?2)
        ORDER BY m.id LIMIT 500"
        ))
        .map_err(sql)?;
    let rows = private
        .query_map(params![agent.name, now], |row| pm(row, agent, now, lease))
        .map_err(sql)?;
    let mut candidates = rows.collect::<Result<Vec<_>, _>>().map_err(sql)?;
    let mut notices = tx
        .prepare_cached(
            "SELECT n.id, n.state, n.settled_ms
        FROM federation_notice n JOIN federation_owner f ON f.generation = n.owner_generation
        WHERE f.sender = ?1 AND n.settled_ms > ?2 ORDER BY n.settled_ms, n.id LIMIT 8",
        )
        .map_err(sql)?;
    for candidate in notices
        .query_map(
            params![agent.name, now.saturating_sub(NOTICE_KEEP_MS)],
            |row| notice(row, now, lease),
        )
        .map_err(sql)?
    {
        candidates.push(candidate.map_err(sql)?);
    }
    Ok(candidates)
}

fn fresh_batch(
    agent_items: Vec<Candidate>,
    now: i64,
    lease: i64,
    limit: usize,
) -> DbResult<(Batch, Vec<i64>)> {
    let mut batch = Batch {
        position: Some(random_id()),
        expires_in_ms: remaining(lease, now),
        ..Batch::default()
    };
    let mut expiries = Vec::new();
    let mut federated = 0;
    let mut bytes = 0;
    let mut escaped_bytes = 0;
    let mut skipped_federated_pm = false;
    for candidate in agent_items {
        let remote_pm = candidate.item.origin.is_some();
        let federated_item = remote_pm || candidate.item.id.starts_with("notice:");
        let added_bytes = candidate.item.line.len() + "irc: ".len() + 1;
        if batch.items.len() == MAX_LINES {
            batch.more = true;
            break;
        }
        if (federated_item && federated >= limit.min(MAX_FEDERATED_LINES))
            || (remote_pm && skipped_federated_pm)
            || bytes + added_bytes > MAX_RENDERED_BYTES
        {
            skipped_federated_pm |= remote_pm;
            batch.more = true;
            continue;
        }
        let added_escaped_bytes = serde_json::to_vec(&candidate.item.line)
            .map_err(|_| "delivery encoding failed")?
            .len();
        // A large eligible first message may use the hard cap on its own.
        if !batch.items.is_empty()
            && escaped_bytes + added_escaped_bytes > TARGET_ESCAPED_LINES_BYTES
        {
            batch.more = true;
            break;
        }
        batch.items.push(candidate.item);
        if serde_json::to_vec(&batch)
            .map_err(|_| "delivery encoding failed")?
            .len()
            > MAX_ENCODED_BYTES
        {
            batch.items.pop();
            skipped_federated_pm |= remote_pm;
            batch.more = true;
            continue;
        }
        bytes += added_bytes;
        escaped_bytes += added_escaped_bytes;
        federated += usize::from(federated_item);
        expiries.push(candidate.expires_ms);
    }
    if batch.items.is_empty() {
        batch.position = None;
        batch.expires_in_ms = 0;
    }
    Ok((batch, expiries))
}

fn outstanding(
    tx: &Transaction<'_>,
    agent: &BoundAgent,
    generation: i64,
    now: i64,
) -> DbResult<Option<(String, i64, bool)>> {
    tx.query_row(
        "SELECT position, expires_ms, has_more FROM federation_delivery_batch
        WHERE binding_id = ?1 AND generation = ?2 AND finished = 0 AND expires_ms > ?3",
        params![agent.binding_id, generation, now],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .optional()
    .map_err(sql)
}

fn read_offered(
    tx: &Transaction<'_>,
    agent: &BoundAgent,
    position: &str,
    lease: i64,
    now: i64,
) -> DbResult<Vec<Item>> {
    let mut ids = tx
        .prepare_cached(
            "SELECT delivery_id, expires_ms FROM federation_delivery_item
        WHERE position = ?1 AND acknowledged = 0 AND expires_ms > ?2 ORDER BY ordinal",
        )
        .map_err(sql)?;
    let issued = ids
        .query_map(params![position, now], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    let mut items = Vec::new();
    for (id, fresh_until) in issued {
        let expires = fresh_until.min(lease);
        let candidate = if let Some(id) = id.strip_prefix("pm:") {
            tx.query_row(
                &format!(
                    "SELECT {PM_FIELDS} FROM delivery d JOIN message m ON m.id = d.message_id
                    LEFT JOIN federation_message f ON f.message_id = m.id
                    WHERE d.recipient = ?1 AND d.message_id = ?2 AND d.delivered_ms IS NULL
                        AND (f.expires_ms IS NULL OR f.expires_ms > ?3)"
                ),
                params![agent.name, id, now],
                |row| pm(row, agent, now, expires),
            )
            .optional()
            .map_err(sql)?
        } else if let Some(id) = id.strip_prefix("notice:") {
            tx.query_row(
                "SELECT n.id, n.state, n.settled_ms
                FROM federation_notice n JOIN federation_owner f ON f.generation = n.owner_generation
                WHERE f.sender = ?1 AND n.id = ?2 AND n.settled_ms > ?3",
                params![agent.name, id, now.saturating_sub(NOTICE_KEEP_MS)],
                |row| notice(row, now, expires),
            ).optional().map_err(sql)?
        } else {
            return Err("invalid stored delivery ID".into());
        };
        if let Some(candidate) = candidate {
            items.push(candidate.item);
        }
    }
    Ok(items)
}

fn prune_in(tx: &Transaction<'_>, now: i64) -> DbResult<()> {
    tx.execute(
        "DELETE FROM federation_delivery_batch WHERE retain_until_ms <= ?1",
        [now],
    )
    .map_err(sql)?;
    tx.execute(
        "UPDATE federation_delivery_batch SET finished = 1 WHERE finished = 0 AND expires_ms <= ?1",
        [now],
    )
    .map_err(sql)?;
    Ok(())
}

/// Clean up old position receipts and expire offers without consuming inbox data.
pub(crate) fn prune(db: &mut Connection, now: i64) -> DbResult<()> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    prune_in(&tx, now)?;
    tx.commit().map_err(sql)
}

fn space(tx: &Transaction<'_>, agent: &BoundAgent, now: i64) -> DbResult<bool> {
    let per_agent: i64 = tx
        .query_row(
            "SELECT count(*) FROM federation_delivery_batch WHERE binding_id = ?1",
            [&agent.binding_id],
            |row| row.get(0),
        )
        .map_err(sql)?;
    if per_agent >= MAX_BATCHES_PER_AGENT {
        let removed = tx
            .execute(
                "DELETE FROM federation_delivery_batch WHERE position = (
                SELECT position FROM federation_delivery_batch
                WHERE binding_id = ?1 AND finished = 1 AND expires_ms <= ?2
                ORDER BY expires_ms, position LIMIT 1
            )",
                params![agent.binding_id, now],
            )
            .map_err(sql)?;
        if removed == 0 {
            return Ok(false);
        }
    }
    let total: i64 = tx
        .query_row(
            "SELECT count(*) FROM federation_delivery_batch",
            [],
            |row| row.get(0),
        )
        .map_err(sql)?;
    if total >= MAX_BATCHES_PER_HUB {
        let removed = tx.execute(
            "DELETE FROM federation_delivery_batch WHERE position = (
                SELECT position FROM federation_delivery_batch WHERE finished = 1 AND expires_ms <= ?1
                ORDER BY expires_ms, position LIMIT 1
            )",
            [now],
        ).map_err(sql)?;
        return Ok(removed != 0);
    }
    Ok(true)
}

/// Offer one nonconsuming batch to a verified named agent. A valid resume
/// position is confined to this durable binding and grant generation. A
/// fresh outstanding offer is repeated until its remaining work is settled.
pub(crate) fn prefetch(
    db: &mut Connection,
    now: i64,
    peer: &str,
    generation: i64,
    local_seat: &str,
    resume: Option<&str>,
    hook_lines: usize,
) -> DbResult<Batch> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let agent = bindings::require(&tx, peer, generation, local_seat)?;
    prune_in(&tx, now)?;
    if let Some(position) = resume {
        check_position(&tx, &agent, generation, position)?;
    }
    if let Some((position, lease, more)) = outstanding(&tx, &agent, generation, now)? {
        let items = read_offered(&tx, &agent, &position, lease, now)?;
        if !items.is_empty() {
            tx.commit().map_err(sql)?;
            return Ok(Batch {
                position: Some(position),
                expires_in_ms: remaining(lease, now),
                items,
                more,
            });
        }
        tx.execute(
            "UPDATE federation_delivery_batch SET finished = 1 WHERE position = ?1",
            [&position],
        )
        .map_err(sql)?;
    }
    let lease = now.saturating_add(LEASE_MS);
    let (mut batch, expiries) =
        fresh_batch(candidates(&tx, &agent, now, lease)?, now, lease, hook_lines)?;
    if let Some(position) = &batch.position {
        if space(&tx, &agent, now)? {
            tx.execute(
                "INSERT INTO federation_delivery_batch(position, binding_id, generation, expires_ms, retain_until_ms, has_more)
                VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                params![position, agent.binding_id, generation, lease, lease.saturating_add(BATCH_RETAIN_MS), batch.more],
            ).map_err(sql)?;
            let mut insert = tx.prepare_cached(
                "INSERT INTO federation_delivery_item(position, delivery_id, ordinal, expires_ms)
                VALUES(?1, ?2, ?3, ?4)",
            ).map_err(sql)?;
            for (ordinal, (item, expires_ms)) in batch.items.iter().zip(expiries).enumerate() {
                insert
                    .execute(params![position, item.id, ordinal as i64, expires_ms])
                    .map_err(sql)?;
            }
        } else {
            batch = Batch {
                more: true,
                ..Batch::default()
            };
        }
    }
    tx.commit().map_err(sql)?;
    Ok(batch)
}

fn check_position(
    tx: &Transaction<'_>,
    agent: &BoundAgent,
    generation: i64,
    position: &str,
) -> DbResult<()> {
    if !valid_id(position) {
        return Err("invalid delivery position".into());
    }
    let allowed = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM federation_delivery_batch
            WHERE position = ?1 AND binding_id = ?2 AND generation = ?3)",
            params![position, agent.binding_id, generation],
            |row| row.get::<_, bool>(0),
        )
        .map_err(sql)?;
    if !allowed {
        return Err("invalid delivery position".into());
    }
    Ok(())
}

/// Acknowledge a subset of issued IDs. Repeating an acknowledgment consumes
/// nothing new. Stale offers and expired items do not consume pending data.
pub(crate) fn ack(
    db: &mut Connection,
    now: i64,
    peer: &str,
    generation: i64,
    local_seat: &str,
    position: &str,
    ids: &[String],
) -> DbResult<usize> {
    if ids.len() > MAX_ACK_IDS || ids.iter().any(|id| id.len() > 64) {
        return Err("invalid delivery acknowledgment".into());
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let agent = bindings::require(&tx, peer, generation, local_seat)?;
    prune_in(&tx, now)?;
    check_position(&tx, &agent, generation, position)?;
    let mut acknowledged = 0;
    for id in ids {
        let issued: Option<(i64, bool)> = tx
            .query_row(
                "SELECT expires_ms, acknowledged FROM federation_delivery_item
            WHERE position = ?1 AND delivery_id = ?2",
                params![position, id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(sql)?;
        let (expires_ms, already_marked) = issued.ok_or("invalid delivery acknowledgment")?;
        if already_marked || expires_ms <= now {
            continue;
        }
        if let Some(id) = id.strip_prefix("pm:") {
            tx.execute(
                "UPDATE delivery SET delivered_ms = ?3
                WHERE message_id = ?1 AND recipient = ?2 AND delivered_ms IS NULL",
                params![id, agent.name, now],
            )
            .map_err(sql)?;
        } else if let Some(id) = id.strip_prefix("notice:") {
            tx.execute(
                "DELETE FROM federation_notice WHERE id = ?1 AND owner_generation =
                    (SELECT generation FROM federation_owner WHERE sender = ?2)",
                params![id, agent.name],
            )
            .map_err(sql)?;
        } else {
            return Err("invalid stored delivery ID".into());
        }
        tx.execute(
            "UPDATE federation_delivery_item SET acknowledged = 1
            WHERE position = ?1 AND delivery_id = ?2",
            params![position, id],
        )
        .map_err(sql)?;
        acknowledged += 1;
    }
    tx.execute(
        "UPDATE federation_delivery_batch SET finished = 1 WHERE position = ?1
        AND NOT EXISTS(SELECT 1 FROM federation_delivery_item
            WHERE position = ?1 AND acknowledged = 0 AND expires_ms > ?2)",
        params![position, now],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(acknowledged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::{
        bindings::tests::{NOW, machine, request, setup},
        grants::{self, Grant},
        pairs::{
            self,
            tests::{fixture, migrate_fixture},
        },
    };

    fn agent(db: &mut Connection, machine: &Grant, seat: &str, name: &str) -> BoundAgent {
        bindings::claim(db, NOW, &machine.peer, machine.generation, seat, name).unwrap()
    }

    fn message(db: &Connection, recipient: &str, body: &str, expiry: Option<i64>) -> String {
        db.execute(
            "INSERT INTO message(at_ms,sender,kind,body) VALUES(?1,'Alice','pm',?2)",
            params![NOW, body],
        )
        .unwrap();
        let id = db.last_insert_rowid();
        db.execute(
            "INSERT INTO delivery(message_id,recipient) VALUES(?1,?2)",
            params![id, recipient],
        )
        .unwrap();
        if let Some(expiry) = expiry {
            db.execute(
                "INSERT INTO federation_message VALUES(?1,'remote-hub','PeerHub-1',?2,?3)",
                params![id, expiry, body.len() as i64],
            )
            .unwrap();
        }
        format!("pm:{id}")
    }

    fn pending(db: &Connection, name: &str) -> i64 {
        db.query_row(
            "SELECT count(*) FROM delivery WHERE recipient=?1 AND delivered_ms IS NULL",
            [name],
            |row| row.get(0),
        )
        .unwrap()
    }

    fn read(db: &mut Connection, grant: &Grant, now: i64, resume: Option<&str>) -> Batch {
        prefetch(
            db,
            now,
            &grant.peer,
            grant.generation,
            "primary-seat",
            resume,
            MAX_FEDERATED_LINES,
        )
        .unwrap()
    }

    #[test]
    fn inbound_render_vector_matches_real_delivery_and_structured_origin() {
        let vector: serde_json::Value = serde_json::from_str(include_str!(
            "../../testdata/vectors/federation/inbound-render.json"
        ))
        .unwrap();
        let mut db = fixture();
        setup(&mut db);
        migrate(&db).unwrap();
        let grant = machine(&mut db, 0);
        agent(&mut db, &grant, "primary-seat", "Bob");
        let local = message(&db, "Bob", "hello", None);
        let remote = message(&db, "Bob", "hello", Some(NOW + 20_000));
        let id = |value: &str| value.strip_prefix("pm:").unwrap().parse::<i64>().unwrap();
        db.execute(
            "UPDATE message SET machine = 'desk' WHERE id IN (?1, ?2)",
            params![id(&local), id(&remote)],
        )
        .unwrap();
        db.execute(
            "UPDATE federation_message SET origin_hub_id = ?2, origin_handle = ?3
             WHERE message_id = ?1",
            params![
                id(&remote),
                vector["origin"]["hubId"].as_str().unwrap(),
                vector["origin"]["handle"].as_str().unwrap(),
            ],
        )
        .unwrap();

        let batch = read(&mut db, &grant, NOW, None);
        assert_eq!(batch.items.len(), 2);
        assert_eq!(batch.items[0].id, local);
        assert_eq!(batch.items[0].line, vector["local"].as_str().unwrap());
        assert!(batch.items[0].origin.is_none());
        assert!(
            serde_json::to_value(&batch.items[0])
                .unwrap()
                .get("origin")
                .is_none()
        );
        assert_eq!(batch.items[1].id, remote);
        assert_eq!(batch.items[1].line, vector["remote"].as_str().unwrap());
        assert_eq!(
            serde_json::to_value(&batch.items[1].origin).unwrap(),
            vector["origin"]
        );
        assert_eq!(pending(&db, "Bob"), 2);
    }

    #[test]
    fn fresh_offer_uses_local_hub_limit_without_consuming_overflow() {
        let mut db = fixture();
        setup(&mut db);
        migrate(&db).unwrap();
        let grant = machine(&mut db, 0);
        agent(&mut db, &grant, "primary-seat", "Bob");
        let first = message(&db, "Bob", "first", Some(NOW + 10000));
        message(&db, "Bob", "second", Some(NOW + 10000));
        let batch = prefetch(
            &mut db,
            NOW,
            &grant.peer,
            grant.generation,
            "primary-seat",
            None,
            1,
        )
        .unwrap();
        assert!(batch.more);
        assert_eq!(batch.items.len(), 1);
        assert_eq!(batch.items[0].id, first);
        assert_eq!(pending(&db, "Bob"), 2);
    }

    #[test]
    fn prefetch_is_nonconsuming_and_verified_batches_support_partial_ack() {
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("../../testdata/vectors/federation/spoke.json"))
                .unwrap();
        let expected = &vectors["delivery"];
        let mut db = fixture();
        setup(&mut db);
        migrate(&db).unwrap();
        let grant = machine(&mut db, 0);
        agent(&mut db, &grant, "primary-seat", "Bob");
        agent(&mut db, &grant, "other-seat", "Carla");
        let first = message(&db, "Bob", "hello", None);
        let second = message(&db, "Bob", "remote hello", Some(NOW + 20_000));
        message(&db, "Carla", "private", None);
        db.execute("UPDATE agent_room SET cursor=44 WHERE name='Bob'", [])
            .unwrap();
        let batch = read(&mut db, &grant, NOW, None);
        assert_eq!(batch.expires_in_ms, LEASE_MS as u64);
        assert_eq!(
            batch
                .items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            [&first, &second].map(String::as_str)
        );
        let offered: Vec<_> = batch.items.iter().map(|item| &item.line).collect();
        assert_eq!(serde_json::json!(offered), expected["offered"]);
        assert_eq!(batch.items[1].expires_in_ms, 20_000);
        assert_eq!(pending(&db, "Bob"), expected["pending_after_offer"]);
        assert_eq!(pending(&db, "Carla"), 1);
        let cursor: i64 = db
            .query_row(
                "SELECT cursor FROM agent_room WHERE name='Bob'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(cursor, 44);
        let position = batch.position.as_deref().unwrap();
        assert!(
            prefetch(
                &mut db,
                NOW,
                &grant.peer,
                grant.generation,
                "other-seat",
                Some(position),
                MAX_FEDERATED_LINES
            )
            .is_err()
        );

        assert!(
            ack(
                &mut db,
                NOW + 1,
                &grant.peer,
                grant.generation,
                "primary-seat",
                position,
                &[first.clone(), "pm:9999".into()]
            )
            .is_err()
        );
        assert_eq!(pending(&db, "Bob"), expected["pending_after_offer"]);
        assert_eq!(
            ack(
                &mut db,
                NOW + 1,
                &grant.peer,
                grant.generation,
                "primary-seat",
                position,
                std::slice::from_ref(&first)
            )
            .unwrap(),
            expected["ack_first"]
        );
        assert_eq!(
            ack(
                &mut db,
                NOW + 2,
                &grant.peer,
                grant.generation,
                "primary-seat",
                position,
                std::slice::from_ref(&first)
            )
            .unwrap(),
            expected["ack_first_again"]
        );
        let remaining = read(&mut db, &grant, NOW + 2, Some(position));
        assert_eq!(remaining.position, batch.position);
        assert_eq!(remaining.items[0].id, second);
        assert_eq!(pending(&db, "Bob"), expected["pending_after_replay"]);
    }

    #[test]
    fn event_polls_do_not_consume_spoke_offers_or_advance_room_cursors() {
        use crate::core::{Hub, Session, Settings};
        use crate::mcp::events;

        let mut db = fixture();
        setup(&mut db);
        migrate(&db).unwrap();
        let grant = machine(&mut db, 0);
        let bob = agent(&mut db, &grant, "primary-seat", "Bob");
        agent(&mut db, &grant, "other-seat", "Carla");
        let mentioned = message(&db, "Bob", "Hello Bob", None);
        let plain = message(&db, "Bob", "quiet note", None);
        message(&db, "Carla", "Bob private for Carla", None);
        db.execute("UPDATE agent_room SET cursor=44 WHERE name='Bob'", [])
            .unwrap();
        let mut hub = Hub::new(db, Settings::default());
        hub.now = NOW;
        let offer = read(&mut hub.db, &grant, NOW, None);
        let position = offer.position.as_deref().unwrap();
        assert_eq!(offer.items.len(), 2);
        let session = Session {
            name: "Bob".into(),
            seat: bob.hub_seat,
            ..Default::default()
        };
        let poll = |hub: &mut Hub, params: &[u8]| -> serde_json::Value {
            serde_json::from_slice(&events::poll(hub, &session, b"1", params)).unwrap()
        };
        let filter = br#"{"name":"mairc.pm","cursor":"0","arguments":{"mention":true}}"#;
        let first = poll(&mut hub, filter);
        let events = first["result"]["events"].as_array().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["data"]["text"], "Hello Bob");
        let next = serde_json::json!({"name":"mairc.pm", "cursor":first["result"]["cursor"],
                                     "arguments":{"mention":true}});
        assert!(
            poll(&mut hub, &serde_json::to_vec(&next).unwrap())["result"]["events"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let all = poll(&mut hub, br#"{"name":"mairc.pm","cursor":"0"}"#);
        let all = all["result"]["events"].as_array().unwrap();
        assert_eq!(all.len(), 2);
        assert!(
            all.iter()
                .all(|event| event["data"]["text"] != "Bob private for Carla")
        );
        assert_eq!(pending(&hub.db, "Bob"), 2);
        assert_eq!(pending(&hub.db, "Carla"), 1);
        assert_eq!(
            hub.db
                .query_row(
                    "SELECT cursor FROM agent_room WHERE name='Bob'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            44
        );
        let resumed = read(&mut hub.db, &grant, NOW, Some(position));
        assert_eq!(resumed.position.as_deref(), Some(position));
        assert_eq!(
            resumed
                .items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            [mentioned.as_str(), plain.as_str()]
        );
        let ids = [mentioned, plain];
        assert_eq!(
            ack(
                &mut hub.db,
                NOW + 1,
                &grant.peer,
                grant.generation,
                "primary-seat",
                position,
                &ids
            )
            .unwrap(),
            2
        );
        assert_eq!(
            ack(
                &mut hub.db,
                NOW + 2,
                &grant.peer,
                grant.generation,
                "primary-seat",
                position,
                &ids
            )
            .unwrap(),
            0
        );
        assert_eq!(pending(&hub.db, "Bob"), 0);
        assert_eq!(pending(&hub.db, "Carla"), 1);
        assert!(read(&mut hub.db, &grant, NOW + 2, None).items.is_empty());
    }

    #[test]
    fn restart_expiry_and_reapproval_never_consume_stale_offers() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hub.db");
        let mut db = Connection::open(&path).unwrap();
        migrate_fixture(&db);
        pairs::initialize(&mut db, "LocalHub").unwrap();
        setup(&mut db);
        migrate(&db).unwrap();
        let grant = machine(&mut db, 0);
        agent(&mut db, &grant, "primary-seat", "Bob");
        let local = message(&db, "Bob", "local", None);
        let remote = message(&db, "Bob", "short remote", Some(NOW + 6));
        let offered = read(&mut db, &grant, NOW, None);
        let position = offered.position.unwrap();
        drop(db);

        let mut db = Connection::open(&path).unwrap();
        migrate_fixture(&db);
        setup(&mut db);
        migrate(&db).unwrap();
        let resumed = read(&mut db, &grant, NOW + 5, Some(&position));
        assert_eq!(resumed.position.as_deref(), Some(position.as_str()));
        assert_eq!(resumed.items[1].expires_in_ms, 1);
        assert_eq!(
            ack(
                &mut db,
                NOW + 6,
                &grant.peer,
                grant.generation,
                "primary-seat",
                &position,
                &[remote]
            )
            .unwrap(),
            0
        );
        assert_eq!(pending(&db, "Bob"), 2);
        let renewed = read(&mut db, &grant, NOW + LEASE_MS, Some(&position));
        assert_ne!(renewed.position.as_deref(), Some(position.as_str()));
        assert_eq!(renewed.items[0].id, local);

        grants::revoke(&mut db, &grant.peer).unwrap();
        assert!(
            ack(
                &mut db,
                NOW + LEASE_MS + 1,
                &grant.peer,
                grant.generation,
                "primary-seat",
                renewed.position.as_deref().unwrap(),
                std::slice::from_ref(&local)
            )
            .is_err()
        );
        let request = request(0);
        grants::approve(&mut db, NOW + LEASE_MS + 2, &request).unwrap();
        let next = grants::activate(&mut db, NOW + LEASE_MS + 2, &request.peer)
            .unwrap()
            .unwrap();
        assert!(
            prefetch(
                &mut db,
                NOW + LEASE_MS + 2,
                &next.peer,
                next.generation,
                "primary-seat",
                renewed.position.as_deref(),
                MAX_FEDERATED_LINES
            )
            .is_err()
        );
        assert_eq!(
            read(&mut db, &next, NOW + LEASE_MS + 2, None).items[0].id,
            local
        );
        assert_eq!(pending(&db, "Bob"), 2);
    }

    #[test]
    fn mixed_offer_fits_spoke_buffer() {
        let mut db = fixture();
        setup(&mut db);
        migrate(&db).unwrap();
        let grant = machine(&mut db, 0);
        agent(&mut db, &grant, "primary-seat", "Bob");
        message(&db, "Bob", "remote", Some(NOW + 10_000));
        for _ in 0..5 {
            message(&db, "Bob", "local", None);
        }
        let batch = read(&mut db, &grant, NOW, None);
        assert!(batch.more);
        assert_eq!(batch.items.len(), 5);
        assert_eq!(pending(&db, "Bob"), 6);
    }

    #[test]
    fn hook_batch_bounds_encoded_size_and_consumes_notices_only_on_ack() {
        let mut db = fixture();
        setup(&mut db);
        migrate(&db).unwrap();
        let grant = machine(&mut db, 0);
        agent(&mut db, &grant, "primary-seat", "Bob");
        db.execute("INSERT INTO federation_owner VALUES('Bob','owner')", [])
            .unwrap();
        let notice = format!("{:032x}", 99);
        db.execute(
            "INSERT INTO federation_notice VALUES(?1,'owner','unconfirmed',?2)",
            params![notice, NOW],
        )
        .unwrap();
        for _ in 0..4 {
            message(&db, "Bob", &char::from(92).to_string().repeat(4000), None);
        }
        for _ in 0..7 {
            message(&db, "Bob", "remote", Some(NOW + LEASE_MS));
        }
        let batch = read(&mut db, &grant, NOW, None);
        assert!(batch.more);
        assert!(
            batch
                .items
                .iter()
                .map(|item| item.line.len() + "irc: ".len() + 1)
                .sum::<usize>()
                <= MAX_RENDERED_BYTES
        );
        assert!(serde_json::to_vec(&batch).unwrap().len() <= MAX_ENCODED_BYTES);
        let first_ids = batch
            .items
            .iter()
            .map(|item| item.id.clone())
            .collect::<Vec<_>>();
        let grant_args = (&grant.peer, grant.generation, "primary-seat");
        ack(
            &mut db,
            NOW + 1,
            grant_args.0,
            grant_args.1,
            grant_args.2,
            batch.position.as_deref().unwrap(),
            &first_ids,
        )
        .unwrap();
        let mut saw_notice = first_ids.contains(&format!("notice:{notice}"));
        for offset in 2..=6 {
            let batch = read(&mut db, &grant, NOW + offset, None);
            let Some(position) = &batch.position else {
                break;
            };
            let ids = batch
                .items
                .iter()
                .map(|item| item.id.clone())
                .collect::<Vec<_>>();
            assert!(
                batch
                    .items
                    .iter()
                    .filter(|item| item.origin.is_some() || item.id.starts_with("notice:"))
                    .count()
                    <= MAX_FEDERATED_LINES
            );
            if ids.contains(&format!("notice:{notice}")) {
                let still_pending: i64 = db
                    .query_row("SELECT count(*) FROM federation_notice", [], |row| {
                        row.get(0)
                    })
                    .unwrap();
                assert_eq!(still_pending, 1);
                saw_notice = true;
            }
            ack(
                &mut db,
                NOW + offset,
                grant_args.0,
                grant_args.1,
                grant_args.2,
                position,
                &ids,
            )
            .unwrap();
        }
        assert!(saw_notice);
        let retained: i64 = db
            .query_row("SELECT count(*) FROM federation_notice", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(retained, 0);
    }
}
