//! Serve bounded, authenticated spoke sessions on the hub database owner.

use super::{bindings, delivery, grants, pairs};
use crate::{core::Hub, core::Session, mcp, names, tools};
use rand::Rng;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;

const SESSION_LIMIT: usize = 64;
const IDLE_MS: i64 = 300_000;
const LEASE_MS: i64 = 30_000;
const MAX_FRAME_BYTES: usize = 16_384;
const UNAVAILABLE: &str = "hub unavailable";

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Activate {
        hub: String,
    },
    Mcp {
        seat: String,
        session: String,
        body: Value,
    },
    Prefetch {
        seat: String,
        session: String,
        position: Option<String>,
        #[serde(default, rename = "topicOffset")]
        topic_offset: usize,
    },
    Ack {
        seat: String,
        session: String,
        position: String,
        ids: Vec<String>,
    },
    RoomsAck {
        seat: String,
        session: String,
        position: String,
    },
    Close {
        seat: String,
        session: String,
    },
}

enum Fault {
    Unavailable,
    InvalidSession,
}

impl From<String> for Fault {
    fn from(_: String) -> Self {
        Self::Unavailable
    }
}

struct Slot {
    peer: String,
    generation: i64,
    seat: String,
    binding_id: Option<String>,
    activity_ms: i64,
    reclaimable: bool,
}

impl Slot {
    fn matches(&self, peer: &str, generation: i64, seat: &str) -> bool {
        self.peer == peer && self.generation == generation && self.seat == seat
    }

    fn binding_current(&mut self, hub: &Hub) -> Result<bool, String> {
        let current = bindings::open(&hub.db, &self.peer, self.generation, &self.seat)?
            .agent
            .map(|agent| agent.binding_id);
        // A shim can initialize before irc_name or operator recovery. Once
        // named, its token must never follow a seat transfer, even to a new
        // binding with the same agent spelling.
        if self.binding_id.is_none() {
            self.binding_id = current;
            return Ok(true);
        }
        Ok(self.binding_id == current)
    }

    fn live(&self, now: i64) -> bool {
        now >= self.activity_ms && now.saturating_sub(self.activity_ms) < IDLE_MS
    }
}

/// Hub-owned volatile session slots. A transport outage does not clear these
/// slots. A daemon restart requires a new session with the verified seat.
pub(crate) struct Sessions {
    slots: HashMap<String, Slot>,
    mcp: mcp::Server,
}

impl Default for Sessions {
    fn default() -> Self {
        Self {
            slots: HashMap::new(),
            mcp: mcp::Server::federated(),
        }
    }
}

impl Sessions {
    /// Remove idle slots and those whose grant or named binding changed.
    pub(crate) fn prune(&mut self, hub: &Hub) -> Result<(), String> {
        let mut error = Ok(());
        self.slots.retain(|_, slot| {
            if !slot.live(hub.now) || hub.legacy_restricted {
                return false;
            }
            let current = grants::authorize(&hub.db, &slot.peer, slot.generation)
                .and_then(|authorized| Ok(authorized && slot.binding_current(hub)?));
            match current {
                Ok(current) => current,
                Err(err) => {
                    error = Err(err);
                    false
                }
            }
        });
        error
    }

    fn session(
        &mut self,
        hub: &Hub,
        peer: &str,
        generation: i64,
        seat: &str,
        token: String,
        foreground: bool,
    ) -> Result<String, Fault> {
        if !token.is_empty() {
            let slot = self.slots.get_mut(&token).ok_or(Fault::InvalidSession)?;
            if !slot.matches(peer, generation, seat)
                || !slot.live(hub.now)
                || !slot.binding_current(hub)?
            {
                return Err(Fault::InvalidSession);
            }
            // The service polls every named seat even if its shim crashed. A
            // prefetch or acknowledgment retry must not keep an abandoned slot
            // alive or consume the next authenticated link's right to reclaim it.
            if foreground {
                slot.activity_ms = hub.now;
                slot.reclaimable = false;
            }
            return Ok(token);
        }
        if !foreground {
            return Err(Fault::InvalidSession);
        }

        let owner = bindings::open(&hub.db, peer, generation, seat)?.agent;
        self.prune(hub)?;
        // A new authenticated connection can replace a slot left behind by a
        // crashed shim. A live session on the same connection stays exclusive.
        self.slots
            .retain(|_, slot| !(slot.reclaimable && slot.matches(peer, generation, seat)));
        if self.slots.len() >= SESSION_LIMIT
            || self
                .slots
                .values()
                .any(|slot| slot.matches(peer, generation, seat))
        {
            return Err(Fault::Unavailable);
        }
        let token = loop {
            let token = pairs::random_id();
            if !self.slots.contains_key(&token) {
                break token;
            }
        };
        self.slots.insert(
            token.clone(),
            Slot {
                peer: peer.into(),
                generation,
                seat: seat.into(),
                binding_id: owner.map(|agent| agent.binding_id),
                activity_ms: hub.now,
                reclaimable: false,
            },
        );
        Ok(token)
    }

    /// Serve one operation after IPC has authenticated the peer and route
    /// generation. Only activation accepts a pending grant.
    pub(crate) fn handle(
        &mut self,
        hub: &mut Hub,
        peer: &str,
        generation: i64,
        body: Value,
    ) -> Result<Value, String> {
        if hub.legacy_restricted || hub.policy.is_some() {
            return Ok(json!({"error": "revoked"}));
        }
        let Ok(request) = serde_json::from_value::<Request>(body) else {
            return Ok(json!({"error": UNAVAILABLE}));
        };
        if let Request::Activate { hub: wanted } = request {
            let grant = grants::get(&hub.db, hub.now, peer)?;
            if grant.is_none_or(|grant| grant.generation != generation || grant.hub != wanted)
                || grants::activate(&mut hub.db, hub.now, peer)?.is_none()
            {
                return Ok(json!({"error": "revoked"}));
            }
            // One transport per grant and exactly one activation per transport.
            for slot in self.slots.values_mut() {
                if slot.peer == peer && slot.generation == generation {
                    slot.reclaimable = true;
                }
            }
            return Ok(json!({"ok": true, "hub": wanted, "leaseMs": LEASE_MS}));
        }
        if !grants::authorize(&hub.db, peer, generation)? {
            return Ok(json!({"error": "revoked"}));
        }
        let response = match self.serve(hub, peer, generation, request) {
            Ok(response) => response,
            Err(Fault::InvalidSession) => json!({"error": UNAVAILABLE, "sessionInvalid": true}),
            Err(Fault::Unavailable) => json!({"error": UNAVAILABLE}),
        };
        if serde_json::to_vec(&response)
            .map_err(|_| UNAVAILABLE)?
            .len()
            > MAX_FRAME_BYTES
        {
            return Ok(json!({"error": UNAVAILABLE}));
        }
        Ok(response)
    }

    fn serve(
        &mut self,
        hub: &mut Hub,
        peer: &str,
        generation: i64,
        request: Request,
    ) -> Result<Value, Fault> {
        match request {
            Request::Activate { .. } => Err(Fault::Unavailable),
            Request::Mcp {
                seat,
                session,
                body,
            } => {
                if !body.is_object() {
                    return Err(Fault::Unavailable);
                }
                let token = self.session(hub, peer, generation, &seat, session, true)?;
                let read = body["method"] == "tools/call"
                    && body["params"]["name"] == "irc_read"
                    && body
                        .pointer("/params/arguments/skip")
                        .and_then(Value::as_i64)
                        .unwrap_or(0)
                        <= 0;
                let (reply, agent) = self.call(hub, peer, generation, &seat, body)?;
                // irc_name can create a new durable binding during the call.
                // Pin it before another serialized operation can transfer it.
                let slot = self.slots.get_mut(&token).ok_or(Fault::InvalidSession)?;
                if !agent.is_empty() && slot.binding_id.is_none() {
                    slot.binding_id =
                        Some(bindings::require(&hub.db, peer, generation, &seat)?.binding_id);
                }
                let mut response =
                    json!({"ok": true, "session": token, "body": reply, "agent": agent});
                if read
                    && reply["result"].is_object()
                    && reply["result"]["isError"] != true
                    && let Some(position) = hub.spoke_read_position(&agent)
                {
                    response["readPosition"] = json!(position);
                }
                Ok(response)
            }
            Request::Prefetch {
                seat,
                session,
                position,
                topic_offset,
            } => {
                self.session(hub, peer, generation, &seat, session, false)?;
                let agent = bindings::require(&hub.db, peer, generation, &seat)?;
                let batch = delivery::prefetch(
                    &mut hub.db,
                    hub.now,
                    peer,
                    generation,
                    &seat,
                    position.as_deref(),
                    hub.settings.federation_hook_lines as usize,
                )?;
                let mut reply = json!({"ok": true, "batch": batch});
                let base = serde_json::to_vec(&reply)
                    .map_err(|_| Fault::Unavailable)?
                    .len();
                let room_budget = MAX_FRAME_BYTES.saturating_sub(base + 16).min(8192);
                reply["rooms"] = hub.spoke_rooms(&agent.name, topic_offset, room_budget)?;
                Ok(reply)
            }
            Request::Ack {
                seat,
                session,
                position,
                ids,
            } => {
                self.session(hub, peer, generation, &seat, session, false)?;
                delivery::ack(
                    &mut hub.db,
                    hub.now,
                    peer,
                    generation,
                    &seat,
                    &position,
                    &ids,
                )?;
                Ok(json!({"ok": true}))
            }
            Request::RoomsAck {
                seat,
                session,
                position,
            } => {
                self.session(hub, peer, generation, &seat, session, false)?;
                let agent = bindings::require(&hub.db, peer, generation, &seat)?;
                hub.ack_spoke_rooms(&agent.name, &position)?;
                Ok(json!({"ok": true}))
            }
            Request::Close { seat, session } => {
                let token = self.session(hub, peer, generation, &seat, session, false)?;
                self.slots.remove(&token);
                Ok(json!({"ok": true}))
            }
        }
    }

    fn call(
        &self,
        hub: &mut Hub,
        peer: &str,
        generation: i64,
        local_seat: &str,
        body: Value,
    ) -> Result<(Value, String), String> {
        let seat = bindings::open(&hub.db, peer, generation, local_seat)?;
        let mut session = Session {
            seat: seat.hub_seat,
            ..Default::default()
        };
        if let Some(agent) = seat.agent {
            session.name = agent.name;
            session.send_scope = agent.binding_id;
        }

        let tool = body["params"]["name"].as_str();
        let method = body["method"].as_str();
        if method.is_some_and(|method| method.starts_with("tasks/"))
            || (method == Some("tools/call") && tool == Some("irc_review"))
        {
            let error = body.get("id").map_or(Value::Null, |id| {
                json!({"jsonrpc": "2.0", "id": id, "error": {
                    "code": -32601, "message": "method not found"
                }})
            });
            return Ok((error, session.name));
        }

        let bytes = serde_json::to_vec(&body).map_err(|_| UNAVAILABLE)?;
        let prior_room_scope = std::mem::replace(&mut hub.spoke_room_only, true);
        let prior_exhausted = std::mem::take(&mut hub.budget_exhausted);
        let prior_budget_denied = std::mem::take(&mut hub.budget_denied);
        let prior_charged = std::mem::take(&mut hub.charged);
        let prior_denied = std::mem::take(&mut hub.denied);
        let reply = if method == Some("tools/call") && tool == Some("irc_name") {
            let mut naming = Naming {
                hub,
                peer,
                generation,
                local_seat,
            };
            self.mcp.handle(&mut naming, &mut session, &bytes)
        } else {
            self.mcp.handle(hub, &mut session, &bytes)
        };
        hub.spoke_room_only = prior_room_scope;
        hub.budget_exhausted = prior_exhausted;
        hub.budget_denied = prior_budget_denied;
        hub.charged = prior_charged;
        hub.denied = prior_denied;

        let reply = if reply.body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&reply.body).map_err(|_| UNAVAILABLE)?
        };
        Ok((reply, session.name))
    }
}

struct Naming<'a> {
    hub: &'a mut Hub,
    peer: &'a str,
    generation: i64,
    local_seat: &'a str,
}

impl tools::Backend for Naming<'_> {
    fn set_name(
        &mut self,
        want: &str,
        hub_seat: &str,
        rooms: Option<&[String]>,
    ) -> Result<(String, Vec<String>), String> {
        let seat = bindings::open(&self.hub.db, self.peer, self.generation, self.local_seat)?;
        if seat.hub_seat != hub_seat {
            return Err(UNAVAILABLE.into());
        }
        self.hub.validate_name_rooms(rooms)?;

        let want = want.trim();
        let name = if !want.is_empty() {
            want.to_owned()
        } else if let Some(agent) = seat.agent {
            agent.name
        } else {
            let mut rng = rand::thread_rng();
            names::generate(&mut |n| rng.gen_range(0..n), &mut |candidate| {
                self.hub.db_agent(candidate).map(|(_, taken)| taken)
            })?
        };
        let agent = bindings::claim(
            &mut self.hub.db,
            self.hub.now,
            self.peer,
            self.generation,
            self.local_seat,
            &name,
        )?;
        self.hub.set_name(&agent.name, &agent.hub_seat, rooms)
    }

    fn set_doing(&mut self, name: &str, doing: &str) -> Result<String, String> {
        self.hub.set_doing(name, doing)
    }
}

impl mcp::ReviewBackend for Naming<'_> {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::{
        bindings::tests::{NOW, machine, request, setup},
        grants::Grant,
        pairs::tests::{add_agent, fixture},
    };

    fn hub() -> Hub {
        let mut db = fixture();
        setup(&mut db);
        delivery::migrate(&db).unwrap();
        let mut hub = Hub::new(db, Default::default());
        hub.now = NOW;
        hub
    }

    fn call(sessions: &mut Sessions, hub: &mut Hub, grant: &Grant, body: Value) -> Value {
        sessions
            .handle(hub, &grant.peer, grant.generation, body)
            .unwrap()
    }

    fn rpc(seat: &str, session: &str, body: Value) -> Value {
        json!({"op": "mcp", "seat": seat, "session": session, "body": body})
    }

    fn ping(seat: &str, session: &str) -> Value {
        rpc(
            seat,
            session,
            json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}),
        )
    }

    fn name(seat: &str, session: &str, args: Value) -> Value {
        rpc(
            seat,
            session,
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "irc_name", "arguments": args}
            }),
        )
    }

    #[test]
    fn oversized_read_preserves_rooms_until_a_later_report() {
        let mut hub = hub();
        hub.settings.max_public_len = 999;
        hub.settings.public_cooldown_s = 0;
        let grant = machine(&mut hub.db, 0);
        let mut sessions = Sessions::default();
        let bound = call(
            &mut sessions,
            &mut hub,
            &grant,
            name("desk", "", json!({"name":"Bob"})),
        );
        let session = bound["session"].as_str().unwrap();
        hub.set_name("Alice", "alice", None).unwrap();
        for _ in 0..5 {
            hub.send("Alice", &[], &"🙂".repeat(999)).unwrap();
        }
        let read = |n| {
            rpc(
                "desk",
                session,
                json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"irc_read","arguments":{"n":n}}}),
            )
        };
        let oversized = call(&mut sessions, &mut hub, &grant, read(5));
        assert_eq!(oversized["error"], UNAVAILABLE);
        let prefetch = json!({"op":"prefetch","seat":"desk","session":session});
        let preview = call(&mut sessions, &mut hub, &grant, prefetch.clone());
        assert!(!preview["rooms"]["lines"].as_array().unwrap().is_empty());
        let small = call(&mut sessions, &mut hub, &grant, read(1));
        let position = small["readPosition"].as_str().unwrap();
        let before = call(&mut sessions, &mut hub, &grant, prefetch.clone());
        assert_eq!(before["rooms"]["lines"], preview["rooms"]["lines"]);
        let ack = json!({"op":"rooms_ack","seat":"desk","session":session,"position":position});
        assert_eq!(call(&mut sessions, &mut hub, &grant, ack)["ok"], true);
        assert_eq!(
            call(&mut sessions, &mut hub, &grant, prefetch)["rooms"]["lines"],
            json!([])
        );
    }

    #[test]
    fn agent_seats_are_isolated_and_close_does_not_interrupt_other_agents() {
        let mut hub = hub();
        let first = machine(&mut hub.db, 0);
        let other_machine = machine(&mut hub.db, 1);
        add_agent(&hub.db, "Alice");
        let mut sessions = Sessions::default();

        let reply = call(&mut sessions, &mut hub, &first, ping("one", ""));
        let one = reply["session"].as_str().unwrap();
        assert!(pairs::valid_id(one));
        for (grant, seat, token) in [
            (&first, "two", one),
            (&other_machine, "one", one),
            (&first, "one", "forged"),
        ] {
            assert_eq!(
                call(&mut sessions, &mut hub, grant, ping(seat, token)),
                json!({"error": UNAVAILABLE, "sessionInvalid": true})
            );
        }
        assert_eq!(
            call(&mut sessions, &mut hub, &first, ping("one", "")),
            json!({"error": UNAVAILABLE})
        );
        let reply = call(
            &mut sessions,
            &mut hub,
            &first,
            name("one", one, json!({"name": "Alice"})),
        );
        assert_eq!(reply["agent"], "");
        assert!(reply["body"].to_string().contains("name taken"));

        let reply = call(
            &mut sessions,
            &mut hub,
            &first,
            name("one", one, json!({"name": "First", "rooms": "invalid"})),
        );
        assert_eq!(reply["agent"], "");
        assert!(!hub.db_agent("First").unwrap().1);

        let first_agent = call(
            &mut sessions,
            &mut hub,
            &first,
            name("one", one, json!({"name": "First"})),
        );
        assert_eq!(first_agent["agent"], "First");
        let second_agent = call(&mut sessions, &mut hub, &first, name("two", "", json!({})));
        let two = second_agent["session"].as_str().unwrap();
        let generated_name = second_agent["agent"].as_str().unwrap();
        assert!(names::valid(generated_name));
        assert_ne!(one, two);
        assert_ne!(generated_name, "First");

        assert_eq!(
            call(
                &mut sessions,
                &mut hub,
                &first,
                json!({"op": "close", "seat": "one", "session": one}),
            ),
            json!({"ok": true})
        );
        assert_eq!(
            call(&mut sessions, &mut hub, &first, ping("two", two))["agent"],
            generated_name
        );
        let reopened = call(&mut sessions, &mut hub, &first, ping("one", ""));
        assert_ne!(reopened["session"], one);
        assert_eq!(reopened["agent"], "First");
        assert!(!hub.spoke_room_only);
    }

    #[test]
    fn activation_and_reconnect_recheck_grant_generation_and_legacy_policy() {
        let mut hub = hub();
        let request = request(0);
        let approval = grants::approve(&mut hub.db, NOW, &request).unwrap();
        let pending = grants::get(&hub.db, NOW, &request.peer).unwrap().unwrap();
        let mut sessions = Sessions::default();
        assert_eq!(
            call(&mut sessions, &mut hub, &pending, ping("one", "")),
            json!({"error": "revoked"})
        );
        assert_eq!(
            call(
                &mut sessions,
                &mut hub,
                &pending,
                json!({"op": "activate", "hub": "wrong"}),
            ),
            json!({"error": "revoked"})
        );

        let activate = json!({"op": "activate", "hub": approval.hub});
        hub.legacy_restricted = true;
        assert_eq!(
            call(&mut sessions, &mut hub, &pending, activate.clone()),
            json!({"error": "revoked"})
        );
        hub.legacy_restricted = false;
        assert_eq!(
            call(&mut sessions, &mut hub, &pending, activate),
            json!({"ok": true, "hub": approval.hub, "leaseMs": LEASE_MS})
        );
        let reply = call(&mut sessions, &mut hub, &pending, ping("one", ""));
        let token = reply["session"].as_str().unwrap();
        let notification = rpc(
            "one",
            token,
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        );
        assert!(call(&mut sessions, &mut hub, &pending, notification)["body"].is_null());

        let review = rpc(
            "one",
            token,
            json!({"jsonrpc": "2.0", "id": 1, "method": "tasks/get"}),
        );
        assert_eq!(
            call(&mut sessions, &mut hub, &pending, review)["body"]["error"]["code"],
            -32601
        );
        assert_eq!(
            call(&mut sessions, &mut hub, &pending, ping("one", token))["session"],
            token
        );
        grants::revoke(&mut hub.db, &request.peer).unwrap();
        assert_eq!(
            call(&mut sessions, &mut hub, &pending, ping("one", token)),
            json!({"error": "revoked"})
        );
        sessions.prune(&hub).unwrap();
        assert!(sessions.slots.is_empty());
    }

    #[test]
    fn next_authenticated_link_can_reclaim_a_crashed_session_only_once() {
        let mut hub = hub();
        let grant = machine(&mut hub.db, 0);
        let mut sessions = Sessions::default();
        let first = call(&mut sessions, &mut hub, &grant, ping("seat", ""));
        let original = first["session"].as_str().unwrap();
        assert_eq!(
            call(&mut sessions, &mut hub, &grant, ping("seat", ""))["error"],
            UNAVAILABLE
        );
        let activate = json!({"op":"activate","hub":grant.hub});
        assert_eq!(call(&mut sessions, &mut hub, &grant, activate)["ok"], true);
        let next = call(&mut sessions, &mut hub, &grant, ping("seat", ""));
        assert!(next["session"].is_string());
        assert_ne!(next["session"], original);
        assert_eq!(
            call(&mut sessions, &mut hub, &grant, ping("seat", original))["sessionInvalid"],
            true
        );
        assert_eq!(
            call(&mut sessions, &mut hub, &grant, ping("seat", ""))["error"],
            UNAVAILABLE
        );
    }

    #[test]
    fn background_polling_cannot_keep_an_abandoned_shim_alive() {
        let mut hub = hub();
        let grant = machine(&mut hub.db, 0);
        let mut sessions = Sessions::default();
        let named = call(
            &mut sessions,
            &mut hub,
            &grant,
            name("desk", "", json!({"name":"Bob"})),
        );
        let token = named["session"].as_str().unwrap();
        let poll = json!({"op":"prefetch","seat":"desk","session":token});
        let active = call(&mut sessions, &mut hub, &grant, ping("active", ""));
        let other = active["session"].as_str().unwrap();
        hub.now += IDLE_MS - 1;
        assert_eq!(
            call(&mut sessions, &mut hub, &grant, poll.clone())["ok"],
            true
        );
        assert_eq!(
            call(&mut sessions, &mut hub, &grant, ping("active", other))["ok"],
            true
        );
        assert_eq!(
            call(&mut sessions, &mut hub, &grant, ping("desk", ""))["error"],
            UNAVAILABLE
        );
        hub.now += 1;
        assert_eq!(
            call(&mut sessions, &mut hub, &grant, poll)["sessionInvalid"],
            true
        );
        let reopened = call(&mut sessions, &mut hub, &grant, ping("desk", ""));
        assert_eq!(reopened["agent"], "Bob");
        assert_ne!(reopened["session"], token);
        assert_eq!(
            call(&mut sessions, &mut hub, &grant, ping("active", other))["ok"],
            true
        );
    }

    #[test]
    fn reconnect_polling_preserves_reclaim_until_foreground_use() {
        let mut hub = hub();
        let grant = machine(&mut hub.db, 0);
        let mut sessions = Sessions::default();
        for (seat, agent) in [("abandoned", "Bob"), ("live", "Alice")] {
            let reply = call(
                &mut sessions,
                &mut hub,
                &grant,
                name(seat, "", json!({"name":agent})),
            );
            let token = reply["session"].as_str().unwrap();
            let activate = json!({"op":"activate","hub":grant.hub});
            assert_eq!(call(&mut sessions, &mut hub, &grant, activate)["ok"], true);
            let poll = json!({"op":"prefetch","seat":seat,"session":token});
            assert_eq!(call(&mut sessions, &mut hub, &grant, poll)["ok"], true);
            if seat == "live" {
                assert_eq!(
                    call(&mut sessions, &mut hub, &grant, ping(seat, token))["ok"],
                    true
                );
                assert_eq!(
                    call(&mut sessions, &mut hub, &grant, ping(seat, ""))["error"],
                    UNAVAILABLE
                );
            } else {
                let replacement = call(&mut sessions, &mut hub, &grant, ping(seat, ""));
                assert_eq!(replacement["agent"], agent);
                assert_ne!(replacement["session"], token);
                assert_eq!(
                    call(&mut sessions, &mut hub, &grant, ping(seat, token))["sessionInvalid"],
                    true
                );
            }
        }
    }

    #[test]
    fn initially_unnamed_slot_can_adopt_an_approved_recovery_only_once() {
        let mut hub = hub();
        let grant = machine(&mut hub.db, 0);
        let other = machine(&mut hub.db, 1);
        let mut sessions = Sessions::default();
        let opened = call(&mut sessions, &mut hub, &grant, ping("desk", ""));
        let token = opened["session"].as_str().unwrap();
        assert_eq!(opened["agent"], "");
        add_agent(&hub.db, "Alice");
        let alice = bindings::recover(
            &mut hub.db,
            NOW,
            &grant.peer,
            grant.generation,
            "desk",
            "Alice",
            "seat-Alice",
        )
        .unwrap();
        let named = call(&mut sessions, &mut hub, &grant, ping("desk", token));
        assert_eq!(named["agent"], "Alice");
        bindings::recover(
            &mut hub.db,
            NOW,
            &other.peer,
            other.generation,
            "new",
            "Alice",
            &alice.hub_seat,
        )
        .unwrap();
        add_agent(&hub.db, "Bob");
        bindings::recover(
            &mut hub.db,
            NOW,
            &grant.peer,
            grant.generation,
            "desk",
            "Bob",
            "seat-Bob",
        )
        .unwrap();
        for body in [
            json!({"op":"prefetch","seat":"desk","session":token}),
            json!({"op":"ack","seat":"desk","session":token,"position":"p","ids":[]}),
            json!({"op":"rooms_ack","seat":"desk","session":token,"position":"p"}),
            ping("desk", token),
            json!({"op":"close","seat":"desk","session":token}),
        ] {
            assert_eq!(
                call(&mut sessions, &mut hub, &grant, body)["sessionInvalid"],
                true
            );
        }
        let new = call(&mut sessions, &mut hub, &grant, ping("desk", ""));
        assert_eq!(new["agent"], "Bob");
        assert_ne!(new["session"], token);
    }

    #[test]
    fn naming_pins_the_binding_before_a_same_name_transfer_round_trip() {
        let mut hub = hub();
        let grant = machine(&mut hub.db, 0);
        let other = machine(&mut hub.db, 1);
        let mut sessions = Sessions::default();
        let named = call(
            &mut sessions,
            &mut hub,
            &grant,
            name("desk", "", json!({"name":"Alice"})),
        );
        let token = named["session"].as_str().unwrap();
        let first = bindings::require(&hub.db, &grant.peer, grant.generation, "desk").unwrap();
        let moved = bindings::recover(
            &mut hub.db,
            NOW,
            &other.peer,
            other.generation,
            "new",
            "Alice",
            &first.hub_seat,
        )
        .unwrap();
        let restored = bindings::recover(
            &mut hub.db,
            NOW,
            &grant.peer,
            grant.generation,
            "desk",
            "Alice",
            &moved.hub_seat,
        )
        .unwrap();
        assert_ne!(first.binding_id, restored.binding_id);
        assert_eq!(
            call(&mut sessions, &mut hub, &grant, ping("desk", token))["sessionInvalid"],
            true
        );
        let new = call(&mut sessions, &mut hub, &grant, ping("desk", ""));
        assert_eq!(new["agent"], "Alice");
        assert_ne!(new["session"], token);
    }

    #[test]
    fn live_slot_capacity_and_expiry_are_bounded() {
        let mut hub = hub();
        let grant = machine(&mut hub.db, 0);
        let mut sessions = Sessions::default();
        for index in 0..SESSION_LIMIT {
            let seat = format!("seat-{index}");
            let reply = call(&mut sessions, &mut hub, &grant, ping(&seat, ""));
            assert!(reply["session"].is_string());
        }
        assert_eq!(
            call(&mut sessions, &mut hub, &grant, ping("overflow", "")),
            json!({"error": UNAVAILABLE})
        );
        hub.now += IDLE_MS;
        sessions.prune(&hub).unwrap();
        assert!(sessions.slots.is_empty());
        assert!(call(&mut sessions, &mut hub, &grant, ping("overflow", ""))["session"].is_string());
    }
}
