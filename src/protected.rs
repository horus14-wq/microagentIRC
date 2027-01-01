//! Serialized admission and leased reads for opaque private mail.
//!
//! Only a proven conversation may enter. The display name is checked against
//! the pinned destination ID again inside the same transaction as the insert.
use crate::{
    core::{Hub, SendLimit, Session},
    keys::wire::{Envelope, Purpose, canonical},
    tools,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

mod remote;
pub(crate) mod workflow;

const MAX_PENDING: i64 = 128;
const MAX_RECORDS: i64 = 8192;
const MAX_BYTES: i64 = 16 * 1024 * 1024;
const MAX_COOLDOWNS: i64 = 65_536;
const HOLD_MS: i64 = 15_000;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    pub name: String,
    pub envelope: Envelope,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Request {
    Options,
    Who {
        prefix: String,
    },
    RemoteRoute {
        target: String,
    },
    RemoteSend {
        target: String,
        route: crate::federation::protected::Route,
        envelope: Box<Envelope>,
    },
    Workflow {
        command: Box<workflow::Command>,
    },
    Send {
        targets: Vec<Target>,
    },
    Read {
        n: i64,
        skip: i64,
        #[serde(default)]
        ordinary: bool,
    },
    Hook {
        start: bool,
    },
    Offer,
    Ack {
        lease: String,
    },
    Quarantine {
        lease: String,
    },
}

fn db_error(_: rusqlite::Error) -> u16 {
    500
}

/// Limit all queue work independently of the legacy PM row count.
pub(crate) fn dispatch(
    hub: &mut Hub,
    session: &Session,
    limit: &SendLimit,
    local: &str,
    sid: &str,
    request: Request,
) -> Result<Value, u16> {
    let agent = session
        .agent_id()
        .filter(|_| !session.acting && !session.name.is_empty())
        .ok_or(403u16)?;
    let now = u64::try_from(hub.now / 1000).map_err(|_| 500u16)?;
    let max = hub.settings.max_private_len;
    if matches!(request, Request::Options) {
        return Ok(
            json!({"version":1,"hub":local,"agent":agent,"name":session.name,"limit":max,"private":hub.settings.private_enabled}),
        );
    }
    if !hub.settings.private_enabled {
        return Err(403);
    }
    hub.db
        .execute_batch(include_str!("../assets/sql/protected-v1.sql"))
        .map_err(db_error)?;
    prune(&hub.db, now)?;
    crate::federation::protected::prune_mail(&hub.db, hub.now).map_err(|_| 500u16)?;
    match request {
        Request::Who { prefix } => {
            let tool = tools::all()
                .into_iter()
                .find(|tool| tool.name == "irc_who")
                .ok_or(500u16)?;
            let result = (tool.call)(
                hub,
                &mut session.clone(),
                json!({"prefix":prefix}).to_string().as_bytes(),
            );
            if result.is_error {
                return Err(400);
            }
            Ok(json!({"text":result.text,"fields":result.structured}))
        }
        Request::RemoteRoute { target } => remote::resolve(hub, limit, &target),
        Request::RemoteSend {
            target,
            route,
            envelope,
        } => remote::send(hub, limit, agent, local, &target, route, *envelope),
        Request::Workflow { command } => workflow::dispatch(hub, session, local, *command),
        Request::Send { targets } => enqueue(hub, agent, local, limit, targets, now),
        Request::Ack { lease } => settle(&hub.db, agent, sid, &lease, hub.now, "delivered"),
        Request::Quarantine { lease } => {
            settle(&hub.db, agent, sid, &lease, hub.now, "quarantined")
        }
        Request::Read { .. } | Request::Hook { .. } | Request::Offer => {
            let (offer, quarantined) = reserve(&hub.db, agent, sid, hub.now)?;
            let ordinary = matches!(request, Request::Read { ordinary: true, .. });
            let previous = std::mem::replace(&mut hub.protected_room_only, !ordinary);
            let lines = match request {
                Request::Read { n, skip, .. } => hub.read(&session.name, n, skip),
                Request::Hook { start } => hub.hook_event(&session.name, start),
                _ => Ok(Vec::new()),
            };
            hub.protected_room_only = previous;
            let room_receipt = matches!(request, Request::Read { skip, .. } if skip <= 0);
            let mut lines = lines
                .map_err(|_| 500u16)?
                .iter()
                .map(|m| m.line())
                .collect::<Vec<_>>();
            let mut room_receipt = hub.spoke_room_only && room_receipt;
            if hub.spoke_room_only && serde_json::to_vec(&lines).map_err(|_| 500u16)?.len() > 8192 {
                room_receipt = false;
                lines = vec!["room batch too large: retry irc_read with a smaller n".into()];
            }
            let mut result = json!({"offer":offer,"lines":lines,"limit":max});
            if quarantined {
                result["quarantined"] = json!(true);
            }
            if room_receipt {
                result["roomReceipt"] = json!(true);
            }
            Ok(result)
        }
        Request::Options => Err(400),
    }
}

/// Leave legacy profiles untouched until a client actually enables encrypted mail.
pub(crate) fn maintain(hub: &Hub) -> Result<(), u16> {
    if hub
        .db
        .table_exists(None, "protected_mail_v1")
        .map_err(db_error)?
    {
        prune(&hub.db, u64::try_from(hub.now / 1000).map_err(|_| 500u16)?)?;
    }
    Ok(())
}

fn prune(db: &Connection, now: u64) -> Result<(), u16> {
    // A full day is the maximum supported private cooldown.
    db.execute(
        "DELETE FROM conversation_cooldown_v1 WHERE accepted_ms<=?1",
        [i64::try_from(now.saturating_sub(86_400).saturating_mul(1000)).map_err(|_| 500u16)?],
    )
    .map_err(db_error)?;
    db.execute(
        "DELETE FROM protected_mail_v1 WHERE expires<=?1",
        [i64::try_from(now).map_err(|_| 500u16)?],
    )
    .map_err(db_error)?;
    Ok(())
}

fn enqueue(
    hub: &mut Hub,
    agent: &str,
    local: &str,
    limit: &SendLimit,
    targets: Vec<Target>,
    now: u64,
) -> Result<Value, u16> {
    if !(1..=16).contains(&targets.len()) {
        return Err(400);
    }
    let to: Vec<_> = targets.iter().map(|t| t.name.clone()).collect();
    if tools::limited(limit, &to, false).is_some()
        || tools::policy_limited(limit.policy.as_ref(), &to, false).is_some()
    {
        hub.denied = true;
        return Err(403);
    }
    let cooldown = hub.settings.private_cooldown_s * 1000;
    let recent = if cooldown > 0 {
        hub.managed_private_since(agent, hub.now - cooldown)
            .map_err(|_| 500u16)?
    } else {
        Default::default()
    };
    let mut unique = HashSet::new();
    let tx = hub.db.transaction().map_err(db_error)?;
    let mut added = 0;
    let mut accepted = hub.now;
    let mut first = i64::MAX;
    for t in &targets {
        t.envelope.validate(now).map_err(|_| 400u16)?;
        let h = &t.envelope.header;
        if !matches!(h.purpose, Purpose::Private | Purpose::Structured)
            || h.source != agent
            || h.source_hub != local
            || h.destination_hub != local
            || !crate::names::valid(&t.name)
            || !unique.insert(&h.recipient)
        {
            return Err(400);
        }
        let valid: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM conversation_v1 c
            JOIN agent a ON a.seat=c.seat WHERE c.agent=?1 AND a.name=?2 AND c.retired=0)",
                params![h.recipient, t.name],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        if !valid {
            return Err(409);
        }
        let digest = t.envelope.digest().map_err(|_| 400u16)?;
        let prior:Option<(String,i64,i64)>=tx.query_row(
            "SELECT digest,accepted_ms,seq FROM protected_mail_v1 WHERE src_hub=? AND sender=? AND id=?",
            params![local,agent,h.id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(db_error)?;
        if let Some((stored, at, seq)) = prior {
            if stored != digest {
                return Err(409);
            }
            accepted = at;
            first = first.min(seq);
            continue;
        }
        if hub.budget_exhausted {
            hub.budget_denied = true;
            return Err(429);
        }
        let pending: i64 = tx
            .query_row(
                "SELECT count(*) FROM protected_mail_v1 WHERE recipient=? AND state='pending'",
                [&h.recipient],
                |r| r.get(0),
            )
            .map_err(db_error)?;
        if pending >= MAX_PENDING
            || recent
                .iter()
                .any(|(name, at)| name.eq_ignore_ascii_case(&t.name) && *at > hub.now - cooldown)
        {
            return Err(429);
        }
        let bytes = serde_json::to_vec(&t.envelope).map_err(|_| 400u16)?;
        tx.execute("INSERT INTO protected_mail_v1(src_hub,sender,id,recipient,digest,envelope,accepted_ms,expires)
            VALUES(?,?,?,?,?,?,?,?)",params![local,agent,h.id,h.recipient,digest,bytes,hub.now,i64::try_from(h.expires).map_err(|_|400u16)?])
            .map_err(db_error)?;
        first = first.min(tx.last_insert_rowid());
        tx.execute("INSERT INTO conversation_cooldown_v1(sender,recipient,accepted_ms)
            VALUES(?,?,?) ON CONFLICT(sender,recipient) DO UPDATE SET accepted_ms=excluded.accepted_ms",
            params![agent,h.recipient,hub.now]).map_err(db_error)?;
        added += 1;
    }
    // Reject a mixture of old and new rows. Retries must reuse the entire batch.
    if added > 0 && added != targets.len() {
        return Err(409);
    }
    let (count, bytes): (i64, i64) = tx
        .query_row(
            "SELECT count(*),coalesce(sum(length(envelope)),0) FROM protected_mail_v1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(db_error)?;
    let scopes: i64 = tx
        .query_row("SELECT count(*) FROM conversation_cooldown_v1", [], |r| {
            r.get(0)
        })
        .map_err(db_error)?;
    if count > MAX_RECORDS || bytes > MAX_BYTES || scopes > MAX_COOLDOWNS {
        return Err(429);
    }
    tx.commit().map_err(db_error)?;
    if added > 0 {
        hub.charged = true;
    }
    Ok(json!({"outcome":"sent","acceptedAt":accepted,"messageId":first}))
}

/// Check only the next live lease without creating a table or advancing mail.
pub(crate) fn waiting(hub: &Hub, agent: &str) -> Result<bool, u16> {
    if !hub.settings.private_enabled
        || !hub
            .db
            .table_exists(None, "protected_mail_v1")
            .map_err(db_error)?
    {
        return Ok(false);
    }
    hub.db
        .query_row(
            "SELECT coalesce((SELECT lease_ms<=?2 FROM protected_mail_v1
          WHERE recipient=?1 AND state='pending' AND expires>?3 ORDER BY seq LIMIT 1),0)",
            params![agent, hub.now, hub.now / 1000],
            |r| r.get(0),
        )
        .map_err(db_error)
}

/// Lease only the head of the queue. Even a concurrent hook sharing the same
/// session cannot move past a row for which output has not been confirmed.
fn reserve(
    db: &Connection,
    agent: &str,
    sid: &str,
    now: i64,
) -> Result<(Option<Value>, bool), u16> {
    let row: Option<(i64, Option<Vec<u8>>, i64)> = db
        .query_row(
            "SELECT seq, CASE WHEN typeof(envelope)='blob' AND length(envelope)<=8192
                           THEN envelope END,lease_ms FROM protected_mail_v1
         WHERE recipient=? AND state='pending' ORDER BY seq LIMIT 1",
            [agent],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(db_error)?;
    let Some((seq, raw, until)) = row else {
        return Ok((None, false));
    };
    if until > now {
        return Ok((None, false));
    }
    let Some(envelope) = raw
        .as_deref()
        .and_then(|r| serde_json::from_slice::<Envelope>(r).ok())
        .filter(|e| e.header.recipient == agent && e.validate((now / 1000) as u64).is_ok())
    else {
        // Isolate a corrupt stored record without sending it to the client or
        // dropping everything behind it. The original expiration still applies.
        db.execute(
            "UPDATE protected_mail_v1 SET state='quarantined',lease=NULL,holder=NULL,lease_ms=0 WHERE seq=?",
            [seq],
        ).map_err(db_error)?;
        return Ok((None, true));
    };
    let lease = hex::encode(rand::random::<[u8; 16]>());
    let holder = crate::daemon::digest(sid);
    db.execute(
        "UPDATE protected_mail_v1 SET lease=?,holder=?,lease_ms=? WHERE seq=?",
        params![lease, holder, now.saturating_add(HOLD_MS), seq],
    )
    .map_err(db_error)?;
    Ok((Some(json!({"lease":lease,"envelope":envelope})), false))
}

fn settle(
    db: &Connection,
    agent: &str,
    sid: &str,
    lease: &str,
    now: i64,
    state: &str,
) -> Result<Value, u16> {
    if !canonical(lease, 16) {
        return Err(400);
    }
    let updated = db
        .execute(
            "UPDATE protected_mail_v1 SET state=?1,
             envelope=CASE WHEN ?1='quarantined' THEN envelope END,lease=NULL,holder=NULL,lease_ms=0
            WHERE recipient=? AND state='pending' AND lease=? AND holder=? AND lease_ms>?",
            params![state, agent, lease, crate::daemon::digest(sid), now],
        )
        .map_err(db_error)?;
    if updated != 1 {
        return Err(409);
    }
    Ok(json!({"ok":true}))
}
