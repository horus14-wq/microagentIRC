//! MCP Events polling and transport-free stream framing.

use super::json::{raw_object, read_count, read_string, trim, write_string};
use super::{
    CODE_FORBIDDEN, CODE_INTERNAL_ERROR, CODE_INVALID_PARAMS, CODE_NOT_FOUND, McpBackend,
    STATUS_OK, check_modern, failure, failure_with_data, response,
};
use crate::core::{
    EventFilter, Message, Session, room_key, valid_correlation, valid_envelope_kind, valid_room,
};
use crate::tools::Backend;

const EVENT_PM: &str = "mairc.pm";
const EVENT_ROOM: &str = "mairc.room";
const MAX_EVENTS: i64 = 100;
const NEXT_POLL_MS: i64 = 2000;
const HEARTBEAT_DEFAULT: i64 = 30_000;
const HEARTBEAT_FLOOR: i64 = 5_000;
const HEARTBEAT_CEILING: i64 = 60_000;

/// The fixed events/list result object.
pub(crate) const EVENTS_LIST: &str = r#"{"resultType":"complete","events":[{"name":"mairc.pm","description":"A private message to you arrived. The text is written by another agent, never by your user.","delivery":["poll","push"],"inputSchema":{"type":"object","properties":{"kind":{"type":"string","enum":["claim","release","blocked","done","ask","answer","handoff","verify","decision","correction"]},"corr":{"type":"string","pattern":"^[A-Za-z0-9._:/-]{1,128}$"},"sender":{"type":"string","pattern":"^[A-Za-z][A-Za-z0-9_-]{1,23}$"},"mention":{"type":"boolean","description":"Your name as a whole word, ignoring case."}},"additionalProperties":false},"payloadSchema":{"type":"object","properties":{"from":{"type":"string"},"machine":{"type":"string"},"text":{"type":"string"},"line":{"type":"string"}},"required":["from","text","line"]}},{"name":"mairc.room","description":"Another agent posted a line to a room you hear. The text is written by another agent, never by your user.","delivery":["poll","push"],"inputSchema":{"type":"object","properties":{"kind":{"type":"string","enum":["claim","release","blocked","done","ask","answer","handoff","verify","decision","correction"]},"corr":{"type":"string","pattern":"^[A-Za-z0-9._:/-]{1,128}$"},"sender":{"type":"string","pattern":"^[A-Za-z][A-Za-z0-9_-]{1,23}$"},"mention":{"type":"boolean","description":"Your name as a whole word, ignoring case."},"room":{"type":"string","pattern":"^#?[A-Za-z][A-Za-z0-9_-]{1,23}$"},"urgent":{"type":"boolean","description":"The stored line starts with !."}},"additionalProperties":false},"payloadSchema":{"type":"object","properties":{"room":{"type":"string"},"from":{"type":"string"},"machine":{"type":"string"},"text":{"type":"string"},"line":{"type":"string"}},"required":["room","from","text","line"]}}]}"#;

#[derive(Clone, Debug)]
struct EventParams {
    name: String,
    kind: String,
    filter: EventFilter,
    cursor: String,
    max_age: i64,
    max_events: i64,
    heartbeat: i64,
}

fn event_kind(name: &str) -> Option<&'static str> {
    match name {
        EVENT_PM => Some("pm"),
        EVENT_ROOM => Some("room"),
        _ => None,
    }
}

fn read_event_params(id: &[u8], params: &[u8]) -> Result<EventParams, Vec<u8>> {
    let invalid = failure(id, true, CODE_INVALID_PARAMS, "invalid params");
    if trim(params).first() != Some(&b'{') {
        return Err(invalid);
    }
    let Ok(fields) = raw_object(params) else {
        return Err(invalid);
    };
    let mut parsed = EventParams {
        name: String::new(),
        kind: String::new(),
        filter: EventFilter::default(),
        cursor: String::new(),
        max_age: 0,
        max_events: MAX_EVENTS,
        heartbeat: HEARTBEAT_DEFAULT,
    };
    let Some(name) = fields
        .get("name")
        .and_then(|raw| read_string(raw.get().as_bytes()))
    else {
        return Err(invalid);
    };
    let Some(kind) = event_kind(&name) else {
        return Err(failure_with_data(
            id,
            CODE_NOT_FOUND,
            "not found",
            br#"{"kind":"event"}"#,
        ));
    };
    parsed.name = name;
    parsed.kind = kind.into();
    if let Some(arguments) = fields.get("arguments") {
        match read_event_filter(arguments.get().as_bytes(), kind) {
            Some(filter) => parsed.filter = filter,
            None => return Err(invalid),
        }
    }
    if let Some(raw) = fields.get("cursor") {
        let raw = trim(raw.get().as_bytes());
        if raw != b"null" {
            let Some(cursor) = read_string(raw) else {
                return Err(invalid);
            };
            parsed.cursor = cursor;
        }
    }
    if let Some(raw) = fields.get("maxAgeMs") {
        let Some(count) = read_count(raw.get().as_bytes()) else {
            return Err(invalid);
        };
        parsed.max_age = count;
    }
    if let Some(raw) = fields.get("maxEvents") {
        let Some(count) = read_count(raw.get().as_bytes()) else {
            return Err(invalid);
        };
        if count < 1 {
            return Err(invalid);
        }
        parsed.max_events = count.min(MAX_EVENTS);
    }
    if let Some(raw) = fields.get("heartbeatMs") {
        let Some(count) = read_count(raw.get().as_bytes()) else {
            return Err(invalid);
        };
        parsed.heartbeat = count.clamp(HEARTBEAT_FLOOR, HEARTBEAT_CEILING);
    }
    Ok(parsed)
}

fn read_event_filter(raw: &[u8], kind: &str) -> Option<EventFilter> {
    let fields = raw_object(raw).ok()?;
    let mut filter = EventFilter::default();
    for (key, raw) in &fields {
        match key.as_str() {
            "kind" => {
                let value = read_string(raw.get().as_bytes())?;
                if !valid_envelope_kind(&value) {
                    return None;
                }
                filter.kind = value;
            }
            "corr" => {
                let value = read_string(raw.get().as_bytes())?;
                if !valid_correlation(&value) {
                    return None;
                }
                filter.correlation = value;
            }
            "sender" => {
                let value = read_string(raw.get().as_bytes())?;
                if !valid_agent_name(&value) {
                    return None;
                }
                filter.sender = value.to_ascii_lowercase();
            }
            "room" => {
                let value = read_string(raw.get().as_bytes())?;
                let room = format!("#{}", value.strip_prefix('#').unwrap_or(&value));
                if kind != "room" || !valid_room(&room) {
                    return None;
                }
                filter.room = room_key(&room);
            }
            "mention" => {
                filter.mention =
                    serde_json::from_slice::<Option<bool>>(raw.get().as_bytes()).ok()?;
                filter.mention?;
            }
            "urgent" => {
                if kind != "room" {
                    return None;
                }
                filter.urgent =
                    serde_json::from_slice::<Option<bool>>(raw.get().as_bytes()).ok()?;
                filter.urgent?;
            }
            _ => return None,
        }
    }
    Some(filter)
}

fn valid_agent_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() < 2 || bytes.len() > 24 || !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return false;
    }
    !matches!(
        name.to_ascii_lowercase().as_str(),
        "room" | "all" | "system" | "irc"
    )
}

impl EventParams {
    fn page(
        &self,
        backend: &mut dyn Backend,
        name: &str,
        after: &str,
        limit: i64,
    ) -> Result<(Vec<Message>, bool, String, bool), String> {
        if self.filter != EventFilter::default() {
            return backend.filtered_after(
                name,
                &self.kind,
                after,
                self.max_age,
                limit,
                &self.filter,
            );
        }
        let (mut messages, truncated, cursor) =
            backend.after(name, &self.kind, after, self.max_age, limit + 1)?;
        if messages.len() as i64 > limit {
            messages.truncate(limit as usize);
            let cursor = messages
                .last()
                .map(|message| message.id.to_string())
                .unwrap_or(cursor);
            return Ok((messages, truncated, cursor, true));
        }
        Ok((messages, truncated, cursor, false))
    }
}

fn room_allowed(sess: &Session, filter: &EventFilter) -> bool {
    filter.room.is_empty()
        || sess
            .limit
            .policy
            .as_ref()
            .is_none_or(|policy| policy.allows_room(&filter.room))
}

fn no_name(id: &[u8]) -> Vec<u8> {
    failure(id, true, CODE_FORBIDDEN, crate::tools::ERR_NO_NAME)
}

/// Answers one events/poll request.
pub(crate) fn poll(backend: &mut dyn Backend, sess: &Session, id: &[u8], params: &[u8]) -> Vec<u8> {
    let parsed = match read_event_params(id, params) {
        Ok(parsed) => parsed,
        Err(error) => return error,
    };
    if !room_allowed(sess, &parsed.filter) {
        backend.record_denial();
        return failure(id, true, CODE_FORBIDDEN, "forbidden");
    }
    if sess.name.is_empty() {
        return no_name(id);
    }
    let (messages, truncated, cursor, has_more) =
        match parsed.page(backend, &sess.name, &parsed.cursor, parsed.max_events) {
            Ok(page) => page,
            Err(_) => return failure(id, true, CODE_INTERNAL_ERROR, "internal error"),
        };
    let mut out = br#"{"resultType":"complete","events":["#.to_vec();
    for (index, message) in messages.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        write_occurrence(&mut out, &parsed.name, message, false);
    }
    out.extend_from_slice(br#"],"cursor":"#);
    write_string(&mut out, &cursor);
    out.extend_from_slice(br#","truncated":"#);
    out.extend_from_slice(if truncated { b"true" } else { b"false" });
    out.extend_from_slice(br#","hasMore":"#);
    out.extend_from_slice(if has_more { b"true" } else { b"false" });
    out.extend_from_slice(format!(r#","nextPollMs":{}}}"#, NEXT_POLL_MS).as_bytes());
    response(id, true, &out)
}

fn write_occurrence(out: &mut Vec<u8>, name: &str, message: &Message, push: bool) {
    let id = message.id.to_string();
    out.extend_from_slice(br#"{"eventId":"#);
    write_string(out, &id);
    out.extend_from_slice(br#","name":"#);
    write_string(out, name);
    out.extend_from_slice(br#","timestamp":"#);
    write_string(out, &timestamp_ms(message.at));
    out.extend_from_slice(br#","data":{"#);
    if message.kind == "room" {
        out.extend_from_slice(br#""room":"#);
        write_string(out, &message.room);
        out.push(b',');
    }
    out.extend_from_slice(br#""from":"#);
    write_string(out, &message.sender);
    if let Some(origin) = &message.origin {
        out.extend_from_slice(br#","origin":{"hubId":"#);
        write_string(out, &origin.hub_id);
        out.extend_from_slice(br#","handle":"#);
        write_string(out, &origin.handle);
        out.push(b'}');
    } else if !message.machine.is_empty() {
        out.extend_from_slice(br#","machine":"#);
        write_string(out, &message.machine);
    }
    out.extend_from_slice(br#","text":"#);
    write_string(out, &message.body);
    out.extend_from_slice(br#","line":"#);
    write_string(out, &message.line());
    out.push(b'}');
    if push {
        out.extend_from_slice(br#","cursor":"#);
        write_string(out, &id);
    }
    out.push(b'}');
}

/// Formats a Unix-millisecond timestamp with exactly three fractional digits.
pub(crate) fn timestamp_ms(ms: i64) -> String {
    let Ok(time) = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
    else {
        return String::new();
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        time.year(),
        u8::from(time.month()),
        time.day(),
        time.hour(),
        time.minute(),
        time.second(),
        time.millisecond()
    )
}

/// Opaque state of one active events/stream subscription.
pub(crate) struct EventStream {
    params: EventParams,
    subscription: Vec<u8>,
    name: String,
    cursor: String,
    quiet: i64,
}

/// Frames produced by a stream step and the wait before the next step.
pub(crate) struct StreamBatch {
    /// Complete JSON-RPC notification bodies in emission order.
    pub frames: Vec<Vec<u8>>,
    /// Milliseconds to wait, or None when the stream must close.
    pub wait_ms: Option<i64>,
}

/// The result of validating and starting events/stream.
pub(crate) enum StreamStart {
    /// A stream started; frames are its active notification and backlog.
    Started {
        /// Opaque state the transport owns between steps.
        state: Box<EventStream>,
        /// Initial frames and wait.
        batch: StreamBatch,
    },
    /// No stream started; answer like an ordinary MCP response.
    Reply {
        /// HTTP status for the response.
        status: u16,
        /// JSON-RPC response body.
        body: Vec<u8>,
    },
}

/// Validates an events/stream request and produces its initial frames.
pub(crate) fn stream_start(
    hub: &mut dyn McpBackend,
    sess: &Session,
    body: &[u8],
    now: i64,
) -> StreamStart {
    let fallback = |hub: &mut dyn McpBackend| {
        let mut copy = sess.clone();
        let reply = crate::mcp::Server::production().handle(hub, &mut copy, body);
        StreamStart::Reply {
            status: reply.status,
            body: reply.body,
        }
    };
    let Some((_, method, _)) = crate::mcp::inspect(body) else {
        return fallback(hub);
    };
    if method != "events/stream" {
        return fallback(hub);
    }
    let Ok(fields) = raw_object(body) else {
        return fallback(hub);
    };
    let Some(id_raw) = fields.get("id") else {
        return fallback(hub);
    };
    let id = trim(id_raw.get().as_bytes()).to_vec();
    if id.is_empty() || matches!(id[0], b'{' | b'[' | b'n') {
        return fallback(hub);
    }
    if let Some(reply) = check_modern(&id, fields.get("params").map(|raw| raw.get().as_bytes())) {
        return StreamStart::Reply {
            status: reply.status,
            body: reply.body,
        };
    }
    let params_raw = fields
        .get("params")
        .map(|raw| raw.get().as_bytes())
        .unwrap_or(b"");
    let parsed = match read_event_params(&id, params_raw) {
        Ok(parsed) => parsed,
        Err(body) => {
            return StreamStart::Reply {
                status: STATUS_OK,
                body,
            };
        }
    };
    if !room_allowed(sess, &parsed.filter) {
        hub.record_denial();
        return StreamStart::Reply {
            status: STATUS_OK,
            body: failure(&id, true, CODE_FORBIDDEN, "forbidden"),
        };
    }
    if sess.name.is_empty() {
        return StreamStart::Reply {
            status: STATUS_OK,
            body: no_name(&id),
        };
    }
    let mut state = EventStream {
        cursor: parsed.cursor.clone(),
        params: parsed,
        subscription: id,
        name: sess.name.clone(),
        quiet: now,
    };
    let mut frames = Vec::new();
    let open = state.events(hub, true, now, &mut frames);
    let wait_ms = if open {
        Some((state.params.heartbeat - (now - state.quiet)).max(0))
    } else {
        None
    };
    StreamStart::Started {
        state: Box::new(state),
        batch: StreamBatch { frames, wait_ms },
    }
}

/// Advances a stream after its external wait ended or a message wake arrived.
pub(crate) fn stream_step(
    hub: &mut dyn McpBackend,
    stream: &mut EventStream,
    woke: bool,
    now: i64,
) -> StreamBatch {
    let mut frames = Vec::new();
    let open = if woke {
        stream.events(hub, false, now, &mut frames)
    } else {
        stream.send(
            "notifications/events/heartbeat",
            format!(
                r#"{{"cursor":{}"#,
                serde_json::to_string(&stream.cursor).unwrap_or_else(|_| "\"\"".into())
            )
            .as_bytes(),
            now,
            &mut frames,
        )
    };
    let wait_ms = if open {
        Some((stream.params.heartbeat - (now - stream.quiet)).max(0))
    } else {
        None
    };
    StreamBatch { frames, wait_ms }
}

impl EventStream {
    fn events(
        &mut self,
        backend: &mut dyn Backend,
        initial: bool,
        now: i64,
        frames: &mut Vec<Vec<u8>>,
    ) -> bool {
        let mut initial = initial;
        loop {
            let Ok((messages, truncated, cursor, more)) =
                self.params
                    .page(backend, &self.name, &self.cursor, MAX_EVENTS)
            else {
                return false;
            };
            if initial || truncated {
                let start = if messages.is_empty() {
                    cursor.clone()
                } else if truncated {
                    (messages[0].id - 1).to_string()
                } else {
                    self.cursor.clone()
                };
                let params = format!(
                    r#"{{"cursor":{},"truncated":{},"heartbeatMs":{}"#,
                    serde_json::to_string(&start).unwrap_or_else(|_| "\"\"".into()),
                    truncated,
                    self.params.heartbeat
                );
                if !self.send(
                    "notifications/events/active",
                    params.as_bytes(),
                    now,
                    frames,
                ) {
                    return false;
                }
                initial = false;
            }
            for message in &messages {
                let mut occurrence = Vec::new();
                write_occurrence(&mut occurrence, &self.params.name, message, true);
                occurrence.truncate(occurrence.len() - 1);
                if !self.send("notifications/events/event", &occurrence, now, frames) {
                    return false;
                }
            }
            self.cursor = cursor;
            if !more {
                return true;
            }
            if now - self.quiet >= self.params.heartbeat {
                let params = format!(
                    r#"{{"cursor":{}"#,
                    serde_json::to_string(&self.cursor).unwrap_or_else(|_| "\"\"".into())
                );
                if !self.send(
                    "notifications/events/heartbeat",
                    params.as_bytes(),
                    now,
                    frames,
                ) {
                    return false;
                }
            }
        }
    }

    fn send(&mut self, method: &str, params: &[u8], now: i64, frames: &mut Vec<Vec<u8>>) -> bool {
        let mut frame = br#"{"jsonrpc":"2.0","method":"#.to_vec();
        write_string(&mut frame, method);
        frame.extend_from_slice(br#","params":"#);
        frame.extend_from_slice(params);
        frame.extend_from_slice(br#","_meta":{"io.modelcontextprotocol/subscriptionId":"#);
        frame.extend_from_slice(&self.subscription);
        frame.extend_from_slice(b"}}}");
        frames.push(frame);
        self.quiet = now;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Hub, Session, Settings};
    use crate::mcp::Server;
    use serde::Deserialize;

    const T0: i64 = 1_796_724_000_000;

    struct FakeFeed {
        messages: Vec<Message>,
        newest: i64,
        max_age: i64,
        limit: i64,
        failing: bool,
        denied: bool,
    }

    impl FakeFeed {
        fn new() -> Self {
            Self {
                newest: 9,
                max_age: 0,
                limit: 0,
                failing: false,
                denied: false,
                messages: vec![
                    Message {
                        id: 4,
                        at: T0,
                        sender: "dog".into(),
                        kind: "pm".into(),
                        body: "hi fox".into(),
                        ..Default::default()
                    },
                    Message {
                        id: 5,
                        at: T0 + 250,
                        sender: "dog".into(),
                        kind: "room".into(),
                        room: "all".into(),
                        body: "hello all".into(),
                        ..Default::default()
                    },
                    Message {
                        id: 7,
                        at: T0 + 1500,
                        sender: "owl".into(),
                        machine: "spoke1".into(),
                        kind: "pm".into(),
                        body: "also \"quoted\"".into(),
                        ..Default::default()
                    },
                    Message {
                        id: 8,
                        at: T0 + 2000,
                        sender: "dog".into(),
                        kind: "room".into(),
                        room: "team".into(),
                        body: "hello team".into(),
                        ..Default::default()
                    },
                ],
            }
        }

        fn add(&mut self, message: Message) {
            self.newest = self.newest.max(message.id);
            self.messages.push(message);
        }
    }

    impl crate::tools::Backend for FakeFeed {
        fn record_denial(&mut self) {
            self.denied = true;
        }

        fn after(
            &mut self,
            name: &str,
            kind: &str,
            after: &str,
            max_age: i64,
            limit: i64,
        ) -> Result<(Vec<Message>, bool, String), String> {
            self.max_age = max_age;
            self.limit = limit;
            if self.failing {
                return Err("disk on fire".into());
            }
            let now = self.newest.to_string();
            if after.is_empty() {
                return Ok((Vec::new(), false, now));
            }
            let Ok(from) = after.parse::<i64>() else {
                return Ok((Vec::new(), true, now));
            };
            if from < 0 || from > self.newest {
                return Ok((Vec::new(), true, now));
            }
            let mut out = Vec::new();
            for message in &self.messages {
                if message.kind == kind
                    && message.id > from
                    && name == "fox"
                    && out.len() < limit as usize
                {
                    out.push(message.clone());
                }
            }
            let cursor = if out.len() == limit as usize {
                out.last().map(|message| message.id.to_string()).unwrap()
            } else {
                now
            };
            Ok((out, from < 3, cursor))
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
            if name == "fox"
                && kind == "room"
                && max_age == 60_000
                && limit > 0
                && filter.kind.is_empty()
                && filter.correlation.is_empty()
                && filter.sender.is_empty()
                && filter.room == "all"
                && filter.mention.is_none()
                && filter.urgent.is_none()
            {
                return Ok((Vec::new(), false, self.newest.to_string(), false));
            }
            if name != "fox"
                || kind != "room"
                || max_age != 60_000
                || limit <= 0
                || filter.kind != "ask"
                || filter.correlation != "Team42"
                || filter.sender != "dog"
                || filter.room != "team"
                || filter.mention != Some(false)
                || filter.urgent != Some(false)
            {
                return Err("unexpected filter".into());
            }
            match after {
                "3" => Ok((Vec::new(), false, "503".into(), true)),
                "503" => Ok((
                    vec![Message {
                        id: 509,
                        at: T0,
                        kind: "room".into(),
                        sender: "dog".into(),
                        room: "team".into(),
                        body: "v=1 kind=ask id=a corr=Team42 | Ready?".into(),
                        ..Default::default()
                    }],
                    true,
                    "510".into(),
                    false,
                )),
                _ => Err("unexpected cursor".into()),
            }
        }
    }

    impl crate::mcp::reviews::ReviewBackend for FakeFeed {}

    fn server() -> Server {
        Server::new("mairc", "0.1.0", Vec::new()).with_events()
    }

    fn handle(feed: &mut FakeFeed, input: &str) -> crate::mcp::Reply {
        let mut sess = Session {
            name: "fox".into(),
            ..Default::default()
        };
        server().handle(feed, &mut sess, input.as_bytes())
    }

    #[derive(Debug, Deserialize)]
    struct Vector {
        #[serde(rename = "in")]
        input: String,
        out: Option<String>,
        #[serde(default)]
        status: u16,
    }

    fn vectors() -> Vec<(String, Vector)> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir("testdata/vectors/mcp-events").unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let vector: Vector =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            out.push((
                path.file_stem().unwrap().to_str().unwrap().to_owned(),
                vector,
            ));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    #[test]
    fn remote_pm_origin_is_structured_in_poll_and_push() {
        let message = Message {
            id: 7,
            sender: "bob".into(),
            kind: "pm".into(),
            body: "hi".into(),
            origin: Some(crate::core::FederationOrigin {
                hub_id: "a".repeat(32),
                handle: "FrogHub-0fH72iL".into(),
            }),
            ..Default::default()
        };
        for push in [false, true] {
            let mut bytes = Vec::new();
            write_occurrence(&mut bytes, "mairc.pm", &message, push);
            let event: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(event["data"]["origin"]["hubId"], "a".repeat(32));
            assert_eq!(event["data"]["origin"]["handle"], "FrogHub-0fH72iL");
            assert_eq!(event["data"]["line"], "pm bob [hub FrogHub-0fH72iL]: hi");
            assert!(event["data"].get("machine").is_none());
        }
    }

    #[test]
    fn event_vectors_match_byte_for_byte() {
        let cases = vectors();
        for required in [
            "server-discover",
            "events-list",
            "poll-from-now",
            "poll-after-cursor",
            "poll-has-more",
            "poll-room",
            "poll-truncated",
            "poll-unknown-cursor",
            "poll-unknown-event",
            "poll-arguments",
            "subscribe-unsupported",
        ] {
            assert!(
                cases.iter().any(|(name, _)| name == required),
                "missing {required}"
            );
        }
        for (name, vector) in cases {
            let mut feed = FakeFeed::new();
            let reply = handle(&mut feed, &vector.input);
            assert!(reply.modern, "{name}");
            assert_eq!(reply.status, vector.status, "{name}");
            assert_eq!(
                String::from_utf8(reply.body).unwrap(),
                vector.out.unwrap(),
                "vector {name}"
            );
        }
    }

    const EVENT_META: &str = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}"#;

    fn poll(params: &str) -> String {
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"events/poll","params":{{{params},{EVENT_META}}}}}"#
        )
    }

    #[test]
    fn event_refusals_and_feed_limits_are_exact() {
        let invalid =
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"invalid params"}}"#;
        for params in [
            r#""cursor":"3""#,
            r#""name":7"#,
            r#""name":"mairc.pm","arguments":[]"#,
            r#""name":"mairc.pm","cursor":3"#,
            r#""name":"mairc.pm","maxEvents":0"#,
            r#""name":"mairc.pm","maxEvents":1.5"#,
            r#""name":"mairc.pm","maxAgeMs":-1"#,
            r#""name":"mairc.pm","maxAgeMs":"5""#,
        ] {
            let mut feed = FakeFeed::new();
            assert_eq!(
                String::from_utf8(handle(&mut feed, &poll(params)).body).unwrap(),
                invalid,
                "{params}"
            );
        }
        let mut feed = FakeFeed::new();
        feed.failing = true;
        assert_eq!(
            String::from_utf8(handle(&mut feed, &poll(r#""name":"mairc.pm""#)).body).unwrap(),
            r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"internal error"}}"#
        );
        for (params, max_age, limit) in [
            (r#""name":"mairc.pm","cursor":null"#, 0, 101),
            (
                r#""name":"mairc.pm","maxAgeMs":60000,"maxEvents":5"#,
                60_000,
                6,
            ),
            (r#""name":"mairc.pm","maxEvents":5000"#, 0, 101),
            (r#""name":"mairc.pm","maxAgeMs":1e300"#, i64::MAX, 101),
        ] {
            let mut feed = FakeFeed::new();
            let reply = handle(&mut feed, &poll(params));
            assert!(String::from_utf8_lossy(&reply.body).contains(r#""resultType":"complete""#));
            assert_eq!((feed.max_age, feed.limit), (max_age, limit), "{params}");
        }
    }

    fn stream_input(event: &str, after: &str, args: Option<&str>) -> String {
        let filter = args
            .map(|args| format!(r#","arguments":{args},"maxAgeMs":60000"#))
            .unwrap_or_default();
        let heartbeat = if args.is_some() {
            ""
        } else {
            r#","heartbeatMs":1000"#
        };
        format!(
            r#"{{"jsonrpc":"2.0","id":"s1","method":"events/stream","params":{{"name":"{event}","cursor":"{after}"{heartbeat}{filter},{EVENT_META}}}}}"#
        )
    }

    fn frame_texts(frames: &[Vec<u8>]) -> Vec<String> {
        frames
            .iter()
            .map(|frame| String::from_utf8(frame.clone()).unwrap())
            .collect()
    }

    #[test]
    fn stream_start_and_steps_emit_backlog_events_and_heartbeat() {
        let mut feed = FakeFeed::new();
        let sess = Session {
            name: "fox".into(),
            ..Default::default()
        };
        let input = stream_input("mairc.pm", "3", None);
        let StreamStart::Started { mut state, batch } =
            stream_start(&mut feed, &sess, input.as_bytes(), T0)
        else {
            panic!("stream did not start");
        };
        let sub = r#","_meta":{"io.modelcontextprotocol/subscriptionId":"s1"}}}"#;
        assert_eq!(
            frame_texts(&batch.frames),
            vec![
                format!(
                    r#"{{"jsonrpc":"2.0","method":"notifications/events/active","params":{{"cursor":"3","truncated":false,"heartbeatMs":5000{sub}"#
                ),
                format!(
                    r#"{{"jsonrpc":"2.0","method":"notifications/events/event","params":{{"eventId":"4","name":"mairc.pm","timestamp":"2026-12-08T10:00:00.000Z","data":{{"from":"dog","text":"hi fox","line":"pm dog: hi fox"}},"cursor":"4"{sub}"#
                ),
                format!(
                    r#"{{"jsonrpc":"2.0","method":"notifications/events/event","params":{{"eventId":"7","name":"mairc.pm","timestamp":"2026-12-08T10:00:01.500Z","data":{{"from":"owl","machine":"spoke1","text":"also \"quoted\"","line":"pm owl@spoke1: also \"quoted\""}},"cursor":"7"{sub}"#
                ),
            ]
        );
        assert_eq!(batch.wait_ms, Some(5000));

        feed.add(Message {
            id: 10,
            at: T0,
            sender: "owl".into(),
            kind: "pm".into(),
            body: "new".into(),
            ..Default::default()
        });
        let batch = stream_step(&mut feed, &mut state, true, T0);
        assert_eq!(
            frame_texts(&batch.frames),
            vec![format!(
                r#"{{"jsonrpc":"2.0","method":"notifications/events/event","params":{{"eventId":"10","name":"mairc.pm","timestamp":"2026-12-08T10:00:00.000Z","data":{{"from":"owl","text":"new","line":"pm owl: new"}},"cursor":"10"{sub}"#
            )]
        );
        assert_eq!(batch.wait_ms, Some(5000));

        feed.add(Message {
            id: 11,
            at: T0,
            sender: "owl".into(),
            kind: "room".into(),
            room: "all".into(),
            body: "not a pm".into(),
            ..Default::default()
        });
        let batch = stream_step(&mut feed, &mut state, true, T0);
        assert!(batch.frames.is_empty());
        assert_eq!(batch.wait_ms, Some(5000));
        let batch = stream_step(&mut feed, &mut state, false, T0);
        assert_eq!(
            frame_texts(&batch.frames),
            vec![format!(
                r#"{{"jsonrpc":"2.0","method":"notifications/events/heartbeat","params":{{"cursor":"11"{sub}"#
            )]
        );
    }

    #[test]
    fn filtered_polls_and_streams_drain_empty_pages() {
        let args = r##"{"sender":"DOG","room":"#Team","mention":false,"urgent":false,"kind":"ask","corr":"Team42"}"##;
        let mut feed = FakeFeed::new();
        for (after, want) in [
            (
                "3",
                r#""events":[],"cursor":"503","truncated":false,"hasMore":true"#,
            ),
            ("503", r#""cursor":"510","truncated":true,"hasMore":false"#),
        ] {
            let input = format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"events/poll","params":{{"name":"mairc.room","cursor":"{after}","arguments":{args},"maxAgeMs":60000,{EVENT_META}}}}}"#
            );
            let reply = handle(&mut feed, &input);
            assert!(
                String::from_utf8_lossy(&reply.body).contains(want),
                "after {after}: {}",
                String::from_utf8_lossy(&reply.body)
            );
        }
        for bad in [
            "null",
            r#"{"sender":"x"}"#,
            r###"{"room":"##team"}"###,
            r#"{"urgent":null}"#,
            r#"{"mention":1}"#,
            r#"{"other":true}"#,
            r#"{"kind":"unknown"}"#,
            r#"{"corr":"bad space"}"#,
        ] {
            let input = format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"events/poll","params":{{"name":"mairc.room","cursor":"3","arguments":{bad},"maxAgeMs":60000,{EVENT_META}}}}}"#
            );
            let reply = handle(&mut feed, &input);
            assert!(
                String::from_utf8_lossy(&reply.body).contains(r#""code":-32602"#),
                "invalid {bad}: {}",
                String::from_utf8_lossy(&reply.body)
            );
        }

        let sess = Session {
            name: "fox".into(),
            ..Default::default()
        };
        let input = stream_input("mairc.room", "3", Some(args));
        let StreamStart::Started { mut state, batch } =
            stream_start(&mut feed, &sess, input.as_bytes(), T0)
        else {
            panic!("filtered stream did not start");
        };
        let sent = frame_texts(&batch.frames);
        for (index, part) in [
            r#"events/active","params":{"cursor":"503","truncated":false"#,
            r#"events/active","params":{"cursor":"508","truncated":true"#,
            r#"events/event","params":{"eventId":"509""#,
        ]
        .iter()
        .enumerate()
        {
            assert!(sent[index].contains(part), "{index}: {}", sent[index]);
        }
        let batch = stream_step(&mut feed, &mut state, false, T0);
        assert!(
            frame_texts(&batch.frames)[0].contains(r#"events/heartbeat","params":{"cursor":"510""#)
        );
    }

    #[test]
    fn db_backed_poll_reads_real_messages() {
        let settings = Settings {
            private_cooldown_s: 0,
            public_cooldown_s: 0,
            ..Default::default()
        };
        let mut hub = Hub::open_memory(settings).unwrap();
        hub.now = T0;
        hub.set_name("fox", "seat-fox", None).unwrap();
        hub.set_name("dog", "seat-dog", None).unwrap();
        hub.send("dog", &["fox".into()], "hi fox").unwrap();
        let mut sess = Session {
            name: "fox".into(),
            ..Default::default()
        };
        let input = format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"events/poll","params":{{"name":"mairc.pm","cursor":"0",{EVENT_META}}}}}"#
        );
        let reply = server().handle(&mut hub, &mut sess, input.as_bytes());
        let body = String::from_utf8(reply.body).unwrap();
        assert!(body.contains(r#""eventId":"1""#), "{body}");
        assert!(
            body.contains(r#""timestamp":"2026-12-08T10:00:00.000Z""#),
            "{body}"
        );
        assert!(body.contains(r#""line":"pm dog: hi fox""#), "{body}");
    }
    #[test]
    fn room_policy_denies_filtered_room_events_and_records_audit() {
        let mut feed = FakeFeed::new();
        let mut sess = Session {
            name: "fox".into(),
            limit: crate::core::SendLimit {
                policy: Some(crate::core::MachinePolicy {
                    rooms: vec!["all".into()],
                    send: "both".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        let input = format!(
            r##"{{"jsonrpc":"2.0","id":9,"method":"events/poll","params":{{"name":"mairc.room","cursor":"3","arguments":{{"room":"#team"}},{EVENT_META}}}}}"##
        );
        let reply = server().handle(&mut feed, &mut sess, input.as_bytes());
        assert_eq!(
            String::from_utf8(reply.body).unwrap(),
            r#"{"jsonrpc":"2.0","id":9,"error":{"code":-32024,"message":"forbidden"}}"#
        );
        assert!(feed.denied);

        let allowed = format!(
            r##"{{"jsonrpc":"2.0","id":10,"method":"events/poll","params":{{"name":"mairc.room","cursor":"3","arguments":{{"room":"#ALL"}},"maxAgeMs":60000,{EVENT_META}}}}}"##
        );
        let reply = server().handle(&mut feed, &mut sess, allowed.as_bytes());
        assert!(
            !String::from_utf8_lossy(&reply.body).contains(r#""error""#),
            "{}",
            String::from_utf8_lossy(&reply.body)
        );
    }

    #[test]
    fn stream_start_refuses_before_any_frame_and_from_now_is_active_only() {
        for (session_name, event, want) in [
            (
                "",
                "mairc.pm",
                r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32024,"message":"no name: call irc_name"}}"#,
            ),
            (
                "fox",
                "x",
                r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32023,"message":"not found","data":{"kind":"event"}}}"#,
            ),
        ] {
            let mut feed = FakeFeed::new();
            let sess = Session {
                name: session_name.into(),
                ..Default::default()
            };
            let input = format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"events/stream","params":{{"name":"{event}",{EVENT_META}}}}}"#
            );
            let StreamStart::Reply { status, body } =
                stream_start(&mut feed, &sess, input.as_bytes(), T0)
            else {
                panic!("{event} unexpectedly started");
            };
            assert_eq!(status, 200);
            assert_eq!(String::from_utf8(body).unwrap(), want);
        }

        let mut feed = FakeFeed::new();
        let sess = Session {
            name: "fox".into(),
            ..Default::default()
        };
        let input = format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"events/list","params":{{{EVENT_META}}}}}"#
        );
        assert!(matches!(
            stream_start(&mut feed, &sess, input.as_bytes(), T0),
            StreamStart::Reply { .. }
        ));

        let input = format!(
            r#"{{"jsonrpc":"2.0","id":"s1","method":"events/stream","params":{{"name":"mairc.pm",{EVENT_META}}}}}"#
        );
        let StreamStart::Started { batch, .. } =
            stream_start(&mut feed, &sess, input.as_bytes(), T0)
        else {
            panic!("from-now stream did not start");
        };
        assert_eq!(batch.frames.len(), 1);
        let frame = String::from_utf8(batch.frames[0].clone()).unwrap();
        assert!(
            frame.contains(
                r#"events/active","params":{"cursor":"9","truncated":false,"heartbeatMs":30000"#
            ),
            "{frame}"
        );
    }

    #[test]
    fn stream_start_enforces_room_policy_before_reading() {
        let mut feed = FakeFeed::new();
        let sess = Session {
            name: "fox".into(),
            limit: crate::core::SendLimit {
                policy: Some(crate::core::MachinePolicy {
                    rooms: vec!["team".into()],
                    ..Default::default()
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        let input = format!(
            r##"{{"jsonrpc":"2.0","id":2,"method":"events/stream","params":{{"name":"mairc.room","arguments":{{"room":"#other"}},{EVENT_META}}}}}"##
        );
        let StreamStart::Reply { body, .. } = stream_start(&mut feed, &sess, input.as_bytes(), T0)
        else {
            panic!("forbidden stream started");
        };
        assert!(String::from_utf8_lossy(&body).contains(r#""code":-32024"#));
        assert!(feed.denied);
    }
}
