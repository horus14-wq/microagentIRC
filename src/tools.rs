//! Expose the local chat tools and the optional paired-hub status catalogue.

use crate::core::{
    EventFilter, Hub, Message, SendReceipt, Session, Settings, Topic, check_doing, room_key,
    valid_room,
};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub(crate) const BAD_ARGUMENTS: &str = "bad arguments";
pub(crate) const NOTHING_NEW: &str = "nothing new";
pub(crate) const NOBODY_YET: &str = "nobody yet";
pub(crate) const SENT: &str = "sent";
pub(crate) const SENT_DEMOTED: &str = "sent, not urgent: one urgent line per 10 minutes";
pub(crate) const TOPIC_SET: &str = "topic set";
pub(crate) const TOPIC_CLEARED: &str = "topic cleared";
pub(crate) const TOPIC_FOR_ROOM: &str = "topic is for the room";
pub(crate) const READ_ONLY: &str = "read only";
pub(crate) const ROOM_NOT_ALLOWED: &str = "room not allowed";
pub(crate) const NOT_ALLOWED: &str = "not allowed: ";
pub(crate) const ERR_NO_NAME: &str = "no name: call irc_name";
pub(crate) const ERR_ENVELOPE: &str = "bad message metadata";

/// Chat, feed and roster operations used by the tools and MCP resources.
///
/// The production implementation forwards to the synchronous inherent methods on
/// [`Hub`]. Tests use small fakes, preserving the Go package's unit-test boundaries.
pub(crate) trait Backend {
    /// Queue one private DM from the effective named session, if explicitly enabled.
    fn queue_dm(
        &mut self,
        _session: &Session,
        _target: &str,
        _text: &str,
    ) -> Result<String, String> {
        Err("federation disabled".into())
    }

    /// Look up a private outcome without revealing another sender's identifiers.
    fn dm_status(&mut self, _session: &Session, _id: &str) -> Result<String, String> {
        Err("unknown message".into())
    }

    /// Sets or confirms an agent name and optionally replaces its rooms.
    fn set_name(
        &mut self,
        _want: &str,
        _seat: &str,
        _rooms: Option<&[String]>,
    ) -> Result<(String, Vec<String>), String> {
        Err("internal error".into())
    }

    /// Stores an agent status, returning the stored form.
    fn set_doing(&mut self, _name: &str, _doing: &str) -> Result<String, String> {
        Err("internal error".into())
    }

    /// Sends ordinary text and reports whether urgent marking was demoted.
    fn send(&mut self, _from: &str, _to: &[String], _text: &str) -> Result<bool, String> {
        Err("internal error".into())
    }

    /// Sends a structured message once under its receipt key.
    fn send_once(
        &mut self,
        _from: &str,
        _to: &[String],
        _text: &str,
        _receipt: &mut SendReceipt,
    ) -> Result<(), String> {
        Err(ERR_ENVELOPE.into())
    }

    /// Reports whether this backend accepts structured sends.
    fn structured_supported(&self) -> bool {
        false
    }

    /// Reads private and room delivery for an agent.
    fn read(&mut self, _name: &str, _n: i64, _skip: i64) -> Result<Vec<Message>, String> {
        Err("internal error".into())
    }

    /// Reads a room topic as one agent sees it.
    fn topic(&mut self, _name: &str, _room: &str) -> Result<Topic, String> {
        Err("internal error".into())
    }

    /// Sets or clears a room topic.
    fn set_topic(&mut self, _from: &str, _room: &str, _text: &str) -> Result<String, String> {
        Err("internal error".into())
    }

    /// Lists recently seen agents or rooms selected by prefix.
    fn who(&mut self, _prefix: &str) -> Result<(Vec<crate::core::Seen>, i64), String> {
        Err("internal error".into())
    }

    /// Reads one page of a room roster.
    fn roster_page(
        &mut self,
        _room: &str,
        _offset: i64,
    ) -> Result<(Vec<crate::core::Seen>, i64), String> {
        Err("internal error".into())
    }

    /// Reads an unfiltered event page without marking delivery.
    fn after(
        &mut self,
        _name: &str,
        _kind: &str,
        _after: &str,
        _max_age: i64,
        _limit: i64,
    ) -> Result<(Vec<Message>, bool, String), String> {
        Err("internal error".into())
    }

    /// Reads a filtered event page without marking delivery.
    fn filtered_after(
        &mut self,
        _name: &str,
        _kind: &str,
        _after: &str,
        _max_age: i64,
        _limit: i64,
        _filter: &EventFilter,
    ) -> Result<(Vec<Message>, bool, String, bool), String> {
        Err("internal error".into())
    }

    /// Returns the settings snapshot in force for this request.
    fn settings(&self) -> Settings {
        Settings::default()
    }

    /// Returns the request clock in Unix milliseconds.
    fn now(&self) -> i64 {
        crate::core::now_ms()
    }

    /// Records a policy denial in the surrounding request audit.
    fn record_denial(&mut self) {}
}

impl Backend for Hub {
    fn queue_dm(&mut self, session: &Session, target: &str, text: &str) -> Result<String, String> {
        crate::federation::send::queue(self, session, target, text)
    }

    fn dm_status(&mut self, session: &Session, id: &str) -> Result<String, String> {
        crate::federation::send::lookup(self, session, id)
    }

    fn set_name(
        &mut self,
        want: &str,
        seat: &str,
        rooms: Option<&[String]>,
    ) -> Result<(String, Vec<String>), String> {
        Hub::set_name(self, want, seat, rooms)
    }

    fn set_doing(&mut self, name: &str, doing: &str) -> Result<String, String> {
        Hub::set_doing(self, name, doing)
    }

    fn send(&mut self, from: &str, to: &[String], text: &str) -> Result<bool, String> {
        Hub::send(self, from, to, text)
    }

    fn send_once(
        &mut self,
        from: &str,
        to: &[String],
        text: &str,
        receipt: &mut SendReceipt,
    ) -> Result<(), String> {
        Hub::send_once(self, from, to, text, receipt)
    }

    fn structured_supported(&self) -> bool {
        true
    }

    fn read(&mut self, name: &str, n: i64, skip: i64) -> Result<Vec<Message>, String> {
        Hub::read(self, name, n, skip)
    }

    fn topic(&mut self, name: &str, room: &str) -> Result<Topic, String> {
        Hub::topic(self, name, room)
    }

    fn set_topic(&mut self, from: &str, room: &str, text: &str) -> Result<String, String> {
        Hub::set_topic(self, from, room, text)
    }

    fn who(&mut self, prefix: &str) -> Result<(Vec<crate::core::Seen>, i64), String> {
        Hub::who(self, prefix)
    }

    fn roster_page(
        &mut self,
        room: &str,
        offset: i64,
    ) -> Result<(Vec<crate::core::Seen>, i64), String> {
        Hub::roster_page(self, room, offset)
    }

    fn after(
        &mut self,
        name: &str,
        kind: &str,
        after: &str,
        max_age: i64,
        limit: i64,
    ) -> Result<(Vec<Message>, bool, String), String> {
        Hub::after(self, name, kind, after, max_age, limit)
    }

    fn filtered_after(
        &mut self,
        name: &str,
        kind: &str,
        after: &str,
        max_age: i64,
        limit: i64,
        filter: &EventFilter,
    ) -> Result<(Vec<Message>, bool, String, bool), String> {
        Hub::filtered_after(self, name, kind, after, max_age, limit, filter)
    }

    fn settings(&self) -> Settings {
        self.settings.clone()
    }

    fn now(&self) -> i64 {
        self.now
    }

    fn record_denial(&mut self) {
        self.denied = true;
    }
}

/// The outcome of one tool call, before MCP wraps it in a JSON-RPC result.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ToolResult {
    /// Bare text shown to legacy and modern clients.
    pub text: String,
    /// Whether the call failed as a tool result rather than a protocol error.
    pub is_error: bool,
    /// Deliberately exposed typed fields for modern clients.
    pub structured: Option<BTreeMap<String, Value>>,
}

/// One static tool catalogue entry.
#[derive(Clone, Copy)]
pub(crate) struct Tool {
    /// Stable wire name.
    pub name: &'static str,
    /// Stable wire description.
    pub description: &'static str,
    /// Compact JSON input schema.
    pub input_schema: &'static str,
    /// Synchronous implementation.
    pub call: fn(&mut dyn Backend, &mut Session, &[u8]) -> ToolResult,
}

/// Returns the four tools in their stable catalogue order.
pub(crate) fn all() -> Vec<Tool> {
    vec![
        Tool {
            name: "irc_name",
            description: "Set your chat name, or omit name to get one; doing: your one-line status; rooms: \"#a,#b\" you hear.",
            input_schema: r#"{"type":"object","properties":{"name":{"type":"string"},"doing":{"type":"string"},"rooms":{"type":"string"}}}"#,
            call: irc_name,
        },
        Tool {
            name: "irc_send",
            description: "Send to the room, to=\"#team\" (joins it), or privately: to=\"a,b\"; topic:true also sets the room topic.",
            input_schema: r#"{"type":"object","properties":{"text":{"type":"string"},"to":{"type":"string"},"topic":{"type":"boolean"}},"required":["text"]}"#,
            call: irc_send,
        },
        Tool {
            name: "irc_read",
            description: "Unread private messages and the last n room lines, ending skip lines before the newest.",
            input_schema: r#"{"type":"object","properties":{"n":{"type":"integer"},"skip":{"type":"integer"}}}"#,
            call: irc_read,
        },
        Tool {
            name: "irc_who",
            description: "Names seen recently, one per line, with status; prefix filters; \"#team\" lists a room, \"#\" the rooms.",
            input_schema: r#"{"type":"object","properties":{"prefix":{"type":"string"}}}"#,
            call: irc_who,
        },
    ]
}

/// Extend an explicitly configured hub's catalogue without changing the ordinary four tools.
pub(crate) fn federated() -> Vec<Tool> {
    let mut tools = all();
    tools[1].description = "Send locally, or queue private plain text to one agent@alias on a paired hub. Both hub operators can read it.";
    tools.push(Tool {
        name: "irc_dm_status",
        description: "Check one DM you queued. Accepted means stored at the other hub, not read.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string","pattern":"^[0-9a-f]{32}$"}},"required":["id"],"additionalProperties":false}"#,
        call: irc_dm_status,
    });
    tools
}

fn irc_dm_status(backend: &mut dyn Backend, sess: &mut Session, args: &[u8]) -> ToolResult {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Query {
        id: String,
    }
    let Ok(Query { id }) = serde_json::from_slice(args) else {
        return fail(BAD_ARGUMENTS);
    };
    match backend.dm_status(sess, &id) {
        Ok(state) => {
            let mut fields = outcome_fields(&state);
            fields.insert("federationMessageId".into(), Value::String(id));
            structured(state, fields)
        }
        Err(error) => fail(&error),
    }
}

fn irc_name(backend: &mut dyn Backend, sess: &mut Session, args: &[u8]) -> ToolResult {
    let Some(object) = parse_object(args) else {
        return fail(BAD_ARGUMENTS);
    };
    let Some(name_in) = optional_string(&object, "name") else {
        return fail(BAD_ARGUMENTS);
    };
    let Some(doing_in) = optional_string(&object, "doing") else {
        return fail(BAD_ARGUMENTS);
    };
    let Some(rooms_in) = optional_string(&object, "rooms") else {
        return fail(BAD_ARGUMENTS);
    };

    let rooms = rooms_in.as_ref().map(|rooms| recipients(rooms));
    let mut doing = String::new();
    if let Some(raw) = &doing_in {
        match check_doing(raw) {
            Ok(checked) => doing = checked,
            Err(err) => return fail(&err),
        }
    }

    let (name, heard, result, named) = take_name(
        backend,
        sess,
        name_in.as_deref(),
        doing_in.is_some(),
        rooms.as_deref(),
    );
    if !named {
        return result;
    }
    let mut you = format!("you are {name}");
    let mut fields = BTreeMap::new();
    fields.insert("name".into(), Value::String(name.clone()));
    if let Some(heard) = heard
        && (heard.len() > 1 || (heard.len() == 1 && heard[0] != "#all"))
    {
        you.push_str(" in ");
        you.push_str(&heard.join(" "));
    }
    if doing_in.is_none() {
        return structured(you, fields);
    }
    if let Err(err) = backend.set_doing(&name, &doing) {
        return fail(&err);
    }
    if doing.is_empty() {
        return structured(you, fields);
    }
    structured(format!("{you}, doing: {doing}"), fields)
}

fn take_name(
    backend: &mut dyn Backend,
    sess: &mut Session,
    want_name: Option<&str>,
    keep_name: bool,
    rooms: Option<&[String]>,
) -> (String, Option<Vec<String>>, ToolResult, bool) {
    let mut want = want_name.unwrap_or_default().to_owned();
    if sess.acting {
        let trimmed = want.trim();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case(&sess.name) {
            return (String::new(), None, fail("name taken"), false);
        }
        let Some(rooms) = rooms else {
            return (sess.name.clone(), None, ToolResult::default(), true);
        };
        return match backend.set_name(&sess.name, "", Some(rooms)) {
            Ok((_, heard)) => (sess.name.clone(), Some(heard), ToolResult::default(), true),
            Err(err) => (String::new(), None, fail(&err), false),
        };
    }

    let trimmed = want.trim();
    if !trimmed.is_empty() && sess.held_by_other.contains(&trimmed.to_lowercase()) {
        return (String::new(), None, fail("name taken"), false);
    }
    if want_name.is_none() && keep_name && !sess.name.is_empty() {
        if rooms.is_none() {
            return (sess.name.clone(), None, ToolResult::default(), true);
        }
        want = sess.name.clone();
    }
    match backend.set_name(&want, &sess.seat, rooms) {
        Ok((name, heard)) => {
            sess.name = name.clone();
            (name, Some(heard), ToolResult::default(), true)
        }
        Err(err) => (String::new(), None, fail(&err), false),
    }
}

fn irc_send(backend: &mut dyn Backend, sess: &mut Session, args: &[u8]) -> ToolResult {
    let Some(object) = parse_object(args) else {
        return fail(BAD_ARGUMENTS);
    };
    let Some(text_in) = optional_string(&object, "text") else {
        return fail(BAD_ARGUMENTS);
    };
    let Some(to_in) = optional_string(&object, "to") else {
        return fail(BAD_ARGUMENTS);
    };
    let Some(topic) = optional_bool(&object, "topic") else {
        return fail(BAD_ARGUMENTS);
    };
    let text = text_in.unwrap_or_default();
    let to = to_in.as_deref().map(recipients).unwrap_or_default();

    if let refused @ Some(_) = limited(&sess.limit, &to, topic) {
        return fail(refused.as_deref().unwrap_or_default());
    }
    if let Some(refused) = policy_limited(sess.limit.policy.as_ref(), &to, topic) {
        backend.record_denial();
        return fail(&refused);
    }

    if to.iter().any(|target| target.contains('@')) {
        if sess.envelope.is_some() {
            return fail(ERR_ENVELOPE);
        }
        if topic
            || to.len() != 1
            || to[0].starts_with('#')
            || to_in.as_deref().is_none_or(|s| s.trim() != to[0])
        {
            return fail("bad recipients");
        }
        return match backend.queue_dm(sess, &to[0], &text) {
            Ok(id) => {
                let mut fields = outcome_fields("queued");
                fields.insert("federationMessageId".into(), Value::String(id.clone()));
                structured(format!("queued {id}"), fields)
            }
            Err(error) => fail(&error),
        };
    }

    if let Some(envelope) = sess.envelope.clone() {
        let line = envelope.render(&text);
        if !backend.structured_supported() || topic || line.is_err() || sess.send_scope.is_empty() {
            return fail(ERR_ENVELOPE);
        }
        let line = line.unwrap_or_default();
        let mut receipt = SendReceipt {
            scope: sess.send_scope.clone(),
            key: envelope.id.clone(),
            ..Default::default()
        };
        if let Err(err) = backend.send_once(&sess.name, &to, &line, &mut receipt) {
            return fail(&err);
        }
        let mut fields = BTreeMap::new();
        fields.insert("outcome".into(), Value::String("sent".into()));
        fields.insert(
            "message".into(),
            serde_json::to_value(&envelope).unwrap_or(Value::Null),
        );
        fields.insert("messageId".into(), Value::from(receipt.message_id));
        fields.insert("acceptedAt".into(), Value::from(receipt.accepted));
        return structured(SENT, fields);
    }

    if topic {
        let room = if to.len() == 1 && to[0].starts_with('#') {
            to[0].as_str()
        } else if to.is_empty() {
            ""
        } else {
            return fail(TOPIC_FOR_ROOM);
        };
        return match backend.set_topic(&sess.name, room, &text) {
            Ok(topic) if topic.is_empty() => {
                structured(TOPIC_CLEARED, outcome_fields("topic_cleared"))
            }
            Ok(_) => structured(TOPIC_SET, outcome_fields("topic_set")),
            Err(err) => fail(&err),
        };
    }

    match backend.send(&sess.name, &to, &text) {
        Ok(true) => structured(SENT_DEMOTED, outcome_fields("sent_demoted")),
        Ok(false) => structured(SENT, outcome_fields("sent")),
        Err(err) => fail(&err),
    }
}

fn outcome_fields(outcome: &str) -> BTreeMap<String, Value> {
    BTreeMap::from([("outcome".into(), Value::String(outcome.into()))])
}

/// Decode the room window before either ordinary or protected delivery can
/// move a cursor or reserve private mail. Null fields use the defaults.
pub(crate) fn read_window(object: &Map<String, Value>) -> Option<(i64, i64)> {
    let n = optional_i64(object, "n")?.unwrap_or(0);
    let skip = optional_i64(object, "skip")?.unwrap_or(0).max(0);
    Some((n, skip))
}

fn irc_read(backend: &mut dyn Backend, sess: &mut Session, args: &[u8]) -> ToolResult {
    let Some(object) = parse_object(args) else {
        return fail(BAD_ARGUMENTS);
    };
    let Some((n, skip)) = read_window(&object) else {
        return fail(BAD_ARGUMENTS);
    };
    let msgs = match backend.read(&sess.name, n, skip) {
        Ok(msgs) => msgs,
        Err(err) => return fail(&err),
    };
    if msgs.is_empty() {
        return structured(
            NOTHING_NEW,
            BTreeMap::from([("lines".into(), Value::Array(vec![]))]),
        );
    }
    let lines: Vec<String> = msgs.iter().map(Message::line).collect();
    let text = lines.join("\n");
    let values = lines.into_iter().map(Value::String).collect();
    let mut fields = BTreeMap::from([("lines".into(), Value::Array(values))]);
    let origins: Vec<Value> = msgs
        .iter()
        .enumerate()
        .filter_map(|(index, message)| {
            message.origin.as_ref().map(|origin| {
                serde_json::json!({
                    "index":index, "hubId":origin.hub_id, "handle":origin.handle,
                })
            })
        })
        .collect();
    if !origins.is_empty() {
        fields.insert("origins".into(), Value::Array(origins));
    }
    structured(text, fields)
}

fn irc_who(backend: &mut dyn Backend, sess: &mut Session, args: &[u8]) -> ToolResult {
    let Some(object) = parse_object(args) else {
        return fail(BAD_ARGUMENTS);
    };
    let Some(prefix) = optional_string(&object, "prefix") else {
        return fail(BAD_ARGUMENTS);
    };
    let prefix = prefix.unwrap_or_default();
    let (seen, more) = match backend.who(&prefix) {
        Ok(value) => value,
        Err(err) => return fail(&err),
    };
    let room = if prefix.starts_with('#') {
        prefix.as_str()
    } else {
        ""
    };
    let topic = match backend.topic(&sess.name, room) {
        Ok(topic) => topic,
        Err(err) => return fail(&err),
    };

    let mut lines = Vec::with_capacity(seen.len() + 2);
    if !topic.text.is_empty() {
        let mut message = topic.message();
        message.room = room_key(room);
        lines.push(message.line());
    }
    if seen.is_empty() {
        lines.push(NOBODY_YET.into());
    }
    for entry in &seen {
        lines.push(who_line(entry));
    }
    if more > 0 {
        lines.push(format!("+{more} more"));
    }

    let entries: Vec<Value> = seen
        .iter()
        .map(|entry| {
            Value::Object(Map::from_iter([
                ("age_seconds".into(), Value::from(entry.age.max(0) / 1000)),
                ("doing".into(), Value::String(entry.doing.clone())),
                ("name".into(), Value::String(entry.name.clone())),
            ]))
        })
        .collect();
    let mut fields = BTreeMap::new();
    fields.insert(
        "lines".into(),
        Value::Array(lines.iter().cloned().map(Value::String).collect()),
    );
    fields.insert("entries".into(), Value::Array(entries));
    fields.insert("more".into(), Value::from(more));
    if !topic.text.is_empty() && topic.at != 0 {
        fields.insert(
            "topic_timestamp".into(),
            Value::String(format_rfc3339_nano_ms(topic.at)),
        );
    }
    if prefix.trim() == "#" {
        let rooms: Vec<Value> = seen
            .iter()
            .filter_map(|entry| {
                let (name, count) = entry.name.split_once(' ')?;
                let members = count.parse::<i64>().ok().filter(|n| *n >= 0)?;
                valid_room(name).then(|| {
                    Value::Object(Map::from_iter([
                        ("members".into(), Value::from(members)),
                        ("name".into(), Value::String(name.into())),
                    ]))
                })
            })
            .collect();
        fields.insert("rooms".into(), Value::Array(rooms));
    }
    structured(lines.join("\n"), fields)
}

/// Renders one roster entry with status age in minutes, hours or days.
pub(crate) fn who_line(entry: &crate::core::Seen) -> String {
    if entry.doing.is_empty() {
        return entry.name.clone();
    }
    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 3_600_000;
    const DAY: i64 = 86_400_000;
    let age = if entry.age < HOUR {
        format!("{}m", entry.age / MINUTE)
    } else if entry.age < 48 * HOUR {
        format!("{}h", entry.age / HOUR)
    } else {
        format!("{}d", entry.age / DAY)
    };
    format!("{} ({}, {})", entry.name, entry.doing, age)
}

fn parse_object(args: &[u8]) -> Option<Map<String, Value>> {
    let trimmed = trim_ascii(args);
    if trimmed.is_empty() || trimmed == b"null" {
        return Some(Map::new());
    }
    if trimmed.first() != Some(&b'{') {
        return None;
    }
    match serde_json::from_slice::<Value>(trimmed) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

fn field<'a>(object: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    object.get(name).or_else(|| {
        object
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    })
}

fn optional_string(object: &Map<String, Value>, name: &str) -> Option<Option<String>> {
    match field(object, name) {
        None | Some(Value::Null) => Some(None),
        Some(Value::String(s)) => Some(Some(s.clone())),
        _ => None,
    }
}

fn optional_bool(object: &Map<String, Value>, name: &str) -> Option<bool> {
    match field(object, name) {
        None | Some(Value::Null) => Some(false),
        Some(Value::Bool(value)) => Some(*value),
        _ => None,
    }
}

fn optional_i64(object: &Map<String, Value>, name: &str) -> Option<Option<i64>> {
    match field(object, name) {
        None | Some(Value::Null) => Some(None),
        Some(Value::Number(n)) => n.as_i64().map(Some),
        _ => None,
    }
}

/// Splits recipients on commas and ASCII whitespace, dropping empty parts.
pub(crate) fn recipients(to: &str) -> Vec<String> {
    to.split([',', ' ', '\t', '\n', '\r'])
        .filter(|part| !part.is_empty())
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(crate) fn limited(
    limit: &crate::core::SendLimit,
    to: &[String],
    topic: bool,
) -> Option<String> {
    if limit.read_only {
        return Some(READ_ONLY.into());
    }
    if !limit.to.is_empty() {
        if topic || to.is_empty() || to.iter().any(|recipient| recipient.starts_with('#')) {
            return Some(ROOM_NOT_ALLOWED.into());
        }
        let refused: Vec<&str> = to
            .iter()
            .filter(|name| {
                !limit
                    .to
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(name))
            })
            .map(String::as_str)
            .collect();
        if !refused.is_empty() {
            return Some(format!("{NOT_ALLOWED}{}", refused.join(",")));
        }
    }
    None
}

pub(crate) fn policy_limited(
    policy: Option<&crate::core::MachinePolicy>,
    to: &[String],
    topic: bool,
) -> Option<String> {
    let policy = policy?;
    let is_room = to.is_empty() || (to.len() == 1 && to[0].starts_with('#'));
    if is_room || topic {
        let room = if to.len() == 1 && to[0].starts_with('#') {
            room_key(&to[0])
        } else {
            "all".into()
        };
        if !policy.can_send_rooms() || !policy.allows_room(&room) {
            return Some(ROOM_NOT_ALLOWED.into());
        }
        return None;
    }
    if !policy.can_send_private() {
        return Some("pm off".into());
    }
    let mut seen = std::collections::HashSet::new();
    let mut unique = 0_i64;
    let mut refused = Vec::new();
    for name in to {
        if !seen.insert(name.to_lowercase()) {
            continue;
        }
        unique += 1;
        if !policy.allows_recipient(name) {
            refused.push(name.as_str());
        }
    }
    let mut max_recipients = policy.max_recipients;
    if max_recipients <= 0 || max_recipients > 16 {
        max_recipients = 16;
    }
    if unique > max_recipients {
        return Some(format!("too many recipients (max {max_recipients})"));
    }
    if !refused.is_empty() {
        return Some(format!("{NOT_ALLOWED}{}", refused.join(",")));
    }
    None
}

fn structured(text: impl Into<String>, fields: BTreeMap<String, Value>) -> ToolResult {
    ToolResult {
        text: text.into(),
        is_error: false,
        structured: Some(fields),
    }
}

pub(crate) fn fail(text: &str) -> ToolResult {
    let text = if text.is_empty() { "error" } else { text };
    let mut result = ToolResult {
        text: text.into(),
        is_error: true,
        structured: None,
    };
    if let Some(rest) = text.strip_prefix("cooldown ") {
        let field = rest.split(':').next().unwrap_or_default();
        if let Some(seconds) = field
            .strip_suffix('s')
            .and_then(|digits| digits.parse::<u64>().ok())
        {
            result.structured = Some(BTreeMap::from([
                ("cooldown_seconds".into(), Value::from(seconds)),
                ("error".into(), Value::String(text.into())),
            ]));
        }
    }
    result
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(start, |pos| pos + 1);
    &bytes[start..end]
}

/// Formats Unix milliseconds as Go's RFC3339Nano in UTC.
pub(crate) fn format_rfc3339_nano_ms(ms: i64) -> String {
    crate::core::rfc3339_ms(ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Envelope, Hub, MachinePolicy, SendLimit, Session, Settings};
    use serde_json::Value;

    fn settings() -> Settings {
        Settings {
            private_cooldown_s: 0,
            public_cooldown_s: 0,
            ..Default::default()
        }
    }

    fn hub(names: &[&str]) -> Hub {
        let mut hub = Hub::open_memory(settings()).unwrap();
        hub.now = 1_700_000_000_000;
        for (index, name) in names.iter().enumerate() {
            hub.set_name(name, &format!("seat{index}"), None).unwrap();
        }
        hub
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn call(hub: &mut Hub, sess: &mut Session, name: &str, args: &str) -> ToolResult {
        let tool = all().into_iter().find(|tool| tool.name == name).unwrap();
        (tool.call)(hub, sess, args.as_bytes())
    }

    fn named_session(name: &str) -> Session {
        Session {
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn tool_catalogue_is_byte_stable() {
        let server = crate::mcp::Server::production();
        let want = include_bytes!("../testdata/vectors/tools/tools-list.json");
        assert_eq!(server.tool_list_bytes(), want);
    }

    #[test]
    fn irc_name_decodes_leniently_and_rejects_wrong_types() {
        let mut hub = hub(&[]);
        let mut sess = Session {
            seat: "seat-main".into(),
            ..Default::default()
        };
        for args in ["", "null", " ", r#"{"extra":1}"#] {
            let got = call(&mut hub, &mut sess, "irc_name", args);
            assert!(!got.is_error, "{args}: {}", got.text);
            assert!(got.text.starts_with("you are "), "{}", got.text);
        }
        for args in [
            "[]",
            r#""x""#,
            r#"{"name":7}"#,
            r#"{"doing":true}"#,
            r#"{"rooms":{}}"#,
        ] {
            let got = call(&mut hub, &mut sess, "irc_name", args);
            assert_eq!(got.text, BAD_ARGUMENTS, "{args}");
            assert!(got.is_error);
        }
    }

    #[test]
    fn irc_name_rooms_doing_and_session_binding_match_go() {
        let mut hub = hub(&[]);
        let mut sess = Session {
            seat: "seat-a".into(),
            ..Default::default()
        };
        let got = call(
            &mut hub,
            &mut sess,
            "irc_name",
            r##"{"name":"bob","rooms":"#team,#all","doing":" shipping "}"##,
        );
        assert_eq!(got.text, "you are bob in #all #team, doing: shipping");
        assert_eq!(sess.name, "bob");
        assert_eq!(
            got.structured.as_ref().unwrap().get("name"),
            Some(&Value::String("bob".into()))
        );

        let confirmed = call(&mut hub, &mut sess, "irc_name", r#"{"doing":"next"}"#);
        assert_eq!(confirmed.text, "you are bob, doing: next");
        let other_seat = &mut Session {
            seat: "seat-b".into(),
            ..Default::default()
        };
        let taken = call(&mut hub, other_seat, "irc_name", r#"{"name":"BOB"}"#);
        assert_eq!(taken.text, "name taken");
        let bad = call(
            &mut hub,
            &mut sess,
            "irc_name",
            r#"{"name":"bad!","doing":"x"}"#,
        );
        assert_eq!(
            bad.text,
            "bad name: use letters, 0-9, _ or -, 2-24 chars, letter first"
        );
        assert_eq!(sess.name, "bob");
    }

    #[test]
    fn irc_name_acting_and_held_checks_precede_store() {
        let mut hub = hub(&["greenfox"]);
        let mut acting = Session {
            name: "greenfox".into(),
            acting: true,
            ..Default::default()
        };
        let confirm = call(&mut hub, &mut acting, "irc_name", r#"{"name":"GREENFOX"}"#);
        assert_eq!(confirm.text, "you are greenfox");
        let different = call(&mut hub, &mut acting, "irc_name", r#"{"name":"other"}"#);
        assert_eq!(different.text, "name taken");

        let mut held = Session::default();
        held.held_by_other.insert("taken".into());
        let got = call(&mut hub, &mut held, "irc_name", r#"{"name":"Taken"}"#);
        assert_eq!(got.text, "name taken");
    }

    #[test]
    fn irc_read_formats_nothing_pm_rooms_and_skip() {
        let mut hub = hub(&["alice", "bob"]);
        let mut alice = named_session("alice");
        let idle = call(&mut hub, &mut alice, "irc_read", "{}");
        assert_eq!(idle.text, NOTHING_NEW);
        assert_eq!(
            idle.structured.as_ref().unwrap().get("lines"),
            Some(&Value::Array(vec![]))
        );

        hub.send("bob", &strings(&["alice"]), "secret").unwrap();
        for index in 1..=12 {
            hub.send("bob", &[], &format!("r{index}")).unwrap();
        }
        let got = call(&mut hub, &mut alice, "irc_read", r#"{"n":2}"#);
        assert_eq!(got.text, "pm bob: secret\nroom bob: r11\nroom bob: r12");
        let paged = call(&mut hub, &mut alice, "irc_read", r#"{"n":2,"skip":-4}"#);
        assert_eq!(paged.text, "room bob: r11\nroom bob: r12");
        let older = call(&mut hub, &mut alice, "irc_read", r#"{"n":2,"skip":10}"#);
        assert_eq!(older.text, "room bob: r1\nroom bob: r2");
    }

    #[test]
    fn irc_send_reports_topics_demotion_and_bad_arguments() {
        let mut hub = hub(&["alice", "bob"]);
        let mut alice = named_session("alice");
        let sent = call(
            &mut hub,
            &mut alice,
            "irc_send",
            r#"{"to":"bob","text":"hi"}"#,
        );
        assert_eq!(sent.text, SENT);
        assert_eq!(
            sent.structured.as_ref().unwrap().get("outcome"),
            Some(&Value::String("sent".into()))
        );
        let read = hub.read("bob", 1, 0).unwrap();
        assert_eq!(read[0].line(), "pm alice: hi");

        let topic = call(
            &mut hub,
            &mut alice,
            "irc_send",
            r##"{"to":"#team","text":"goal","topic":true}"##,
        );
        assert_eq!(topic.text, TOPIC_SET);
        let cleared = call(
            &mut hub,
            &mut alice,
            "irc_send",
            r##"{"to":"#team","text":"","topic":true}"##,
        );
        assert_eq!(cleared.text, TOPIC_CLEARED);
        let wrong = call(
            &mut hub,
            &mut alice,
            "irc_send",
            r#"{"to":"bob","text":"goal","topic":true}"#,
        );
        assert_eq!(wrong.text, TOPIC_FOR_ROOM);
        for (args, want) in [
            (r#"{"text":"  ","topic":true}"#, TOPIC_CLEARED),
            (r#"{"text":"x","to":" , ","topic":true}"#, TOPIC_SET),
            (
                r##"{"text":"x","to":"#team,bob","topic":true}"##,
                TOPIC_FOR_ROOM,
            ),
            (r##"{"text":"x","to":"#bad!","topic":true}"##, "bad room"),
        ] {
            assert_eq!(call(&mut hub, &mut alice, "irc_send", args).text, want);
        }
        for args in [
            "[]",
            r#"{"text":7}"#,
            r#"{"to":false}"#,
            r#"{"topic":"yes"}"#,
        ] {
            assert_eq!(
                call(&mut hub, &mut alice, "irc_send", args).text,
                BAD_ARGUMENTS
            );
        }
    }

    #[test]
    fn irc_send_token_restrictions_and_policy_are_prechecked() {
        let mut hub = hub(&["alice", "bob", "carol"]);
        let mut sess = named_session("alice");
        sess.limit = SendLimit {
            read_only: true,
            ..Default::default()
        };
        assert_eq!(
            call(&mut hub, &mut sess, "irc_send", r#"{"text":"hi"}"#).text,
            READ_ONLY
        );
        sess.limit = SendLimit {
            to: strings(&["BOB"]),
            ..Default::default()
        };
        assert_eq!(
            call(&mut hub, &mut sess, "irc_send", r#"{"text":"hi"}"#).text,
            ROOM_NOT_ALLOWED
        );
        assert_eq!(
            call(
                &mut hub,
                &mut sess,
                "irc_send",
                r#"{"to":"bob,carol","text":"hi"}"#
            )
            .text,
            "not allowed: carol"
        );
        let ok = call(
            &mut hub,
            &mut sess,
            "irc_send",
            r#"{"to":"BOB","text":"hi"}"#,
        );
        assert_eq!(ok.text, SENT);

        sess.limit = SendLimit {
            policy: Some(MachinePolicy {
                role: "writer".into(),
                rooms: strings(&["team"]),
                send: "both".into(),
                recipients: Some(strings(&["bob"])),
                max_recipients: 1,
                ..Default::default()
            }),
            ..Default::default()
        };
        hub.denied = false;
        let denied = call(
            &mut hub,
            &mut sess,
            "irc_send",
            r##"{"to":"#other","text":"hi"}"##,
        );
        assert_eq!(denied.text, ROOM_NOT_ALLOWED);
        assert!(hub.denied);
        hub.denied = false;
        let room = call(
            &mut hub,
            &mut sess,
            "irc_send",
            r##"{"to":"#TEAM","text":"hi"}"##,
        );
        assert_eq!(room.text, SENT);
        let pm = call(
            &mut hub,
            &mut sess,
            "irc_send",
            r#"{"to":"carol","text":"hi"}"#,
        );
        assert_eq!(pm.text, "not allowed: carol");
        assert!(hub.denied);

        sess.send_scope = "scope".into();
        sess.envelope = Some(Envelope {
            version: 1,
            kind: "ask".into(),
            id: "policy".into(),
            correlation: "check".into(),
            ..Default::default()
        });
        hub.denied = false;
        let structured_denied = call(
            &mut hub,
            &mut sess,
            "irc_send",
            r#"{"to":"carol","text":"hi"}"#,
        );
        assert_eq!(structured_denied.text, "not allowed: carol");
        assert!(hub.denied);
        sess.limit.read_only = true;
        hub.denied = false;
        assert_eq!(
            call(&mut hub, &mut sess, "irc_send", r#"{"text":"hi"}"#).text,
            READ_ONLY
        );
        assert!(!hub.denied);
    }

    #[test]
    fn structured_send_round_trips_receipts_and_conflicts() {
        let mut hub = hub(&["sender", "first", "second"]);
        let envelope = Envelope {
            version: 1,
            kind: "ask".into(),
            id: "m1".into(),
            correlation: "check".into(),
            ..Default::default()
        };
        let mut sess = Session {
            name: "sender".into(),
            send_scope: "scope".into(),
            envelope: Some(envelope),
            ..Default::default()
        };
        let args = r#"{"to":"first,second","text":"ready?"}"#;
        let got = call(&mut hub, &mut sess, "irc_send", args);
        assert_eq!(got.text, SENT);
        let structured = got.structured.as_ref().unwrap();
        assert!(structured.get("messageId").unwrap().as_i64().unwrap() > 0);
        assert_eq!(structured.get("acceptedAt"), Some(&Value::from(hub.now)));
        let retry = call(
            &mut hub,
            &mut sess,
            "irc_send",
            r#"{"to":"SECOND,first,First","text":"ready?"}"#,
        );
        assert_eq!(retry, got);
        for reader in ["first", "second"] {
            let lines = hub.read(reader, 1, 0).unwrap();
            assert_eq!(
                lines[0].line(),
                "pm sender: v=1 kind=ask id=m1 corr=check | ready?"
            );
        }
        let conflict = call(
            &mut hub,
            &mut sess,
            "irc_send",
            r#"{"to":"first,second","text":"changed"}"#,
        );
        assert_eq!(conflict.text, "conflicting update");
    }

    #[test]
    fn cooldown_errors_have_typed_seconds() {
        let got = fail("cooldown 42s: fox");
        assert_eq!(
            got.structured.as_ref().unwrap().get("cooldown_seconds"),
            Some(&Value::from(42_i64))
        );
        assert_eq!(
            got.structured.as_ref().unwrap().get("error"),
            Some(&Value::String("cooldown 42s: fox".into()))
        );
        assert!(fail("cooldown unknown").structured.is_none());
    }

    #[test]
    fn irc_who_formats_entries_topics_rooms_and_more() {
        let mut hub = hub(&["bob", "ann"]);
        hub.set_doing("bob", "desk").unwrap();
        hub.now += 3 * 60_000;
        hub.set_topic("ann", "#team", "ship rc5").unwrap();
        hub.set_name("carol", "seat-carol", Some(&strings(&["#team"])))
            .unwrap();
        let mut sess = named_session("ann");
        let got = call(&mut hub, &mut sess, "irc_who", r##"{"prefix":"#team"}"##);
        assert!(
            got.text.starts_with("topic #team ann: ship rc5\n"),
            "{}",
            got.text
        );
        assert!(got.text.contains("carol"), "{}", got.text);
        let structured = got.structured.as_ref().unwrap();
        assert!(structured.contains_key("entries"));
        assert!(structured.contains_key("topic_timestamp"));

        let all = call(&mut hub, &mut sess, "irc_who", r##"{"prefix":"#"}"##);
        assert!(all.text.contains("#team"), "{}", all.text);
        let rooms = all
            .structured
            .as_ref()
            .unwrap()
            .get("rooms")
            .and_then(Value::as_array)
            .unwrap();
        assert!(
            rooms
                .iter()
                .any(|room| room.get("name") == Some(&Value::String("#team".into()))),
            "rooms: {rooms:?}"
        );
    }

    struct WhoBackend {
        seen: Vec<crate::core::Seen>,
        more: i64,
        topic: crate::core::Topic,
    }

    impl Backend for WhoBackend {
        fn who(&mut self, _prefix: &str) -> Result<(Vec<crate::core::Seen>, i64), String> {
            Ok((self.seen.clone(), self.more))
        }

        fn topic(&mut self, _name: &str, _room: &str) -> Result<Topic, String> {
            Ok(self.topic.clone())
        }
    }

    #[test]
    fn who_structured_entries_rooms_and_topic_timestamp_are_exact() {
        let mut backend = WhoBackend {
            seen: vec![crate::core::Seen {
                name: "fox".into(),
                doing: "busy".into(),
                age: 0,
            }],
            more: 2,
            topic: Topic::default(),
        };
        let mut sess = named_session("fox");
        let tool = all()
            .into_iter()
            .find(|tool| tool.name == "irc_who")
            .unwrap();
        let got = (tool.call)(&mut backend, &mut sess, br#"{}"#);
        assert_eq!(
            serde_json::to_value(got.structured.unwrap()).unwrap(),
            serde_json::json!({
                "entries":[{"age_seconds":0,"doing":"busy","name":"fox"}],
                "lines":["fox (busy, 0m)","+2 more"],
                "more":2
            })
        );

        backend.seen = vec![
            crate::core::Seen {
                name: "#all 12".into(),
                ..Default::default()
            },
            crate::core::Seen {
                name: "#team 3".into(),
                ..Default::default()
            },
        ];
        backend.more = 0;
        let got = (tool.call)(&mut backend, &mut sess, br##"{"prefix":"#"}"##);
        assert_eq!(
            serde_json::to_value(got.structured.unwrap()).unwrap(),
            serde_json::json!({
                "entries":[
                    {"age_seconds":0,"doing":"","name":"#all 12"},
                    {"age_seconds":0,"doing":"","name":"#team 3"}
                ],
                "lines":["#all 12","#team 3"],
                "more":0,
                "rooms":[{"members":12,"name":"#all"},{"members":3,"name":"#team"}]
            })
        );

        backend.seen = Vec::new();
        backend.topic = Topic {
            text: "goal".into(),
            setter: "fox".into(),
            at: 1_767_323_045_000,
            ..Default::default()
        };
        let got = (tool.call)(&mut backend, &mut sess, br##"{"prefix":"#team"}"##);
        assert_eq!(
            serde_json::to_value(got.structured.unwrap()).unwrap(),
            serde_json::json!({
                "entries":[],
                "lines":["topic #team fox: goal","nobody yet"],
                "more":0,
                "topic_timestamp":"2026-01-02T03:04:05Z"
            })
        );
    }

    struct ErrorBackend(&'static str);
    impl Backend for ErrorBackend {
        fn set_name(
            &mut self,
            _want: &str,
            _seat: &str,
            _rooms: Option<&[String]>,
        ) -> Result<(String, Vec<String>), String> {
            Err(self.0.into())
        }

        fn send(&mut self, _from: &str, _to: &[String], _text: &str) -> Result<bool, String> {
            Err(self.0.into())
        }

        fn read(&mut self, _name: &str, _n: i64, _skip: i64) -> Result<Vec<Message>, String> {
            Err(self.0.into())
        }

        fn who(&mut self, _prefix: &str) -> Result<(Vec<crate::core::Seen>, i64), String> {
            Err(self.0.into())
        }
    }

    #[test]
    fn bad_arguments_and_unknown_fields_match_go_decoding() {
        let mut hub = hub(&["alice"]);
        let mut sess = named_session("alice");
        for (tool, args) in [
            ("irc_name", "[]"),
            ("irc_name", r#""x""#),
            ("irc_name", r#"{"name":3}"#),
            ("irc_name", "{"),
            ("irc_send", r#"{"text":5}"#),
            ("irc_send", r#"{"text":"hi","to":["a"]}"#),
            ("irc_send", "7"),
            ("irc_read", r#"{"n":"3"}"#),
            ("irc_read", r#"{"n":1.5}"#),
            ("irc_read", "true"),
            ("irc_read", r#"{"skip":"2"}"#),
            ("irc_read", r#"{"skip":0.5}"#),
            ("irc_who", "[1]"),
            ("irc_who", r#"{"prefix":3}"#),
        ] {
            let got = call(&mut hub, &mut sess, tool, args);
            assert_eq!(got.text, BAD_ARGUMENTS, "{tool} {args}");
            assert!(got.is_error);
        }
        for args in ["", "null", " ", r#"{"extra":1}"#, r#"{"PREFIX":""}"#] {
            let got = call(&mut hub, &mut sess, "irc_who", args);
            assert!(!got.is_error, "{args}: {}", got.text);
        }
    }

    #[test]
    fn chat_errors_pass_through_verbatim() {
        for tool in all() {
            for want in [
                "no name: call irc_name",
                "empty",
                "pm off",
                "room off",
                "too many recipients (max 16)",
                "bad name: use letters, 0-9, _ or -, 2-24 chars, letter first",
                "name taken",
                "bad recipients",
                "bad room",
                "too many rooms",
                "too many rooms for you (8)",
                "cooldown 42s",
                "too long 300/256",
                "unknown: bob,carol",
            ] {
                let mut sess = named_session("alice");
                let got = (tool.call)(&mut ErrorBackend(want), &mut sess, br#"{"text":"hi"}"#);
                assert_eq!(got.text, want, "{}", tool.name);
                assert!(got.is_error);
            }
        }
    }

    #[test]
    fn recipients_split_commas_and_ascii_space_then_trim_unicode_space() {
        for (input, want) in [
            ("aa,bb", vec!["aa", "bb"]),
            ("aa, bb", vec!["aa", "bb"]),
            ("aa bb", vec!["aa", "bb"]),
            (" aa ,, bb ", vec!["aa", "bb"]),
            ("", vec![]),
            (" , ", vec![]),
            ("\u{a0}#team", vec!["#team"]),
        ] {
            assert_eq!(recipients(input), want, "{input:?}");
        }
    }

    #[test]
    fn machine_policy_matrix_and_unicode_room_classification_are_exact() {
        let policy = MachinePolicy {
            rooms: strings(&["team"]),
            send: "both".into(),
            recipients: Some(strings(&["fox", "bee"])),
            max_recipients: 2,
            ..Default::default()
        };
        for (to, want) in [
            (vec![], Some(ROOM_NOT_ALLOWED.to_owned())),
            (strings(&["#TEAM"]), None),
            (
                strings(&["fox", "owl"]),
                Some("not allowed: owl".to_owned()),
            ),
            (
                strings(&["fox", "bee", "owl"]),
                Some("too many recipients (max 2)".to_owned()),
            ),
        ] {
            assert_eq!(policy_limited(Some(&policy), &to, false), want, "{to:?}");
        }
        assert_eq!(
            policy_limited(
                Some(&MachinePolicy {
                    rooms: strings(&["team"]),
                    send: "rooms".into(),
                    ..Default::default()
                }),
                &strings(&["fox"]),
                false
            ),
            Some("pm off".into())
        );
        assert_eq!(
            policy_limited(
                Some(&MachinePolicy {
                    send: "none".into(),
                    ..Default::default()
                }),
                &strings(&["#team"]),
                false
            ),
            Some(ROOM_NOT_ALLOWED.into())
        );
        assert_eq!(policy_limited(None, &strings(&["fox"]), false), None);
        assert_eq!(
            policy_limited(
                Some(&MachinePolicy {
                    rooms: strings(&["team"]),
                    send: "private".into(),
                    ..Default::default()
                }),
                &recipients("\u{a0}#team"),
                false
            ),
            Some(ROOM_NOT_ALLOWED.into())
        );
    }

    #[test]
    fn send_recipient_splitting_demotion_and_idle_read_contract() {
        let mut hub = hub(&["alice", "aa", "bb"]);
        let mut sess = named_session("alice");
        for (to, want) in [
            ("aa,bb", vec!["aa", "bb"]),
            ("aa, bb", vec!["aa", "bb"]),
            ("aa bb", vec!["aa", "bb"]),
            (" aa ,, bb ", vec!["aa", "bb"]),
        ] {
            let args = format!(r#"{{"text":"hi","to":"{to}"}}"#);
            assert_eq!(call(&mut hub, &mut sess, "irc_send", &args).text, SENT);
            for reader in want {
                assert!(!hub.read(reader, 1, 0).unwrap().is_empty(), "{to}");
            }
        }
        let idle = call(&mut hub, &mut sess, "irc_read", "");
        assert_eq!(idle.text, NOTHING_NEW);
        assert!(idle.text.len() <= 16);
        assert_eq!(idle.text.split(' ').count(), 2);
        hub.now += 1;
        hub.send("alice", &[], "!stop: main is broken").unwrap();
        assert_eq!(
            call(&mut hub, &mut sess, "irc_send", r#"{"text":"!again"}"#).text,
            SENT_DEMOTED
        );
    }

    struct StructuredBackend {
        name: String,
        demoted: bool,
        messages: Vec<Message>,
    }

    impl Backend for StructuredBackend {
        fn set_name(
            &mut self,
            _want: &str,
            _seat: &str,
            _rooms: Option<&[String]>,
        ) -> Result<(String, Vec<String>), String> {
            Ok((self.name.clone(), vec!["#all".into()]))
        }

        fn send(&mut self, _from: &str, _to: &[String], _text: &str) -> Result<bool, String> {
            Ok(self.demoted)
        }

        fn read(&mut self, _name: &str, _n: i64, _skip: i64) -> Result<Vec<Message>, String> {
            Ok(self.messages.clone())
        }

        fn topic(&mut self, _name: &str, _room: &str) -> Result<Topic, String> {
            Ok(Topic::default())
        }

        fn set_topic(&mut self, _from: &str, _room: &str, text: &str) -> Result<String, String> {
            Ok(text.trim().into())
        }

        fn who(&mut self, _prefix: &str) -> Result<(Vec<crate::core::Seen>, i64), String> {
            Ok((Vec::new(), 0))
        }
    }

    #[test]
    fn structured_results_have_exact_modern_shapes() {
        let cases = [
            (
                "irc_name",
                r#"{}"#,
                serde_json::json!({"name":"fox"}),
                StructuredBackend {
                    name: "fox".into(),
                    demoted: false,
                    messages: Vec::new(),
                },
            ),
            (
                "irc_send",
                r#"{"text":"hello"}"#,
                serde_json::json!({"outcome":"sent"}),
                StructuredBackend {
                    name: "fox".into(),
                    demoted: false,
                    messages: Vec::new(),
                },
            ),
            (
                "irc_send",
                r#"{"text":"hello"}"#,
                serde_json::json!({"outcome":"sent_demoted"}),
                StructuredBackend {
                    name: "fox".into(),
                    demoted: true,
                    messages: Vec::new(),
                },
            ),
            (
                "irc_send",
                r#"{"text":"hello","topic":true}"#,
                serde_json::json!({"outcome":"topic_set"}),
                StructuredBackend {
                    name: "fox".into(),
                    demoted: false,
                    messages: Vec::new(),
                },
            ),
            (
                "irc_send",
                r#"{"text":"","topic":true}"#,
                serde_json::json!({"outcome":"topic_cleared"}),
                StructuredBackend {
                    name: "fox".into(),
                    demoted: false,
                    messages: Vec::new(),
                },
            ),
            (
                "irc_read",
                r#"{}"#,
                serde_json::json!({"lines":[]}),
                StructuredBackend {
                    name: "fox".into(),
                    demoted: false,
                    messages: Vec::new(),
                },
            ),
            (
                "irc_read",
                r#"{}"#,
                serde_json::json!({"lines":["pm fox: hello"]}),
                StructuredBackend {
                    name: "fox".into(),
                    demoted: false,
                    messages: vec![Message {
                        kind: "pm".into(),
                        sender: "fox".into(),
                        body: "hello".into(),
                        ..Default::default()
                    }],
                },
            ),
        ];
        let mut sess = named_session("fox");
        for (name, args, want, mut backend) in cases {
            let tool = all().into_iter().find(|tool| tool.name == name).unwrap();
            let result = (tool.call)(&mut backend, &mut sess, args.as_bytes());
            assert!(!result.is_error, "{name}: {}", result.text);
            assert_eq!(
                serde_json::to_value(result.structured.unwrap()).unwrap(),
                want,
                "{name} {args}"
            );
        }
    }

    #[test]
    fn bare_results_do_not_expose_json_or_trailing_newline() {
        for tool in all() {
            let mut backend = StructuredBackend {
                name: "a".into(),
                demoted: false,
                messages: vec![Message {
                    kind: "room".into(),
                    sender: "a".into(),
                    body: "b".into(),
                    ..Default::default()
                }],
            };
            let mut sess = named_session("a");
            let got = (tool.call)(&mut backend, &mut sess, br#"{"text":"x"}"#);
            assert!(!got.text.is_empty(), "{}", tool.name);
            assert!(!got.text.ends_with('\n'), "{}", tool.name);
            assert!(!got.text.starts_with('{'), "{}", tool.name);
            assert!(!got.text.starts_with('#'), "{}", tool.name);
        }
    }

    #[test]
    fn doing_set_clear_keep_and_validation_order_match_go() {
        let mut hub = hub(&[]);
        let mut sess = Session {
            seat: "s".into(),
            ..Default::default()
        };
        let set = call(
            &mut hub,
            &mut sess,
            "irc_name",
            r#"{"name":"bob","doing":" store migration "}"#,
        );
        assert_eq!(set.text, "you are bob, doing: store migration");
        let clear = call(&mut hub, &mut sess, "irc_name", r#"{"doing":""}"#);
        assert_eq!(clear.text, "you are bob");
        let keep = call(&mut hub, &mut sess, "irc_name", r#"{"name":"fox"}"#);
        assert_eq!(keep.text, "you are fox");
        let bad = call(
            &mut hub,
            &mut sess,
            "irc_name",
            r#"{"name":"badname","doing":"a\nb"}"#,
        );
        assert_eq!(bad.text, "bad doing");
        assert_eq!(sess.name, "fox");
        let long = format!(r#"{{"doing":"{}"}}"#, "x".repeat(61));
        assert_eq!(
            call(&mut hub, &mut sess, "irc_name", &long).text,
            "too long"
        );
    }
    struct NameBackend {
        heard: Option<Vec<String>>,
        error: Option<String>,
        set_called: bool,
        got_want: String,
        got_seat: String,
        got_rooms: Option<Vec<String>>,
        got_doing: Option<String>,
    }

    impl Backend for NameBackend {
        fn set_name(
            &mut self,
            want: &str,
            seat: &str,
            rooms: Option<&[String]>,
        ) -> Result<(String, Vec<String>), String> {
            self.set_called = true;
            self.got_want = want.into();
            self.got_seat = seat.into();
            self.got_rooms = rooms.map(|rooms| rooms.to_vec());
            if let Some(error) = &self.error {
                return Err(error.clone());
            }
            let heard = self.heard.clone().unwrap_or_else(|| vec!["#all".into()]);
            Ok(("greenfox1".into(), heard))
        }

        fn set_doing(&mut self, _name: &str, doing: &str) -> Result<String, String> {
            self.got_doing = Some(doing.into());
            Ok(doing.into())
        }
    }

    struct NameCase {
        session: Session,
        args: &'static str,
        heard: Option<Vec<String>>,
        text: &'static str,
        is_error: bool,
        error: Option<&'static str>,
        asked: bool,
        want: &'static str,
        rooms: Option<Vec<String>>,
    }

    #[test]
    fn rooms_replacement_empty_split_invalid_capacity_and_acting_match_go() {
        let seat_session = || Session {
            seat: "s".into(),
            ..Default::default()
        };
        let named_session_with_seat = || Session {
            name: "fox".into(),
            seat: "s".into(),
            ..Default::default()
        };
        let acting_session = || Session {
            name: "fox".into(),
            seat: "s".into(),
            acting: true,
            ..Default::default()
        };
        let team = || strings(&["#all", "#team"]);
        let cases = vec![
            NameCase {
                session: seat_session(),
                args: "{}",
                heard: None,
                text: "you are greenfox1",
                is_error: false,
                error: None,
                asked: true,
                want: "",
                rooms: None,
            },
            NameCase {
                session: seat_session(),
                args: "{}",
                heard: Some(team()),
                text: "you are greenfox1 in #all #team",
                is_error: false,
                error: None,
                asked: true,
                want: "",
                rooms: None,
            },
            NameCase {
                session: seat_session(),
                args: r##"{"rooms":"#all,#team"}"##,
                heard: Some(team()),
                text: "you are greenfox1 in #all #team",
                is_error: false,
                error: None,
                asked: true,
                want: "",
                rooms: Some(strings(&["#all", "#team"])),
            },
            NameCase {
                session: seat_session(),
                args: r##"{"rooms":" #team  #infra "}"##,
                heard: Some(strings(&["#all", "#infra", "#team"])),
                text: "you are greenfox1 in #all #infra #team",
                is_error: false,
                error: None,
                asked: true,
                want: "",
                rooms: Some(strings(&["#team", "#infra"])),
            },
            NameCase {
                session: seat_session(),
                args: r#"{"rooms":" , "}"#,
                heard: None,
                text: "you are greenfox1",
                is_error: false,
                error: None,
                asked: true,
                want: "",
                rooms: Some(Vec::new()),
            },
            NameCase {
                session: seat_session(),
                args: r##"{"rooms":"#team","doing":"parser bead"}"##,
                heard: Some(team()),
                text: "you are greenfox1 in #all #team, doing: parser bead",
                is_error: false,
                error: None,
                asked: true,
                want: "",
                rooms: Some(strings(&["#team"])),
            },
            NameCase {
                session: named_session_with_seat(),
                args: r#"{"doing":"x"}"#,
                heard: Some(team()),
                text: "you are fox, doing: x",
                is_error: false,
                error: None,
                asked: false,
                want: "",
                rooms: None,
            },
            NameCase {
                session: named_session_with_seat(),
                args: r##"{"doing":"x","rooms":"#team"}"##,
                heard: Some(team()),
                text: "you are greenfox1 in #all #team, doing: x",
                is_error: false,
                error: None,
                asked: true,
                want: "fox",
                rooms: Some(strings(&["#team"])),
            },
            NameCase {
                session: seat_session(),
                args: r##"{"rooms":"team"}"##,
                heard: None,
                text: "bad room",
                is_error: true,
                error: Some("bad room"),
                asked: true,
                want: "",
                rooms: Some(strings(&["team"])),
            },
            NameCase {
                session: seat_session(),
                args: r##"{"rooms":"#a"}"##,
                heard: None,
                text: "too many rooms for you (8)",
                is_error: true,
                error: Some("too many rooms for you (8)"),
                asked: true,
                want: "",
                rooms: Some(strings(&["#a"])),
            },
            NameCase {
                session: seat_session(),
                args: r##"{"rooms":["#a"]}"##,
                heard: None,
                text: BAD_ARGUMENTS,
                is_error: true,
                error: None,
                asked: false,
                want: "",
                rooms: None,
            },
            NameCase {
                session: acting_session(),
                args: r##"{"rooms":"#team"}"##,
                heard: Some(team()),
                text: "you are fox in #all #team",
                is_error: false,
                error: None,
                asked: true,
                want: "fox",
                rooms: Some(strings(&["#team"])),
            },
            NameCase {
                session: acting_session(),
                args: "{}",
                heard: Some(team()),
                text: "you are fox",
                is_error: false,
                error: None,
                asked: false,
                want: "",
                rooms: None,
            },
        ];
        for case in cases {
            let acting = case.session.acting;
            let mut backend = NameBackend {
                heard: case.heard,
                error: case.error.map(str::to_owned),
                set_called: false,
                got_want: String::new(),
                got_seat: String::new(),
                got_rooms: None,
                got_doing: None,
            };
            let mut sess = case.session;
            let tool = all()
                .into_iter()
                .find(|tool| tool.name == "irc_name")
                .unwrap();
            let result = (tool.call)(&mut backend, &mut sess, case.args.as_bytes());
            assert_eq!(result.text, case.text, "{}", case.args);
            assert_eq!(result.is_error, case.is_error, "{}", case.args);
            assert_eq!(backend.set_called, case.asked, "{}", case.args);
            if case.asked {
                assert_eq!(backend.got_want, case.want, "{}", case.args);
                assert_eq!(backend.got_rooms, case.rooms, "{}", case.args);
                assert_eq!(
                    backend.got_seat,
                    if acting { "" } else { "s" },
                    "{}",
                    case.args
                );
            }
            if case.is_error {
                assert_eq!(backend.got_doing, None, "{}", case.args);
            }
        }
    }
}
