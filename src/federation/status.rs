//! Owner-scoped outgoing outcomes and bounded hook failure notices.

use super::pairs::{DbResult, random_id, sql};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

const OUTCOME_KEEP_MS: i64 = 600_000;
const OUTCOMES_PER_OWNER: i64 = 64;
const OUTCOMES_PER_HUB: i64 = 4096;
const NOTICES_PER_OWNER: i64 = 8;
const NOTICES_PER_HUB: i64 = 512;

/// What the originating hub currently knows about a queued DM.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum State {
    Queued,
    Accepted,
    Rejected,
    Expired,
    Unconfirmed,
}

impl State {
    /// Stable storage value also used as the sender-visible result.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Expired => "expired",
            Self::Unconfirmed => "unconfirmed",
        }
    }

    fn parse(value: &str) -> DbResult<Self> {
        match value {
            "queued" => Ok(Self::Queued),
            "accepted" => Ok(Self::Accepted),
            "rejected" => Ok(Self::Rejected),
            "expired" => Ok(Self::Expired),
            "unconfirmed" => Ok(Self::Unconfirmed),
            _ => Err("invalid stored federation status".into()),
        }
    }
}

/// One unconsumed sender failure notice. It carries neither text nor recipient.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Notice {
    pub id: String,
    pub state: State,
}

pub(super) fn ensure_owner(tx: &Transaction<'_>, sender: &str) -> DbResult<(String, String)> {
    let name: String = tx
        .query_row(
            "SELECT name FROM agent WHERE name = ?1 AND seat IS NOT NULL",
            [sender],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?
        .ok_or("no name: call irc_name")?;
    let generation: Option<String> = tx
        .query_row(
            "SELECT generation FROM federation_owner WHERE sender = ?1",
            [&name],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?;
    if let Some(generation) = generation {
        return Ok((name, generation));
    }
    let generation = random_id();
    tx.execute(
        "INSERT INTO federation_owner(sender, generation) VALUES(?1, ?2)",
        params![name, generation],
    )
    .map_err(sql)?;
    Ok((name, generation))
}

/// Invalidate a name moved to a different place inside the store transaction.
/// Seat release and agent deletion also invalidate ownership via DB triggers.
pub(crate) fn invalidate_owner(tx: &Transaction<'_>, sender: &str) -> DbResult<()> {
    tx.execute("DELETE FROM federation_owner WHERE sender = ?1", [sender])
        .map(|_| ())
        .map_err(sql)
}

/// Look up a message on the effective bound agent's durable ownership epoch.
/// Unknown, expired and other-owner IDs all return `None`.
pub(crate) fn get(db: &Connection, now: i64, sender: &str, id: &str) -> DbResult<Option<State>> {
    let stored: Option<(String, i64, bool)> = db
        .query_row(
            "SELECT o.state, o.deadline_ms, o.possible_delivery
        FROM federation_outbox o JOIN federation_owner f
            ON f.sender = ?1 AND f.generation = o.owner_generation
        WHERE o.id = ?2 AND (o.state = 'queued' OR o.settled_ms > ?3)",
            params![sender, id, now.saturating_sub(OUTCOME_KEEP_MS)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(sql)?;
    stored
        .map(|(value, deadline, possible)| {
            let state = State::parse(&value)?;
            if state == State::Queued && deadline <= now {
                if deadline <= now.saturating_sub(OUTCOME_KEEP_MS) {
                    return Ok(None);
                }
                return Ok(Some(if possible {
                    State::Unconfirmed
                } else {
                    State::Expired
                }));
            }
            Ok(Some(state))
        })
        .transpose()
        .map(Option::flatten)
}

/// List a bounded prefix of fresh sender failure notices without consuming it.
/// The hook can select a smaller prefix to meet its remaining byte budget.
pub(crate) fn pending_notices(
    db: &Connection,
    now: i64,
    sender: &str,
    limit: usize,
) -> DbResult<Vec<Notice>> {
    let mut stmt = db
        .prepare_cached(
            "SELECT n.id, n.state FROM federation_notice n JOIN federation_owner f
            ON f.sender = ?1 AND f.generation = n.owner_generation
        WHERE n.settled_ms > ?2 ORDER BY n.settled_ms, n.id LIMIT ?3",
        )
        .map_err(sql)?;
    let rows = stmt
        .query_map(
            params![
                sender,
                now.saturating_sub(OUTCOME_KEEP_MS),
                limit.min(NOTICES_PER_OWNER as usize) as i64
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .map_err(sql)?;
    rows.map(|row| {
        let (id, state) = row.map_err(sql)?;
        Ok(Notice {
            id,
            state: State::parse(&state)?,
        })
    })
    .collect()
}

/// Consume only the selected notices for the current owner. Repeating the
/// operation or trying another owner's IDs consumes no additional notices.
pub(crate) fn consume_notices(
    db: &mut Connection,
    sender: &str,
    ids: &[String],
) -> DbResult<usize> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let mut consumed = 0;
    {
        let mut delete = tx
            .prepare_cached(
                "DELETE FROM federation_notice WHERE id = ?1 AND owner_generation =
                (SELECT generation FROM federation_owner WHERE sender = ?2)",
            )
            .map_err(sql)?;
        for id in ids {
            consumed += delete.execute(params![id, sender]).map_err(sql)?;
        }
    }
    tx.commit().map_err(sql)?;
    Ok(consumed)
}

pub(super) fn settle_terminal(
    tx: &Transaction<'_>,
    id: &str,
    owner_generation: &str,
    state: State,
    now: i64,
) -> DbResult<()> {
    let affected = tx
        .execute(
            "UPDATE federation_outbox SET state = ?2, settled_ms = ?3, body = NULL, size_bytes = 0
            WHERE id = ?1 AND state = 'queued'",
            params![id, state.as_str(), now],
        )
        .map_err(sql)?;
    if affected == 0 {
        return Ok(());
    }
    if matches!(state, State::Rejected | State::Unconfirmed) {
        tx.execute(
            "INSERT INTO federation_notice(id, owner_generation, state, settled_ms)
            SELECT ?1, generation, ?3, ?4 FROM federation_owner WHERE generation = ?2",
            params![id, owner_generation, state.as_str(), now],
        )
        .map_err(sql)?;
        tx.execute(
            "DELETE FROM federation_notice WHERE id IN (
                SELECT id FROM federation_notice WHERE owner_generation = ?1
                ORDER BY settled_ms DESC, id DESC LIMIT -1 OFFSET ?2
            )",
            params![owner_generation, NOTICES_PER_OWNER],
        )
        .map_err(sql)?;
    }
    tx.execute(
        "DELETE FROM federation_outbox WHERE id IN (
            SELECT id FROM federation_outbox WHERE owner_generation = ?1 AND state <> 'queued'
            ORDER BY settled_ms DESC, id DESC LIMIT -1 OFFSET ?2
        )",
        params![owner_generation, OUTCOMES_PER_OWNER],
    )
    .map_err(sql)?;
    Ok(())
}

pub(super) fn prune(tx: &Transaction<'_>, now: i64) -> DbResult<()> {
    let cutoff = now.saturating_sub(OUTCOME_KEEP_MS);
    tx.execute(
        "DELETE FROM federation_outbox WHERE state <> 'queued' AND settled_ms <= ?1",
        [cutoff],
    )
    .map_err(sql)?;
    tx.execute(
        "DELETE FROM federation_notice WHERE settled_ms <= ?1",
        [cutoff],
    )
    .map_err(sql)?;
    tx.execute(
        "DELETE FROM federation_notice WHERE id IN (
            SELECT id FROM federation_notice ORDER BY settled_ms DESC, id DESC LIMIT -1 OFFSET ?1
        )",
        [NOTICES_PER_HUB],
    )
    .map_err(sql)?;
    tx.execute(
        "DELETE FROM federation_outbox WHERE id IN (
            SELECT id FROM federation_outbox WHERE state <> 'queued'
            ORDER BY settled_ms DESC, id DESC LIMIT -1 OFFSET ?1
        )",
        [OUTCOMES_PER_HUB],
    )
    .map_err(sql)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::{
        outbox::{self, Settlement},
        pairs::{
            self,
            tests::{add_agent, approval, fixture},
        },
    };

    const START: i64 = 1_800_000_000_000;

    fn reject(db: &mut Connection, pair: &pairs::Pair, now: i64, sender: &str) -> String {
        let id = outbox::enqueue(db, now, &pair.hub_id, sender, "Bob", "fixture", 0).unwrap();
        assert!(
            outbox::mark_attempt(db, &id, pair.generation, now, now + 1)
                .unwrap()
                .is_some()
        );
        assert!(outbox::settle(db, &id, pair.generation, now, Settlement::Rejected).unwrap());
        id
    }

    #[test]
    fn owner_eviction_retains_newest_outcomes_and_failure_notices_independently() {
        let mut db = fixture();
        let pair = pairs::approve(&mut db, &approval(1)).unwrap();
        add_agent(&db, "Alice");
        add_agent(&db, "Carla");
        let other = reject(&mut db, &pair, START, "Carla");
        let mut ids = Vec::new();
        for index in 0..65 {
            let now = START + index;
            ids.push(reject(&mut db, &pair, now, "Alice"));
            assert_eq!(
                get(&db, now, "Alice", &ids[0]).unwrap(),
                (index < 64).then_some(State::Rejected)
            );
            let notices = pending_notices(&db, now, "Alice", 100).unwrap();
            assert_eq!(
                notices.into_iter().map(|n| n.id).collect::<Vec<_>>(),
                ids[ids.len().saturating_sub(8)..]
            );
        }
        assert_eq!(
            get(&db, START + 64, "Alice", &ids[1]).unwrap(),
            Some(State::Rejected)
        );
        assert_eq!(
            pending_notices(&db, START + 64, "Carla", 8).unwrap()[0].id,
            other
        );
        let cutoff = START + 64 + 600_000;
        assert_eq!(
            get(&db, cutoff - 1, "Alice", &ids[64]).unwrap(),
            Some(State::Rejected)
        );
        assert_eq!(get(&db, cutoff, "Alice", &ids[64]).unwrap(), None);
        assert!(pending_notices(&db, cutoff, "Alice", 8).unwrap().is_empty());
        outbox::expire(&mut db, cutoff).unwrap();
        assert_eq!(counts(&db), (0, 0));
    }

    fn counts(db: &Connection) -> (i64, i64) {
        db.query_row(
            "SELECT (SELECT count(*) FROM federation_outbox WHERE state <> 'queued'),
                    (SELECT count(*) FROM federation_notice)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
    }

    #[test]
    fn hub_eviction_preserves_queued_work_and_newer_records_of_other_owners() {
        let mut db = fixture();
        let pair = pairs::approve(&mut db, &approval(1)).unwrap();
        let origin = pairs::local(&db).unwrap().unwrap().hub_id;
        // Preload precisely 64 owners at both per-owner ceilings. The
        // overflow goes through normal enqueue, attempt and settlement.
        let tx = db.transaction().unwrap();
        for group in 0..64 {
            let sender = format!("Owner{group}");
            add_agent(&tx, &sender);
            let (_, generation) = ensure_owner(&tx, &sender).unwrap();
            tx.execute(
                "WITH RECURSIVE batch(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM batch WHERE n<63)
                 INSERT INTO federation_outbox(id,origin,destination,sender,owner_generation,
                    recipient,size_bytes,created_ms,deadline_ms,next_attempt_ms,state,settled_ms)
                 SELECT printf('%032x', ?1+n), ?2, ?3, ?4, ?5, 'Bob', 0, ?6, ?6+300000, ?6,
                    CASE WHEN n<8 THEN 'rejected' ELSE 'accepted' END, ?6+?1+n FROM batch",
                params![group * 64, origin, pair.hub_id, sender, generation, START],
            )
            .unwrap();
        }
        tx.execute(
            "INSERT INTO federation_notice SELECT id,owner_generation,state,settled_ms
                FROM federation_outbox WHERE state='rejected'",
            [],
        )
        .unwrap();
        tx.commit().unwrap();
        let now = START + 4096;
        add_agent(&db, "Alice");
        let queued =
            outbox::enqueue(&mut db, now, &pair.hub_id, "Alice", "Bob", "keep", 0).unwrap();
        assert_eq!(counts(&db), (4096, 512));
        let oldest = format!("{:032x}", 0);
        let next = format!("{:032x}", 1);
        assert_eq!(
            get(&db, now, "Owner0", &oldest).unwrap(),
            Some(State::Rejected)
        );
        let latest = reject(&mut db, &pair, now, "Alice");
        assert_eq!(counts(&db), (4096, 512));
        assert_eq!(get(&db, now, "Owner0", &oldest).unwrap(), None);
        assert_eq!(
            get(&db, now, "Owner0", &next).unwrap(),
            Some(State::Rejected)
        );
        assert_eq!(pending_notices(&db, now, "Owner0", 8).unwrap()[0].id, next);
        assert_eq!(pending_notices(&db, now, "Alice", 8).unwrap()[0].id, latest);
        assert_eq!(
            get(&db, now, "Alice", &queued).unwrap(),
            Some(State::Queued)
        );
    }
}
