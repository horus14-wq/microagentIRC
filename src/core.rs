//! Values shared across transport, chat and SQLite. Times are Unix milliseconds.
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(crate) fn now_ms() -> i64 {
    (OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

/// Formats UTC timestamps with the shortest exact fractional second for wire messages.
pub(crate) fn rfc3339_ms(ms: i64) -> String {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .ok()
        .and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_default()
}

/// Formats timestamps at second precision for token files and log lines.
pub(crate) fn rfc3339(ms: i64) -> String {
    OffsetDateTime::from_unix_timestamp(ms.div_euclid(1_000))
        .ok()
        .and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_default()
}

/// Converts an RFC3339 timestamp with an explicit zone to Unix milliseconds.
pub(crate) fn parse_rfc3339(text: &str) -> Option<i64> {
    let t = OffsetDateTime::parse(text, &Rfc3339).ok()?;
    Some(t.unix_timestamp_nanos().div_euclid(1_000_000) as i64)
}

/// Returns the local minute after midnight, using UTC if zone data is unavailable.
pub(crate) fn local_minute_of_day(ms: i64) -> i64 {
    let Ok(utc) = OffsetDateTime::from_unix_timestamp(ms.div_euclid(1_000)) else {
        return 0;
    };
    let local = time::UtcOffset::local_offset_at(utc)
        .ok()
        .and_then(|offset| utc.checked_to_offset(offset))
        .unwrap_or(utc);
    i64::from(local.hour()) * 60 + i64::from(local.minute())
}

/// Displays the local wall clock time of a message in the terminal.
pub(crate) fn local_hhmm(ms: i64) -> String {
    let minute = local_minute_of_day(ms);
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Settings {
    pub max_private_len: i64,
    pub max_public_len: i64,
    pub max_room_lines: i64,
    pub private_enabled: bool,
    pub public_enabled: bool,
    pub private_cooldown_s: i64,
    pub public_cooldown_s: i64,
    pub keep_messages: i64,
    pub keep_hours: i64,
    pub check_private_every: i64,
    pub check_room_every: i64,
    pub max_rooms: i64,
    pub max_rooms_per_agent: i64,
    pub listen: String,
    pub hook_timeout_ms: i64,
    pub hub: String,
    /// Maximum lifetime of new messages in seconds.
    pub federation_ttl_s: i64,
    /// Initial retry delay in milliseconds.
    pub federation_retry_initial_ms: i64,
    /// Maximum retry delay including jitter in milliseconds.
    pub federation_retry_max_ms: i64,
    /// Maximum pending outbound entries per sender.
    pub federation_queue_agent: i64,
    /// Maximum pending outbound entries per destination.
    pub federation_queue_peer: i64,
    /// Maximum pending outbound entries across the hub.
    pub federation_queue_hub: i64,
    /// Maximum per-peer ingress refill per minute.
    pub federation_peer_per_minute: i64,
    /// Maximum ingress burst per peer.
    pub federation_peer_burst: i64,
    /// Shared ingress refill per minute.
    pub federation_hub_per_minute: i64,
    /// Maximum ingress burst across the hub.
    pub federation_hub_burst: i64,
    /// Remote PMs and failure notices per hook or fresh spoke offer.
    ///
    /// The bound applies equally to Unix sockets and local Windows named pipes.
    pub federation_hook_lines: i64,
    /// Local freshness limit in milliseconds, capped by the hub grant.
    pub spoke_buffer_ms: i64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_private_len: 512,
            max_public_len: 256,
            max_room_lines: 10,
            private_enabled: true,
            public_enabled: true,
            private_cooldown_s: 10,
            public_cooldown_s: 60,
            keep_messages: 1000,
            keep_hours: 24,
            check_private_every: 1,
            check_room_every: 10,
            max_rooms: 64,
            max_rooms_per_agent: 8,
            listen: "127.0.0.1:4747".into(),
            hook_timeout_ms: 1000,
            hub: String::new(),
            federation_ttl_s: 300,
            federation_retry_initial_ms: 1000,
            federation_retry_max_ms: 24000,
            federation_queue_agent: 8,
            federation_queue_peer: 128,
            federation_queue_hub: 512,
            federation_peer_per_minute: 30,
            federation_peer_burst: 10,
            federation_hub_per_minute: 60000,
            federation_hub_burst: 1000,
            federation_hook_lines: 5,
            spoke_buffer_ms: 30000,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MachinePolicy {
    pub role: String,
    pub rooms: Vec<String>,
    pub send: String,
    /// Omission permits every recipient. A present empty list permits none.
    pub recipients: Option<Vec<String>>,
    pub max_recipients: i64,
    pub sends_per_minute: i64,
    pub notices: bool,
    pub reviews: bool,
}

impl MachinePolicy {
    /// Applies the role's private recipient restriction independently of the token mode.
    pub fn allows_recipient(&self, name: &str) -> bool {
        self.recipients
            .as_ref()
            .is_none_or(|allowed| allowed.iter().any(|n| n.eq_ignore_ascii_case(name)))
    }

    pub fn allows_room(&self, key: &str) -> bool {
        self.rooms.iter().any(|r| r == key)
    }
    pub fn can_send_private(&self) -> bool {
        matches!(self.send.as_str(), "private" | "both")
    }
    pub fn can_send_rooms(&self) -> bool {
        !self.rooms.is_empty() && matches!(self.send.as_str(), "rooms" | "both")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SendLimit {
    pub policy: Option<MachinePolicy>,
    pub read_only: bool,
    pub to: Vec<String>,
}

#[derive(Clone, Default)]
pub(crate) struct Session {
    pub name: String,
    pub seat: String,
    pub acting: bool,
    pub send_scope: String,
    pub held_by_other: HashSet<String>,
    pub limit: SendLimit,
    pub envelope: Option<Envelope>,
    pub review_key: String,
    pub review_supplied: bool,
    pub issuer: String,
}

impl Session {
    /// Stable managed identity after proof. Legacy and provisional sessions have none.
    pub(crate) fn agent_id(&self) -> Option<&str> {
        crate::conversation::agent_id(&self.seat)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Agent {
    pub name: String,
    pub seat: String,
    pub machine: String,
    pub last_seen: i64,
    pub last_public_at: i64,
    pub last_private_at: i64,
    pub doing: String,
    pub doing_at: i64,
}

/// Verified remote sender attribution captured from local pairing state at delivery.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct FederationOrigin {
    /// Immutable full hub identifier, independent of aliases and transport keys.
    pub hub_id: String,
    /// Locally approved display label with a short disambiguating suffix.
    pub handle: String,
}

/// One directed private message carried by an authenticated, negotiated DM stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct FederatedDm {
    /// Random 128-bit lowercase hexadecimal identifier reused on every retry.
    pub id: String,
    /// Stable hub ID bound to the ingress stream's authenticated peer.
    pub origin: String,
    /// Final receiving hub ID, never a relay.
    pub destination: String,
    /// Agent spelling attested by the originating hub.
    pub sender: String,
    /// Case-folded agent name on the receiving hub.
    pub recipient: String,
    /// Untrusted plain text, excluding line breaks and control characters.
    pub text: String,
    /// Origin-local lifetime left when this particular attempt starts, in milliseconds.
    /// The receiver measures its own negotiation and IPC lease separately.
    pub remaining_ms: u64,
}

impl FederatedDm {
    /// Encode immutable fields in protocol order using unsigned big-endian UTF-8 byte lengths.
    pub(crate) fn immutable_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for value in [
            &self.origin,
            &self.destination,
            &self.id,
            &self.sender,
            &self.recipient,
            &self.text,
        ] {
            // The frame ceiling is far smaller than the length field.
            bytes.extend_from_slice(&(value.len() as u32).to_be_bytes());
            bytes.extend_from_slice(value.as_bytes());
        }
        bytes
    }

    /// Bind a receipt to the immutable message, independent of transport, clocks and retry count.
    pub(crate) fn digest(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        Sha256::digest(self.immutable_bytes()).into()
    }
}

/// A visible chat entry with optional authenticated attribution for remote private messages.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Message {
    pub id: i64,
    pub at: i64,
    pub sender: String,
    pub machine: String,
    pub kind: String,
    pub room: String,
    pub body: String,
    /// Present only for an inbox row committed from a verified remote pairing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<FederationOrigin>,
}

impl Message {
    pub fn line(&self) -> String {
        let mut out = self.kind.clone();
        if !self.room.is_empty() && self.room != "all" {
            out.push_str(" #");
            out.push_str(&self.room);
        }
        if !self.sender.is_empty() {
            out.push(' ');
            out.push_str(&self.sender);
            if let Some(origin) = &self.origin {
                out.push_str(" [hub ");
                out.push_str(&origin.handle);
                out.push(']');
            } else if !self.machine.is_empty() {
                out.push('@');
                out.push_str(&self.machine);
            }
        }
        out.push_str(": ");
        out.push_str(&self.body);
        out
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Topic {
    pub text: String,
    pub setter: String,
    pub machine: String,
    pub at: i64,
}
impl Topic {
    pub fn message(&self) -> Message {
        Message {
            sender: self.setter.clone(),
            machine: self.machine.clone(),
            body: self.text.clone(),
            at: self.at,
            kind: "topic".into(),
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Seen {
    pub name: String,
    pub doing: String,
    pub age: i64,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct EventFilter {
    pub kind: String,
    pub correlation: String,
    pub sender: String,
    pub room: String,
    pub mention: Option<bool>,
    pub urgent: Option<bool>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SendReceipt {
    pub scope: String,
    pub destination: String,
    pub key: String,
    pub fingerprint: String,
    pub message_id: i64,
    pub accepted: i64,
}

pub(crate) fn valid_room(s: &str) -> bool {
    // A reserved agent name such as "all" can still name a room.
    s.strip_prefix('#').is_some_and(|name| {
        (2..=24).contains(&name.len())
            && name.as_bytes()[0].is_ascii_alphabetic()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
}
pub(crate) fn room_key(s: &str) -> String {
    s.strip_prefix('#').unwrap_or(s).to_ascii_lowercase()
}
pub(crate) fn check_doing(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.chars().any(char::is_control) {
        return Err("bad doing".into());
    }
    if text.chars().count() > 60 {
        return Err("too long".into());
    }
    Ok(text.into())
}

// This is Unicode L, M, N, P or S, plus ASCII space, matching unicode.IsPrint.
pub(crate) fn printable(s: &str) -> bool {
    use unicode_general_category::{GeneralCategory::*, get_general_category};
    s.chars().all(|c| {
        c == ' '
            || !matches!(
                get_general_category(c),
                Control
                    | Format
                    | LineSeparator
                    | ParagraphSeparator
                    | PrivateUse
                    | SpaceSeparator
                    | Surrogate
                    | Unassigned
            )
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Envelope {
    #[serde(rename = "v")]
    pub version: i64,
    pub kind: String,
    pub id: String,
    #[serde(rename = "corr")]
    pub correlation: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub state: String,
    #[serde(rename = "sev", default, skip_serializing_if = "String::is_empty")]
    pub severity: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reply_to: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub r#ref: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub ttl: i64,
}
fn is_zero(value: &i64) -> bool {
    *value == 0
}

pub(crate) fn valid_correlation(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
}
pub(crate) fn valid_envelope_kind(k: &str) -> bool {
    matches!(
        k,
        "claim"
            | "release"
            | "blocked"
            | "done"
            | "ask"
            | "answer"
            | "handoff"
            | "verify"
            | "decision"
            | "correction"
    )
}

impl Envelope {
    pub fn render(&self, text: &str) -> Result<String, String> {
        if self.version != 1
            || !valid_correlation(&self.id)
            || !valid_correlation(&self.correlation)
            || !(0..=86400).contains(&self.ttl)
            || text.trim().is_empty()
            || !printable(text)
            || !valid_envelope_kind(&self.kind)
            || (self.kind == "correction" && self.reply_to.is_empty())
        {
            return Err("bad message metadata".into());
        }
        let mut out = format!(
            "v=1 kind={} id={} corr={}",
            self.kind, self.id, self.correlation
        );
        for (key, val) in [
            ("state", &self.state),
            ("sev", &self.severity),
            ("reply_to", &self.reply_to),
            ("ref", &self.r#ref),
        ] {
            if !val.is_empty() {
                if !valid_correlation(val) {
                    return Err("bad message metadata".into());
                }
                out.push(' ');
                out.push_str(key);
                out.push('=');
                out.push_str(val);
            }
        }
        if self.ttl != 0 {
            out.push_str(&format!(" ttl={}", self.ttl));
        }
        Ok(format!("{out} | {}", text.trim()))
    }
}

/// Text prefixes support local display and filters. They never confer a receipt.
pub(crate) fn parse_envelope(body: &str) -> Option<(Envelope, String)> {
    let (prefix, text) = body.split_once(" | ")?;
    if !prefix.starts_with("v=1 ") {
        return None;
    }
    let mut fields = HashMap::new();
    for tok in prefix.split_whitespace() {
        let (key, value) = tok.split_once('=')?;
        if key.is_empty() || value.is_empty() || fields.insert(key, value).is_some() {
            return None;
        }
    }
    let get = |key: &str| fields.get(key).copied().unwrap_or_default().to_owned();
    let ttl = match fields.get("ttl") {
        Some(val) => val.parse::<i64>().ok().filter(|v| *v > 0)?,
        None => 0,
    };
    let env = Envelope {
        version: 1,
        kind: get("kind"),
        id: get("id"),
        correlation: get("corr"),
        state: get("state"),
        severity: get("sev"),
        reply_to: get("reply_to"),
        r#ref: get("ref"),
        ttl,
    };
    env.render(text).ok()?;
    Some((env, text.trim().into()))
}

/// The dispatcher serializes short operations. No socket wait holds the database.
pub(crate) struct Hub {
    pub db: rusqlite::Connection,
    /// Enabled only on an explicitly configured hub after its private schema is ready.
    pub federation_enabled: bool,
    /// Legacy restrictions also apply after an operator moves a seat back to its prior connection.
    /// A configured legacy role policy requires an explicit mapping before spoke admission.
    pub legacy_restricted: bool,
    /// The authenticated spoke coordinator owns private reads during a scoped MCP operation.
    pub spoke_room_only: bool,
    /// Preserve pending ordinary private mail when an encrypted-only client reads rooms.
    pub protected_room_only: bool,
    pub settings: Settings,
    pub now: i64,
    pub chat: crate::chat::ChatState,
    pub policy: Option<MachinePolicy>,
    pub budget_exhausted: bool,
    pub budget_denied: bool,
    pub charged: bool,
    pub denied: bool,
    pub issuers: HashMap<String, SendLimit>,
}

impl Hub {
    pub fn new(db: rusqlite::Connection, settings: Settings) -> Self {
        Self {
            db,
            federation_enabled: false,
            legacy_restricted: false,
            spoke_room_only: false,
            protected_room_only: false,
            settings,
            now: now_ms(),
            chat: Default::default(),
            policy: None,
            budget_exhausted: false,
            budget_denied: false,
            charged: false,
            denied: false,
            issuers: HashMap::new(),
        }
    }
    pub fn charge(&mut self) -> Result<(), String> {
        if self.budget_exhausted {
            self.budget_denied = true;
            return Err("send budget exhausted".into());
        }
        self.charged = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Settings, parse_envelope, parse_rfc3339, rfc3339, rfc3339_ms};

    #[test]
    fn default_room_is_reserved_only_for_agents() {
        assert!(super::valid_room("#all"));
        assert!(!crate::names::valid("all"));
    }

    #[test]
    fn time_encodings_match_wire_and_token_files() {
        for (ms, text) in [
            (0, "1970-01-01T00:00:00Z"),
            (-1, "1969-12-31T23:59:59.999Z"),
            (120, "1970-01-01T00:00:00.12Z"),
            (175_800_000_001, "1975-07-28T17:20:00.001Z"),
        ] {
            assert_eq!(rfc3339_ms(ms), text);
            assert_eq!(parse_rfc3339(text), Some(ms));
        }
        assert_eq!(parse_rfc3339("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(rfc3339(-1), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn config_vector() {
        assert_eq!(
            serde_json::to_string_pretty(&Settings::default()).unwrap(),
            include_str!("../testdata/vectors/config.default.json").trim_end()
        );
    }

    #[test]
    fn envelope_text_is_only_a_hint() {
        let text = "v=1 kind=correction id=m.2 corr=r7 reply_to=m.1 ttl=1 | a & b";
        let (e, body) = parse_envelope(text).unwrap();
        assert_eq!(e.render(&body).unwrap(), text);
        for bad in [
            "v=1 kind=correction id=m corr=r | text",
            "v=1 kind=ask id=m id=x corr=r | text",
            "v=1 kind=ask id=m corr=r ttl=0 | text",
            "v=1 kind=ask id=m corr=r | a\nb",
        ] {
            assert!(parse_envelope(bad).is_none());
        }
    }
}
