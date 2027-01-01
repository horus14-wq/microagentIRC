//! Define the public wire fields for notice and review operations.
//! Preserve field order and HTML escaping for compatibility with existing clients.

use serde::{Deserialize, Deserializer, Serialize};

/// Decodes like Go's `encoding/json`: absent keys and explicit nulls leave the zero value.
pub(crate) fn de_string<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

/// Decodes an optional integer the way Go leaves a missing or null field at zero.
pub(crate) fn de_i64<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    Ok(Option::<i64>::deserialize(d)?.unwrap_or_default())
}

/// Serde's `skip_serializing_if` predicate matching Go's `omitempty`.
fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

/// One immutable report addressed to a private inbox (`core.JobNotice`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobNotice {
    #[serde(default, deserialize_with = "de_i64")]
    pub id: i64,
    #[serde(default, deserialize_with = "de_string")]
    pub job: String,
    #[serde(default, deserialize_with = "de_string")]
    pub update: String,
    #[serde(default, deserialize_with = "de_string")]
    pub state: String,
    #[serde(default, deserialize_with = "de_string")]
    pub summary: String,
    #[serde(rename = "at_ms", default, deserialize_with = "de_i64")]
    pub at_ms: i64,
}

/// A page of notices: selected reports plus the consumer's replay position (`core.NoticePage`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticePage {
    #[serde(
        rename = "notices",
        default,
        skip_serializing_if = "is_default",
        deserialize_with = "de_i64"
    )]
    pub version: i64,
    pub items: Vec<JobNotice>,
    #[serde(default, deserialize_with = "de_i64")]
    pub cursor: i64,
    #[serde(default, skip_serializing_if = "is_default")]
    pub gap: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub more: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub offered: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub acknowledged: bool,
    #[serde(
        rename = "deadline_ms",
        default,
        skip_serializing_if = "is_default",
        deserialize_with = "de_i64"
    )]
    pub deadline_ms: i64,
}

/// The current outcome of one private peer review (`core.Review`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    #[serde(default, deserialize_with = "de_string")]
    pub id: String,
    #[serde(default, deserialize_with = "de_string")]
    pub from: String,
    #[serde(default, deserialize_with = "de_string")]
    pub to: String,
    #[serde(default, deserialize_with = "de_string")]
    pub text: String,
    #[serde(default, deserialize_with = "de_string")]
    pub state: String,
    #[serde(default, deserialize_with = "de_string")]
    pub reply: String,
    #[serde(default, deserialize_with = "de_i64")]
    pub revision: i64,
    #[serde(rename = "created_ms", default, deserialize_with = "de_i64")]
    pub created_ms: i64,
    #[serde(rename = "updated_ms", default, deserialize_with = "de_i64")]
    pub updated_ms: i64,
    #[serde(rename = "deadline_ms", default, deserialize_with = "de_i64")]
    pub deadline_ms: i64,
}

/// Pending inbox work or one authorized review (`core.ReviewPage`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewPage {
    pub items: Vec<Review>,
}

/// One authorized notice operation (`core.NoticeCommand`). Digests only, never bearer values.
#[derive(Clone, Debug, Default)]
pub struct NoticeCommand {
    /// Digest of the registering session id; moves routes only for the same occupant.
    pub origin: String,
    pub action: String,
    pub owner: String,
    pub grant: String,
    /// Proven worker ID, sealed delegation and envelope expiry in Unix milliseconds.
    pub(crate) delegation: Option<(String, String, i64)>,
    pub issuer: String,
    pub name: String,
    pub seat: String,
    pub job: String,
    pub update: String,
    pub state: String,
    pub summary: String,
    /// Unix milliseconds.
    pub now: i64,
    pub deadline: i64,
    pub cursor: i64,
}

/// One authenticated review operation (`core.ReviewCommand`). `ttl` is seconds; times are ms.
#[derive(Clone, Debug, Default)]
pub struct ReviewCommand {
    pub action: String,
    pub owner: String,
    pub issuer: String,
    /// Live session name and seat, used only by `bind`.
    pub name: String,
    pub seat: String,
    pub id: String,
    pub to: String,
    pub text: String,
    pub op: String,
    pub state: String,
    /// Unix milliseconds.
    pub now: i64,
    /// Seconds.
    pub ttl: i64,
    /// Only new protected invitations must fit within their envelope lifetime.
    pub(crate) protected_until_ms: Option<i64>,
    pub revision: i64,
}

/// Errors from the coordination surface. `Display` matches the Go sentinel texts; `status`
/// is the HTTP status the daemon answered with for each kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoordError {
    /// `core.ErrNoRoute`: "notice route unavailable".
    NoRoute,
    /// `core.ErrConflict`: "conflicting update".
    Conflict,
    /// `core.ErrQuota`: "quota reached".
    Quota,
    /// `core.ErrReviewDenied`: "review not allowed".
    ReviewDenied,
    /// `core.ErrReviewInput`: "invalid review request".
    ReviewInput,
    /// `core.ErrSendBudget`: "send budget exhausted".
    SendBudget,
    /// SQLite or other store failure; the daemon answers 503.
    Db(String),
    /// Any other failure; the daemon answers 503.
    Other(String),
}

impl CoordError {
    /// The HTTP status the daemon maps this error to (404/409/429/403/400/503).
    pub fn status(&self) -> u16 {
        match self {
            Self::NoRoute => 404,
            Self::Conflict => 409,
            Self::Quota | Self::SendBudget => 429,
            Self::ReviewDenied => 403,
            Self::ReviewInput => 400,
            Self::Db(_) | Self::Other(_) => 503,
        }
    }
}

impl std::fmt::Display for CoordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoRoute => "notice route unavailable",
            Self::Conflict => "conflicting update",
            Self::Quota => "quota reached",
            Self::ReviewDenied => "review not allowed",
            Self::ReviewInput => "invalid review request",
            Self::SendBudget => "send budget exhausted",
            Self::Db(e) | Self::Other(e) => e,
        })
    }
}

impl std::error::Error for CoordError {}

impl From<rusqlite::Error> for CoordError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(e.to_string())
    }
}

/// `encoding/json` string quoting: short escapes for `\n`, `\r`, `\t`; `\u00XX` for other
/// control bytes; `<`, `>`, `&` and U+2028/U+2029 escaped; all else raw UTF-8.
pub(crate) fn go_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `json.Marshal` of a `core.Review`, used for journal snapshots and page output.
pub(crate) fn review_json(r: &Review) -> String {
    let revision = r.revision;
    let created_ms = r.created_ms;
    let updated_ms = r.updated_ms;
    let deadline_ms = r.deadline_ms;
    format!(
        "{{\"id\":{},\"from\":{},\"to\":{},\"text\":{},\"state\":{},\"reply\":{},\"revision\":{revision},\"created_ms\":{created_ms},\"updated_ms\":{updated_ms},\"deadline_ms\":{deadline_ms}}}",
        go_quote(&r.id),
        go_quote(&r.from),
        go_quote(&r.to),
        go_quote(&r.text),
        go_quote(&r.state),
        go_quote(&r.reply)
    )
}

impl JobNotice {
    fn to_go_json(&self) -> String {
        let id = self.id;
        let at_ms = self.at_ms;
        format!(
            "{{\"id\":{id},\"job\":{},\"update\":{},\"state\":{},\"summary\":{},\"at_ms\":{at_ms}}}",
            go_quote(&self.job),
            go_quote(&self.update),
            go_quote(&self.state),
            go_quote(&self.summary)
        )
    }
}

impl NoticePage {
    /// Go `json.Marshal` bytes of the page: field order and `omitempty` rules preserved.
    pub fn to_go_json(&self) -> String {
        let mut out = String::from("{");
        let mut first = true;
        let field = |out: &mut String, first: &mut bool, key: &str, val: String| {
            if !*first {
                out.push(',');
            }
            *first = false;
            out.push_str(key);
            out.push(':');
            out.push_str(&val);
        };
        if self.version != 0 {
            field(
                &mut out,
                &mut first,
                "\"notices\"",
                self.version.to_string(),
            );
        }
        let items = self
            .items
            .iter()
            .map(JobNotice::to_go_json)
            .collect::<Vec<_>>()
            .join(",");
        field(&mut out, &mut first, "\"items\"", format!("[{items}]"));
        field(&mut out, &mut first, "\"cursor\"", self.cursor.to_string());
        if self.gap {
            field(&mut out, &mut first, "\"gap\"", "true".into());
        }
        if self.more {
            field(&mut out, &mut first, "\"more\"", "true".into());
        }
        if self.offered {
            field(&mut out, &mut first, "\"offered\"", "true".into());
        }
        if self.acknowledged {
            field(&mut out, &mut first, "\"acknowledged\"", "true".into());
        }
        if self.deadline_ms != 0 {
            field(
                &mut out,
                &mut first,
                "\"deadline_ms\"",
                self.deadline_ms.to_string(),
            );
        }
        out.push('}');
        out
    }
}

impl ReviewPage {
    /// Go `json.Marshal` bytes of the page.
    pub fn to_go_json(&self) -> String {
        let items = self
            .items
            .iter()
            .map(review_json)
            .collect::<Vec<_>>()
            .join(",");
        format!("{{\"items\":[{items}]}}")
    }
}
