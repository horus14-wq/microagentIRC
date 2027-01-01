//! Explicitly enabled protected DM routing for current bilateral pairs.

use super::pairs::{self, DbResult, sql};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

mod driver;
mod inbox;
mod outbox;
mod wire;

pub(super) use driver::Driver;
pub(crate) use inbox::prune_mail;
pub(crate) use outbox::{Admission, enqueue, status};

/// The authorized mapping at recipient selection time, rechecked before enqueue.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Route {
    pub pair: String,
    pub conversation: String,
    pub consent: String,
}

/// Install protected pair and queue metadata alongside the existing registry.
pub(super) fn migrate(db: &Connection) -> DbResult<()> {
    db.execute_batch(include_str!("../../../assets/sql/fed-protected-v2.sql"))
        .map_err(sql)
}

/// Read an already provisioned namespace without changing the local identity.
fn conversation(db: &Connection) -> DbResult<Option<String>> {
    if !db.table_exists(None, "conversation_hub_v1").map_err(sql)? {
        return Ok(None);
    }
    db.query_row(
        "SELECT hub FROM conversation_hub_v1 WHERE singleton=1",
        [],
        |r| r.get(0),
    )
    .optional()
    .map_err(sql)
}

fn current(db: &Connection, pair: &pairs::Pair) -> DbResult<Option<Route>> {
    if !pair.active {
        return Ok(None);
    }
    db.query_row(
        "SELECT hub,conversation,consent FROM fed_protected_pair_v2 WHERE hub=? AND generation=?",
        params![pair.hub_id, pair.generation],
        |r| {
            Ok(Route {
                pair: r.get(0)?,
                conversation: r.get(1)?,
                consent: r.get(2)?,
            })
        },
    )
    .optional()
    .map_err(sql)
}

/// Parse only a single qualified private address.
pub(crate) fn address(target: &str) -> Option<(&str, &str)> {
    let (recipient, alias) = target.split_once('@')?;
    (crate::names::valid(recipient) && pairs::valid_label(alias, 24)).then_some((recipient, alias))
}

/// Resolve an alias only through the current pinned pair and explicit opt-in.
pub(crate) fn resolve(db: &Connection, alias: &str) -> DbResult<Option<Route>> {
    match pairs::resolve(db, alias)? {
        Some(pair) => current(db, &pair),
        None => Ok(None),
    }
}

/// Reconcile expired work and fence invalid authorizations.
pub(super) fn maintain(db: &Connection, now: i64) -> DbResult<()> {
    outbox::maintain(db, now)?;
    inbox::maintain(db, now)
}

/// Authenticate a local operator's explicit namespace and recipient binding.
pub(super) fn admin(db: &mut Connection, op: &str, request: &Value) -> DbResult<Value> {
    let local = conversation(db)?;
    if op == "protected_conversation" {
        return Ok(json!({"conversation":local}));
    }
    let alias = request["alias"].as_str().ok_or("invalid alias")?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let pair = pairs::list(&tx)?
        .into_iter()
        .find(|pair| pair.alias.eq_ignore_ascii_case(alias))
        .ok_or("unknown hub")?;
    if op == "protected_revoke" {
        tx.execute(
            "DELETE FROM fed_protected_pair_v2 WHERE hub=?",
            [&pair.hub_id],
        )
        .map_err(sql)?;
        tx.commit().map_err(sql)?;
        return Ok(json!({"state":"revoked"}));
    }
    if op == "protected_status" {
        return Ok(match current(&tx, &pair)? {
            Some(route) => json!({"state":"active","conversation":route.conversation}),
            None => json!({"state":"disabled"}),
        });
    }
    let peer = request["conversation"]
        .as_str()
        .ok_or("invalid conversation")?;
    if !pair.active || !pairs::valid_id(peer) || local.as_deref().is_none_or(|local| local == peer)
    {
        return Err("invalid protected pair".into());
    }
    let raw = request["recipients"]
        .as_array()
        .ok_or("invalid recipients")?;
    if raw.len() > 256 {
        return Err("invalid recipients".into());
    }
    let mut agents = Vec::with_capacity(raw.len());
    for agent in raw {
        let agent = agent
            .as_str()
            .filter(|s| pairs::valid_id(s))
            .ok_or("invalid recipient")?;
        let allowed: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM conversation_v1 c
                JOIN agent a ON a.seat=c.seat
                WHERE c.agent=? AND c.retired=0 AND substr(a.name,1,1)<>'!')",
                [agent],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if !allowed || agents.contains(&agent) {
            return Err("invalid recipient".into());
        }
        agents.push(agent);
    }
    agents.sort_unstable();
    if let Some(route) = current(&tx, &pair)?
        && route.conversation == peer
    {
        let mut query = tx
            .prepare("SELECT agent FROM fed_protected_recipient_v2 WHERE hub=? ORDER BY agent")
            .map_err(sql)?;
        let registered = query
            .query_map([&pair.hub_id], |r| r.get::<_, String>(0))
            .map_err(sql)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql)?;
        if registered == agents {
            return Ok(json!({"state":"active","conversation":peer}));
        }
    }
    tx.execute(
        "DELETE FROM fed_protected_pair_v2 WHERE hub=?",
        [&pair.hub_id],
    )
    .map_err(sql)?;
    tx.execute(
        "INSERT INTO fed_protected_pair_v2(hub,conversation,generation,consent) VALUES(?,?,?,?)",
        params![pair.hub_id, peer, pair.generation, pairs::random_id()],
    )
    .map_err(sql)?;
    for agent in agents {
        tx.execute(
            "INSERT INTO fed_protected_recipient_v2(hub,agent) VALUES(?,?)",
            params![pair.hub_id, agent],
        )
        .map_err(sql)?;
    }
    tx.commit().map_err(sql)?;
    Ok(json!({"state":"active","conversation":peer}))
}

#[cfg(test)]
mod tests;
