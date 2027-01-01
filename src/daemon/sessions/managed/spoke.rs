//! Reuse the daemon's managed ownership table on the enrolled machine link.

use super::{Connection, Hub, Sessions};
use crate::{
    core::SendLimit,
    daemon::{Server, auth::Caller},
    federation::grants,
};
use serde_json::{Value, json};

const MAX_SESSIONS: usize = 64;
const PER_MACHINE: usize = 8;
const MAX_FRAME: usize = 16 * 1024;

impl Connection {
    /// Separate HTTP bearer refresh from Noise machine-grant refresh.
    pub(in crate::daemon) fn spoke_scope(&self, hub: &Hub) -> Option<bool> {
        let (peer, generation) = self.managed.as_ref()?.spoke.as_ref()?;
        Some(authorized(hub, peer, *generation))
    }
}

fn authorized(hub: &Hub, peer: &str, generation: i64) -> bool {
    hub.federation_enabled
        && !hub.legacy_restricted
        && hub.policy.is_none()
        && grants::authorize(&hub.db, peer, generation).unwrap_or(false)
}

impl Server {
    /// Handle only the managed machine operation on the private child IPC path.
    pub(crate) fn spoke_managed_event(&mut self, event: &Value) -> Option<Value> {
        if event["op"] != "machine" || event["body"]["op"] != "managed" {
            return None;
        }
        let stream = event["stream"].as_u64().filter(|n| *n != 0)?;
        let peer = event["peer"].as_str()?;
        let generation = event["generation"].as_i64()?;
        let response = if authorized(&self.hub, peer, generation) {
            let issuer = format!("mairc/spoke/v1/{peer}/{generation}");
            let caller = Caller {
                machine: format!("@mairc-spoke/{peer}"),
                issuer,
                limit: SendLimit::default(),
            };
            let prior = (
                std::mem::take(&mut self.hub.budget_exhausted),
                std::mem::take(&mut self.hub.budget_denied),
                std::mem::take(&mut self.hub.charged),
                std::mem::take(&mut self.hub.denied),
            );
            let result = self.spoke_managed(peer, generation, &caller, &event["body"]);
            (
                self.hub.budget_exhausted,
                self.hub.budget_denied,
                self.hub.charged,
                self.hub.denied,
            ) = prior;
            self.wake();
            match result {
                Ok(response)
                    if serde_json::to_vec(&response)
                        .is_ok_and(|bytes| bytes.len() <= MAX_FRAME) =>
                {
                    response
                }
                Ok(_) => json!({"ok":true,"status":413}),
                Err(404) => json!({"error":"hub unavailable","sessionInvalid":true}),
                Err(status) => json!({"ok":true,"status":status}),
            }
        } else {
            json!({"error":"revoked"})
        };
        Some(json!({"op":"machine_reply","stream":stream,"body":response}))
    }

    fn spoke_managed(
        &mut self,
        peer: &str,
        generation: i64,
        caller: &Caller,
        frame: &Value,
    ) -> Result<Value, u16> {
        let id = frame["session"].as_str().ok_or(400u16)?;
        let body = &frame["body"];
        if body["op"] == "initialize" {
            if !id.is_empty() || body["rpc"]["method"] != "initialize" {
                return Err(400);
            }
            let bytes = serde_json::to_vec(&body["rpc"]).map_err(|_| 400u16)?;
            let reply = self
                .protocol
                .handle(&mut self.hub, &mut Default::default(), &bytes);
            let data: Value = serde_json::from_slice(&reply.body).map_err(|_| 400u16)?;
            if data["result"].is_null() {
                return Ok(json!({"ok":true,"status":200,"body":data}));
            }
            let (sid, hub) =
                self.seats
                    .provisional_spoke(&mut self.hub, caller, peer, generation)?;
            return Ok(
                json!({"ok":true,"status":200,"session":sid,"conversation":hub,"body":data}),
            );
        }
        if !crate::keys::wire::canonical(id, 16) {
            return Err(400);
        }
        if body["op"] == "mcp" {
            let rpc = &body["rpc"];
            if !is_public(rpc) {
                return Err(403);
            }
            let conn = self
                .seats
                .connections
                .get_mut(id)
                .filter(|conn| conn.permitted(caller, self.hub.now))
                .ok_or(404u16)?;
            if conn.provisional() && rpc["method"] == "tools/call" {
                return Err(403);
            }
            let bytes = serde_json::to_vec(rpc).map_err(|_| 400u16)?;
            let reply = self
                .protocol
                .handle(&mut self.hub, &mut conn.session, &bytes);
            conn.touch(self.hub.now);
            let body = if reply.body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&reply.body).map_err(|_| 500u16)?
            };
            return Ok(json!({"ok":true,"status":200,"body":body}));
        }
        let bytes = serde_json::to_vec(body).map_err(|_| 400u16)?;
        let result = self.seats.conversation(&mut self.hub, caller, id, &bytes)?;
        Ok(json!({"ok":true,"status":200,"body":result}))
    }
}

impl Sessions {
    fn provisional_spoke(
        &mut self,
        hub: &mut Hub,
        caller: &Caller,
        peer: &str,
        generation: i64,
    ) -> Result<(String, String), u16> {
        self.connections.retain(|_, conn| {
            conn.spoke_scope(hub)
                .is_none_or(|ok| ok && conn.live(hub.now))
        });
        let count = |machine: Option<&str>| {
            self.connections
                .values()
                .filter(|conn| {
                    conn.managed
                        .as_ref()
                        .is_some_and(|managed| managed.spoke.is_some())
                        && machine.is_none_or(|machine| conn.machine == machine)
                })
                .count()
        };
        if count(None) >= MAX_SESSIONS || count(Some(&caller.machine)) >= PER_MACHINE {
            return Err(429);
        }
        let (sid, id) = self.provisional(hub, caller)?;
        self.connections
            .get_mut(&sid)
            .and_then(|conn| conn.managed.as_mut())
            .ok_or(500u16)?
            .spoke = Some((peer.to_owned(), generation));
        Ok((sid, id))
    }
}

fn is_public(rpc: &Value) -> bool {
    match rpc["method"].as_str() {
        Some(
            "notifications/initialized"
            | "notifications/cancelled"
            | "ping"
            | "tools/list"
            | "server/discover",
        ) => true,
        Some("tools/call") => match rpc["params"]["name"].as_str() {
            Some("irc_name" | "irc_who" | "irc_dm_status") => true,
            Some("irc_send") => {
                let params = &rpc["params"];
                let args = &params["arguments"];
                params["_meta"].get("mairc/message").is_none()
                    && args.as_object().is_some_and(|obj| {
                        obj.keys()
                            .all(|k| matches!(k.as_str(), "to" | "text" | "topic"))
                    })
                    && (args.get("to").is_none()
                        || args["to"]
                            .as_str()
                            .is_some_and(|s| s.is_empty() || crate::core::valid_room(s)))
            }
            _ => false,
        },
        _ => false,
    }
}
