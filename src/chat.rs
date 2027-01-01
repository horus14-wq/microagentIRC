//! Chat rules for naming, sending, reading, topics, rosters, hooks and event feeds.

use crate::core::{EventFilter, Hub, MachinePolicy, Message, Seen, SendReceipt, Settings, Topic};
use crate::{names, store};
use rand::Rng;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

const WHO_LIMIT: i64 = 50;
const HOOK_PM_LIMIT: i64 = 20;
const TOUCH_EVERY_MS: i64 = 60_000;
mod spoke;

const NAME_ATTEMPTS: usize = 64;
const URGENT_EVERY_MS: i64 = 10 * 60_000;
const MENTION_SCAN: i64 = 500;
const EVENT_WINDOW: i64 = 500;
const ALL_ROOM: &str = "all";
const MAX_TOPIC_LEN: i64 = 200;
const MAX_RECIPIENTS: i64 = 16;

/// Per-hook budget shared by attributed remote PMs and local sender notices.
pub(crate) struct HookBudget {
    limit: usize,
    lines: usize,
    bytes: usize,
}

impl HookBudget {
    /// Capture the current operator limit for this individual selection.
    pub(crate) fn new(settings: &Settings) -> Self {
        Self {
            lines: 0,
            bytes: 0,
            limit: settings.federation_hook_lines.clamp(1, 5) as usize,
        }
    }

    /// Charge the UTF-8 line including its hook prefix and final newline.
    pub(crate) fn accept(&mut self, message: &Message) -> bool {
        let bytes = message.line().len() + "irc: ".len() + 1;
        if self.lines >= self.limit || self.bytes + bytes > 8192 {
            return false;
        }
        self.lines += 1;
        self.bytes += bytes;
        true
    }
}

#[derive(Default)]
struct AgentState {
    spoke_offer: Option<spoke::Offer>,
    spoke_read: Option<spoke::Offer>,
    private_events: i64,
    room_events: i64,
    has_unread_pm: bool,
    cursors: HashMap<String, i64>,
    topic_at: HashMap<String, i64>,
    last_touch: i64,
}

#[derive(Default)]
struct RoomState {
    max_id: i64,
    urgent_id: i64,
    topic: Topic,
}

/// Hot-path chat state kept beside the SQLite connection in `Hub`.
///
/// The state is advisory delivery state only: cursors, counters and topics are
/// reloaded from SQLite when an agent or room is first used after a restart.
/// Urgent windows are intentionally memory-only, so a restart starts a fresh
/// ten-minute window as the Go implementation does.
pub(crate) struct ChatState {
    /// A previously unbound name acquired in this serialized request.
    /// The HTTP dispatcher invalidates old holders after the commit.
    pub(crate) rebound_name: Option<String>,
    agents: HashMap<String, AgentState>,
    rooms: HashMap<String, RoomState>,
    urgent_at: HashMap<String, i64>,
    rnd: Box<dyn FnMut(usize) -> usize + Send>,
}

impl Default for ChatState {
    fn default() -> Self {
        Self {
            rebound_name: None,
            agents: HashMap::new(),
            rooms: HashMap::new(),
            urgent_at: HashMap::new(),
            rnd: Box::new(|n| rand::thread_rng().gen_range(0..n)),
        }
    }
}

fn allows_room(policy: &Option<MachinePolicy>, room: &str) -> bool {
    policy.as_ref().is_none_or(|p| p.allows_room(room))
}

fn can_send_private(policy: &Option<MachinePolicy>) -> bool {
    policy.as_ref().is_none_or(|p| p.can_send_private())
}

fn can_send_rooms(policy: &Option<MachinePolicy>) -> bool {
    policy.as_ref().is_none_or(|p| p.can_send_rooms())
}

fn room_order(a: &str, b: &str) -> std::cmp::Ordering {
    if a == b {
        std::cmp::Ordering::Equal
    } else if a == ALL_ROOM {
        std::cmp::Ordering::Less
    } else if b == ALL_ROOM {
        std::cmp::Ordering::Greater
    } else {
        a.cmp(b)
    }
}

fn ordered_rooms(cursors: &HashMap<String, i64>, policy: &Option<MachinePolicy>) -> Vec<String> {
    let mut rooms = cursors
        .keys()
        .filter(|room| allows_room(policy, room))
        .cloned()
        .collect::<Vec<_>>();
    rooms.sort_by(|a, b| room_order(a, b));
    rooms
}

fn local(messages: &mut [Message], machine: &str) {
    for message in messages {
        if machine.is_empty() || message.machine == machine {
            message.machine.clear();
        }
    }
}

fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_run = false;
    for ch in text.chars() {
        if ch.is_control() {
            if !in_run {
                out.push(' ');
                in_run = true;
            }
        } else {
            in_run = false;
            out.push(ch);
        }
    }
    out.trim().to_string()
}

fn notice(kind: &str, body: String) -> Message {
    Message {
        kind: kind.into(),
        body,
        ..Default::default()
    }
}

fn count(n: i64, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

fn too_many_for_you(settings: &Settings) -> String {
    format!("too many rooms for you ({})", settings.max_rooms_per_agent)
}

fn too_long(n: usize, limit: i64) -> String {
    format!("too long {n}/{limit}")
}

fn target(to: &[String]) -> Result<(String, Vec<String>), String> {
    if to.is_empty() {
        return Ok((ALL_ROOM.into(), Vec::new()));
    }
    let has_room = to.iter().any(|r| r.trim().starts_with('#'));
    if !has_room {
        return Ok((String::new(), to.to_vec()));
    }
    if to.len() != 1 {
        return Err("bad recipients".into());
    }
    let room = to[0].trim();
    if !crate::core::valid_room(room) {
        return Err("bad room".into());
    }
    Ok((crate::core::room_key(room), Vec::new()))
}

fn topic_room_key(room: &str) -> Result<String, String> {
    let room = room.trim();
    if room.is_empty() {
        return Ok(ALL_ROOM.into());
    }
    if !crate::core::valid_room(room) {
        return Err("bad room".into());
    }
    Ok(crate::core::room_key(room))
}

fn unmark(body: &str) -> String {
    let mut out = body.trim().to_string();
    while out.starts_with('!') {
        out = out.trim_start_matches('!').trim().to_string();
    }
    out
}

fn name_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

fn mentions(body: &str, name: &str) -> bool {
    let body = names::key(body);
    let name = names::key(name);
    if name.is_empty() || body.len() < name.len() {
        return false;
    }
    let bytes = body.as_bytes();
    let needle = name.as_bytes();
    for start in 0..=bytes.len() - needle.len() {
        if &bytes[start..start + needle.len()] != needle {
            continue;
        }
        let end = start + needle.len();
        if (start == 0 || !name_byte(bytes[start - 1]))
            && (end == bytes.len() || !name_byte(bytes[end]))
        {
            return true;
        }
    }
    false
}

fn parse_cursor(cursor: &str, newest: i64) -> Result<i64, bool> {
    let Ok(id) = cursor.parse::<i64>() else {
        return Err(false);
    };
    if id < 0 || id > newest || id.to_string() != cursor {
        return Err(false);
    }
    Ok(id)
}

fn matches_event(filter: &EventFilter, name: &str, message: &Message) -> bool {
    if !filter.kind.is_empty() || !filter.correlation.is_empty() {
        let Some((envelope, _)) = crate::core::parse_envelope(&message.body) else {
            return false;
        };
        if (!filter.kind.is_empty() && envelope.kind != filter.kind)
            || (!filter.correlation.is_empty() && envelope.correlation != filter.correlation)
        {
            return false;
        }
    }
    (filter.sender.is_empty() || filter.sender == names::key(&message.sender))
        && (filter.room.is_empty() || filter.room == message.room)
        && filter
            .mention
            .is_none_or(|want| want == mentions(&message.body, name))
        && filter
            .urgent
            .is_none_or(|want| want == message.body.starts_with('!'))
}

struct SendAfterCharge<'a> {
    from: &'a str,
    room: bool,
    room_key: &'a str,
    recipients: &'a [String],
    body: &'a mut String,
    now: i64,
    joining: bool,
    receipt: Option<&'a mut SendReceipt>,
}

impl Hub {
    fn deny_room(&mut self) -> String {
        self.denied = true;
        "room not allowed".into()
    }

    fn machine_of(&self, name: &str) -> Result<String, String> {
        let (agent, _) = self.db_agent(name)?;
        Ok(agent.machine)
    }

    fn refresh_room(&mut self, room: &str) -> Result<(), String> {
        let max_id = self.db_max_room_id(room)?;
        let topic = self.db_topic(room)?;
        let state = self.chat.rooms.entry(room.into()).or_default();
        state.max_id = state.max_id.max(max_id);
        state.topic = topic;
        Ok(())
    }

    fn ensure_room(&mut self, room: &str) -> Result<(), String> {
        if !self.chat.rooms.contains_key(room) {
            self.refresh_room(room)?;
        }
        Ok(())
    }

    fn ensure_state(&mut self, name: &str) -> Result<(), String> {
        let key = names::key(name);
        if self.chat.agents.contains_key(&key) {
            return Ok(());
        }
        let unread = self.db_has_unread_pm(name)?;
        let rooms = self.db_rooms(name)?;
        for (room, _) in &rooms {
            self.ensure_room(room)?;
        }
        let mut state = AgentState {
            has_unread_pm: unread,
            ..Default::default()
        };
        for (room, cursor) in rooms {
            state.cursors.insert(room, cursor);
        }
        self.chat.agents.insert(key, state);
        Ok(())
    }

    fn state_mut(&mut self, name: &str) -> Result<&mut AgentState, String> {
        self.ensure_state(name)?;
        self.chat
            .agents
            .get_mut(&names::key(name))
            .ok_or_else(|| "chat state missing".to_string())
    }

    fn join_room(&mut self, name: &str, room: &str) -> Result<(), String> {
        self.refresh_room(room)?;
        let cursor = self
            .chat
            .rooms
            .get(room)
            .map(|state| state.max_id)
            .unwrap_or_default();
        self.db_join(name, room, cursor)?;
        let state = self.state_mut(name)?;
        state.cursors.insert(room.into(), cursor);
        state.spoke_offer = None;
        state.spoke_read = None;
        Ok(())
    }

    fn rooms_free(&self, rooms: &[String], settings: &Settings) -> Result<(), String> {
        let mut held = self.db_room_count()?;
        if held + rooms.len() as i64 <= settings.max_rooms {
            return Ok(());
        }
        for room in rooms {
            if room == ALL_ROOM {
                continue;
            }
            let members = self.db_agent_count(room, 0, "")?;
            let newest = self.db_max_room_id(room)?;
            if members == 0 && newest == 0 {
                held += 1;
                if held > settings.max_rooms {
                    return Err("too many rooms".into());
                }
            }
        }
        Ok(())
    }

    /// Release only the display name. Its private rows stay at an unaddressable
    /// key until the same authenticated conversation chooses its next name.
    pub(crate) fn park_conversation(&mut self, agent: &str, seat: &str) -> Result<(), String> {
        self.bind_managed(&format!("!{agent}"), seat)
    }

    // Managed names move the existing mailbox. A released legacy row can still
    // carry unread mail and therefore cannot be adopted through irc_name.
    fn bind_managed(&mut self, name: &str, seat: &str) -> Result<(), String> {
        let old = self.name_for_seat(seat)?;
        if self.db_agent(name)?.1 && !old.eq_ignore_ascii_case(name) {
            return Err("name taken".into());
        }
        if old.eq_ignore_ascii_case(name) {
            return self.db_upsert_agent(name, seat, self.now);
        }
        // A legacy remote outbox and its name grants require operator migration.
        if !old.is_empty() && self.legacy_restricted {
            return Err("name taken".into());
        }
        let tx = self.db.transaction().map_err(|e| e.to_string())?;
        if !old.is_empty() {
            crate::protected::workflow::retire_empty_review_binding(&tx, &old, seat)
                .map_err(|e| e.to_string())?;
        }
        // Name-keyed grants cannot follow a different owner or be inherited by
        // a new holder. Both names must be clear before either transition.
        for sql in [
            "SELECT EXISTS(SELECT 1 FROM notice_route WHERE name IN (?1,?2))",
            "SELECT EXISTS(SELECT 1 FROM review_binding WHERE name IN (?1,?2))",
        ] {
            if tx
                .query_row(sql, [old.as_str(), name], |r| r.get::<_, bool>(0))
                .map_err(|e| e.to_string())?
            {
                return Err("name taken".into());
            }
        }
        if tx
            .table_exists(None, "federation_owner")
            .map_err(|e| e.to_string())?
            && tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM federation_owner WHERE sender IN (?1,?2))",
                    [old.as_str(), name],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(|e| e.to_string())?
        {
            return Err("name taken".into());
        }
        if tx
            .table_exists(None, "federation_recipient")
            .map_err(|e| e.to_string())?
            && tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM federation_recipient WHERE recipient IN (?1,?2))",
                    [old.as_str(), name],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(|e| e.to_string())?
        {
            return Err("name taken".into());
        }
        if old.is_empty() {
            drop(tx);
            return self.db_upsert_agent(name, seat, self.now);
        }
        for sql in [
            "UPDATE delivery SET recipient=?1 WHERE recipient=?2",
            "UPDATE agent_room SET name=?1 WHERE name=?2",
        ] {
            tx.execute(sql, [name, &old]).map_err(|e| e.to_string())?;
        }
        let moved = tx
            .execute(
                "UPDATE agent SET name=?1,last_seen_ms=?2 WHERE seat=?3 AND name=?4",
                rusqlite::params![
                    name,
                    if name.starts_with('!') { 0 } else { self.now },
                    seat,
                    old
                ],
            )
            .map_err(|e| e.to_string())?;
        if moved != 1 {
            return Err("name taken".into());
        }
        tx.commit().map_err(|e| e.to_string())?;
        self.chat.agents.remove(&names::key(&old));
        self.chat.agents.remove(&names::key(name));
        if let Some(at) = self.chat.urgent_at.remove(&names::key(&old)) {
            self.chat.urgent_at.insert(names::key(name), at);
        }
        Ok(())
    }

    fn bind_name(&mut self, want: &str, seat: &str) -> Result<String, String> {
        let now = self.now;
        if want.is_empty() {
            let (agent, ok) = self.db_agent_by_seat(seat)?;
            if ok && !agent.name.starts_with('!') {
                return Ok(agent.name);
            }
            for _ in 0..NAME_ATTEMPTS {
                let generated = {
                    let db = &self.db;
                    let mut taken = |candidate: &str| {
                        store::agent_by_name_in(db, candidate).map(|(_, taken)| taken)
                    };
                    let rnd = &mut self.chat.rnd;
                    names::generate(rnd, &mut taken)?
                };
                let result = if crate::conversation::agent_id(seat).is_some() {
                    self.bind_managed(&generated, seat)
                } else {
                    self.db_upsert_agent(&generated, seat, now)
                };
                match result {
                    Ok(()) => return Ok(generated),
                    Err(error) if error == "name taken" => continue,
                    Err(error) => return Err(error),
                }
            }
            return Err("name taken".into());
        }
        let mut name = want.trim().to_string();
        names::check(&name)?;
        if name == names::key(&name) {
            let (agent, ok) = self.db_agent(&name)?;
            if ok {
                name = agent.name;
            }
        }
        if crate::conversation::agent_id(seat).is_some() {
            self.bind_managed(&name, seat)?;
        } else {
            self.db_upsert_agent(&name, seat, now)?;
        }
        Ok(name)
    }

    /// Returns the name remembered for a seat, or an empty string.
    pub(crate) fn name_for_seat(&self, seat: &str) -> Result<String, String> {
        let (agent, ok) = self.db_agent_by_seat(seat)?;
        Ok(if ok { agent.name } else { String::new() })
    }

    /// Validate memberships and capacity before either a local or machine-scoped name claim.
    pub(crate) fn validate_name_rooms(
        &mut self,
        rooms: Option<&[String]>,
    ) -> Result<Option<Vec<String>>, String> {
        let mut keys: Option<Vec<String>> = None;
        if let Some(list) = rooms {
            let settings = self.settings.clone();
            let mut seen = HashSet::new();
            let mut parsed = Vec::new();
            for raw in list {
                let room = raw.trim();
                if !crate::core::valid_room(room) {
                    return Err("bad room".into());
                }
                let key = crate::core::room_key(room);
                if seen.insert(key.clone()) {
                    parsed.push(key);
                }
            }
            if parsed.is_empty() {
                parsed.push(ALL_ROOM.into());
            }
            for room in &parsed {
                if !allows_room(&self.policy, room) {
                    return Err(self.deny_room());
                }
            }
            if parsed.len() as i64 > settings.max_rooms_per_agent {
                return Err(too_many_for_you(&settings));
            }
            self.rooms_free(&parsed, &settings)?;
            keys = Some(parsed);
        }
        Ok(keys)
    }

    /// Binds a name to a seat and optionally replaces its visible room memberships.
    ///
    /// An empty `want` reuses the seat's existing name or generates one. `rooms`
    /// of `None` leaves memberships alone; otherwise the deduplicated list
    /// replaces visible memberships, with an empty list meaning `#all`. Every
    /// validation and capacity check runs before the name is bound.
    pub(crate) fn set_name(
        &mut self,
        want: &str,
        seat: &str,
        rooms: Option<&[String]>,
    ) -> Result<(String, Vec<String>), String> {
        let keys = self.validate_name_rooms(rooms)?;

        let mut preserve_hidden = false;
        if self.policy.is_some() && keys.is_some() {
            let mut member = want.trim().to_string();
            if want.is_empty() {
                member = self.name_for_seat(seat)?;
            }
            if !member.is_empty() {
                let prior = self.db_rooms(&member)?;
                preserve_hidden = !prior.is_empty();
                let mut total = keys.as_ref().map_or(0, Vec::len) as i64;
                for (room, _) in prior {
                    if !allows_room(&self.policy, &room) {
                        total += 1;
                    }
                }
                if total > self.settings.max_rooms_per_agent {
                    return Err(too_many_for_you(&self.settings));
                }
            }
        }

        let name = self.bind_name(want, seat)?;
        self.ensure_state(&name)?;
        if let Some(keys) = keys {
            let existing = {
                let state = self.state_mut(&name)?;
                state.cursors.keys().cloned().collect::<Vec<_>>()
            };
            for room in existing {
                let hidden_kept = preserve_hidden && !allows_room(&self.policy, &room);
                if !hidden_kept && !keys.contains(&room) {
                    self.db_leave(&name, &room)?;
                    if let Some(state) = self.chat.agents.get_mut(&names::key(&name)) {
                        state.cursors.remove(&room);
                        state.topic_at.remove(&room);
                        state.spoke_offer = None;
                        state.spoke_read = None;
                    }
                }
            }
            for room in keys {
                let joined = {
                    let state = self.state_mut(&name)?;
                    state.cursors.contains_key(&room)
                };
                if !joined {
                    self.join_room(&name, &room)?;
                }
            }
        }
        let policy = self.policy.clone();
        let visible = {
            let state = self.state_mut(&name)?;
            ordered_rooms(&state.cursors, &policy)
        };
        Ok((
            name,
            visible.into_iter().map(|room| format!("#{room}")).collect(),
        ))
    }

    fn must_join(&mut self, from: &str, room: &str, settings: &Settings) -> Result<bool, String> {
        let (joined, hears) = {
            let state = self.state_mut(from)?;
            (state.cursors.contains_key(room), state.cursors.len() as i64)
        };
        if joined {
            return Ok(false);
        }
        if hears >= settings.max_rooms_per_agent {
            return Err(too_many_for_you(settings));
        }
        self.rooms_free(&[room.into()], settings)?;
        Ok(true)
    }

    fn take_urgent(&mut self, from: &str, now: i64) -> bool {
        let key = names::key(from);
        if self
            .chat
            .urgent_at
            .get(&key)
            .is_some_and(|at| now - at < URGENT_EVERY_MS)
        {
            return false;
        }
        self.chat
            .urgent_at
            .retain(|_, at| now - *at < URGENT_EVERY_MS);
        self.chat.urgent_at.insert(key, now);
        true
    }

    /// Resolve the last local PM per current recipient across both delivery modes.
    pub(crate) fn managed_private_since(
        &self,
        agent: &str,
        since: i64,
    ) -> Result<HashMap<String, i64>, String> {
        let mut query = self
            .db
            .prepare(
                "SELECT recipient,max(at_ms) FROM (
                SELECT d.recipient,m.at_ms FROM conversation_sender_v1 s
                JOIN message m ON m.id=s.message_id JOIN delivery d ON d.message_id=m.id
                WHERE s.agent=?1 AND m.at_ms>=?2 AND NOT EXISTS(
                    SELECT 1 FROM federation_message f WHERE f.message_id=m.id)
                UNION ALL
                SELECT a.name,c.accepted_ms FROM conversation_cooldown_v1 c
                JOIN conversation_v1 r ON r.agent=c.recipient
                JOIN agent a ON a.seat=r.seat
                WHERE c.sender=?1 AND c.accepted_ms>=?2
             ) GROUP BY recipient COLLATE NOCASE",
            )
            .map_err(|e| e.to_string())?;
        query
            .query_map(rusqlite::params![agent, since], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<HashMap<_, _>, _>>()
            .map_err(|e| e.to_string())
    }

    fn check_cooldown(
        &self,
        from: &str,
        room: bool,
        recipients: &[String],
        settings: &Settings,
        now: i64,
    ) -> Result<(), String> {
        let cooldown = if room {
            settings.public_cooldown_s * 1000
        } else {
            settings.private_cooldown_s * 1000
        };
        if cooldown <= 0 {
            return Ok(());
        }
        let mut left = 0;
        let mut blocker = String::new();
        if room {
            let (agent, ok) = self.db_agent(from)?;
            if ok && agent.last_public_at != 0 {
                left = cooldown - (now - agent.last_public_at);
            }
        } else {
            let since = now - cooldown - 1000;
            let seat = self.seat_of(from)?;
            let last = if let Some(agent) = crate::conversation::agent_id(&seat) {
                self.managed_private_since(agent, since)?
            } else {
                self.db_private_since(from, since)?
            };
            for recipient in recipients {
                let recipient_key = names::key(recipient);
                for (to, at) in &last {
                    if names::key(to) != recipient_key {
                        continue;
                    }
                    let wait = cooldown - (now - at);
                    let blocker_key = names::key(&blocker);
                    if wait > left || (wait == left && recipient_key < blocker_key) {
                        left = wait;
                        blocker = recipient.clone();
                    }
                }
            }
        }
        if left <= 0 {
            return Ok(());
        }
        let seconds = ((left + 999) / 1000).max(1);
        let mut text = format!("cooldown {seconds}s");
        if !blocker.is_empty() {
            text.push_str(": ");
            text.push_str(&blocker);
        }
        Err(text)
    }

    /// Sends an ordinary message to `#all`, one room, or private recipients.
    ///
    /// The return value is true when a leading urgent mark was demoted because
    /// the sender used an urgent line inside the previous ten minutes. Sending
    /// to a room joins it after validation and before insertion.
    pub(crate) fn send(&mut self, from: &str, to: &[String], text: &str) -> Result<bool, String> {
        self.send_internal(from, to, text, None)
    }

    /// Sends a structured message once, reconciling identical recent retries.
    ///
    /// `receipt` must have a scope and client key and `text` must carry a
    /// versioned envelope prefix. An identical in-window retry returns success
    /// with the original message id and acceptance time in `receipt`.
    pub(crate) fn send_once(
        &mut self,
        from: &str,
        to: &[String],
        text: &str,
        receipt: &mut SendReceipt,
    ) -> Result<(), String> {
        if receipt.scope.is_empty() || receipt.key.is_empty() || !text.starts_with("v=1 ") {
            return Err("bad message metadata".into());
        }
        self.send_internal(from, to, text, Some(receipt))?;
        Ok(())
    }

    fn send_internal(
        &mut self,
        from: &str,
        to: &[String],
        text: &str,
        mut receipt: Option<&mut SendReceipt>,
    ) -> Result<bool, String> {
        if from.is_empty() {
            return Err("no name: call irc_name".into());
        }
        let mut body = clean(text);
        if body.is_empty() {
            return Err("empty".into());
        }
        let (room_key, to) = target(to)?;
        let settings = self.settings.clone();
        let room = !room_key.is_empty();
        if room && (!can_send_rooms(&self.policy) || !allows_room(&self.policy, &room_key)) {
            return Err(self.deny_room());
        }
        if room && !settings.public_enabled {
            return Err("room off".into());
        }
        if !room && (!settings.private_enabled || !can_send_private(&self.policy)) {
            return Err("pm off".into());
        }
        let limit = if room {
            settings.max_public_len
        } else {
            settings.max_private_len
        };
        let length = body.chars().count();
        if length as i64 > limit {
            return Err(too_long(length, limit));
        }

        let mut recipients = Vec::new();
        if !room {
            let mut seen = HashSet::new();
            for raw in &to {
                let name = raw.trim().to_string();
                if seen.insert(names::key(&name)) {
                    recipients.push(name);
                }
            }
            if recipients.len() as i64 > MAX_RECIPIENTS {
                return Err("too many recipients (max 16)".into());
            }
            let mut unknown = Vec::new();
            for slot in recipients.iter_mut() {
                let name = slot.clone();
                if names::key(&name) == names::key(from) {
                    unknown.push(name);
                    continue;
                }
                let (agent, ok) = self.db_agent(&name)?;
                if ok {
                    *slot = agent.name;
                } else {
                    unknown.push(name);
                }
            }
            if !unknown.is_empty() {
                return Err(format!("unknown: {}", unknown.join(",")));
            }
        }

        let now = self.now;
        if let Some(receipt) = receipt.as_deref_mut() {
            let mut namespaces = recipients
                .iter()
                .map(|name| names::key(name))
                .collect::<Vec<_>>();
            namespaces.sort();
            receipt.destination = if room {
                format!("#{room_key}")
            } else {
                namespaces.join(",")
            };
            receipt.fingerprint = hex::encode(Sha256::digest(body.as_bytes()));
            if self.db_find_send(receipt, now)? {
                return Ok(false);
            }
        }

        let joining = if room {
            self.must_join(from, &room_key, &settings)?
        } else {
            false
        };
        self.check_cooldown(from, room, &recipients, &settings, now)?;
        self.charge()?;
        let result = self.send_after_charge(SendAfterCharge {
            from,
            room,
            room_key: &room_key,
            recipients: &recipients,
            body: &mut body,
            now,
            joining,
            receipt,
        });
        if result.is_err() {
            self.charged = false;
        }
        result
    }

    fn send_after_charge(&mut self, work: SendAfterCharge<'_>) -> Result<bool, String> {
        let SendAfterCharge {
            from,
            room,
            room_key,
            recipients,
            body,
            now,
            joining,
            receipt,
        } = work;
        let mut demoted = false;
        if room && body.starts_with('!') {
            demoted = !self.take_urgent(from, now);
            if demoted {
                *body = unmark(body);
                if body.is_empty() {
                    return Err("empty".into());
                }
            }
        }
        if joining {
            self.join_room(from, room_key)?;
        }
        let message = if let Some(receipt) = receipt {
            self.db_insert_once(
                Message {
                    at: now,
                    sender: from.into(),
                    kind: if room { "room".into() } else { "pm".into() },
                    room: if room { room_key.into() } else { String::new() },
                    body: body.clone(),
                    ..Default::default()
                },
                recipients,
                Some(receipt),
            )?
        } else if room {
            self.db_insert_room(room_key, from, body, now)?
        } else {
            self.db_insert_pm(from, recipients, body, now)?
        };
        let _ = self.prune_at(now, self.settings.keep_hours, self.settings.keep_messages);
        if room {
            let state = self.chat.rooms.entry(room_key.into()).or_default();
            state.max_id = state.max_id.max(message.id);
            if body.starts_with('!') {
                state.urgent_id = state.urgent_id.max(message.id);
            }
        } else {
            for recipient in recipients {
                self.mark_inbox_pending(recipient);
            }
        }
        Ok(demoted)
    }

    /// Invalidate cached inbox emptiness only after a delivery has committed.
    /// Uncached agents load their unread state from SQLite on first use.
    pub(crate) fn mark_inbox_pending(&mut self, recipient: &str) {
        if let Some(state) = self.chat.agents.get_mut(&names::key(recipient)) {
            state.has_unread_pm = true;
        }
    }

    fn unread_pms(
        &mut self,
        name: &str,
        now: i64,
        limit: i64,
    ) -> Result<(Vec<Message>, bool), String> {
        let (mut messages, more, dropped) = self.db_unread_pms(name, now, limit)?;
        if dropped > 0 {
            messages.insert(
                0,
                notice(
                    "pm",
                    format!(
                        "{} dropped",
                        count(dropped, "older message", "older messages")
                    ),
                ),
            );
        }
        if more > 0 {
            messages.push(notice("pm", format!("{more} more, irc_read")));
        }
        Ok((messages, more > 0))
    }

    /// Reads topics, unread private mail and room history for an agent.
    ///
    /// Private messages are consumed. A non-positive `n` uses the configured
    /// room-line limit. Positive `skip` pages backward without moving cursors;
    /// otherwise every visible room cursor advances to its newest stored line.
    pub(crate) fn read(&mut self, name: &str, n: i64, skip: i64) -> Result<Vec<Message>, String> {
        if name.is_empty() {
            return Err("no name: call irc_name".into());
        }
        let settings = self.settings.clone();
        let n = if n <= 0 || n > settings.max_room_lines {
            settings.max_room_lines
        } else {
            n
        };
        let skip = skip.clamp(0, i64::MAX - n);
        let now = self.now;
        let machine = self.machine_of(name)?;
        let policy = self.policy.clone();
        let rooms = {
            let room_only = self.spoke_room_only || self.protected_room_only;
            let state = self.state_mut(name)?;
            if !room_only {
                state.has_unread_pm = false;
            }
            ordered_rooms(&state.cursors, &policy)
        };
        let mut out = Vec::new();
        for room in &rooms {
            self.ensure_room(room)?;
            let topic = &self.chat.rooms[room].topic;
            if !topic.text.is_empty() {
                let mut message = topic.message();
                message.room = room.clone();
                out.push(message);
            }
        }
        if !self.spoke_room_only && !self.protected_room_only {
            let (pms, _) = self.unread_pms(name, now, 0)?;
            out.extend(pms);
        }

        let mut tail = Vec::new();
        if rooms.len() == 1 {
            tail = self.db_room_tail(&rooms[0], n, skip)?;
        } else {
            for room in &rooms {
                tail.extend(self.db_room_tail(room, n + skip, 0)?);
            }
            tail.sort_by_key(|message| message.id);
            let skip_count = usize::try_from(skip).unwrap_or(usize::MAX);
            let n_count = usize::try_from(n).unwrap_or(usize::MAX);
            let end = tail.len().saturating_sub(skip_count);
            let start = end.saturating_sub(n_count);
            tail = tail[start..end].to_vec();
        }
        out.extend(tail.clone());
        local(&mut out, &machine);
        if skip > 0 {
            return Ok(out);
        }

        for message in &tail {
            let state = self.chat.rooms.entry(message.room.clone()).or_default();
            state.max_id = state.max_id.max(message.id);
        }
        let newest_by_room = rooms
            .iter()
            .map(|room| {
                (
                    room.clone(),
                    self.chat
                        .rooms
                        .get(room)
                        .map(|room_state| room_state.max_id)
                        .unwrap_or_default(),
                )
            })
            .collect::<HashMap<_, _>>();
        if self.spoke_room_only {
            self.offer_spoke_read(name, newest_by_room)?;
            return Ok(out);
        }
        let mut moved = Vec::new();
        {
            let state = self.state_mut(name)?;
            for room in &rooms {
                let Some(cursor) = state.cursors.get(room).copied() else {
                    continue;
                };
                let newest = newest_by_room.get(room).copied().unwrap_or_default();
                if newest > cursor {
                    state.cursors.insert(room.clone(), newest);
                    moved.push((room.clone(), newest));
                }
            }
        }
        for (room, id) in moved {
            self.db_set_room_cursor(name, &room, id)?;
        }
        Ok(out)
    }

    fn room_since(
        &mut self,
        name: &str,
        due: &[String],
        cursors: &HashMap<String, i64>,
    ) -> Result<Vec<Message>, String> {
        let limit = self.settings.max_room_lines;
        let mut lines = Vec::new();
        let mut read = HashMap::new();
        for room in due {
            let cursor = cursors.get(room).copied().unwrap_or_default();
            let got = self.db_room_since(room, cursor, name, limit + 1)?;
            read.insert(room.clone(), got.len() as i64);
            lines.extend(got);
        }
        if due.len() > 1 {
            lines.sort_by_key(|message| message.id);
        }
        if lines.len() as i64 <= limit {
            return Ok(lines);
        }
        let limit_count = usize::try_from(limit.max(0)).unwrap_or(0);
        lines = lines[lines.len() - limit_count..].to_vec();
        let mut kept = HashMap::new();
        let mut oldest = HashMap::new();
        for message in &lines {
            if kept.get(&message.room).copied().unwrap_or_default() == 0 {
                oldest.insert(message.room.clone(), message.id);
            }
            *kept.entry(message.room.clone()).or_insert(0i64) += 1;
        }
        let mut skipped = HashMap::new();
        let mut named = Vec::new();
        for room in due {
            let read_count = read.get(room).copied().unwrap_or_default();
            let kept_count = kept.get(room).copied().unwrap_or_default();
            if read_count == kept_count {
                continue;
            }
            let cursor = cursors.get(room).copied().unwrap_or_default();
            let mut total = read_count;
            if total > limit {
                total = self.db_room_count_since(room, cursor, name)?;
            }
            let missing = total - kept_count;
            skipped.insert(room.clone(), missing);
            if missing <= 0 {
                continue;
            }
            let before = oldest.get(room).copied().unwrap_or(i64::MAX);
            let older = self.db_room_between(room, cursor, before, name, MENTION_SCAN)?;
            for message in older {
                if mentions(&message.body, name) || message.body.starts_with('!') {
                    named.push(message);
                }
            }
        }
        named.sort_by_key(|message| message.id);
        if named.len() as i64 > limit {
            named = named[named.len() - limit_count..].to_vec();
        }
        for message in &named {
            if let Some(count) = skipped.get_mut(&message.room) {
                *count -= 1;
            }
        }
        let mut out = Vec::new();
        for room in due {
            let count = skipped.get(room).copied().unwrap_or_default();
            if count > 0 {
                let mut notice = notice(
                    "room",
                    format!(
                        "{} skipped",
                        self::count(count, "earlier line", "earlier lines")
                    ),
                );
                notice.room = room.clone();
                out.push(notice);
            }
        }
        out.extend(named);
        out.extend(lines);
        Ok(out)
    }

    /// Report possible work for the next remote hook without advancing any
    /// counter, cursor, lease or acknowledgment. A start hook can repeat topics.
    pub(crate) fn hook_hint(
        &mut self,
        name: &str,
        ordinary_mail: bool,
    ) -> Result<(bool, bool), String> {
        if name.is_empty() {
            return Ok((false, false));
        }
        self.ensure_state(name)?;
        let key = names::key(name);
        let rooms = ordered_rooms(&self.chat.agents[&key].cursors, &self.policy);
        let mut pending = ordinary_mail && self.chat.agents[&key].has_unread_pm;
        let mut start = false;
        for room in rooms {
            self.ensure_room(&room)?;
            let state = &self.chat.agents[&key];
            let current = &self.chat.rooms[&room];
            pending |= current.max_id > state.cursors.get(&room).copied().unwrap_or_default();
            if !current.topic.text.is_empty() {
                start = true;
                pending |=
                    current.topic.at != state.topic_at.get(&room).copied().unwrap_or_default();
            }
        }
        if !pending && self.federation_enabled {
            pending = !crate::federation::status::pending_notices(&self.db, self.now, name, 1)?
                .is_empty();
        }
        Ok((pending, pending || start))
    }

    /// Counts one hook event and returns everything due for delivery now.
    ///
    /// Returned private messages and room lines are already consumed. Topic
    /// lines precede private and room lines. When nothing is due the result is
    /// empty; hook polling does not mutate delivery cursors unnecessarily.
    pub(crate) fn hook_event(&mut self, name: &str, start: bool) -> Result<Vec<Message>, String> {
        if name.is_empty() {
            return Ok(Vec::new());
        }
        let now = self.now;
        let policy = self.policy.clone();
        let check_private_every = self.settings.check_private_every;
        let check_room_every = self.settings.check_room_every;
        self.ensure_state(name)?;
        let rooms = {
            let state = self.state_mut(name)?;
            state.private_events += 1;
            state.room_events += 1;
            ordered_rooms(&state.cursors, &policy)
        };
        let mut out = Vec::new();
        for room in &rooms {
            self.ensure_room(room)?;
            let topic = self.chat.rooms[room].topic.clone();
            let shown = self
                .chat
                .agents
                .get(&names::key(name))
                .and_then(|state| state.topic_at.get(room).copied())
                .unwrap_or_default();
            if !topic.text.is_empty() && (start || shown != topic.at) {
                if let Some(state) = self.chat.agents.get_mut(&names::key(name)) {
                    state.topic_at.insert(room.clone(), topic.at);
                }
                let mut message = topic.message();
                message.room = room.clone();
                out.push(message);
            }
        }

        let (private_due, unread) = {
            let state = self.state_mut(name)?;
            if state.private_events >= check_private_every {
                state.private_events = 0;
                (true, state.has_unread_pm)
            } else {
                (false, false)
            }
        };
        if private_due && unread && !self.protected_room_only {
            let (pms, more) = self.unread_pms(name, now, HOOK_PM_LIMIT)?;
            if let Some(state) = self.chat.agents.get_mut(&names::key(name)) {
                state.has_unread_pm = more;
            }
            out.extend(pms);
        }
        if private_due && self.federation_enabled {
            let mut budget = HookBudget::new(&self.settings);
            for message in out.iter().filter(|m| m.origin.is_some()) {
                budget.accept(message);
            }
            let mut ids = Vec::new();
            for item in crate::federation::status::pending_notices(
                &self.db,
                now,
                name,
                budget.limit - budget.lines,
            )? {
                let line = notice(&format!("dm {}", item.id), item.state.as_str().into());
                if !budget.accept(&line) {
                    break;
                }
                ids.push(item.id);
                out.push(line);
            }
            if !ids.is_empty() {
                crate::federation::status::consume_notices(&mut self.db, name, &ids)?;
            }
        }

        for room in &rooms {
            self.ensure_room(room)?;
        }
        let cursors_now = {
            let state = self.state_mut(name)?;
            state.cursors.clone()
        };
        let mut urgent = false;
        let mut due = Vec::new();
        for room in &rooms {
            let room_state = &self.chat.rooms[room];
            let cursor = cursors_now.get(room).copied().unwrap_or_default();
            urgent = urgent || room_state.urgent_id > cursor;
            if room_state.max_id > cursor {
                due.push(room.clone());
            }
        }
        let room_due = {
            let state = self.state_mut(name)?;
            if state.room_events >= check_room_every || urgent {
                state.room_events = 0;
                true
            } else {
                false
            }
        };
        if room_due && !due.is_empty() {
            let lines = self.room_since(name, &due, &cursors_now)?;
            // An error in one room must leave every later room pending.
            for room in due {
                let newest = self.chat.rooms[&room].max_id;
                self.state_mut(name)?.cursors.insert(room.clone(), newest);
                self.db_set_room_cursor(name, &room, newest)?;
            }
            out.extend(lines);
        }

        let touch = {
            let state = self.state_mut(name)?;
            if now - state.last_touch >= TOUCH_EVERY_MS {
                state.last_touch = now;
                true
            } else {
                false
            }
        };
        if touch {
            self.db_touch(name, now)?;
        }
        if out.is_empty() {
            return Ok(out);
        }
        if let Ok(machine) = self.machine_of(name) {
            local(&mut out, &machine);
        }
        Ok(out)
    }

    /// Replaces the settings in force without resetting hook counters.
    pub(crate) fn reload(&mut self, settings: Settings) {
        self.settings = settings;
    }

    /// Stores an agent's one-line status after exact validation.
    pub(crate) fn set_doing(&mut self, name: &str, doing: &str) -> Result<String, String> {
        if name.is_empty() {
            return Err("no name: call irc_name".into());
        }
        let doing = crate::core::check_doing(doing)?;
        let now = self.now;
        self.db_set_doing(name, &doing, now)?;
        Ok(doing)
    }

    /// Sets or clears a room topic, using room-send permission and cooldown rules.
    ///
    /// A non-empty topic is also posted as a room line. An empty topic is
    /// cleared without posting, but still checks the room switch, cooldown and
    /// send budget. The returned string is the cleaned topic in force.
    pub(crate) fn set_topic(
        &mut self,
        from: &str,
        room: &str,
        text: &str,
    ) -> Result<String, String> {
        if from.is_empty() {
            return Err("no name: call irc_name".into());
        }
        let key = topic_room_key(room)?;
        if !can_send_rooms(&self.policy) || !allows_room(&self.policy, &key) {
            return Err(self.deny_room());
        }
        let mut body = clean(text);
        let length = body.chars().count();
        if length as i64 > MAX_TOPIC_LEN {
            return Err(too_long(length, MAX_TOPIC_LEN));
        }
        let now = self.now;
        let mut clear_charged = false;
        if !body.is_empty() {
            let to = if key == ALL_ROOM {
                Vec::new()
            } else {
                vec![format!("#{key}")]
            };
            let demoted = self.send(from, &to, &body)?;
            if demoted {
                body = unmark(&body);
            }
        } else {
            let settings = self.settings.clone();
            if !settings.public_enabled {
                return Err("room off".into());
            }
            self.check_cooldown(from, true, &[], &settings, now)?;
            self.charge()?;
            clear_charged = true;
        }
        let result = self.finish_set_topic(from, &key, &body, now);
        if result.is_err() && clear_charged {
            self.charged = false;
        }
        result
    }

    fn finish_set_topic(
        &mut self,
        from: &str,
        key: &str,
        body: &str,
        now: i64,
    ) -> Result<String, String> {
        let topic = if body.is_empty() {
            Topic::default()
        } else {
            Topic {
                text: body.into(),
                setter: from.into(),
                machine: self.machine_of(from)?,
                at: now,
            }
        };
        self.db_set_topic(key, &topic)?;
        self.ensure_room(key)?;
        if let Some(room) = self.chat.rooms.get_mut(key) {
            room.topic = topic.clone();
        }
        self.ensure_state(from)?;
        if let Some(state) = self.chat.agents.get_mut(&names::key(from)) {
            state.topic_at.insert(key.into(), topic.at);
        }
        Ok(body.into())
    }

    /// Returns a room topic as one reader sees it.
    ///
    /// The setter machine is hidden when setter and reader are on the same
    /// machine. Bad or denied room names yield the zero topic rather than an
    /// error, matching the read-side Go contract.
    pub(crate) fn topic(&self, name: &str, room: &str) -> Result<Topic, String> {
        let trimmed = room.trim();
        if !trimmed.is_empty() && !crate::core::valid_room(trimmed) {
            return Ok(Topic::default());
        }
        let key = topic_room_key(trimmed).unwrap_or_else(|_| ALL_ROOM.into());
        if !allows_room(&self.policy, &key) {
            return Ok(Topic::default());
        }
        let mut topic = if let Some(state) = self.chat.rooms.get(&key) {
            state.topic.clone()
        } else {
            self.db_topic(&key)?
        };
        if topic.machine.is_empty() || name.is_empty() {
            return Ok(topic);
        }
        let machine = self.machine_of(name)?;
        let mut line = vec![topic.message()];
        local(&mut line, &machine);
        topic.machine = line[0].machine.clone();
        Ok(topic)
    }

    /// Lists recently seen agents, room members, or rooms for `irc_who`.
    ///
    /// At most fifty entries are returned; `more` counts matching entries left
    /// outside that page. `#` alone lists rooms as `#room members` entries.
    pub(crate) fn who(&self, prefix: &str) -> Result<(Vec<Seen>, i64), String> {
        let now = self.now;
        let since = now - self.settings.keep_hours * 3_600_000;
        let mut prefix = prefix.trim().to_string();
        let mut room = String::new();
        if prefix == "#" {
            return self.rooms_seen(since);
        }
        if prefix.starts_with('#') {
            if !crate::core::valid_room(&prefix) {
                return Ok((Vec::new(), 0));
            }
            room = crate::core::room_key(&prefix);
            if !allows_room(&self.policy, &room) {
                return Ok((Vec::new(), 0));
            }
            prefix.clear();
        }
        let mut agents = self.db_agents(&room, since, &prefix, WHO_LIMIT + 1)?;
        let mut more = 0;
        if agents.len() as i64 > WHO_LIMIT {
            agents.truncate(WHO_LIMIT as usize);
            let total = self.db_agent_count(&room, since, &prefix)?;
            more = (total - WHO_LIMIT).max(0);
        }
        let mut seen = Vec::new();
        for agent in agents {
            let mut entry = Seen {
                name: agent.name,
                ..Default::default()
            };
            if !agent.doing.is_empty() {
                entry.doing = agent.doing;
                entry.age = (now - agent.doing_at).max(0);
            }
            seen.push(entry);
        }
        Ok((seen, more))
    }

    fn rooms_seen(&self, since: i64) -> Result<(Vec<Seen>, i64), String> {
        let mut list = self.db_room_list(since)?;
        list.retain(|(room, _)| allows_room(&self.policy, room));
        let more = (list.len() as i64 - WHO_LIMIT).max(0);
        list.truncate(list.len() - more as usize);
        Ok((
            list.into_iter()
                .map(|(room, members)| Seen {
                    name: format!("#{room} {members}"),
                    ..Default::default()
                })
                .collect(),
            more,
        ))
    }

    /// Returns one bounded page of a room roster and the count after the page.
    pub(crate) fn roster_page(
        &mut self,
        room: &str,
        offset: i64,
    ) -> Result<(Vec<Seen>, i64), String> {
        if !crate::core::valid_room(room) || offset < 0 {
            return Err("bad room".into());
        }
        let key = crate::core::room_key(room);
        if !allows_room(&self.policy, &key) {
            return Ok((Vec::new(), 0));
        }
        let now = self.now;
        let since = now - self.settings.keep_hours * 3_600_000;
        let mut agents = self.db_agents_page(&key, since, offset, WHO_LIMIT + 1)?;
        let mut more = 0;
        if agents.len() as i64 > WHO_LIMIT {
            agents.truncate(WHO_LIMIT as usize);
            let total = self.db_agent_count(&key, since, "")?;
            more = (total - offset - agents.len() as i64).max(0);
        }
        let mut seen = Vec::new();
        for agent in agents {
            let mut entry = Seen {
                name: agent.name,
                doing: agent.doing,
                ..Default::default()
            };
            if !entry.doing.is_empty() {
                entry.age = (now - agent.doing_at).max(0);
            }
            seen.push(entry);
        }
        Ok((seen, more))
    }

    /// Reads an unfiltered event feed after a cursor without consuming delivery.
    ///
    /// An empty cursor means now. An unknown cursor is truncated and restarts
    /// from now. The returned cursor is the newest considered message id in
    /// decimal form.
    pub(crate) fn after(
        &mut self,
        name: &str,
        kind: &str,
        after: &str,
        max_age: i64,
        limit: i64,
    ) -> Result<(Vec<Message>, bool, String), String> {
        let (oldest, newest) = self.db_message_ids()?;
        let now_cursor = newest.to_string();
        if after.is_empty() {
            return Ok((Vec::new(), false, now_cursor));
        }
        let Ok(from) = parse_cursor(after, newest) else {
            return Ok((Vec::new(), true, now_cursor));
        };
        let truncated = from < newest && (oldest == 0 || from + 1 < oldest);
        let cutoff = if max_age > 0 { self.now - max_age } else { 0 };
        let mut cursor = from;
        let mut out = Vec::new();
        let mut exhausted = false;
        while (out.len() as i64) < limit {
            let mut n = limit - out.len() as i64;
            if kind == "room" && self.policy.is_some() {
                n = n.max(100);
            }
            let page = self.db_messages_after(kind, name, cursor, n)?;
            let page_len = page.len() as i64;
            for message in page {
                cursor = message.id;
                let visible = kind != "room" || allows_room(&self.policy, &message.room);
                let fresh = max_age <= 0 || message.at >= cutoff;
                if visible && fresh {
                    out.push(message);
                    if out.len() as i64 == limit {
                        break;
                    }
                }
            }
            if out.len() as i64 == limit || cursor >= newest {
                break;
            }
            if page_len < n {
                exhausted = true;
                break;
            }
        }
        if exhausted && newest > cursor {
            cursor = newest;
        }
        if !name.is_empty() {
            let machine = self.machine_of(name)?;
            local(&mut out, &machine);
        }
        Ok((out, truncated, cursor.to_string()))
    }

    /// Reads one bounded filtered event window without consuming delivery.
    ///
    /// `more` means unconsidered ids remain after the returned cursor, so an
    /// empty page can still be progress. Gaps anywhere in the scanned id window
    /// set `truncated`.
    pub(crate) fn filtered_after(
        &mut self,
        name: &str,
        kind: &str,
        after: &str,
        max_age: i64,
        limit: i64,
        filter: &EventFilter,
    ) -> Result<(Vec<Message>, bool, String, bool), String> {
        if name.is_empty() {
            return Err("no name: call irc_name".into());
        }
        let (oldest, newest) = self.db_message_ids()?;
        let parsed = parse_cursor(after, newest);
        let valid = parsed.is_ok();
        let from = parsed.unwrap_or(0);
        if !valid || from == newest || oldest == 0 {
            let truncated = !after.is_empty() && (!valid || from < newest);
            return Ok((Vec::new(), truncated, newest.to_string(), false));
        }
        let start = from.max(oldest - 1);
        let mut end = start + (newest - start).min(EVENT_WINDOW);
        let page = self.db_event_window(kind, name, start, end)?;
        let cutoff = self.now - max_age;
        let mut out = Vec::new();
        let mut previous = start;
        let mut truncated = start != from;
        for message in page {
            let visible = message.kind == kind
                && (kind != "room" || allows_room(&self.policy, &message.room))
                && (max_age == 0 || message.at >= cutoff)
                && matches_event(filter, name, &message);
            let id = message.id;
            if visible {
                if out.len() as i64 == limit {
                    end = previous;
                    break;
                }
                out.push(message);
            }
            truncated = truncated || id != previous + 1;
            previous = id;
        }
        if !out.is_empty() {
            let machine = self.machine_of(name)?;
            local(&mut out, &machine);
        }
        Ok((
            out,
            truncated || previous < end,
            end.to_string(),
            end < newest,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Settings;

    const T0: i64 = 1_700_000_000_000;

    fn no_cooldown() -> Settings {
        Settings {
            private_cooldown_s: 0,
            public_cooldown_s: 0,
            ..Default::default()
        }
    }

    fn setup(settings: Settings, agents: &[&str]) -> Hub {
        let mut hub = Hub::open_memory(settings).unwrap();
        hub.now = T0;
        for (index, name) in agents.iter().enumerate() {
            hub.db_upsert_agent(name, &format!("seat{index}"), T0)
                .unwrap();
        }
        hub
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    fn lines(messages: &[Message]) -> Vec<String> {
        messages.iter().map(Message::line).collect()
    }

    fn add(hub: &mut Hub, ms: i64) {
        hub.now += ms;
    }

    #[test]
    fn send_rules_in_order_with_exact_texts() {
        let long = "x".repeat(300);
        let many = (0..17)
            .map(|index| format!("a{index:02}"))
            .collect::<Vec<_>>();
        let mut off = no_cooldown();
        off.public_enabled = false;
        off.private_enabled = false;

        let mut hub = setup(no_cooldown(), &["alice", "bob"]);
        assert_eq!(
            hub.send("", &[], "hi"),
            Err("no name: call irc_name".into())
        );
        assert_eq!(hub.send("alice", &[], " \n\t "), Err("empty".into()));
        assert_eq!(
            hub.send("alice", &[], &long),
            Err("too long 300/256".into())
        );
        assert_eq!(
            hub.send("alice", &many, "hi"),
            Err("too many recipients (max 16)".into())
        );
        assert_eq!(
            hub.send("alice", &strings(&["bob", "dave", "carol"]), "hi"),
            Err("unknown: dave,carol".into())
        );
        assert_eq!(
            hub.send("alice", &strings(&["alice"]), "hi"),
            Err("unknown: alice".into())
        );

        let mut hub = setup(off, &["alice", "bob"]);
        assert_eq!(hub.send("alice", &[], "hi"), Err("room off".into()));
        assert_eq!(
            hub.send("alice", &strings(&["bob"]), "hi"),
            Err("pm off".into())
        );
        assert_eq!(hub.send("alice", &[], ""), Err("empty".into()));
    }

    #[test]
    fn send_cleans_controls_and_counts_unicode_characters() {
        let mut hub = setup(no_cooldown(), &["alice"]);
        hub.send("alice", &[], "a\n\tb  ").unwrap();
        let got = hub.read("alice", 1, 0).unwrap();
        assert_eq!(got[0].body, "a b");
        hub.send("alice", &[], &"é".repeat(256)).unwrap();
        assert_eq!(
            hub.send("alice", &[], &"é".repeat(257)),
            Err("too long 257/256".into())
        );
    }

    #[test]
    fn private_and_room_cooldowns_are_independent_and_per_recipient() {
        let settings = Settings {
            private_cooldown_s: 60,
            public_cooldown_s: 60,
            ..Default::default()
        };
        let mut hub = setup(settings, &["alice", "bob", "carol", "dave"]);
        hub.send("alice", &[], "one").unwrap();
        add(&mut hub, 18_000);
        assert_eq!(hub.send("alice", &[], "two"), Err("cooldown 42s".into()));
        add(&mut hub, 41_000);
        assert_eq!(hub.send("alice", &[], "two"), Err("cooldown 1s".into()));
        hub.send("alice", &strings(&["bob"]), "pm").unwrap();
        hub.send("alice", &strings(&["carol"]), "pm2").unwrap();
        add(&mut hub, 20_000);
        assert_eq!(
            hub.send("alice", &strings(&["bob"]), "again"),
            Err("cooldown 40s: bob".into())
        );
        assert_eq!(
            hub.send("alice", &strings(&["dave", "carol", "bob"]), "all"),
            Err("cooldown 40s: bob".into())
        );
        hub.send("alice", &strings(&["dave"]), "you").unwrap();
        hub.send("bob", &strings(&["alice"]), "reply").unwrap();
        add(&mut hub, 1_000);
        hub.send("alice", &[], "two").unwrap();
        add(&mut hub, 39_000);
        hub.send("alice", &strings(&["bob", "carol"]), "now")
            .unwrap();
    }

    #[test]
    fn cooldown_names_the_longest_then_alphabetical_blocker() {
        let settings = Settings {
            private_cooldown_s: 60,
            public_cooldown_s: 30,
            ..Default::default()
        };
        let mut hub = setup(settings, &["a", "b", "c"]);
        hub.send("a", &strings(&["c", "b"]), "hi").unwrap();
        add(&mut hub, 15_000);
        assert_eq!(
            hub.send("a", &strings(&["c", "b"]), "hi"),
            Err("cooldown 45s: b".into())
        );
        add(&mut hub, 45_000);
        hub.send("a", &[], "room").unwrap();
        add(&mut hub, 20_000);
        assert_eq!(hub.send("a", &[], "room"), Err("cooldown 10s".into()));
    }

    #[test]
    fn set_name_generates_reuses_validates_and_preserves_spelling() {
        let mut hub = setup(no_cooldown(), &[]);
        let (generated, rooms) = hub.set_name("", "seatA", None).unwrap();
        assert!(names::valid(&generated));
        assert_eq!(rooms, ["#all"]);
        assert_eq!(hub.set_name("", "seatA", None).unwrap().0, generated);
        assert_eq!(
            hub.set_name("9bad", "seatA", None),
            Err("bad name: use letters, 0-9, _ or -, 2-24 chars, letter first".into())
        );
        assert_eq!(
            hub.set_name("room", "seatA", None),
            Err("bad name: use letters, 0-9, _ or -, 2-24 chars, letter first".into())
        );
        hub.set_name("bob", "seatB", None).unwrap();
        assert_eq!(hub.set_name("Bob", "seatA", None), Err("name taken".into()));
        assert_eq!(hub.set_name("  Alice ", "seatA", None).unwrap().0, "Alice");
        assert_eq!(hub.set_name("alice", "seatA", None).unwrap().0, "Alice");
        assert_eq!(hub.set_name("ALICE", "seatA", None).unwrap().0, "ALICE");
        assert_eq!(
            hub.set_name("alice", "seatB", None),
            Err("name taken".into())
        );
    }

    #[test]
    fn private_addresses_ignore_case_but_self_is_unknown() {
        let mut hub = setup(no_cooldown(), &["alice"]);
        hub.set_name("Bob", "seatB", None).unwrap();
        hub.send("alice", &strings(&["BOB", "bob"]), "hi").unwrap();
        let got = hub.read("bob", 0, 0).unwrap();
        assert_eq!(lines(&got), ["pm alice: hi"]);
        hub.send("Bob", &strings(&["ALICE"]), "back").unwrap();
        assert_eq!(
            hub.send("bob", &strings(&["BOB"]), "me"),
            Err("unknown: BOB".into())
        );
    }

    #[test]
    fn read_puts_private_first_then_room_tail_and_moves_cursor() {
        let mut hub = setup(no_cooldown(), &["alice", "bob"]);
        for index in 0..12 {
            hub.send("bob", &[], &format!("r{index}")).unwrap();
        }
        hub.send("bob", &strings(&["alice"]), "secret").unwrap();
        let got = hub.read("alice", 99, 0).unwrap();
        assert_eq!(got.len(), 11);
        assert_eq!(got[0].line(), "pm bob: secret");
        assert_eq!(got[1].body, "r2");
        assert_eq!(got[10].body, "r11");
        let cursor = hub.db_rooms("alice").unwrap()[0].1;
        assert_eq!(cursor, 12);
        let got = hub.read("alice", 2, 0).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].kind, "room");
        assert_eq!(hub.read("", 1, 0), Err("no name: call irc_name".into()));
    }

    #[test]
    fn send_succeeds_and_updates_hook_state_when_prune_fails() {
        let mut settings = no_cooldown();
        settings.check_room_every = 1;
        settings.keep_hours = 1;
        let mut hub = setup(settings, &["alice", "bob"]);
        hub.db_insert_room("all", "alice", "old", T0 - 2 * 3_600_000)
            .unwrap();
        assert_eq!(
            lines(&hub.hook_event("bob", false).unwrap()),
            ["room alice: old"],
            "the first hook moves Bob's cursor past the old line"
        );
        hub.db
            .execute_batch(
                "CREATE TRIGGER fail_prune AFTER DELETE ON message BEGIN
                   SELECT RAISE(FAIL, 'prune fail');
                 END",
            )
            .unwrap();
        hub.send("alice", &[], "new").unwrap();
        assert_eq!(
            lines(&hub.hook_event("bob", false).unwrap()),
            ["room alice: new"]
        );
    }

    #[test]
    fn line_formats_room_topic_machine_and_notice_exactly() {
        let skipped = |room: &str| Message {
            kind: "room".into(),
            room: room.into(),
            body: "12 earlier lines skipped".into(),
            ..Default::default()
        };
        for (message, want) in [
            (
                Message {
                    kind: "room".into(),
                    room: "all".into(),
                    sender: "bob".into(),
                    body: "hi".into(),
                    ..Default::default()
                },
                "room bob: hi",
            ),
            (
                Message {
                    kind: "room".into(),
                    room: "team".into(),
                    sender: "bob".into(),
                    body: "hi".into(),
                    ..Default::default()
                },
                "room #team bob: hi",
            ),
            (
                Message {
                    kind: "room".into(),
                    room: "team".into(),
                    sender: "bob".into(),
                    machine: "spoke1".into(),
                    body: "hi".into(),
                    ..Default::default()
                },
                "room #team bob@spoke1: hi",
            ),
            (
                Message {
                    kind: "topic".into(),
                    room: "team".into(),
                    sender: "bob".into(),
                    body: "goal".into(),
                    ..Default::default()
                },
                "topic #team bob: goal",
            ),
            (
                Message {
                    kind: "topic".into(),
                    room: "all".into(),
                    sender: "bob".into(),
                    body: "goal".into(),
                    ..Default::default()
                },
                "topic bob: goal",
            ),
            (skipped("team"), "room #team: 12 earlier lines skipped"),
            (skipped("all"), "room: 12 earlier lines skipped"),
            (
                Message {
                    kind: "pm".into(),
                    sender: "bob".into(),
                    body: "hi".into(),
                    ..Default::default()
                },
                "pm bob: hi",
            ),
        ] {
            assert_eq!(message.line(), want);
        }
    }

    fn attributed(hub: &mut Hub, text: &str, expiry: i64) -> i64 {
        hub.db
            .execute(
                "INSERT INTO message(at_ms,sender,kind,body) VALUES(?,'bob','pm',?)",
                rusqlite::params![T0, text],
            )
            .unwrap();
        let id = hub.db.last_insert_rowid();
        hub.db
            .execute(
                "INSERT INTO delivery(message_id,recipient) VALUES(?,'alice')",
                [id],
            )
            .unwrap();
        hub.db.execute("INSERT INTO federation_message(message_id,origin_hub_id,origin_handle,expires_ms,size_bytes)
            VALUES(?,'0123456789abcdef0123456789abcdef','FrogHub-0fH72iL',?,?)",
            rusqlite::params![id, expiry, text.len() as i64]).unwrap();
        hub.mark_inbox_pending("ALICE");
        id
    }

    #[test]
    fn federated_events_preserve_ids_origin_and_receiver_local_expiry() {
        let mut hub = setup(no_cooldown(), &["alice", "bob", "eve"]);
        attributed(&mut hub, "expired", T0);
        let id = attributed(&mut hub, "same name", T0 + 1);
        let (events, _, cursor) = hub.after("alice", "pm", "0", 0, 1).unwrap();
        assert_eq!(cursor, id.to_string());
        assert_eq!(lines(&events), ["pm bob [hub FrogHub-0fH72iL]: same name"]);
        assert_eq!(
            events[0].origin.as_ref().unwrap().hub_id,
            "0123456789abcdef0123456789abcdef"
        );
        let (filtered, _, _, _) = hub
            .filtered_after("alice", "pm", "0", 0, 20, &EventFilter::default())
            .unwrap();
        assert_eq!(filtered, events);
        assert!(hub.after("eve", "pm", "0", 0, 20).unwrap().0.is_empty());
        assert!(hub.db_private_since("bob", T0).unwrap().is_empty());
        assert_eq!(hub.read("alice", 1, 0).unwrap(), events);
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
        add(&mut hub, 1);
        assert!(hub.after("alice", "pm", "0", 0, 20).unwrap().0.is_empty());
    }

    #[test]
    fn remote_hook_budget_keeps_skipped_ids_pending_across_local_mail() {
        for (text, count, first) in [("é".repeat(2048), 2, 1), ("ok".to_owned(), 6, 5)] {
            let mut hub = setup(no_cooldown(), &["alice", "bob"]);
            assert!(hub.hook_event("alice", false).unwrap().is_empty());
            let ids: Vec<_> = (0..count)
                .map(|_| attributed(&mut hub, &text, T0 + 500))
                .collect();
            hub.send("bob", &strings(&["alice"]), "local").unwrap();
            let delivered = hub.hook_event("alice", false).unwrap();
            assert_eq!(
                delivered
                    .iter()
                    .filter(|m| m.origin.is_some())
                    .map(|m| m.id)
                    .collect::<Vec<_>>(),
                ids[..first]
            );
            assert!(lines(&delivered).contains(&"pm bob: local".to_string()));
            let rest = hub.read("alice", 1, 0).unwrap();
            assert_eq!(rest.iter().map(|m| m.id).collect::<Vec<_>>(), ids[first..]);
            assert!(hub.hook_event("alice", false).unwrap().is_empty());
        }
    }

    #[test]
    fn failure_notices_share_hook_budget_and_follow_ownership() {
        let mut hub = setup(no_cooldown(), &["alice", "bob"]);
        crate::federation::migrate(&hub.db).unwrap();
        hub.federation_enabled = true;
        hub.db
            .execute("INSERT INTO federation_owner VALUES('alice','owner')", [])
            .unwrap();
        let failed = "a".repeat(32);
        let lost = "b".repeat(32);
        hub.db.execute("INSERT INTO federation_notice VALUES(?1,'owner','rejected',?3),(?2,'owner','unconfirmed',?3)",
            rusqlite::params![failed,lost,T0]).unwrap();
        for _ in 0..4 {
            attributed(&mut hub, "remote", T0 + 500);
        }
        let first = hub.hook_event("alice", false).unwrap();
        assert_eq!(first.len(), 5);
        assert_eq!(first[4].line(), format!("dm {failed}: rejected"));
        assert!(hub.hook_event("bob", false).unwrap().is_empty());
        hub.move_seat("alice", "seat0", "seat0#12345678").unwrap();
        assert_eq!(
            lines(&hub.hook_event("alice", false).unwrap()),
            [format!("dm {lost}: unconfirmed")]
        );
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
        hub.move_seat("alice", "seat0#12345678", "other").unwrap();
        assert_eq!(
            hub.db
                .query_row("SELECT COUNT(*) FROM federation_owner", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn hook_private_cap_notices_and_later_delivery_match_the_exact_table() {
        fn pm_lines(from: i32, to: i32) -> Vec<String> {
            (from..=to)
                .map(|index| format!("pm bob: m{index}"))
                .collect()
        }

        for (unread, between, use_read, dropped) in [
            (25, 0, false, 0),
            (20, 0, false, 0),
            (21, 0, false, 0),
            (25, 0, true, 0),
            (45, 1, false, 0),
            (22, 0, false, 3),
        ] {
            let mut settings = no_cooldown();
            settings.check_private_every = 1;
            let mut hub = setup(settings, &["alice", "bob"]);
            for index in 1..=unread {
                hub.send("bob", &strings(&["alice"]), &format!("m{index}"))
                    .unwrap();
            }
            if dropped != 0 {
                hub.db
                    .execute(
                        "UPDATE agent SET pm_dropped = ? WHERE name = 'alice'",
                        [dropped as i64],
                    )
                    .unwrap();
            }
            let first = hub.hook_event("alice", false).unwrap();
            let mut want_first = Vec::new();
            if dropped != 0 {
                want_first.push(format!("pm: {dropped} older messages dropped"));
            }
            want_first.extend(pm_lines(1, unread.min(20)));
            if unread > 20 {
                want_first.push(format!("pm: {} more, irc_read", unread - 20));
            }
            assert_eq!(lines(&first), want_first, "first for unread {unread}");

            for index in unread + 1..=unread + between {
                hub.send("bob", &strings(&["alice"]), &format!("m{index}"))
                    .unwrap();
            }
            let total = unread + between;
            let second = if use_read {
                hub.read("alice", 1, 0).unwrap()
            } else {
                hub.hook_event("alice", false).unwrap()
            };
            let end = if use_read { total } else { total.min(40) };
            let mut want_second = if end >= 21 {
                pm_lines(21, end)
            } else {
                Vec::new()
            };
            if !use_read && total > 40 {
                want_second.push(format!("pm: {} more, irc_read", total - 40));
            }
            let pms = lines(&second)
                .into_iter()
                .filter(|line| line.starts_with("pm"))
                .collect::<Vec<_>>();
            assert_eq!(pms, want_second, "second for unread {unread}");
        }
    }

    #[test]
    fn hook_without_a_name_returns_nothing() {
        let mut hub = setup(no_cooldown(), &[]);
        assert!(hub.hook_event("", false).unwrap().is_empty());
        assert!(hub.hook_event("", true).unwrap().is_empty());
    }

    #[test]
    fn read_skip_pages_back_without_moving_cursor() {
        let mut hub = setup(no_cooldown(), &["alice", "bob"]);
        for index in 1..=30 {
            hub.send("bob", &[], &format!("r{index}")).unwrap();
        }
        hub.send("bob", &strings(&["alice"]), "hi").unwrap();
        let got = hub.read("alice", 10, 10).unwrap();
        let want = std::iter::once("pm bob: hi".to_string())
            .chain((11..=20).map(|index| format!("room bob: r{index}")))
            .collect::<Vec<_>>();
        assert_eq!(lines(&got), want);
        assert_eq!(hub.db_rooms("alice").unwrap()[0].1, 0);
        let got = hub.read("alice", 3, 0).unwrap();
        assert_eq!(
            lines(&got),
            ["room bob: r28", "room bob: r29", "room bob: r30"]
        );
        assert_eq!(hub.db_rooms("alice").unwrap()[0].1, 30);
    }

    #[test]
    fn unread_private_cap_reports_more_and_pages_next_delivery() {
        let mut settings = no_cooldown();
        settings.check_private_every = 1;
        let mut hub = setup(settings, &["alice", "bob"]);
        for index in 1..=25 {
            hub.send("bob", &strings(&["alice"]), &format!("m{index}"))
                .unwrap();
        }
        let got = hub.hook_event("alice", false).unwrap();
        let mut want = (1..=20)
            .map(|index| format!("pm bob: m{index}"))
            .collect::<Vec<_>>();
        want.push("pm: 5 more, irc_read".into());
        assert_eq!(lines(&got), want);
        let got = hub.hook_event("alice", false).unwrap();
        assert_eq!(
            lines(&got),
            (21..=25)
                .map(|index| format!("pm bob: m{index}"))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn dropped_private_notice_comes_first_once() {
        let mut hub = setup(no_cooldown(), &["alice", "bob"]);
        hub.send("bob", &strings(&["alice"]), "kept").unwrap();
        hub.db
            .execute("UPDATE agent SET pm_dropped=3 WHERE name='alice'", [])
            .unwrap();
        let got = hub.read("alice", 1, 0).unwrap();
        let got_lines = lines(&got);
        assert_eq!(
            &got_lines[..2],
            ["pm: 3 older messages dropped", "pm bob: kept"]
        );
        let got = hub.read("alice", 1, 0).unwrap();
        assert!(!lines(&got).iter().any(|line| line.contains("dropped")));
    }

    #[test]
    fn urgent_lines_are_immediate_then_demoted_for_ten_minutes() {
        let mut settings = no_cooldown();
        settings.check_room_every = 10;
        let mut hub = setup(settings, &["alice", "bob"]);
        assert!(!hub.send("bob", &[], "!wake").unwrap());
        add(&mut hub, 1_000);
        assert_eq!(
            lines(&hub.hook_event("alice", false).unwrap()),
            ["room bob: !wake"]
        );
        assert!(hub.send("bob", &[], "!again").unwrap());
        add(&mut hub, 1_000);
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
        let got = hub.read("alice", 5, 0).unwrap();
        assert!(got.iter().any(|message| message.body == "again"));
        add(&mut hub, 10 * 60_000);
        assert!(!hub.send("bob", &[], "!later").unwrap());
    }

    #[test]
    fn hook_defaults_private_next_event_and_room_every_tenth() {
        let mut hub = setup(no_cooldown(), &["alice", "bob"]);
        hub.send("bob", &strings(&["alice"]), "pm1").unwrap();
        hub.send("bob", &[], "room1").unwrap();
        assert_eq!(
            lines(&hub.hook_event("alice", false).unwrap()),
            ["pm bob: pm1"]
        );
        for _ in 2..=9 {
            assert!(hub.hook_event("alice", false).unwrap().is_empty());
        }
        assert_eq!(
            lines(&hub.hook_event("alice", false).unwrap()),
            ["room bob: room1"]
        );
        for _ in 0..20 {
            assert!(hub.hook_event("alice", false).unwrap().is_empty());
        }
    }

    #[test]
    fn hook_never_delivers_own_room_lines_and_read_clears_pending_state() {
        let mut settings = no_cooldown();
        settings.check_room_every = 1;
        let mut hub = setup(settings, &["alice", "bob"]);
        hub.send("alice", &[], "mine").unwrap();
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
        hub.send("bob", &strings(&["alice"]), "pm1").unwrap();
        hub.send("bob", &[], "room1").unwrap();
        let got = hub.read("alice", 0, 0).unwrap();
        assert_eq!(
            lines(&got),
            ["pm bob: pm1", "room alice: mine", "room bob: room1"]
        );
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
    }

    #[test]
    fn room_mentions_survive_skipped_history_and_reduce_the_notice() {
        let mut settings = no_cooldown();
        settings.check_room_every = 1;
        settings.max_room_lines = 3;
        let mut hub = setup(settings, &["bob", "carol"]);
        for index in 1..=10 {
            let body = match index {
                1 => "bob 1",
                2 => "bob 2",
                3 => "BOB, 3",
                4 => "ask Bob",
                6 => "bobby is not bob's... wait",
                _ => "r",
            };
            let body = if body == "r" {
                format!("r{index}")
            } else {
                body.into()
            };
            hub.send("carol", &[], &body).unwrap();
        }
        let got = hub.hook_event("bob", false).unwrap();
        assert_eq!(
            lines(&got),
            [
                "room: 4 earlier lines skipped",
                "room carol: BOB, 3",
                "room carol: ask Bob",
                "room carol: bobby is not bob's... wait",
                "room carol: r8",
                "room carol: r9",
                "room carol: r10",
            ]
        );
    }

    #[test]
    fn mentions_match_whole_ascii_names_without_case() {
        for (body, name, want) in [
            ("bob: can you look", "bob", true),
            ("BOB, look", "bob", true),
            ("ask Bob.", "bob", true),
            ("bob", "Bob", true),
            ("bobby says hi", "bob", false),
            ("bob_1 and x-bob", "bob", false),
            ("ping red-dog", "red-dog", true),
            ("ping red-dog", "red", false),
            ("ping red-dog", "dog", false),
            ("red, dog", "dog", true),
            ("", "bob", false),
            ("bobbob bob", "bob", true),
            ("café bob", "bob", true),
        ] {
            assert_eq!(mentions(body, name), want, "{body} / {name}");
        }
    }

    fn enter(hub: &mut Hub, name: &str, rooms: &[&str]) -> Vec<String> {
        let seat = hub.seat_of(name).unwrap();
        let list = strings(rooms);
        hub.set_name(name, &seat, Some(&list)).unwrap().1
    }

    fn topic_lines(messages: &[Message]) -> Vec<String> {
        messages
            .iter()
            .filter(|message| message.kind == "topic")
            .map(Message::line)
            .collect()
    }

    #[test]
    fn who_is_recent_first_and_doing_has_exact_validation() {
        let mut hub = setup(no_cooldown(), &["alice", "bob"]);
        hub.db_touch("bob", T0 + 60_000).unwrap();
        let (got, more) = hub.who("").unwrap();
        assert_eq!(more, 0);
        assert_eq!(
            got,
            vec![
                Seen {
                    name: "bob".into(),
                    ..Default::default()
                },
                Seen {
                    name: "alice".into(),
                    ..Default::default()
                }
            ]
        );

        assert_eq!(
            hub.set_doing("bob", "  store migration ").unwrap(),
            "store migration"
        );
        add(&mut hub, 3 * 60_000);
        let (got, _) = hub.who("").unwrap();
        assert_eq!(got[0].doing, "store migration");
        assert_eq!(got[0].age, 3 * 60_000);
        assert_eq!(hub.set_doing("bob", "line\nbreak"), Err("bad doing".into()));
        assert_eq!(hub.set_doing("bob", "tab\there"), Err("bad doing".into()));
        assert_eq!(
            hub.set_doing("bob", &"é".repeat(61)),
            Err("too long".into())
        );
        assert_eq!(
            hub.set_doing("bob", &"é".repeat(60)).unwrap(),
            "é".repeat(60)
        );
        assert_eq!(hub.set_doing("", "x"), Err("no name: call irc_name".into()));
        assert_eq!(hub.set_doing("bob", " ").unwrap(), "");
        let (got, _) = hub.who("b").unwrap();
        assert_eq!(
            got,
            vec![Seen {
                name: "bob".into(),
                ..Default::default()
            }]
        );
    }

    #[test]
    fn who_counts_past_fifty_and_prefixes_without_case() {
        let mut hub = setup(no_cooldown(), &[]);
        for index in 0..60 {
            let colour = if index < 30 { "red" } else { "blue" };
            hub.set_name(
                &format!("{colour}{}", index + 1),
                &format!("seat{index}"),
                None,
            )
            .unwrap();
        }
        let (got, more) = hub.who("").unwrap();
        assert_eq!(got.len(), 50);
        assert_eq!(more, 10);
        let (got, more) = hub.who(" RED ").unwrap();
        assert_eq!(got.len(), 30);
        assert_eq!(more, 0);
        assert!(got.iter().all(|seen| seen.name.starts_with("red")));
        let (got, more) = hub.who("green").unwrap();
        assert!(got.is_empty());
        assert_eq!(more, 0);
    }

    #[test]
    fn machine_is_shown_only_across_machines() {
        let mut settings = no_cooldown();
        settings.check_room_every = 1;
        let mut hub = Hub::open_memory(settings).unwrap();
        hub.now = T0;
        for (name, seat) in [
            ("bob", "@hub/tmux:%1"),
            ("ann", "@hub/tmux:%2"),
            ("owl", "@spoke1/tmux:%1"),
            ("old", "tmux:%9"),
        ] {
            hub.set_name(name, seat, None).unwrap();
        }
        for name in ["bob", "owl", "old"] {
            hub.hook_event(name, false).unwrap();
        }
        let (_, _, feed_cursor) = hub.after("bob", "room", "", 0, 10).unwrap();
        for (from, to, text) in [
            ("owl", "bob", "from the spoke"),
            ("ann", "bob", "from the hub"),
            ("bob", "owl", "to the spoke"),
            ("owl", "old", "to an old client"),
        ] {
            hub.send(from, &strings(&[to]), text).unwrap();
        }
        hub.send("owl", &[], "room from the spoke").unwrap();
        assert_eq!(
            hub.send("bob", &strings(&["owl@spoke1"]), "x"),
            Err("unknown: owl@spoke1".into())
        );
        hub.set_topic("ann", "", "goal: two machines").unwrap();

        let got = hub.hook_event("bob", false).unwrap();
        assert_eq!(
            lines(&got),
            [
                "topic ann: goal: two machines",
                "pm owl@spoke1: from the spoke",
                "pm ann: from the hub",
                "room owl@spoke1: room from the spoke",
                "room ann: goal: two machines",
            ]
        );
        let got = hub.hook_event("owl", false).unwrap();
        assert_eq!(
            lines(&got),
            [
                "topic ann@hub: goal: two machines",
                "pm bob@hub: to the spoke",
                "room ann@hub: goal: two machines",
            ]
        );
        let got = hub.hook_event("old", false).unwrap();
        assert_eq!(
            lines(&got),
            [
                "topic ann: goal: two machines",
                "pm owl: to an old client",
                "room owl: room from the spoke",
                "room ann: goal: two machines",
            ]
        );
        let got = hub.read("owl", 2, 0).unwrap();
        assert_eq!(
            lines(&got),
            [
                "topic ann@hub: goal: two machines",
                "room owl: room from the spoke",
                "room ann@hub: goal: two machines",
            ]
        );
        let (got, _, _) = hub.after("bob", "room", &feed_cursor, 0, 10).unwrap();
        assert_eq!(
            lines(&got),
            [
                "room owl@spoke1: room from the spoke",
                "room ann: goal: two machines"
            ]
        );
        let (got, _, _) = hub.after("", "room", &feed_cursor, 0, 10).unwrap();
        assert_eq!(
            lines(&got),
            [
                "room owl@spoke1: room from the spoke",
                "room ann@hub: goal: two machines"
            ]
        );
        for (name, want) in [("owl", "hub"), ("bob", ""), ("old", ""), ("", "hub")] {
            assert_eq!(
                hub.topic(name, "").unwrap().machine,
                want,
                "topic for {name}"
            );
        }
    }

    #[test]
    fn topic_posts_once_per_agent_changes_clears_and_uses_room_rules() {
        let mut hub = setup(no_cooldown(), &["alice", "bob"]);
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
        assert!(hub.hook_event("bob", true).unwrap().is_empty());
        assert_eq!(
            hub.set_topic("alice", "", " goal: ship rc5\n").unwrap(),
            "goal: ship rc5"
        );
        let got = hub.hook_event("bob", false).unwrap();
        assert_eq!(got[0].line(), "topic alice: goal: ship rc5");
        assert!(hub.hook_event("bob", false).unwrap().is_empty());
        let got = hub.hook_event("bob", true).unwrap();
        assert_eq!(topic_lines(&got), ["topic alice: goal: ship rc5"]);
        assert!(
            hub.hook_event("alice", false).unwrap().is_empty(),
            "the setter knows its topic"
        );

        hub.reload(Settings::default());
        assert!(
            hub.set_topic("alice", "", "goal: ship rc6")
                .unwrap_err()
                .starts_with("cooldown ")
        );
        assert!(
            hub.set_topic("alice", "", "")
                .unwrap_err()
                .starts_with("cooldown ")
        );
        add(&mut hub, 60_000);
        hub.reload(no_cooldown());
        hub.set_topic("alice", "", "goal: ship rc6").unwrap();
        assert_eq!(
            hub.hook_event("bob", false).unwrap()[0].line(),
            "topic alice: goal: ship rc6"
        );
        assert_eq!(
            hub.set_topic("", "", "x"),
            Err("no name: call irc_name".into())
        );
        assert_eq!(
            hub.set_topic("alice", "", &"é".repeat(201)),
            Err("too long 201/200".into())
        );
        let mut off = no_cooldown();
        off.public_enabled = false;
        hub.reload(off);
        assert_eq!(hub.set_topic("alice", "", "x"), Err("room off".into()));
        assert_eq!(hub.set_topic("alice", "", ""), Err("room off".into()));
        hub.reload(no_cooldown());
        let topic = hub.topic("bob", "").unwrap();
        assert_eq!(topic.text, "goal: ship rc6");
        assert_eq!(topic.setter, "alice");
        assert_eq!(hub.set_topic("bob", "", "  ").unwrap(), "");
        assert_eq!(hub.topic("bob", "").unwrap(), Topic::default());
        assert!(topic_lines(&hub.hook_event("bob", true).unwrap()).is_empty());
    }

    #[test]
    fn sends_to_rooms_validate_join_and_enforce_caps_in_order() {
        let mut settings = no_cooldown();
        settings.max_rooms = 3;
        settings.max_rooms_per_agent = 3;
        settings.check_room_every = 1;
        let mut hub = setup(settings.clone(), &["alice", "bob"]);
        for (to, want) in [
            (
                vec!["#team".to_string(), "bob".to_string()],
                "bad recipients",
            ),
            (
                vec!["bob".to_string(), "#team".to_string()],
                "bad recipients",
            ),
            (
                vec!["#team".to_string(), "#ops".to_string()],
                "bad recipients",
            ),
            (strings(&["#t"]), "bad room"),
            (strings(&["#9lives"]), "bad room"),
            (strings(&["#team!"]), "bad room"),
        ] {
            assert_eq!(hub.send("alice", &to, "hi"), Err(want.into()));
        }
        enter(&mut hub, "bob", &["#all", "#team"]);
        hub.send("bob", &strings(&["#team"]), "before alice")
            .unwrap();
        hub.send("alice", &strings(&[" #Team"]), "hi team").unwrap();
        assert_eq!(
            hub.db_rooms("alice").unwrap(),
            [("all".into(), 0), ("team".into(), 1)]
        );
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
        assert_eq!(
            lines(&hub.hook_event("bob", false).unwrap()),
            ["room #team alice: hi team"]
        );
        hub.send("alice", &strings(&["#ops"]), "ops").unwrap();
        assert_eq!(
            hub.send("bob", &strings(&["#dev"]), "x"),
            Err("too many rooms".into())
        );
        assert_eq!(
            hub.send("alice", &strings(&["#dev"]), "x"),
            Err("too many rooms for you (3)".into())
        );
        hub.send("alice", &strings(&["#ops"]), "x").unwrap();
        hub.send("bob", &strings(&["#ops"]), "x").unwrap();
        settings.public_enabled = false;
        hub.reload(settings);
        assert_eq!(
            hub.send("alice", &strings(&["#team"]), "x"),
            Err("room off".into())
        );
    }

    #[test]
    fn cooldown_and_urgent_windows_follow_the_sender_across_rooms() {
        let mut settings = no_cooldown();
        settings.public_cooldown_s = 60;
        let mut hub = setup(settings, &["alice", "bob"]);
        hub.send("alice", &strings(&["#team"]), "a").unwrap();
        for to in [Vec::new(), strings(&["#team"]), strings(&["#ops"])] {
            assert!(
                hub.send("alice", &to, "b")
                    .unwrap_err()
                    .starts_with("cooldown ")
            );
        }
        assert!(
            !hub.db_rooms("alice")
                .unwrap()
                .iter()
                .any(|(room, _)| room == "ops")
        );
        hub.send("alice", &strings(&["bob"]), "private is counted apart")
            .unwrap();
        add(&mut hub, 61_000);
        assert!(!hub.send("alice", &strings(&["#team"]), "!fire").unwrap());
        add(&mut hub, 61_000);
        assert!(hub.send("alice", &[], "!again").unwrap());
    }

    #[test]
    fn set_name_replaces_rooms_and_joining_skips_backlog() {
        for (rooms, want, error) in [
            (vec![], vec!["#all"], None),
            (vec!["#Ops", " #team ", "#ops"], vec!["#ops", "#team"], None),
            (
                vec!["#all", "#ops", "#dev"],
                vec!["#all", "#dev", "#ops"],
                None,
            ),
            (
                vec!["#all", "#ops", "#dev", "#qa"],
                vec!["#all", "#team"],
                Some("too many rooms for you (3)"),
            ),
            (
                vec!["#ops", "#dev", "#qa"],
                vec!["#all", "#team"],
                Some("too many rooms"),
            ),
            (vec!["#team", "#t"], vec!["#all", "#team"], Some("bad room")),
        ] {
            let mut settings = no_cooldown();
            settings.max_rooms = 4;
            settings.max_rooms_per_agent = 3;
            let mut hub = setup(settings, &["alice"]);
            enter(&mut hub, "alice", &["#all", "#team"]);
            let list = strings(&rooms);
            let got = hub.set_name("alice", "seat0", Some(&list));
            if let Some(error) = error {
                assert_eq!(got, Err(error.into()), "rooms {rooms:?}");
            } else {
                assert_eq!(got.unwrap().1, want, "rooms {rooms:?}");
            }
            let (_, now) = hub.set_name("alice", "seat0", None).unwrap();
            assert_eq!(now, want, "rooms in force after {rooms:?}");
            assert_eq!(hub.db_rooms("alice").unwrap().len(), want.len());
        }

        let mut settings = no_cooldown();
        settings.check_room_every = 1;
        let mut hub = setup(settings, &["alice", "bob"]);
        hub.send("bob", &strings(&["#ops"]), "old 1").unwrap();
        hub.send("bob", &strings(&["#ops"]), "old 2").unwrap();
        enter(&mut hub, "alice", &["#all", "#ops"]);
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
        hub.send("bob", &strings(&["#ops"]), "new").unwrap();
        assert_eq!(
            lines(&hub.hook_event("alice", false).unwrap()),
            ["room #ops bob: new"]
        );
        enter(&mut hub, "alice", &[]);
        hub.send("bob", &strings(&["#ops"]), "gone").unwrap();
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
    }

    #[test]
    fn read_merges_room_tails_in_id_order_and_moves_each_cursor() {
        let mut settings = no_cooldown();
        settings.max_room_lines = 4;
        let mut hub = setup(settings, &["alice", "bob", "cat"]);
        enter(&mut hub, "alice", &["#all", "#team"]);
        enter(&mut hub, "cat", &["#team", "#ops"]);
        hub.set_topic("cat", "#team", "goal team").unwrap();
        hub.set_topic("bob", "", "goal all").unwrap();
        for (from, room, text) in [
            ("bob", "", "a1"),
            ("cat", "#team", "t1"),
            ("bob", "", "a2"),
            ("cat", "#team", "t2"),
            ("bob", "", "a3"),
            ("cat", "#team", "t3"),
            ("cat", "#ops", "not alice's"),
        ] {
            let to = if room.is_empty() {
                Vec::new()
            } else {
                strings(&[room])
            };
            hub.send(from, &to, text).unwrap();
        }
        let topics = ["topic bob: goal all", "topic #team cat: goal team"];
        let got = hub.read("alice", 3, 2).unwrap();
        let want = topics
            .iter()
            .map(|line| (*line).to_string())
            .chain(
                ["room #team cat: t1", "room bob: a2", "room #team cat: t2"]
                    .into_iter()
                    .map(str::to_string),
            )
            .collect::<Vec<_>>();
        assert_eq!(lines(&got), want);
        assert_eq!(
            hub.db_rooms("alice").unwrap(),
            [("all".into(), 0), ("team".into(), 0)]
        );
        hub.send("bob", &strings(&["alice"]), "psst").unwrap();
        let got = hub.read("alice", 3, 0).unwrap();
        let want = topics
            .iter()
            .map(|line| (*line).to_string())
            .chain(
                [
                    "pm bob: psst",
                    "room #team cat: t2",
                    "room bob: a3",
                    "room #team cat: t3",
                ]
                .into_iter()
                .map(str::to_string),
            )
            .collect::<Vec<_>>();
        assert_eq!(lines(&got), want);
        assert_eq!(
            hub.db_rooms("alice").unwrap(),
            [("all".into(), 7), ("team".into(), 8)]
        );
    }

    #[test]
    fn hook_cursor_failure_leaves_later_rooms_pending() {
        let mut settings = no_cooldown();
        settings.check_room_every = 1;
        let mut hub = setup(settings, &["alice", "bob"]);
        enter(&mut hub, "alice", &["#all", "#team"]);
        enter(&mut hub, "bob", &["#all", "#team"]);
        hub.send("bob", &[], "first").unwrap();
        hub.send("bob", &strings(&["#team"]), "second").unwrap();
        hub.db
            .execute_batch(
                "CREATE TRIGGER fail_cursor BEFORE UPDATE OF cursor ON agent_room
             WHEN NEW.room='all' BEGIN SELECT RAISE(FAIL, 'cursor error'); END;",
            )
            .unwrap();
        assert!(
            hub.hook_event("alice", false)
                .unwrap_err()
                .contains("cursor error")
        );
        hub.db.execute_batch("DROP TRIGGER fail_cursor").unwrap();
        assert_eq!(
            lines(&hub.hook_event("alice", false).unwrap()),
            ["room #team bob: second"]
        );
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
    }

    #[test]
    fn hook_merges_due_rooms_once_and_keeps_mentions_across_the_cap() {
        let mut settings = no_cooldown();
        settings.max_room_lines = 3;
        settings.check_room_every = 1;
        let mut hub = setup(settings.clone(), &["alice", "bob"]);
        enter(&mut hub, "alice", &["#all", "#team"]);
        enter(&mut hub, "bob", &["#all", "#team"]);
        hub.set_topic("bob", "#team", "goal team").unwrap();
        hub.set_topic("bob", "", "goal all").unwrap();
        assert_eq!(
            lines(&hub.hook_event("alice", true).unwrap()),
            [
                "topic bob: goal all",
                "topic #team bob: goal team",
                "room #team bob: goal team",
                "room bob: goal all",
            ]
        );
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
        add(&mut hub, 1_000);
        hub.set_topic("bob", "#team", "goal two").unwrap();
        assert_eq!(
            lines(&hub.hook_event("alice", false).unwrap()),
            ["topic #team bob: goal two", "room #team bob: goal two"]
        );
        for text in ["a1", "alice: see this", "a3", "a4"] {
            hub.send("bob", &[], text).unwrap();
        }
        for text in ["t1", "t2", "t3", "t4", "t5"] {
            hub.send("bob", &strings(&["#team"]), text).unwrap();
        }
        assert_eq!(
            lines(&hub.hook_event("alice", false).unwrap()),
            [
                "room: 3 earlier lines skipped",
                "room #team: 2 earlier lines skipped",
                "room bob: alice: see this",
                "room #team bob: t3",
                "room #team bob: t4",
                "room #team bob: t5",
            ]
        );
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
        hub.send("bob", &strings(&["#ops"]), "ops").unwrap();
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
        hub.send("bob", &strings(&["#team"]), "t6").unwrap();
        assert_eq!(
            lines(&hub.hook_event("alice", false).unwrap()),
            ["room #team bob: t6"]
        );
        settings.check_room_every = 100;
        hub.reload(settings);
        hub.send("bob", &strings(&["#team"]), "!fire").unwrap();
        assert_eq!(
            lines(&hub.hook_event("alice", false).unwrap()),
            ["room #team bob: !fire"]
        );
        hub.send("bob", &[], "!again").unwrap();
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
    }

    #[test]
    fn topics_are_per_room_and_do_not_cache_unjoined_reads() {
        let mut settings = no_cooldown();
        settings.check_room_every = 1;
        let mut hub = setup(settings, &["alice", "bob"]);
        assert_eq!(
            hub.set_topic("alice", "#Team", " goal: team ").unwrap(),
            "goal: team"
        );
        assert!(
            hub.db_rooms("alice")
                .unwrap()
                .iter()
                .any(|(room, _)| room == "team")
        );
        for (room, want) in [
            ("#team", "goal: team"),
            ("#TEAM", "goal: team"),
            ("", ""),
            ("#all", ""),
            ("#t", ""),
            ("#nosuch", ""),
        ] {
            let topic = hub.topic("bob", room).unwrap();
            assert_eq!(topic.text, want, "topic {room}");
        }
        assert_eq!(hub.set_topic("alice", "#t", "x"), Err("bad room".into()));
        enter(&mut hub, "bob", &["#all", "#team"]);
        assert_eq!(
            topic_lines(&hub.hook_event("bob", false).unwrap()),
            ["topic #team alice: goal: team"]
        );
        hub.chat.rooms.remove("team");
        assert_eq!(hub.topic("bob", "#team").unwrap().text, "goal: team");
        assert!(!hub.chat.rooms.contains_key("team"));
        assert_eq!(hub.set_topic("bob", "#team", "").unwrap(), "");
        assert_eq!(hub.topic("alice", "#team").unwrap(), Topic::default());
    }

    #[test]
    fn policy_hides_denied_memberships_and_preserves_them_for_unrestricted_use() {
        let mut hub = setup(no_cooldown(), &["fox", "owl"]);
        enter(&mut hub, "fox", &["#all", "#ops", "#team"]);
        let policy = MachinePolicy {
            rooms: strings(&["team", "docs"]),
            send: "both".into(),
            ..Default::default()
        };
        hub.policy = Some(policy.clone());
        for rooms in [
            strings(&["#team", "#OPS"]),
            strings(&["#missing"]),
            Vec::new(),
            strings(&["#all"]),
        ] {
            assert_eq!(
                hub.set_name("fox", "seat0", Some(&rooms)),
                Err("room not allowed".into())
            );
        }
        let (_, got) = hub.set_name("fox", "seat0", None).unwrap();
        assert_eq!(got, ["#team"]);
        let docs = strings(&["#Docs"]);
        let (_, got) = hub.set_name("fox", "seat0", Some(&docs)).unwrap();
        assert_eq!(got, ["#docs"]);
        hub.policy = None;
        let (_, got) = hub.set_name("fox", "seat0", None).unwrap();
        assert_eq!(got, ["#all", "#docs", "#ops"]);

        hub.policy = Some(policy.clone());
        for room in ["#ops", "#all", "#missing"] {
            assert_eq!(
                hub.send("fox", &strings(&[room]), "denied"),
                Err("room not allowed".into())
            );
            let (seen, more) = hub.who(room).unwrap();
            assert!(seen.is_empty());
            assert_eq!(more, 0);
            let (seen, more) = hub.roster_page(room, 0).unwrap();
            assert!(seen.is_empty());
            assert_eq!(more, 0);
        }
        let (seen, more) = hub.who("#").unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].name, "#docs 1");
        assert_eq!(more, 0);
        hub.policy = Some(MachinePolicy {
            rooms: strings(&["docs"]),
            send: "private".into(),
            ..Default::default()
        });
        assert_eq!(
            hub.send("fox", &strings(&["#docs"]), "denied"),
            Err("room not allowed".into())
        );
        assert_eq!(
            hub.set_topic("fox", "#docs", ""),
            Err("room not allowed".into())
        );
        hub.policy = Some(MachinePolicy::default());
        let (_, got) = hub.set_name("fox", "seat0", None).unwrap();
        assert!(got.is_empty());
        let (seen, _) = hub.who("ow").unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].name, "owl");
        assert_eq!(
            hub.send("fox", &[], "default"),
            Err("room not allowed".into())
        );
        hub.policy = None;
    }

    #[test]
    fn policy_capacity_counts_existing_hidden_but_not_fresh_default_membership() {
        let mut settings = no_cooldown();
        settings.max_rooms_per_agent = 1;
        let mut hub = setup(settings, &["fox"]);
        hub.policy = Some(MachinePolicy {
            rooms: strings(&["team"]),
            send: "both".into(),
            ..Default::default()
        });
        let rooms = strings(&["#team"]);
        assert_eq!(
            hub.set_name("Fox", "seat0", Some(&rooms)),
            Err("too many rooms for you (1)".into())
        );
        assert_eq!(hub.name_for_seat("seat0").unwrap(), "fox");
        let (name, got) = hub.set_name("owl", "seat1", Some(&rooms)).unwrap();
        assert_eq!(name, "owl");
        assert_eq!(got, ["#team"]);
        assert_eq!(hub.db_rooms("owl").unwrap().len(), 1);
        hub.policy = None;
    }

    #[test]
    fn policy_restricts_room_delivery_but_not_private_mail() {
        let mut settings = no_cooldown();
        settings.check_room_every = 1;
        let mut hub = setup(settings, &["fox", "owl"]);
        enter(&mut hub, "fox", &["#all", "#team"]);
        hub.set_topic("owl", "", "goal").unwrap();
        hub.set_topic("owl", "#team", "goal").unwrap();
        hub.policy = Some(MachinePolicy {
            rooms: strings(&["team"]),
            send: "both".into(),
            ..Default::default()
        });
        assert_eq!(
            hub.set_topic("fox", "", "overwrite"),
            Err("room not allowed".into())
        );
        assert_eq!(hub.topic("fox", "").unwrap(), Topic::default());
        hub.send("owl", &strings(&["fox"]), "private").unwrap();
        let got = hub.hook_event("fox", false).unwrap();
        assert_eq!(
            lines(&got),
            [
                "topic #team owl: goal",
                "pm owl: private",
                "room #team owl: goal"
            ]
        );
        assert_eq!(
            hub.db_rooms("fox").unwrap()[0].1,
            0,
            "hidden #all did not advance"
        );
        hub.policy = None;
        let got = hub.hook_event("fox", false).unwrap();
        assert_eq!(lines(&got), ["topic owl: goal", "room owl: goal"]);
        assert!(hub.hook_event("fox", false).unwrap().is_empty());
    }

    #[test]
    fn policy_feeds_scan_hidden_lines_without_returning_them() {
        let mut hub = setup(no_cooldown(), &["fox", "owl"]);
        enter(&mut hub, "fox", &["#all", "#team"]);
        for room in ["#all", "#team", "#all", "#team"] {
            hub.send("owl", &strings(&[room]), "line").unwrap();
        }
        hub.policy = Some(MachinePolicy {
            rooms: strings(&["team"]),
            send: "both".into(),
            ..Default::default()
        });
        let (got, gap, cursor) = hub.after("fox", "room", "0", 0, 1).unwrap();
        assert!(!gap);
        assert_eq!(cursor, "2");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].room, "team");
        let (got, gap, cursor) = hub.after("fox", "room", "2", 0, 1).unwrap();
        assert!(!gap);
        assert_eq!(cursor, "4");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].room, "team");
        let filter = EventFilter {
            sender: "owl".into(),
            ..Default::default()
        };
        let (got, gap, cursor, more) = hub
            .filtered_after("fox", "room", "0", 0, 10, &filter)
            .unwrap();
        assert_eq!(
            (got.len(), gap, cursor.as_str(), more),
            (2, false, "4", false)
        );
        let filter = EventFilter {
            room: "all".into(),
            ..Default::default()
        };
        let (got, gap, cursor, more) = hub
            .filtered_after("fox", "room", "0", 0, 10, &filter)
            .unwrap();
        assert_eq!(
            (got.len(), gap, cursor.as_str(), more),
            (0, false, "4", false)
        );
        hub.policy = None;
    }

    #[test]
    fn envelope_filters_match_only_valid_structured_prefixes() {
        let mut hub = setup(no_cooldown(), &["fox", "dog"]);
        for body in [
            "v=1 kind=ask id=a corr=Test | First",
            "v=1 kind=ask id=b corr=test | Second",
            "v=1 kind=answer id=c corr=Test | Third",
            "v=1 kind=ask corr=Test | Missing ID",
            "ordinary message",
        ] {
            hub.db_insert_pm("dog", &["fox".into()], body, T0).unwrap();
        }
        for (filter, want) in [
            (
                EventFilter {
                    kind: "ask".into(),
                    ..Default::default()
                },
                vec![1, 2],
            ),
            (
                EventFilter {
                    correlation: "Test".into(),
                    ..Default::default()
                },
                vec![1, 3],
            ),
            (
                EventFilter {
                    kind: "ask".into(),
                    correlation: "Test".into(),
                    ..Default::default()
                },
                vec![1],
            ),
        ] {
            let (messages, gap, cursor, more) = hub
                .filtered_after("fox", "pm", "0", 0, 10, &filter)
                .unwrap();
            assert_eq!(
                messages
                    .iter()
                    .map(|message| message.id)
                    .collect::<Vec<_>>(),
                want
            );
            assert!(!gap);
            assert_eq!(cursor, "5");
            assert!(!more);
        }
    }

    #[test]
    fn filtered_after_pages_windows_reports_more_and_detects_gaps() {
        let mut hub = setup(no_cooldown(), &["fox", "dog", "owl"]);
        for _ in 0..500 {
            hub.db_insert_room("all", "dog", "!fox-1", T0).unwrap();
        }
        for (room, sender, body) in [
            ("all", "dog", "!FOX,"),
            ("all", "owl", "!fox"),
            ("all", "dog", "fox"),
            ("team", "dog", "!fox"),
            ("all", "dog", "!@fox"),
            ("all", "dog", "later"),
        ] {
            hub.db_insert_room(room, sender, body, T0).unwrap();
        }
        hub.db_insert_pm("dog", &["fox".into()], "FOX?", T0)
            .unwrap();
        let filter = EventFilter {
            sender: "dog".into(),
            room: "all".into(),
            mention: Some(true),
            urgent: Some(true),
            ..Default::default()
        };
        for (after, want, cursor, more, gap) in [
            ("", Vec::new(), "507", false, false),
            ("invalid", Vec::new(), "507", false, true),
            ("0", Vec::new(), "500", true, false),
            ("500", vec!["room dog: !FOX,"], "504", true, false),
            ("504", vec!["room dog: !@fox"], "507", false, false),
        ] {
            let (got, got_gap, got_cursor, got_more) = hub
                .filtered_after("fox", "room", after, 0, 1, &filter)
                .unwrap();
            assert_eq!(lines(&got), want, "after {after}");
            assert_eq!(
                (got_cursor.as_str(), got_more, got_gap),
                (cursor, more, gap),
                "after {after}"
            );
        }
        let filter_not = EventFilter {
            urgent: Some(false),
            mention: Some(false),
            ..Default::default()
        };
        let (got, gap, cursor, more) = hub
            .filtered_after("fox", "room", "500", 0, 1, &filter_not)
            .unwrap();
        assert_eq!(lines(&got), ["room dog: later"]);
        assert_eq!((gap, cursor.as_str(), more), (false, "507", false));
        hub.db
            .execute("DELETE FROM message WHERE id=502", [])
            .unwrap();
        add(&mut hub, 60_000);
        let (got, gap, cursor, more) = hub
            .filtered_after("fox", "room", "500", 1_000, 1, &filter)
            .unwrap();
        assert!(got.is_empty());
        assert!(gap);
        assert_eq!(cursor, "507");
        assert!(!more);
        let (pms, _, _, _) = hub
            .filtered_after(
                "fox",
                "pm",
                "506",
                0,
                1,
                &EventFilter {
                    mention: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(pms.len(), 1);
        assert_eq!(pms[0].body, "FOX?");
    }

    #[test]
    fn feed_after_pages_by_cursor_age_and_visibility_without_consuming() {
        let mut hub = setup(no_cooldown(), &["fox", "dog", "owl"]);
        hub.db_insert_pm("dog", &["fox".into()], "p1", T0).unwrap();
        hub.db_insert_room("all", "owl", "r2", T0 + 60_000).unwrap();
        hub.db_insert_pm("owl", &["fox".into(), "dog".into()], "p3", T0 + 120_000)
            .unwrap();
        hub.db_insert_room("all", "fox", "r4", T0 + 180_000)
            .unwrap();
        hub.db_insert_pm("dog", &["fox".into()], "p5", T0 + 240_000)
            .unwrap();
        hub.db_insert_room("all", "dog", "r6", T0 + 300_000)
            .unwrap();
        add(&mut hub, 10 * 60_000);
        for (kind, after, max_age, limit, want, truncated, cursor) in [
            ("pm", "", 0, 100, Vec::new(), false, "6"),
            ("pm", "0", 0, 100, vec!["p1", "p3", "p5"], false, "6"),
            ("pm", "3", 0, 100, vec!["p5"], false, "6"),
            ("room", "0", 0, 100, vec!["r2", "r6"], false, "6"),
            ("pm", "0", 0, 2, vec!["p1", "p3"], false, "3"),
            ("pm", "0", 7 * 60_000, 100, vec!["p5"], false, "6"),
            ("pm", "0", 7 * 60_000, 1, vec!["p5"], false, "5"),
            ("pm", "6", 0, 100, Vec::new(), false, "6"),
            ("pm", "99", 0, 100, Vec::new(), true, "6"),
            ("pm", "abc", 0, 100, Vec::new(), true, "6"),
            ("pm", "03", 0, 100, Vec::new(), true, "6"),
        ] {
            let (messages, got_truncated, got_cursor) =
                hub.after("fox", kind, after, max_age, limit).unwrap();
            assert_eq!(
                messages
                    .iter()
                    .map(|message| message.body.as_str())
                    .collect::<Vec<_>>(),
                want,
                "{kind} after {after}"
            );
            assert_eq!((got_truncated, got_cursor.as_str()), (truncated, cursor));
        }
        let read = hub.read("fox", 0, 0).unwrap();
        assert_eq!(read[0].body, "p1");
        hub.db
            .execute("DELETE FROM message WHERE id IN (1,2)", [])
            .unwrap();
        for (after, want, truncated) in [
            ("0", vec!["p3", "p5"], true),
            ("1", vec!["p3", "p5"], true),
            ("2", vec!["p3", "p5"], false),
        ] {
            let (messages, got_truncated, _) = hub.after("fox", "pm", after, 0, 100).unwrap();
            assert_eq!(
                messages
                    .iter()
                    .map(|message| message.body.as_str())
                    .collect::<Vec<_>>(),
                want
            );
            assert_eq!(got_truncated, truncated, "after {after}");
        }
    }

    #[test]
    fn who_lists_room_members_and_rooms_in_order() {
        let mut hub = setup(no_cooldown(), &["alice", "bob", "cat"]);
        enter(&mut hub, "alice", &["#all", "#team"]);
        enter(&mut hub, "bob", &["#team"]);
        enter(&mut hub, "cat", &["#all", "#ops"]);
        for (prefix, want) in [
            ("#team", vec!["alice", "bob"]),
            (" #TEAM ", vec!["alice", "bob"]),
            ("#all", vec!["alice", "cat"]),
            ("#", vec!["#all 2", "#team 2", "#ops 1"]),
            ("#t", Vec::new()),
            ("#nosuch", Vec::new()),
            ("#bad!", Vec::new()),
        ] {
            let (got, _) = hub.who(prefix).unwrap();
            assert_eq!(
                got.iter()
                    .map(|seen| seen.name.as_str())
                    .collect::<Vec<_>>(),
                want,
                "who {prefix}"
            );
        }
        add(&mut hub, 25 * 3_600_000);
        let (got, _) = hub.who("#").unwrap();
        assert!(got.is_empty());
    }

    #[test]
    fn send_once_reconciles_retries_detects_conflicts_and_respects_budget() {
        let mut hub = setup(no_cooldown(), &["fox", "owl"]);
        let text = "v=1 kind=ask id=a corr=build | ready?";
        let mut receipt = SendReceipt {
            scope: "session".into(),
            key: "a".into(),
            ..Default::default()
        };
        hub.send_once("fox", &strings(&["#team"]), text, &mut receipt)
            .unwrap();
        assert!(receipt.message_id > 0);
        assert_eq!(receipt.accepted, T0);
        let first_id = receipt.message_id;
        let mut retry = SendReceipt {
            scope: "session".into(),
            key: "a".into(),
            ..Default::default()
        };
        hub.send_once("fox", &strings(&["#team"]), text, &mut retry)
            .unwrap();
        assert_eq!(retry.message_id, first_id);
        assert_eq!(hub.db_room_tail("team", 10, 0).unwrap().len(), 1);
        let mut conflict = SendReceipt {
            scope: "session".into(),
            key: "a".into(),
            ..Default::default()
        };
        assert_eq!(
            hub.send_once(
                "fox",
                &strings(&["#team"]),
                "v=1 kind=ask id=a corr=build | changed",
                &mut conflict,
            ),
            Err("conflicting update".into())
        );
        assert_eq!(
            hub.send_once("fox", &strings(&["#team"]), "plain text", &mut conflict),
            Err("bad message metadata".into())
        );

        assert!(!hub.send("fox", &[], "!first").unwrap());
        assert!(hub.charged);
        hub.charged = false;
        assert_eq!(hub.send("fox", &[], "!"), Err("empty".into()));
        assert!(!hub.charged, "a failed send releases its reservation");
        hub.budget_exhausted = true;
        assert_eq!(
            hub.send("fox", &strings(&["#other"]), "no budget"),
            Err("send budget exhausted".into())
        );
        assert!(
            !hub.db_rooms("fox")
                .unwrap()
                .iter()
                .any(|(room, _)| room == "other")
        );
        assert!(hub.budget_denied);
    }

    #[test]
    fn send_reservation_lifecycle_matches_commit_and_refund_rules() {
        let mut hub = setup(no_cooldown(), &["fox", "owl"]);
        assert!(!hub.charged);
        assert_eq!(
            hub.send("fox", &strings(&["unknown"]), "invalid"),
            Err("unknown: unknown".into())
        );
        assert!(!hub.charged, "validation happens before reservation");

        hub.send("fox", &[], "!first").unwrap();
        assert!(hub.charged, "a successful room send commits");
        hub.charged = false;
        assert_eq!(hub.send("fox", &[], "!"), Err("empty".into()));
        assert!(!hub.charged, "a failed send refunds");

        hub.send("fox", &strings(&["owl"]), "private").unwrap();
        assert!(hub.charged, "a successful private send commits");
        hub.charged = false;
        hub.set_topic("fox", "", "goal").unwrap();
        assert!(
            hub.charged,
            "a nonempty topic uses its room line's reservation"
        );
        hub.charged = false;
        hub.set_topic("fox", "", "").unwrap();
        assert!(hub.charged, "clearing a topic reserves explicitly");
        hub.charged = false;

        let text = "v=1 kind=ask id=a corr=build | ready?";
        let mut receipt = SendReceipt {
            scope: "session".into(),
            key: "a".into(),
            ..Default::default()
        };
        hub.send_once("fox", &strings(&["#team"]), text, &mut receipt)
            .unwrap();
        assert!(hub.charged, "a first structured send commits");
        let first_id = receipt.message_id;
        hub.charged = false;
        let mut retry = SendReceipt {
            scope: "session".into(),
            key: "a".into(),
            ..Default::default()
        };
        hub.send_once("fox", &strings(&["#team"]), text, &mut retry)
            .unwrap();
        assert_eq!(retry.message_id, first_id);
        assert!(!hub.charged, "a reconciled retry does not reserve again");

        hub.set_topic("fox", "", "goal two").unwrap();
        assert!(hub.charged);
        hub.charged = false;
        hub.budget_exhausted = true;
        assert_eq!(
            hub.send("fox", &strings(&["#other"]), "no budget"),
            Err("send budget exhausted".into())
        );
        assert!(
            !hub.db_rooms("fox")
                .unwrap()
                .iter()
                .any(|(room, _)| room == "other")
        );
        assert_eq!(
            hub.set_topic("fox", "", ""),
            Err("send budget exhausted".into())
        );
        assert_eq!(hub.topic("fox", "").unwrap().text, "goal two");
        assert!(hub.budget_denied);
        hub.budget_exhausted = false;

        hub.db
            .execute_batch(
                "CREATE TRIGGER fail_topic_clear BEFORE DELETE ON room_topic BEGIN
                   SELECT RAISE(FAIL, 'clear fail');
                 END",
            )
            .unwrap();
        hub.charged = false;
        assert!(hub.set_topic("fox", "", "").is_err());
        assert!(
            !hub.charged,
            "a failed clear refunds its explicit reservation"
        );
        assert_eq!(hub.topic("fox", "").unwrap().text, "goal two");

        hub.db
            .execute_batch(
                "DROP TRIGGER fail_topic_clear;
                 DELETE FROM room_topic;
                 CREATE TRIGGER fail_topic_write BEFORE INSERT ON room_topic BEGIN
                   SELECT RAISE(FAIL, 'write fail');
                 END",
            )
            .unwrap();
        hub.charged = false;
        assert!(hub.set_topic("fox", "", "goal three").is_err());
        assert!(
            hub.charged,
            "a nonempty topic keeps the reservation its successful room send committed"
        );
    }

    #[test]
    fn multi_recipient_private_send_is_one_message_and_zero_cooldown_never_refuses() {
        let mut hub = setup(Settings::default(), &["alice", "bob", "carol"]);
        hub.send("alice", &strings(&["bob", "Carol", "bob"]), "hi")
            .unwrap();
        let count: i64 = hub
            .db
            .query_row("SELECT count(*) FROM message WHERE kind='pm'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 1);
        let deliveries: i64 = hub
            .db
            .query_row("SELECT count(*) FROM delivery", [], |row| row.get(0))
            .unwrap();
        assert_eq!(deliveries, 2);

        let mut hub = setup(no_cooldown(), &["alice"]);
        for index in 0..5 {
            hub.send("alice", &[], &index.to_string()).unwrap();
        }
    }

    #[test]
    fn hook_skipped_notices_follow_the_exact_room_count_rules() {
        for (others, own, pruned, want) in [
            (
                7,
                0,
                0,
                vec![
                    "room: 4 earlier lines skipped",
                    "room bob: r5",
                    "room bob: r6",
                    "room bob: r7",
                ],
            ),
            (
                3,
                0,
                0,
                vec!["room bob: r1", "room bob: r2", "room bob: r3"],
            ),
            (2, 0, 0, vec!["room bob: r1", "room bob: r2"]),
            (
                4,
                5,
                0,
                vec![
                    "room: 1 earlier line skipped",
                    "room bob: r2",
                    "room bob: r3",
                    "room bob: r4",
                ],
            ),
            (
                7,
                0,
                2,
                vec![
                    "room: 2 earlier lines skipped",
                    "room bob: r5",
                    "room bob: r6",
                    "room bob: r7",
                ],
            ),
        ] {
            let mut settings = no_cooldown();
            settings.check_room_every = 1;
            settings.max_room_lines = 3;
            let mut hub = setup(settings, &["alice", "bob"]);
            for index in 0..own {
                hub.send("alice", &[], &format!("a{}", index + 1)).unwrap();
            }
            let mut ids = Vec::new();
            for index in 0..others {
                hub.send("bob", &[], &format!("r{}", index + 1)).unwrap();
                let id: i64 = hub
                    .db
                    .query_row("SELECT max(id) FROM message", [], |row| row.get(0))
                    .unwrap();
                ids.push(id);
            }
            if pruned > 0 {
                hub.db
                    .execute(
                        "DELETE FROM message WHERE id IN (?, ?)",
                        rusqlite::params![ids[0], ids[pruned - 1]],
                    )
                    .unwrap();
            }
            assert_eq!(lines(&hub.hook_event("alice", false).unwrap()), want);
        }
    }

    #[test]
    fn private_checks_wait_for_the_configured_event_count() {
        let mut settings = no_cooldown();
        settings.check_private_every = 3;
        let mut hub = setup(settings, &["alice", "bob"]);
        hub.send("bob", &strings(&["alice"]), "pm1").unwrap();
        for _ in 0..2 {
            assert!(hub.hook_event("alice", false).unwrap().is_empty());
        }
        assert_eq!(
            lines(&hub.hook_event("alice", false).unwrap()),
            ["pm bob: pm1"]
        );
    }

    #[test]
    fn read_after_hook_shows_room_history_but_not_consumed_private_mail() {
        let mut settings = no_cooldown();
        settings.check_room_every = 1;
        let mut hub = setup(settings, &["alice", "bob"]);
        hub.send("bob", &strings(&["alice"]), "pm1").unwrap();
        hub.send("bob", &[], "room1").unwrap();
        assert_eq!(hub.hook_event("alice", false).unwrap().len(), 2);
        assert_eq!(
            lines(&hub.read("alice", 0, 0).unwrap()),
            ["room bob: room1"]
        );
        assert!(hub.hook_event("", true).unwrap().is_empty());
    }

    #[test]
    fn reload_changes_limits_immediately() {
        let mut hub = setup(no_cooldown(), &["alice"]);
        let mut settings = no_cooldown();
        settings.max_public_len = 3;
        hub.reload(settings);
        assert_eq!(hub.send("alice", &[], "four"), Err("too long 4/3".into()));
    }

    #[test]
    fn hook_cursors_survive_chat_state_restart_and_same_name_rebind() {
        let mut settings = no_cooldown();
        settings.check_room_every = 1;
        let mut hub = setup(settings, &["alice", "bob"]);
        hub.send("bob", &[], "before restart").unwrap();
        assert_eq!(hub.hook_event("alice", false).unwrap().len(), 1);
        hub.chat = ChatState::default();
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
        hub.send("bob", &[], "after restart").unwrap();
        assert_eq!(
            lines(&hub.hook_event("alice", false).unwrap()),
            ["room bob: after restart"]
        );

        let seat = hub.seat_of("alice").unwrap();
        assert_eq!(hub.set_name("alice", &seat, None).unwrap().0, "alice");
        assert!(hub.hook_event("alice", false).unwrap().is_empty());
    }

    #[test]
    fn roster_pages_are_bounded_ordered_and_validated() {
        let mut hub = setup(no_cooldown(), &[]);
        for index in 0..60 {
            hub.set_name(&format!("agent{index:02}"), &format!("seat{index}"), None)
                .unwrap();
            let seat = format!("seat{index}");
            let rooms = strings(&["#all", "#team"]);
            hub.set_name(&format!("agent{index:02}"), &seat, Some(&rooms))
                .unwrap();
        }
        let (first, more) = hub.roster_page("#team", 0).unwrap();
        assert_eq!(first.len(), 50);
        assert_eq!(more, 10);
        let (second, more) = hub.roster_page("#team", 50).unwrap();
        assert_eq!(second.len(), 10);
        assert_eq!(more, 0);
        assert_eq!(hub.roster_page("#t", 0), Err("bad room".into()));
        assert_eq!(hub.roster_page("#team", -1), Err("bad room".into()));
    }
}
