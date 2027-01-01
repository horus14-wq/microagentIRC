//! Durable protected attempts with one immutable envelope and bounded status retention.

use super::{Route, current, wire::Packet};
use crate::{
    core::Hub,
    federation::{
        outbox::HORIZON_MS,
        pairs::{self, DbResult, sql},
        wire::Outcome,
    },
    keys::wire::Envelope,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};

const MAX_ROWS: i64 = 4096;
const STATUS_MS: i64 = 600_000;
const MAX_COOLDOWNS: i64 = 32_768;
const COOLDOWN_KEEP_MS: i64 = 86_400_000;

/// A protected send prepared by an already authenticated managed session.
pub(crate) struct Admission<'a> {
    pub source: &'a str,
    pub local: &'a str,
    pub alias: &'a str,
    pub route: Route,
    pub envelope: Envelope,
}

/// Validate and persist a single protected envelope before notifying the driver.
pub(crate) fn enqueue(hub: &mut Hub, admission: Admission<'_>) -> Result<Value, u16> {
    let Admission {
        source,
        local,
        alias,
        route,
        envelope,
    } = admission;
    let db_error = |_| 500u16;
    let now = hub.now;
    let settings = &hub.settings;
    if !hub.federation_enabled || !settings.private_enabled {
        return Err(403);
    }
    if envelope.header.source != source
        || envelope.header.source_hub != local
        || envelope.header.destination_hub != route.conversation
    {
        return Err(400);
    }
    let tx = hub
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error)?;
    let pair = pairs::resolve(&tx, alias)
        .map_err(|_| 500u16)?
        .ok_or(409u16)?;
    if current(&tx, &pair).map_err(|_| 500u16)?.as_ref() != Some(&route) {
        return Err(409);
    }
    let origin = pairs::local(&tx).map_err(|_| 500u16)?.ok_or(409u16)?.hub_id;
    let packet = Packet {
        origin,
        destination: route.pair,
        envelope,
    };
    if !packet.valid(now) || packet.request(HORIZON_MS).is_none() {
        return Err(400);
    }
    let h = &packet.envelope.header;
    let digest = packet.digest();
    let prior: Option<(String, String, i64)> = tx
        .query_row(
            "SELECT digest,state,created_ms FROM fed_protected_outbox_v2 WHERE sender=? AND id=?",
            params![source, h.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(db_error)?;
    if let Some((prior_digest, state, at)) = prior {
        if prior_digest != digest {
            return Err(409);
        }
        return Ok(json!({"outcome":state,"acceptedAt":at,"federationMessageId":h.id}));
    }
    if hub.budget_exhausted {
        hub.budget_denied = true;
        return Err(429);
    }
    let deadline = now
        .saturating_add(
            settings
                .federation_ttl_s
                .saturating_mul(1000)
                .min(HORIZON_MS),
        )
        .min(
            i64::try_from(h.expires)
                .map_err(|_| 400u16)?
                .saturating_mul(1000),
        );
    let raw = serde_json::to_vec(&packet.envelope).map_err(|_| 400u16)?;
    let size = raw.len() as i64;
    let (owned, peer, queued, peer_bytes, total_bytes, rows): (i64, i64, i64, i64, i64, i64) = tx
        .query_row(
            "SELECT count(*) FILTER(WHERE state='queued' AND sender=?1),
                count(*) FILTER(WHERE state='queued' AND destination=?2),
                count(*) FILTER(WHERE state='queued'),
                coalesce(sum(length(envelope)) FILTER(WHERE destination=?2),0),
                coalesce(sum(length(envelope)),0), count(*)
             FROM fed_protected_outbox_v2",
            params![source, packet.destination],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .map_err(db_error)?;
    let last: Option<i64> = tx.query_row(
        "SELECT sent_ms FROM fed_protected_cooldown_v2 WHERE sender=? AND destination=? AND recipient=?",
        params![source,packet.destination,h.recipient], |r| r.get(0),
    ).optional().map_err(db_error)?;
    if owned >= settings.federation_queue_agent.min(8)
        || peer >= settings.federation_queue_peer.min(128)
        || queued >= settings.federation_queue_hub.min(512)
        || peer_bytes + size > 256 * 1024
        || total_bytes + size > 1024 * 1024
        || rows >= MAX_ROWS
        || (settings.private_cooldown_s > 0
            && last.is_some_and(|at| {
                now.saturating_sub(at) < settings.private_cooldown_s.saturating_mul(1000)
            }))
    {
        return Err(429);
    }
    if last.is_none() {
        let count: i64 = tx
            .query_row("SELECT count(*) FROM fed_protected_cooldown_v2", [], |r| {
                r.get(0)
            })
            .map_err(db_error)?;
        if count >= MAX_COOLDOWNS {
            return Err(429);
        }
    }
    tx.execute(
        "INSERT INTO fed_protected_outbox_v2
            (sender,id,recipient,origin,destination,generation,consent,digest,envelope,
             created_ms,deadline_ms,next_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            source,
            h.id,
            h.recipient,
            packet.origin,
            packet.destination,
            pair.generation,
            route.consent,
            digest,
            raw,
            now,
            deadline,
            now
        ],
    )
    .map_err(db_error)?;
    tx.execute(
        "INSERT INTO fed_protected_cooldown_v2(sender,destination,recipient,sent_ms) VALUES(?,?,?,?)
         ON CONFLICT(sender,destination,recipient) DO UPDATE SET sent_ms=excluded.sent_ms",
        params![source,packet.destination,h.recipient,now],
    ).map_err(db_error)?;
    tx.commit().map_err(db_error)?;
    hub.charged = true;
    Ok(json!({"outcome":"queued","acceptedAt":now,"federationMessageId":h.id}))
}

/// Return the state only to the immutable managed sender.
pub(crate) fn status(db: &Connection, sender: &str, id: &str) -> DbResult<Option<String>> {
    db.query_row(
        "SELECT state FROM fed_protected_outbox_v2 WHERE sender=? AND id=?",
        params![sender, id],
        |r| r.get(0),
    )
    .optional()
    .map_err(sql)
}

/// Bounded outbound work and the pinned grant snapshot from its commit.
pub(super) struct Pending {
    pub packet: Packet,
    pub generation: i64,
    pub consent: String,
    pub deadline: i64,
    pub attempts: i64,
}

impl Pending {
    /// Recheck that this attempt is within its deadline and original authorization.
    pub fn allowed(&self, db: &Connection, pair: &pairs::Pair, now: i64) -> DbResult<bool> {
        Ok(self.deadline > now
            && self.generation == pair.generation
            && current(db, pair)?.is_some_and(|route| route.consent == self.consent))
    }
}

/// Read the bounded ready queue. A flight must still commit an attempt before emitting bytes.
pub(super) fn due(db: &Connection, now: i64) -> DbResult<Vec<Pending>> {
    let mut stmt = db
        .prepare_cached(
            "SELECT origin,destination,envelope,generation,consent,deadline_ms,attempts
            FROM fed_protected_outbox_v2 WHERE state='queued' AND next_ms<=?1 AND deadline_ms>?1
            ORDER BY next_ms,id LIMIT 512",
        )
        .map_err(sql)?;
    let rows = stmt
        .query_map([now], |r| {
            let bytes: Vec<u8> = r.get(2)?;
            Ok((
                r.get(0)?,
                r.get(1)?,
                bytes,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .map_err(sql)?;
    rows.map(|row| {
        let (origin, destination, bytes, generation, consent, deadline, attempts) =
            row.map_err(sql)?;
        let envelope = serde_json::from_slice(&bytes).map_err(|_| "invalid stored envelope")?;
        Ok(Pending {
            packet: Packet {
                origin,
                destination,
                envelope,
            },
            generation,
            consent,
            deadline,
            attempts,
        })
    })
    .collect()
}

/// Persist possible delivery before the child is allowed to use this flight.
pub(super) fn attempt(db: &Connection, work: &Pending, now: i64, next: i64) -> DbResult<bool> {
    let h = &work.packet.envelope.header;
    db.execute(
        "UPDATE fed_protected_outbox_v2 SET prior_possible=possible,possible=1,attempts=attempts+1,next_ms=?1
         WHERE sender=?2 AND id=?3 AND state='queued' AND next_ms<=?4 AND deadline_ms>?4",
        params![next,h.source,h.id,now],
    ).map(|count| count == 1).map_err(sql)
}

/// Defer a flight which could not get a valid receipt. Only a durable bound reply settles it.
pub(super) fn complete(
    db: &Connection,
    work: &Pending,
    now: i64,
    next: i64,
    sent: bool,
    unsupported: bool,
    response: Option<Outcome>,
) -> DbResult<()> {
    let h = &work.packet.envelope.header;
    let state = match response {
        Some(Outcome::Accepted) => Some("accepted"),
        Some(Outcome::Rejected) => Some("rejected"),
        Some(Outcome::Conflict) => Some("conflict"),
        _ if unsupported && !sent => Some("conflict"),
        _ => None,
    };
    if let Some(state) = state {
        db.execute(
            "UPDATE fed_protected_outbox_v2 SET
             state=CASE WHEN ?1='conflict' THEN CASE WHEN possible=1 THEN 'unconfirmed' ELSE 'rejected' END ELSE ?1 END,
             envelope=NULL,settled_ms=?2 WHERE sender=?3 AND id=?4 AND state='queued' AND deadline_ms>?2",
            params![state,now,h.source,h.id],
        ).map_err(sql)?;
    } else {
        db.execute(
            "UPDATE fed_protected_outbox_v2 SET next_ms=?1,
             possible=CASE WHEN ?2 THEN prior_possible ELSE possible END
             WHERE sender=?3 AND id=?4 AND state='queued' AND deadline_ms>?5",
            params![
                next,
                sent && response == Some(Outcome::Retry),
                h.source,
                h.id,
                now
            ],
        )
        .map_err(sql)?;
    }
    Ok(())
}

/// Retain outcomes for ten minutes and remove expired or fenced ciphertext transactionally.
pub(super) fn maintain(db: &Connection, now: i64) -> DbResult<()> {
    db.execute(
        "UPDATE fed_protected_outbox_v2 SET envelope=NULL,settled_ms=?1,
         state=CASE WHEN possible=1 THEN 'unconfirmed' WHEN deadline_ms<=?1 THEN 'expired' ELSE 'rejected' END
         WHERE state='queued' AND (deadline_ms<=?1 OR NOT EXISTS(
            SELECT 1 FROM fed_protected_pair_v2 p JOIN federation_pair f ON f.hub_id=p.hub
            WHERE p.hub=destination AND f.active=1 AND f.generation=p.generation
              AND p.generation=fed_protected_outbox_v2.generation AND p.consent=fed_protected_outbox_v2.consent))",
        [now],
    ).map_err(sql)?;
    db.execute(
        "DELETE FROM fed_protected_outbox_v2 WHERE settled_ms<=?",
        [now.saturating_sub(STATUS_MS)],
    )
    .map_err(sql)?;
    db.execute(
        "DELETE FROM fed_protected_cooldown_v2 WHERE sent_ms<=?",
        [now.saturating_sub(COOLDOWN_KEEP_MS)],
    )
    .map_err(sql)?;
    Ok(())
}
