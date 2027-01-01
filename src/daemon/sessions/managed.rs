//! The serialized daemon owner is the only writer of pending and live attachments.
use super::{Connection, Sessions};
use crate::{
    conversation::{self, Challenge},
    core::{Hub, Session},
    daemon::{auth::Caller, digest},
};
use serde::Deserialize;
use serde_json::{Value, json};

/// Unwatched clients must renew through activity within a minute.
pub(super) struct Managed {
    pub(super) scope: String,
    hub: String,
    pending: Option<(i64, Challenge)>,
    spoke: Option<(String, i64)>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Protected { request: crate::protected::Request },
    Attach { agent: String, public: String },
    Takeover { agent: String, public: String },
    Prove { signature: String },
    Hook { start: bool },
    Pending { protected: bool },
    Release { name: String },
    RoomAck { position: String },
    Detach,
}

impl Connection {
    /// An active RPC renews an unwatched lease.
    pub(in crate::daemon) fn touch(&mut self, now: i64) {
        self.touched = now;
        if self.managed.is_some() {
            self.grace = now + 60_000
        }
    }

    /// Check both the current bearer and the live lease on every managed request.
    pub(in crate::daemon) fn permitted(&self, c: &Caller, now: i64) -> bool {
        self.machine == c.machine
            && self.managed.as_ref().is_none_or(|m| {
                m.scope == digest(&c.issuer)
                    && (self.watchers > 0 || (0..60_000).contains(&(now - self.touched)))
            })
    }

    /// A provisional connection may negotiate MCP but cannot access agent state.
    pub(in crate::daemon) fn provisional(&self) -> bool {
        self.managed.is_some() && self.session.agent_id().is_none()
    }
}

impl Sessions {
    /// Allocate a provisional session without consulting the legacy seat or process tables.
    pub(in crate::daemon) fn provisional(
        &mut self,
        hub: &mut Hub,
        c: &Caller,
    ) -> Result<(String, String), u16> {
        let hub_id = conversation::hub_id(hub)?;
        let sid = hex::encode(rand::random::<[u8; 16]>());
        self.connections.insert(
            sid.clone(),
            Connection {
                session: Session::default(),
                machine: c.machine.clone(),
                hook: String::new(),
                pid: 0,
                touched: hub.now,
                grace: hub.now + 60_000,
                watchers: 0,
                managed: Some(Managed {
                    scope: digest(&c.issuer),
                    hub: hub_id.clone(),
                    pending: None,
                    spoke: None,
                }),
            },
        );
        Ok((sid, hub_id))
    }

    /// Handle one authenticated request. Each proof attempt consumes its offer, even on failure.
    pub(in crate::daemon) fn conversation(
        &mut self,
        hub: &mut Hub,
        c: &Caller,
        id: &str,
        body: &[u8],
    ) -> Result<Value, u16> {
        let request: Request = serde_json::from_slice(body).map_err(|_| 400u16)?;
        let conn = self
            .connections
            .get_mut(id)
            .filter(|x| x.permitted(c, hub.now))
            .ok_or(404u16)?;
        let managed = conn.managed.as_mut().ok_or(403u16)?;
        if let Request::Protected { request } = request {
            conn.session.issuer = c.issuer.clone();
            // A managed spoke hook may receive one protected PM. Leave room
            // snapshots to explicit reads that return their own room receipt.
            let request = match request {
                crate::protected::Request::Hook { .. } if managed.spoke.is_some() => {
                    crate::protected::Request::Offer
                }
                other => other,
            };
            let spoke_read = managed.spoke.is_some()
                && matches!(request, crate::protected::Request::Read { .. });
            let previous_room_only = hub.spoke_room_only;
            hub.spoke_room_only |= spoke_read;
            let mut result =
                crate::protected::dispatch(hub, &conn.session, &c.limit, &managed.hub, id, request);
            hub.spoke_room_only = previous_room_only;
            if spoke_read
                && let Ok(body) = &mut result
                && body["roomReceipt"] == true
            {
                body["roomReceipt"] = json!(hub.spoke_read_position(&conn.session.name));
            }
            conn.touch(hub.now);
            return result;
        }
        if let Request::RoomAck { position } = request {
            if managed.spoke.is_none()
                || conn.session.agent_id().is_none()
                || conn.session.name.is_empty()
                || !crate::keys::wire::canonical(&position, 16)
            {
                return Err(403);
            }
            hub.ack_spoke_rooms(&conn.session.name, &position)
                .map_err(|_| 500u16)?;
            return Ok(json!({"ok":true}));
        }
        if matches!(request, Request::Detach) {
            self.connections.remove(id);
            return Ok(json!({}));
        }
        if let Request::Release { name } = request {
            let agent = conn.session.agent_id().ok_or(403u16)?;
            if name.is_empty() || name != conn.session.name {
                return Err(409);
            }
            hub.park_conversation(agent, &conn.session.seat)
                .map_err(|_| 409u16)?;
            self.connections.remove(id);
            return Ok(json!({}));
        }
        if let Request::Pending { protected } = request {
            let agent = conn.session.agent_id().ok_or(403u16)?;
            let mail = protected
                && !conn.session.name.is_empty()
                && crate::protected::waiting(hub, agent)?;
            let (pending, start) = if managed.spoke.is_some() || mail {
                (mail, mail)
            } else {
                hub.hook_hint(&conn.session.name, !protected)
                    .map_err(|_| 500u16)?
            };
            conn.touch(hub.now);
            return Ok(json!({"pending":pending, "start":start}));
        }
        if let Request::Hook { start } = request {
            if managed.spoke.is_some() {
                return Err(403);
            }
            if conn.session.agent_id().is_none() || conn.session.name.is_empty() {
                return Err(409);
            }
            let lines = hub
                .hook_event(&conn.session.name, start)
                .map_err(|_| 500u16)?;
            return Ok(json!({"lines":lines.iter().map(|m|m.line()).collect::<Vec<_>>() }));
        }
        if conn.session.agent_id().is_some() {
            return Err(409);
        }
        let takeover = matches!(request, Request::Takeover { .. });
        let signature = match request {
            Request::Attach { agent, public } | Request::Takeover { agent, public } => {
                let offer = Challenge {
                    hub: managed.hub.clone(),
                    generation: conversation::generation(hub, &agent, &public, &c.machine)?,
                    agent,
                    public,
                    scope: managed.scope.clone(),
                    session: id.to_owned(),
                    nonce: hex::encode(rand::random::<[u8; 32]>()),
                    operation: if takeover { "takeover" } else { "attach" }.into(),
                };
                offer.bytes()?;
                let result = json!(offer);
                managed.pending = Some((hub.now, offer));
                return Ok(result);
            }
            Request::Prove { signature } => signature,
            _ => return Err(400),
        };
        let (created, offer) = managed.pending.take().ok_or(409u16)?;
        if !(0..30_000).contains(&(hub.now - created)) {
            return Err(409);
        }
        let same = |x: &Connection| x.session.agent_id() == Some(offer.agent.as_str());
        let occupied = self
            .connections
            .values()
            .any(|x| same(x) && x.live(hub.now));
        let (seat, name) = offer.register(hub, &c.machine, &signature, occupied)?;
        // No other daemon operation can observe the committed generation until stale
        // owners (including their stream and hook routes) have been removed.
        self.connections.retain(|_, x| !same(x));
        let conn = self.connections.get_mut(id).ok_or(500u16)?;
        conn.session = Session {
            seat,
            name,
            ..Default::default()
        };
        conn.touched = hub.now;
        conn.grace = hub.now + 60_000;
        Ok(json!({"generation":offer.generation}))
    }
}

mod spoke;
