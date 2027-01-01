//! Durable ingress receipts and admission into the existing protected mailbox.

use super::{conversation, current, wire::Packet};
use crate::{
    core::Hub,
    federation::{
        inbox::take_token,
        pairs::{self, DbResult, Pair, sql},
        wire::Outcome,
    },
    keys::wire::SKEW,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

const MAX_PEER_RECEIPTS: i64 = 4096;
const MAX_RECEIPTS: i64 = 32_768;
const MAX_PEER_BYTES: i64 = 256 * 1024;
const MAX_MAIL_BYTES: i64 = 16 * 1024 * 1024;
const MAX_MAIL: i64 = 8192;
const MAX_PENDING: i64 = 128;

/// Admit only a packet for the independently pinned conversation namespaces.
/// A durable receipt states whether this exact packet was once stored.
pub(super) fn ingest(
    hub: &mut Hub,
    pair: &Pair,
    packet: &Packet,
    transport_deadline: i64,
) -> DbResult<Outcome> {
    let h = &packet.envelope.header;
    let now = hub.now;
    let expires = i64::try_from(h.expires).map_err(|_| "invalid envelope expiry")?;
    let expiry = expires.saturating_mul(1000);
    let deadline = transport_deadline.min(expiry);
    let tx = hub
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let Some(pair) = pairs::by_peer(&tx, &pair.peer_id)?
        .filter(|current| current.hub_id == pair.hub_id && current.generation == pair.generation)
    else {
        return Ok(Outcome::Retry);
    };
    let local = conversation(&tx)?;
    let Some(route) = current(&tx, &pair)?.filter(|route| route.conversation == h.source_hub)
    else {
        return Ok(Outcome::Retry);
    };
    if local.as_deref() != Some(h.destination_hub.as_str()) || deadline <= now {
        return Ok(Outcome::Retry);
    }
    let digest = packet.digest();
    let receipt: Option<(String,String)> = tx.query_row(
        "SELECT digest,outcome FROM fed_protected_receipt_v2 WHERE origin=? AND sender=? AND id=?",
        params![packet.origin,h.source,h.id], |r| Ok((r.get(0)?,r.get(1)?)),
    ).optional().map_err(sql)?;
    if let Some((prior, outcome)) = receipt {
        return Ok(if prior != digest {
            Outcome::Conflict
        } else if outcome == "accepted" {
            Outcome::Accepted
        } else {
            Outcome::Rejected
        });
    }

    let (peer_count, total): (i64, i64) = tx
        .query_row(
            "SELECT count(*) FILTER(WHERE origin=?), count(*) FROM fed_protected_receipt_v2",
            [&packet.origin],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(sql)?;
    if peer_count >= MAX_PEER_RECEIPTS
        || total >= MAX_RECEIPTS
        || !take_token(
            &tx,
            Some(&pair.hub_id),
            pair.ingress_per_minute
                .min(hub.settings.federation_peer_per_minute),
            pair.ingress_burst.min(hub.settings.federation_peer_burst),
            now,
        )?
        || !take_token(
            &tx,
            None,
            hub.settings.federation_hub_per_minute,
            hub.settings.federation_hub_burst,
            now,
        )?
    {
        return Ok(Outcome::Retry);
    }
    let allowed = hub.settings.private_enabled
        && tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM conversation_v1 c JOIN fed_protected_recipient_v2 r
           ON c.agent=r.agent WHERE r.hub=? AND c.agent=? AND c.retired=0)",
                params![pair.hub_id, h.recipient],
                |r| r.get::<_, bool>(0),
            )
            .map_err(sql)?;
    if allowed {
        tx.execute_batch(include_str!("../../../assets/sql/protected-v1.sql"))
            .map_err(sql)?;
        tx.execute_batch(include_str!(
            "../../../assets/sql/fed-protected-mail-v2.sql"
        ))
        .map_err(sql)?;
        let bytes = serde_json::to_vec(&packet.envelope).map_err(|_| "invalid envelope")?;
        let (peer_bytes, total_bytes, pending, rows): (i64, i64, i64, i64) = tx
            .query_row(
                "SELECT coalesce(sum(length(m.envelope)) FILTER(WHERE f.origin=?1),0),
                 coalesce(sum(length(m.envelope)),0),
                 count(*) FILTER(WHERE m.recipient=?2 AND m.state='pending'),count(*)
             FROM protected_mail_v1 m LEFT JOIN fed_protected_mail_v2 f ON f.seq=m.seq",
                params![pair.hub_id, h.recipient],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .map_err(sql)?;
        if peer_bytes + bytes.len() as i64 > MAX_PEER_BYTES
            || total_bytes + bytes.len() as i64 > MAX_MAIL_BYTES
            || pending >= MAX_PENDING
            || rows >= MAX_MAIL
        {
            // Valid but capacity-blocked work still consumes ingress credit.
            tx.commit().map_err(sql)?;
            return Ok(Outcome::Retry);
        }
        tx.execute(
            "INSERT INTO protected_mail_v1(src_hub,sender,id,recipient,digest,envelope,accepted_ms,expires)
                VALUES(?,?,?,?,?,?,?,?)",
            params![h.source_hub,h.source,h.id,h.recipient,digest,bytes,now,expires],
        ).map_err(sql)?;
        tx.execute(
            "INSERT INTO fed_protected_mail_v2(seq,origin,consent,deadline_ms) VALUES(?,?,?,?)",
            params![tx.last_insert_rowid(), pair.hub_id, route.consent, deadline],
        )
        .map_err(sql)?;
    }
    let outcome = if allowed { "accepted" } else { "rejected" };
    tx.execute(
        "INSERT INTO fed_protected_receipt_v2(origin,sender,id,digest,outcome,retain_until_ms)
            VALUES(?,?,?,?,?,?)",
        params![
            pair.hub_id,
            h.source,
            h.id,
            digest,
            outcome,
            expiry.saturating_add(SKEW as i64 * 1000)
        ],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(if allowed {
        Outcome::Accepted
    } else {
        Outcome::Rejected
    })
}

/// Remove pending remote ciphertext on expiry or changes to pair/recipient consent.
/// The separate receipt outlives the mail lease and any recipient acknowledgment.
pub(crate) fn prune_mail(db: &Connection, now: i64) -> DbResult<()> {
    if !db
        .table_exists(None, "fed_protected_mail_v2")
        .map_err(sql)?
    {
        return Ok(());
    }
    db.execute(
        "DELETE FROM protected_mail_v1 WHERE seq IN (
             SELECT f.seq FROM fed_protected_mail_v2 f JOIN protected_mail_v1 m ON m.seq=f.seq
             WHERE f.deadline_ms<=? OR NOT EXISTS(
                SELECT 1 FROM fed_protected_pair_v2 p
                JOIN federation_pair q ON q.hub_id=p.hub AND q.generation=p.generation AND q.active=1
                JOIN fed_protected_recipient_v2 r ON r.hub=p.hub AND r.agent=m.recipient
                JOIN conversation_v1 c ON c.agent=r.agent AND c.retired=0
                WHERE f.origin=p.hub AND f.consent=p.consent))",
        [now],
    ).map_err(sql)?;
    Ok(())
}

pub(super) fn maintain(db: &Connection, now: i64) -> DbResult<()> {
    db.execute(
        "DELETE FROM fed_protected_receipt_v2 WHERE retain_until_ms<=?",
        [now],
    )
    .map_err(sql)?;
    prune_mail(db, now)
}
