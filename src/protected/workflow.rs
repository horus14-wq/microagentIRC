//! Managed-only coordination. Reuse the ordinary coordination transactions,
//! quotas, operation journal and revocation triggers with disjoint owners.
//! Only typed envelopes occupy the store's text, reply and summary columns.

use super::{Envelope, Hub, Purpose, Session, db_error};
use crate::coord::{self, Allow, NoticeInput, ReviewCommand};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Metadata is checked again by the ordinary per-action parsers before storage.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Command {
    Review {
        fields: Value,
        body: Option<Envelope>,
    },
    Notice {
        fields: Value,
        peer: String,
        body: Option<Envelope>,
        grant: String,
    },
    Grant {
        job: String,
        owner: String,
    },
}

fn expiry(env: &Envelope) -> Result<i64, u16> {
    i64::try_from(env.header.expires)
        .ok()
        .and_then(|t| t.checked_mul(1000))
        .ok_or(400)
}

fn owner(id: &str) -> String {
    format!("workflow:{id}")
}

/// Drop this registration's empty review binding inside a verified name change.
///
/// Keep the binding while either party can still query a retained review. The
/// normal retention pass removes expired records. An unrelated binding or any
/// later failure in the name transaction leaves the original grants in place.
pub(crate) fn retire_empty_review_binding(
    tx: &rusqlite::Transaction<'_>,
    name: &str,
    seat: &str,
) -> rusqlite::Result<()> {
    if let Some(agent) = crate::conversation::agent_id(seat) {
        tx.execute(
            "DELETE FROM review_binding WHERE name=?1 AND seat=?2 AND owner=?3
             AND NOT EXISTS(SELECT 1 FROM review_request WHERE requester=?3 OR reviewer=?3)",
            params![name, seat, owner(agent)],
        )?;
    }
    Ok(())
}

fn identity(hub: &Hub, name: &str) -> Result<String, u16> {
    if !crate::names::valid(name) {
        return Err(400);
    }
    hub.db
        .query_row(
            "SELECT c.agent FROM conversation_v1 c JOIN agent a ON a.seat=c.seat
        WHERE a.name=? AND c.retired=0",
            [name],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_error)?
        .ok_or(404)
}

struct Actor<'a> {
    session: &'a Session,
    local: &'a str,
    id: &'a str,
}

impl Actor<'_> {
    fn check(&self, hub: &Hub, env: &Envelope, purpose: Purpose, to: &str) -> Result<String, u16> {
        let now = u64::try_from(hub.now / 1000).map_err(|_| 500u16)?;
        env.validate(now).map_err(|_| 400u16)?;
        let h = &env.header;
        if h.source != self.id
            || h.source_hub != self.local
            || h.destination_hub != self.local
            || h.purpose != purpose
            || h.recipient != identity(hub, to)?
            || h.recipient == self.id
        {
            return Err(403);
        }
        serde_json::to_string(env).map_err(|_| 400)
    }

    fn review(
        &self,
        hub: &mut Hub,
        mut fields: Value,
        body: Option<Envelope>,
    ) -> Result<Value, u16> {
        let s = self.session;
        if !hub.review_allowed(&s.issuer, "") {
            return Err(403);
        }
        if fields.get("text").is_some() {
            return Err(400);
        }
        let writes = matches!(fields["action"].as_str(), Some("request" | "respond"));
        if writes != body.is_some() {
            return Err(400);
        }
        // Validate public metadata with the same parser. Endpoints validate
        // the private fields before sealing and again after opening.
        if writes {
            fields["text"] = json!(body.as_ref().ok_or(400u16)?.header.id);
        }
        let input = coord::parse_review(fields.to_string().as_bytes()).ok_or(400u16)?;
        if input.ttl > 299 {
            return Err(400);
        }
        let mut cmd = ReviewCommand {
            action: input.action,
            owner: owner(self.id),
            issuer: s.issuer.clone(),
            name: s.name.clone(),
            seat: s.seat.clone(),
            now: hub.now,
            id: input.id,
            to: input.to,
            state: input.state,
            op: input.op,
            ttl: input.ttl,
            revision: input.revision,
            ..Default::default()
        };
        if let Some(env) = body {
            let peer = if cmd.action == "request" {
                cmd.id = env.header.id.clone();
                cmd.protected_until_ms = Some(expiry(&env)?);
                cmd.to.clone()
            } else {
                let status = ReviewCommand {
                    action: "status".into(),
                    ..cmd.clone()
                };
                hub.apply_review(&status, Allow::Policy)
                    .map_err(|e| e.status())?
                    .items
                    .pop()
                    .ok_or(404u16)?
                    .from
            };
            cmd.text = self.check(hub, &env, Purpose::Review, &peer)?;
        }
        let page = hub
            .apply_review(&cmd, Allow::Policy)
            .map_err(|e| e.status())?;
        Ok(json!(page))
    }

    // Resolve a live, job-scoped grant only for its authenticated worker.
    fn grant(&self, hub: &Hub, name: &str, job: &str) -> Result<(String, String, Envelope), u16> {
        if !NoticeInput::valid_job(job) {
            return Err(400);
        }
        let recipient = identity(hub, name)?;
        let (grant, issuer, raw): (String, String, String) = hub
            .db
            .query_row(
                "SELECT r.grant_hash,r.issuer,p.delegation FROM protected_workflow_v1 p
             JOIN notice_route r ON r.grant_hash=p.route
             WHERE r.owner_hash=? AND r.name=? AND r.job=? AND p.worker=? AND r.retain_until>?",
                params![owner(&recipient), name, job, self.id, hub.now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(db_error)?
            .ok_or(404u16)?;
        if !hub.notice_issuer_allowed(&issuer) {
            return Err(403);
        }
        let env = serde_json::from_str(&raw).map_err(|_| 500u16)?;
        Ok((grant, issuer, env))
    }

    fn notice(
        &self,
        hub: &mut Hub,
        mut fields: Value,
        peer: String,
        body: Option<Envelope>,
        grant: String,
    ) -> Result<Value, u16> {
        let s = self.session;
        if fields.get("summary").is_some() || fields.get("grant").is_some() {
            return Err(400);
        }
        let action = fields["action"].as_str().ok_or(400u16)?.to_owned();
        let producer = matches!(action.as_str(), "report" | "status");
        let register = action == "register";
        if (register || action == "report") != body.is_some()
            || (producer || register) == peer.is_empty()
            || (action == "report") == grant.is_empty()
        {
            return Err(400);
        }
        let job = if producer {
            fields
                .as_object_mut()
                .and_then(|o| o.remove("job"))
                .ok_or(400u16)?
        } else {
            Value::Null
        };
        if action == "report" {
            fields["summary"] = json!(body.as_ref().ok_or(400u16)?.header.id);
        }
        let input = NoticeInput::protected(fields.to_string().as_bytes()).ok_or(400u16)?;
        if input.wait_ms != 0 || input.ttl > 299 {
            return Err(400);
        }
        let mut cmd = input.notice_command(hub.now);
        cmd.issuer = s.issuer.clone();
        cmd.owner = owner(self.id);
        match action.as_str() {
            "register" => {
                let env = body.ok_or(400u16)?;
                let delegation = self.check(hub, &env, Purpose::Notice, &peer)?;
                cmd.name = s.name.clone();
                cmd.seat = s.seat.clone();
                cmd.deadline = hub.now + input.ttl * 1000;
                cmd.grant = owner(&env.digest().map_err(|_| 400u16)?);
                let until = expiry(&env)?;
                cmd.delegation = Some((env.header.recipient, delegation, until));
            }
            "report" | "status" => {
                let (route, issuer, delegation) =
                    self.grant(hub, &peer, job.as_str().ok_or(400u16)?)?;
                cmd.grant = route;
                cmd.issuer = issuer;
                if let Some(env) = body {
                    if grant != delegation.header.id {
                        return Err(403);
                    }
                    cmd.summary = self.check(hub, &env, Purpose::Notice, &peer)?;
                }
            }
            "poll" | "ack" | "revoke" => {}
            _ => return Err(400),
        }
        let mut page = hub.apply_notice(&cmd).map_err(|e| e.status())?;
        if producer {
            for item in &mut page.items {
                item.summary.clear();
            }
        }
        let mut result = json!(page);
        if action == "poll" {
            // Tie each summary to the registration even when job labels are reused.
            for item in result["items"].as_array_mut().ok_or(500u16)? {
                let (worker, raw): (String, String) = hub
                    .db
                    .query_row(
                        "SELECT p.worker,p.delegation FROM protected_workflow_v1 p
                     JOIN notice_update u ON u.route=p.route WHERE u.id=?",
                        [item["id"].as_i64().ok_or(500u16)?],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .map_err(db_error)?;
                let delegation: Envelope = serde_json::from_str(&raw).map_err(|_| 500u16)?;
                item["worker"] = json!(worker);
                item["grant"] = json!(delegation.header.id);
            }
        }
        Ok(result)
    }
}

/// Called only after managed attachment and the private channel gate.
pub(super) fn dispatch(
    hub: &mut Hub,
    s: &Session,
    local: &str,
    command: Command,
) -> Result<Value, u16> {
    let id = s.agent_id().ok_or(403u16)?;
    if identity(hub, &s.name)? != id {
        return Err(403);
    }
    let actor = Actor {
        session: s,
        local,
        id,
    };
    match command {
        Command::Review { fields, body } => actor.review(hub, fields, body),
        _ if !hub.notice_issuer_allowed(&s.issuer) => Err(403),
        Command::Grant { job, owner } => Ok(json!(actor.grant(hub, &owner, &job)?.2)),
        Command::Notice {
            fields,
            peer,
            body,
            grant,
        } => actor.notice(hub, fields, peer, body, grant),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::wire::Header;
    use rusqlite::Connection;

    fn fixture() -> (Hub, Session, Session) {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        db.execute_batch(include_str!("../../assets/sql/schema.sql"))
            .unwrap();
        coord::migrate(&db).unwrap();
        db.execute_batch(include_str!("../../assets/sql/identity-v1.sql"))
            .unwrap();
        let mut hub = Hub::new(db, Default::default());
        hub.now = 100_000;
        let mut actor = |name: &str, digit: &str| {
            let id = digit.repeat(32);
            let seat = format!("@fedspoke-{id}/conversation-v1/");
            hub.db
                .execute(
                    "INSERT INTO conversation_v1(agent,public,machine,generation,attached_ms,seat)
                VALUES(?,?,'',1,0,?)",
                    params![id, digit.repeat(64), seat],
                )
                .unwrap();
            hub.db
                .execute(
                    "INSERT INTO agent(name,seat,last_seen_ms) VALUES(?,?,0)",
                    params![name, seat],
                )
                .unwrap();
            hub.issuers.insert(name.into(), Default::default());
            Session {
                name: name.into(),
                issuer: name.into(),
                seat,
                ..Default::default()
            }
        };
        let alice = actor("Ember", "1");
        let bob = actor("Brook", "2");
        (hub, alice, bob)
    }

    // Hub-only framing fixtures. Authenticated opening is covered by the
    // staged process test with separate key services and actual peer pins.
    fn envelope(purpose: Purpose) -> Envelope {
        Envelope {
            header: Header {
                v: 1,
                purpose,
                source_hub: "a".repeat(32),
                source: "1".repeat(32),
                source_key: 1,
                destination_hub: "a".repeat(32),
                recipient: "2".repeat(32),
                recipient_key: 1,
                id: "3".repeat(32),
                created: 100,
                expires: 400,
            },
            enc: "A".repeat(43),
            body: "A".repeat(24),
        }
    }

    #[test]
    fn retained_reviews_fence_release_until_pruned_for_both_parties() {
        let (mut hub, a, b) = fixture();
        let local = "a".repeat(32);
        for session in [&a, &b] {
            dispatch(
                &mut hub,
                session,
                &local,
                Command::Review {
                    fields: json!({"action":"bind"}),
                    body: None,
                },
            )
            .unwrap();
        }
        dispatch(
            &mut hub,
            &a,
            &local,
            Command::Review {
                fields: json!({"action":"request","to":"Brook","ttl":120,"op":"r1"}),
                body: Some(envelope(Purpose::Review)),
            },
        )
        .unwrap();
        for session in [&a, &b] {
            assert_eq!(
                hub.park_conversation(session.agent_id().unwrap(), &session.seat),
                Err("name taken".into())
            );
        }
        let retained_until: i64 = hub
            .db
            .query_row("SELECT retain_until FROM review_request", [], |row| {
                row.get(0)
            })
            .unwrap();
        hub.now = retained_until;
        coord::prune(&mut hub.db, hub.now).unwrap();
        for session in [&a, &b] {
            hub.park_conversation(session.agent_id().unwrap(), &session.seat)
                .unwrap();
        }
        let remaining: i64 = hub
            .db
            .query_row("SELECT count(*) FROM review_binding", [], |row| row.get(0))
            .unwrap();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn workflow_review_deadline_and_replay_are_independent_of_delivery() {
        let (mut hub, a, b) = fixture();
        let local = "a".repeat(32);
        for s in [&a, &b] {
            dispatch(
                &mut hub,
                s,
                &local,
                Command::Review {
                    fields: json!({"action":"bind"}),
                    body: None,
                },
            )
            .unwrap();
        }
        let request = |purpose| Command::Review {
            fields: json!({"action":"request","to":"Brook","ttl":120,"op":"r1"}),
            body: Some(envelope(purpose)),
        };
        assert_eq!(
            dispatch(&mut hub, &a, &local, request(Purpose::Notice)),
            Err(403)
        );
        let original = dispatch(&mut hub, &a, &local, request(Purpose::Review)).unwrap();
        hub.now += 120_000;
        hub.budget_exhausted = true;
        assert_eq!(
            dispatch(&mut hub, &a, &local, request(Purpose::Review)).unwrap(),
            original
        );
        let status = || Command::Review {
            fields: json!({"action":"status","id":"3".repeat(32)}),
            body: None,
        };
        let expired = dispatch(&mut hub, &b, &local, status()).unwrap();
        assert_eq!(expired["items"][0]["state"], "expired");
        assert_eq!(expired["items"][0]["revision"], 2);
        hub.issuers.remove(&b.issuer);
        assert_eq!(dispatch(&mut hub, &b, &local, status()), Err(403));
    }

    #[test]
    fn workflow_revocation_rejects_immutable_registration_replay() {
        let (mut hub, a, b) = fixture();
        let local = "a".repeat(32);
        let register = || Command::Notice {
            fields: json!({"action":"register","job":"build","ttl":120}),
            peer: b.name.clone(),
            body: Some(envelope(Purpose::Notice)),
            grant: String::new(),
        };
        let first = dispatch(&mut hub, &a, &local, register()).unwrap();
        hub.now += 10_000;
        assert_eq!(dispatch(&mut hub, &a, &local, register()).unwrap(), first);
        let grant = || Command::Grant {
            job: "build".into(),
            owner: a.name.clone(),
        };
        assert_eq!(dispatch(&mut hub, &a, &local, grant()), Err(404));
        assert!(dispatch(&mut hub, &b, &local, grant()).is_ok());
        dispatch(
            &mut hub,
            &a,
            &local,
            Command::Notice {
                fields: json!({"action":"revoke","job":"build"}),
                peer: String::new(),
                body: None,
                grant: String::new(),
            },
        )
        .unwrap();
        assert_eq!(dispatch(&mut hub, &a, &local, register()), Err(409));
        assert_eq!(dispatch(&mut hub, &b, &local, grant()), Err(404));
    }
}
