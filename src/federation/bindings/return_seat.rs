//! Restore only the precise prior assignment recorded during operator recovery.

use super::{DbResult, is_scoped_seat, open, seat_key, sql, status, valid_id};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use sha2::{Digest, Sha256};

const REFUSED: &str = "seat recovery refused";

/// Exact recovery inputs re-presented through the authenticated operator socket.
#[derive(Clone, Copy)]
pub(crate) struct LegacyReturn<'a> {
    /// The approved machine's peer ID.
    pub peer: &'a str,
    /// Grant incarnation used during the original move.
    pub generation: i64,
    /// Machine-local seat, never a free choice of destination.
    pub seat: &'a str,
    /// Agent that moved to the machine.
    pub name: &'a str,
    /// Original full legacy seat verified by the operator.
    pub old_seat: &'a str,
    /// Non-secret identifier returned by the original recovery.
    pub audit_id: &'a str,
}

impl LegacyReturn<'_> {
    fn proof(&self) -> DbResult<String> {
        if is_scoped_seat(self.old_seat) || !valid_id(self.audit_id) {
            return Err(REFUSED.into());
        }
        let mut hash = Sha256::new();
        hash.update(b"mairc legacy seat return v1\0");
        hash.update(self.generation.to_be_bytes());
        // Length-prefix each field. The machine's seat and the prior legacy
        // seat belong to separate namespaces, even if spelled identically.
        for field in [
            self.peer,
            &self.name.to_ascii_lowercase(),
            self.audit_id,
            &seat_key(self.seat)?,
            &seat_key(self.old_seat)?,
        ] {
            hash.update((field.len() as u64).to_be_bytes());
            hash.update(field.as_bytes());
        }
        Ok(hex::encode(hash.finalize()))
    }

    /// Insert an intent or completion only after the seat-change trigger ran.
    pub(super) fn remember(&self, tx: &Transaction<'_>, restored: bool) -> DbResult<()> {
        tx.execute(
            "INSERT INTO federation_legacy_return(agent_name,proof,restored) VALUES(?1,?2,?3)",
            params![self.name, self.proof()?, restored],
        )
        .map(|_| ())
        .map_err(sql)
    }
}

/// Reverse a verified operator move, returning true for a harmless exact replay.
///
/// Stop the selected spoke and reconcile delivery acknowledgments before use.
/// An occupied prior seat, live delivery offer, superseded generation or a
/// missing proof fails closed. No other agent's seat or inbox is modified.
pub(crate) fn restore_legacy(
    db: &mut Connection,
    now: i64,
    request: &LegacyReturn<'_>,
) -> DbResult<bool> {
    crate::names::check(request.name)?;
    let proof = request.proof()?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let current = open(&tx, request.peer, request.generation, request.seat)?;
    let recorded = tx
        .query_row(
            "SELECT a.seat,r.restored FROM federation_legacy_return r
         JOIN agent a ON a.name=r.agent_name
         WHERE r.agent_name=?1 AND r.proof=?2",
            params![request.name, proof],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?)),
        )
        .optional()
        .map_err(sql)?
        .ok_or(REFUSED)?;
    if recorded.1 {
        return if recorded.0 == request.old_seat {
            Ok(true)
        } else {
            Err(REFUSED.into())
        };
    }
    let agent = current.agent.ok_or(REFUSED)?;
    if !agent.name.eq_ignore_ascii_case(request.name)
        || agent.audit_id != request.audit_id
        || agent.hub_seat != recorded.0
    {
        return Err(REFUSED.into());
    }
    let blocked: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM agent WHERE seat=?1)
         OR EXISTS(SELECT 1 FROM federation_delivery_batch b
           JOIN federation_delivery_item i ON i.position=b.position
           WHERE b.binding_id=?2 AND b.finished=0 AND b.expires_ms>?3
             AND i.acknowledged=0 AND i.expires_ms>?3)",
            params![request.old_seat, agent.binding_id, now],
            |row| row.get(0),
        )
        .map_err(sql)?;
    if blocked {
        return Err(REFUSED.into());
    }
    // The schema drops the machine binding, old return proof and all delivery
    // capabilities atomically. Pending inbox rows still belong to this name.
    let changed = tx
        .execute(
            "UPDATE agent SET seat=?1,last_seen_ms=?2 WHERE name=?3 AND seat=?4",
            params![request.old_seat, now, agent.name, agent.hub_seat],
        )
        .map_err(sql)?;
    if changed != 1 {
        return Err(REFUSED.into());
    }
    tx.execute(
        "DELETE FROM hook_session WHERE name=?1 COLLATE NOCASE",
        [&agent.name],
    )
    .map_err(sql)?;
    status::invalidate_owner(&tx, &agent.name)?;
    request.remember(&tx, true)?;
    tx.commit().map_err(sql)?;
    Ok(false)
}
