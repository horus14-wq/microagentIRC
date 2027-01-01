//! Resolve callers by session, process ancestry and seat, in that order.
mod managed;
use super::{digest, header};
use crate::{
    core::{Hub, Session},
    identity::{host_of, legacy, shared_seat, valid_session},
    names,
};
use axum::http::HeaderMap;
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Hook {
    // The Go hook encodes an unavailable process chain as JSON null.
    #[serde(deserialize_with = "hook_pids")]
    pids: Vec<i64>,
    seat: String,
    name: String,
    event: String,
    session: String,
    claimed: String,
}

fn hook_pids<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Vec<i64>, D::Error> {
    Ok(Option::<Vec<i64>>::deserialize(de)?.unwrap_or_default())
}

#[derive(Default)]
pub(super) struct Sessions {
    pub connections: HashMap<String, Connection>,
    bindings: HashMap<String, Binding>,
    claims: HashMap<String, Claim>,
    depth: HashMap<String, usize>,
    hosts: HashMap<String, String>,
}

pub(super) struct Connection {
    managed: Option<managed::Managed>,
    pub session: Session,
    pub machine: String,
    pub hook: String,
    pid: i64,
    pub touched: i64,
    grace: i64,
    pub watchers: usize,
}
impl Connection {
    /// Revoked or rotated bearers cannot keep an owner alive through a stale watch.
    pub(super) fn valid_scope(&self, active: &std::collections::HashSet<String>) -> bool {
        self.managed
            .as_ref()
            .is_none_or(|managed| active.contains(&managed.scope))
    }

    pub fn live(&self, now: i64) -> bool {
        !self.session.acting && (self.watchers != 0 || self.grace > now)
    }
}

struct Binding {
    name: String,
    touched: i64,
    saved: i64,
}

struct Claim {
    at: i64,
    host: String,
    pid: i64,
    seat: String,
}

pub(super) fn pids(raw: &str) -> Vec<i64> {
    raw.split(',')
        .take(16)
        .map(|p| p.trim().parse::<i64>().ok().filter(|n| *n > 0))
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

fn reserved(seat: &str) -> bool {
    use crate::federation::bindings::is_scoped_seat;
    is_scoped_seat(seat) || is_scoped_seat(legacy(seat))
}

impl Sessions {
    pub fn load(hub: &mut Hub) -> Result<Self, String> {
        let mut seats = Self::default();
        for (id, name) in hub.hook_sessions()? {
            seats.bindings.insert(
                id,
                Binding {
                    name,
                    touched: hub.now,
                    saved: hub.now,
                },
            );
        }
        Ok(seats)
    }

    fn bind(&mut self, hub: &mut Hub, id: &str, name: &str) {
        if let Some(b) = self.bindings.get_mut(id)
            && b.name == name
            && hub.now - b.saved < 3_600_000
        {
            b.touched = hub.now;
            return;
        }
        self.bindings.insert(
            id.into(),
            Binding {
                name: name.into(),
                touched: hub.now,
                saved: hub.now,
            },
        );
        if hub.bind_hook_session(id, name).is_err() {
            eprintln!("error: bind hook session");
        }
    }

    pub fn on_machine(&mut self, hub: &mut Hub, name: &str, machine: &str) -> bool {
        if name.starts_with('!') {
            return false;
        }
        let key = name.to_ascii_lowercase();
        if let Some(host) = self.hosts.get(&key) {
            return machine.is_empty() || host == machine;
        }
        let Ok(seat) = hub.seat_of(name) else {
            return false;
        };
        // The stored binding survives a restart without federation flags.
        if reserved(&seat) {
            return false;
        }
        let host = host_of(&seat);
        self.hosts.insert(key, host.into());
        machine.is_empty() || host == machine
    }

    /// A unique unnamed parent stops the walk before a nested CLI can inherit another agent's mail.
    fn by_process(&self, host: &str, chain: &[i64]) -> Option<(String, usize)> {
        for (depth, &pid) in chain.iter().enumerate() {
            if pid <= 0 {
                continue;
            }
            let mut matches = self
                .connections
                .values()
                .filter(|c| c.pid == pid && host_of(&c.session.seat) == host);
            if let Some(c) = matches.next()
                && matches.all(|m| m.session.name == c.session.name)
            {
                return Some((c.session.name.clone(), depth));
            }
        }
        None
    }

    fn remember_depth(&mut self, host: &str, name: &str, chain: &[i64]) {
        if let Some(depth) = chain.iter().position(|&pid| {
            pid > 0
                && self.connections.values().any(|c| {
                    c.pid == pid && c.session.name == name && host_of(&c.session.seat) == host
                })
        }) {
            self.depth
                .entry(name.to_ascii_lowercase())
                .and_modify(|d| *d = (*d).min(depth))
                .or_insert(depth);
        }
    }

    pub fn remembered(hub: &mut Hub, seat: &str) -> Result<String, String> {
        if reserved(seat) {
            return Err("invalid seat".into());
        }
        let name = hub.name_for_seat(seat)?;
        let old = legacy(seat);
        if !name.is_empty() || old == seat {
            return Ok(name);
        }
        let name = hub.name_for_seat(old)?;
        if !name.is_empty() && hub.move_seat(&name, old, seat).is_err() {
            eprintln!("error: move seat");
        }
        Ok(name)
    }

    pub fn acting(&mut self, hub: &mut Hub, headers: &HeaderMap, machine: &str) -> Option<String> {
        let host = host_of(header(headers, "x-mairc-seat"));
        let (name, _) = self.by_process(host, &pids(header(headers, "x-mairc-pids")))?;
        (!name.is_empty() && self.on_machine(hub, &name, machine)).then_some(name)
    }

    pub fn attach(
        &mut self,
        hub: &mut Hub,
        headers: &HeaderMap,
        machine: &str,
        store: bool,
    ) -> Result<(String, Session), String> {
        let id = hex::encode(rand::random::<[u8; 16]>());
        let raw = header(headers, "x-mairc-seat");
        if reserved(raw) {
            return Err("invalid seat".into());
        }
        let old = header(headers, "mcp-session-id");
        if store
            && self
                .connections
                .get(old)
                .is_some_and(|c| c.session.seat == raw)
        {
            self.connections.remove(old);
        }
        let mut s = Session {
            seat: raw.into(),
            ..Default::default()
        };
        if let Some(name) = self.acting(hub, headers, machine) {
            s.acting = true;
            s.name = name;
        } else if !raw.is_empty() {
            let name = Self::remembered(hub, raw)?;
            if self.connections.values().any(|c| {
                c.live(hub.now)
                    && (c.session.seat == raw
                        || (!name.is_empty() && c.session.name.eq_ignore_ascii_case(&name)))
            }) {
                s.seat = crate::identity::own_seat(raw, &id);
            } else {
                s.name = name;
            }
        }
        if store {
            let mut c = Connection {
                session: s.clone(),
                machine: machine.into(),
                hook: String::new(),
                pid: 0,
                touched: hub.now,
                grace: 0,
                managed: None,
                watchers: 0,
            };
            if !s.acting {
                c.pid = header(headers, "x-mairc-pid")
                    .parse::<i64>()
                    .unwrap_or_default()
                    .max(0);
                if header(headers, "x-mairc-watch") == "1" {
                    c.grace = hub.now + 10_000;
                }
                let hook = header(headers, "x-mairc-session");
                if valid_session(hook) {
                    c.hook = hook.into();
                    if !s.name.is_empty() && !self.bindings.contains_key(hook) {
                        self.bind(hub, hook, &s.name);
                    }
                }
            }
            self.connections.insert(id.clone(), c);
        }
        Ok((id, s))
    }

    pub fn name_changed(&mut self, hub: &mut Hub, id: &str, name: &str) {
        let Some(c) = self.connections.get_mut(id) else {
            return;
        };
        let old = std::mem::replace(&mut c.session.name, name.to_owned());
        let hook = c.hook.clone();
        self.hosts.remove(&name.to_ascii_lowercase());
        self.hosts.remove(&old.to_ascii_lowercase());
        if name.is_empty() {
            return;
        }
        if c.managed.is_some() {
            return;
        }
        if !hook.is_empty() && !self.bindings.contains_key(&hook) {
            self.bind(hub, &hook, name);
        }
        if !old.is_empty() {
            if !self
                .connections
                .values()
                .any(|o| !o.session.acting && o.session.name.eq_ignore_ascii_case(&old))
            {
                self.connections
                    .retain(|_, c| !c.session.acting || !c.session.name.eq_ignore_ascii_case(&old));
                let moved: Vec<_> = self
                    .bindings
                    .iter()
                    .filter(|(_, b)| b.name.eq_ignore_ascii_case(&old))
                    .map(|(id, _)| id.clone())
                    .collect();
                for hook in moved {
                    self.bind(hub, &hook, name);
                }
            }
            if hub
                .apply_notice(&crate::coord::NoticeCommand {
                    action: "rename".into(),
                    origin: digest(&format!("notice:{id}")),
                    name: name.into(),
                    now: hub.now,
                    ..Default::default()
                })
                .is_err()
            {
                eprintln!("error: move private notices");
            }
        }
    }

    pub fn note_claim(&mut self, hub: &Hub, id: &str) {
        let Some(c) = self.connections.get(id) else {
            return;
        };
        if c.managed.is_some() || c.session.acting || c.session.name.is_empty() {
            return;
        }
        let key = c.session.name.to_ascii_lowercase();
        self.depth.remove(&key);
        self.claims.insert(
            key,
            Claim {
                at: hub.now,
                host: host_of(&c.session.seat).into(),
                pid: c.pid,
                seat: shared_seat(&c.session.seat).into(),
            },
        );
    }

    fn claim(&mut self, r: &Hook, now: i64) -> bool {
        if !names::valid(&r.claimed) {
            return false;
        }
        let Some(c) = self.claims.get(&r.claimed.to_ascii_lowercase()) else {
            return false;
        };
        if !(0..=60000).contains(&(now - c.at)) {
            return false;
        }
        if c.pid > 0 && !r.pids.is_empty() {
            if host_of(&r.seat) != c.host || !r.pids.contains(&c.pid) {
                return false;
            }
        } else if r.seat.is_empty() || r.seat != c.seat {
            return false;
        }
        self.bindings
            .retain(|_, b| !b.name.eq_ignore_ascii_case(&r.claimed));
        true
    }

    fn resolve(&mut self, hub: &mut Hub, r: &Hook) -> Result<String, String> {
        if !r.name.is_empty() {
            return Ok(r.name.clone());
        }
        let host = host_of(&r.seat);
        let has_id = valid_session(&r.session);
        let mut name = String::new();
        if has_id {
            if self.claim(r, hub.now) {
                name = r.claimed.clone()
            } else if let Some(b) = self.bindings.get(&r.session) {
                name = b.name.clone()
            }
        }
        if name.is_empty() {
            if let Some((matched, depth)) = self.by_process(host, &r.pids) {
                if !has_id
                    || self
                        .depth
                        .get(&matched.to_ascii_lowercase())
                        .is_none_or(|own| depth <= *own)
                {
                    name = matched;
                }
            } else if !r.seat.is_empty() {
                for c in self.connections.values().filter(|c| {
                    !c.session.acting
                        && !c.session.name.is_empty()
                        && shared_seat(&c.session.seat) == r.seat
                }) {
                    if !name.is_empty() && name != c.session.name {
                        return Ok(String::new());
                    }
                    name = c.session.name.clone();
                }
                if name.is_empty() {
                    name = Self::remembered(hub, &r.seat)?;
                }
            }
        }
        if !name.is_empty() && !self.on_machine(hub, &name, "") {
            return Ok(String::new());
        }
        if has_id && !name.is_empty() {
            self.bind(hub, &r.session, &name);
            self.remember_depth(host, &name, &r.pids);
        }
        Ok(name)
    }

    pub fn hook(&mut self, hub: &mut Hub, machine: &str, body: &[u8]) -> (u16, String) {
        let silent = || (204, String::new());
        let r = if body.is_empty() {
            Hook::default()
        } else {
            let Ok(req) = serde_json::from_slice::<Hook>(body) else {
                return silent();
            };
            req
        };
        if reserved(&r.seat) {
            return silent();
        }
        if !machine.is_empty() && (!r.name.is_empty() || host_of(&r.seat) != machine) {
            return (403, String::new());
        }
        let Ok(name) = self.resolve(hub, &r) else {
            return silent();
        };
        let start = r.event == "SessionStart";
        if name.is_empty() || !self.on_machine(hub, &name, machine) {
            if !start {
                return silent();
            }
            let mut out = String::new();
            if let Ok(mut topic) = hub.topic("", "")
                && !topic.text.is_empty()
            {
                let host = host_of(&r.seat);
                if host.is_empty() || topic.machine == host {
                    topic.machine.clear();
                }
                out = topic.message().line();
                out.push('\n');
            }
            out.push_str("irc: call irc_name to join");
            return (200, out);
        }
        match hub.hook_event(&name, start) {
            Ok(msgs) if !msgs.is_empty() => (
                200,
                msgs.iter().map(|m| m.line()).collect::<Vec<_>>().join("\n"),
            ),
            _ => silent(),
        }
    }

    /// Invalidate local connection, hook and host caches after an operator seat transfer.
    #[cfg(any(unix, windows))]
    pub(super) fn forget_recovered(&mut self, name: &str) {
        self.connections
            .retain(|_, c| !c.session.name.eq_ignore_ascii_case(name));
        self.bindings
            .retain(|_, b| !b.name.eq_ignore_ascii_case(name));
        self.hosts.remove(&name.to_ascii_lowercase());
        self.depth.remove(&name.to_ascii_lowercase());
        self.claims.remove(&name.to_ascii_lowercase());
    }

    /// Clear a released name without detaching unrelated clients.
    ///
    /// An acting session has no seat of its own. Drop its ID so the SDK
    /// resolves its parent again, including for an existing Events stream.
    pub(super) fn detach_holders(&mut self, name: &str) {
        self.connections.retain(|_, c| {
            if !c.session.name.eq_ignore_ascii_case(name) {
                return true;
            }
            if c.session.acting {
                return false;
            }
            c.session.name.clear();
            true
        });
        self.bindings
            .retain(|_, b| !b.name.eq_ignore_ascii_case(name));
        let key = name.to_ascii_lowercase();
        self.claims.remove(&key);
        self.hosts.remove(&key);
        self.depth.remove(&key);
    }

    pub fn release(&mut self, hub: &mut Hub, body: &[u8]) -> u16 {
        #[derive(Deserialize)]
        struct Release {
            name: String,
        }
        let Ok(req) = serde_json::from_slice::<Release>(body) else {
            return 400;
        };
        let name = req.name.trim();
        if hub.seat_of(name).is_ok_and(|seat| reserved(&seat)) {
            return 409;
        }
        if name.is_empty() {
            return 400;
        }
        if self
            .connections
            .values()
            .any(|c| c.live(hub.now) && c.session.name.eq_ignore_ascii_case(name))
        {
            return 409;
        }
        match hub.release_name(name) {
            Err(e) if e == "unknown" => return 404,
            Err(_) => return 500,
            _ => (),
        }
        self.detach_holders(name);
        204
    }

    pub fn prune(&mut self, hub: &mut Hub) -> Result<(), String> {
        let now = hub.now;
        const DAY: i64 = 86_400_000;
        self.connections.retain(|_, c| {
            if c.managed.is_some() {
                c.live(now)
            } else {
                now - c.touched <= DAY
            }
        });
        self.bindings.retain(|_, b| now - b.touched <= 7 * DAY);
        self.claims.retain(|_, c| now - c.at <= 60_000);
        let keep: Vec<_> = self
            .connections
            .values()
            .filter(|c| !c.session.name.is_empty())
            .map(|c| c.session.name.clone())
            .collect();
        hub.prune_hook_sessions(now - 7 * DAY)?;
        hub.prune_agents(now - 30 * DAY, &keep)?;
        self.hosts.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_restart_cannot_move_or_inherit_an_enrolled_seat() {
        let mut hub = Hub::open_memory(crate::core::Settings::default()).unwrap();
        let scoped = format!("@fedspoke-{}/{}", "a".repeat(32), "b".repeat(64));
        hub.db_upsert_agent("Alice", &scoped, 1).unwrap();
        hub.bind_hook_session("old", "Alice").unwrap();
        let mut sessions = Sessions::load(&mut hub).unwrap();
        assert!(!sessions.on_machine(&mut hub, "Alice", ""));
        assert_eq!(
            hub.db_upsert_agent("ALICE", "", 2).unwrap_err(),
            "name taken"
        );
        for raw in [scoped.clone(), format!("@legacy/{scoped}")] {
            assert!(Sessions::remembered(&mut hub, &raw).is_err());
            assert_eq!(hub.seat_of("Alice").unwrap(), scoped);
        }
    }

    #[test]
    fn go_hook_without_process_information_can_still_use_the_seat() {
        for body in [r#"{"pids":null}"#, r#"{}"#, r#"{"pids":[]}"#] {
            assert!(serde_json::from_str::<Hook>(body).unwrap().pids.is_empty());
        }
        assert!(serde_json::from_str::<Hook>(r#"{"pids":[4,"5"]}"#).is_err());
        assert_eq!(pids(" 12, 23,34 "), [12, 23, 34]);
        for bad in ["", "-1", "0", "1,,2", "1,2,0", "123,"] {
            assert!(pids(bad).is_empty(), "{bad}");
        }
        assert_eq!(pids(&("1,".repeat(16) + "invalid")).len(), 16);
    }

    #[test]
    fn claim_requires_the_same_machine_and_process_or_the_same_seat_within_one_minute() {
        let mut s = Sessions::default();
        let mut hub = Hub::new(
            rusqlite::Connection::open_in_memory().unwrap(),
            Default::default(),
        );
        hub.now = 1_800_000_000_000;
        add(&mut s, "client", "Alice", 22);
        s.note_claim(&hub, "client");
        let mut req = Hook {
            claimed: "alice".into(),
            session: "session-a".into(),
            seat: "@other/env:work".into(),
            pids: vec![23, 22],
            ..Default::default()
        };
        assert!(!s.claim(&req, hub.now));
        req.seat = "@host/env:other".into();
        assert!(s.claim(&req, hub.now));
        req.pids.clear();
        assert!(!s.claim(&req, hub.now));
        req.seat = "@host/env:work".into();
        assert!(!s.claim(&req, hub.now - 1));
        assert!(s.claim(&req, hub.now + 60_000));
        assert!(!s.claim(&req, hub.now + 60_001));
    }

    #[test]
    fn ambiguous_seats_and_unnamed_children_cannot_read_a_parents_mail() {
        // A hook checks the durable seat before using an in-memory match.
        let mut hub = Hub::open_memory(Default::default()).unwrap();
        hub.db_upsert_agent("Alice", "@host/env:work", 1).unwrap();
        let mut s = Sessions::default();
        add(&mut s, "parent", "Alice", 101);
        add(&mut s, "child", "", 102);
        let mut req = Hook {
            seat: "@host/env:work".into(),
            pids: vec![102, 101],
            ..Default::default()
        };
        assert_eq!(s.resolve(&mut hub, &req).unwrap(), "");
        req.pids.clear();
        assert_eq!(s.resolve(&mut hub, &req).unwrap(), "Alice");
        let neighbor = crate::identity::own_seat(&req.seat, "01234567");
        hub.db_upsert_agent("Bob", &neighbor, 2).unwrap();
        add(&mut s, "neighbor", "Bob", 103);
        s.connections.get_mut("neighbor").unwrap().session.seat = neighbor;
        assert_eq!(s.resolve(&mut hub, &req).unwrap(), "");
        req.pids = vec![103, 101];
        assert_eq!(s.resolve(&mut hub, &req).unwrap(), "Bob");
    }
    fn add(s: &mut Sessions, id: &str, name: &str, pid: i64) {
        s.connections.insert(
            id.into(),
            Connection {
                session: Session {
                    seat: "@host/env:work".into(),
                    name: name.into(),
                    ..Default::default()
                },
                pid,
                machine: String::new(),
                hook: String::new(),
                touched: 100,
                grace: 0,
                managed: None,
                watchers: 1,
            },
        );
    }

    #[test]
    fn ambiguous_pids_and_unclaimed_children() {
        let mut s = Sessions::default();
        add(&mut s, "a", "Alice", 11);
        add(&mut s, "b", "Bob", 11);
        add(&mut s, "c", "Other", 10);
        assert_eq!(s.by_process("host", &[11, 10]), Some(("Other".into(), 1)));
        assert_eq!(s.by_process("remote", &[11, 10]), None);
        add(&mut s, "child", "", 12);
        assert_eq!(s.by_process("host", &[12, 10]), Some(("".into(), 0)));
        assert!(pids("10,abc,2").is_empty());
    }

    #[test]
    fn a_nested_process_cannot_claim_the_outer_agents_binding() {
        let mut hub = Hub::new(
            rusqlite::Connection::open_in_memory().unwrap(),
            Default::default(),
        );
        let mut s = Sessions::default();
        add(&mut s, "a", "Alice", 11);
        s.note_claim(&hub, "a");
        let mut r = Hook {
            claimed: "Alice".into(),
            session: "child".into(),
            seat: "@host/env:work".into(),
            pids: vec![12],
            ..Default::default()
        };
        assert!(!s.claim(&r, hub.now));
        r.pids = vec![11];
        assert!(s.claim(&r, hub.now));
        s.remember_depth("host", "Alice", &r.pids);
        r.claimed.clear();
        r.pids = vec![12, 11];
        assert_eq!(s.resolve(&mut hub, &r).unwrap(), "");
    }
}
