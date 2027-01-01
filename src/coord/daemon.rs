//! Parse coordination requests and validate their job, inbox and review credentials.
//! The HTTP dispatcher resolves the caller and manages long polls outside the database owner.

use super::store::Allow;
use super::types::{CoordError, NoticeCommand, ReviewCommand, ReviewPage, de_i64, de_string};
use crate::core::{Hub, Session};
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// SHA-256 hex digest, matching Go's `noticeDigest`.
pub fn notice_digest(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

/// Whether `s` is 64 lowercase hex characters (`noticeKey`).
pub fn notice_key(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Job and operation label rule shared by notices and reviews (`noticeLabel`, `reviewOp`).
pub fn notice_label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

/// 32-char lowercase hex review id check (`reviewHex(s, 32)`).
pub fn review_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Inbox proof digest: `noticeDigest(X-Mairc-Inbox)` becomes the command owner.
pub fn inbox_owner(key: &str) -> String {
    notice_digest(key)
}

/// Review owner digest for a validated `X-Mairc-Review` key.
pub fn review_owner(key: &str) -> String {
    notice_digest(&format!("review:{key}"))
}

/// Route origin digest bound to an MCP session id (`noticeDigest("notice:"+id)`).
pub fn notice_origin(session: &str) -> String {
    notice_digest(&format!("notice:{session}"))
}

/// Fields accepted by the notice endpoint before resolving the credential owner.
#[derive(Clone, Debug, Default)]
pub struct NoticeInput {
    pub action: String,
    pub job: String,
    pub grant: String,
    pub ttl: i64,
    pub cursor: i64,
    pub wait_ms: i64,
    pub update: String,
    pub state: String,
    pub summary: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoticeWire {
    #[serde(default, deserialize_with = "de_string")]
    action: String,
    #[serde(default, deserialize_with = "de_string")]
    job: String,
    #[serde(default, deserialize_with = "de_string")]
    grant: String,
    #[serde(default, deserialize_with = "de_i64")]
    ttl: i64,
    #[serde(default, deserialize_with = "de_i64")]
    cursor: i64,
    #[serde(rename = "wait_ms", default, deserialize_with = "de_i64")]
    wait_ms: i64,
    #[serde(default, deserialize_with = "de_string")]
    update: String,
    #[serde(default, deserialize_with = "de_string")]
    state: String,
    #[serde(default, deserialize_with = "de_string")]
    summary: String,
}

impl NoticeInput {
    /// Strict decode plus `valid()`: unknown fields, trailing data and bad UTF-8 all reject.
    pub fn parse(body: &[u8]) -> Option<Self> {
        Self::decode(body, false)
    }

    /// Protected registration uses an authenticated delegation instead of a bearer.
    pub(crate) fn protected(body: &[u8]) -> Option<Self> {
        Self::decode(body, true)
    }

    fn decode(body: &[u8], protected: bool) -> Option<Self> {
        let w: NoticeWire = serde_json::from_slice(body).ok()?;
        let input = Self {
            action: w.action,
            job: w.job,
            grant: w.grant,
            ttl: w.ttl,
            cursor: w.cursor,
            wait_ms: w.wait_ms,
            update: w.update,
            state: w.state,
            summary: w.summary,
        };
        let valid = if protected {
            input.valid_for(true)
        } else {
            input.valid()
        };
        valid.then_some(input)
    }

    /// Job labels are routing metadata, including on worker-side grant lookups.
    pub(crate) fn valid_job(job: &str) -> bool {
        notice_label(job)
    }

    /// `noticeInput.valid`: fields each action forbids, then per-action rules.
    pub fn valid(&self) -> bool {
        self.valid_for(false)
    }

    fn valid_for(&self, protected: bool) -> bool {
        if (self.action != "poll" && self.wait_ms != 0)
            || (self.action != "register" && (!self.grant.is_empty() || self.ttl != 0))
            || (self.action != "register" && self.action != "revoke" && !self.job.is_empty())
            || (self.action != "poll" && self.action != "ack" && self.cursor != 0)
            || (self.action != "report"
                && (!self.summary.is_empty() || !self.update.is_empty() || !self.state.is_empty()))
        {
            return false;
        }
        match self.action.as_str() {
            "register" => {
                notice_label(&self.job)
                    && (if protected {
                        self.grant.is_empty()
                    } else {
                        notice_key(&self.grant)
                    })
                    && (1..=86400).contains(&self.ttl)
            }
            "revoke" => notice_label(&self.job),
            "ack" => self.cursor > 0,
            "poll" => self.cursor >= 0 && (0..=3000).contains(&self.wait_ms),
            "hook" | "status" | "check" | "resume" => self.cursor == 0,
            "report" => {
                matches!(
                    self.state.as_str(),
                    "progress" | "completed" | "failed" | "cancelled"
                ) && notice_label(&self.update)
                    && !self.summary.trim().is_empty()
                    && self.summary.chars().count() <= 256
                    && crate::core::printable(&self.summary)
            }
            _ => false,
        }
    }

    /// Fills the store command's consumer-side fields for register/resume.
    pub fn notice_command(&self, now: i64) -> NoticeCommand {
        NoticeCommand {
            action: self.action.clone(),
            job: self.job.clone(),
            update: self.update.clone(),
            state: self.state.clone(),
            summary: self.summary.clone(),
            cursor: self.cursor,
            now,
            ..Default::default()
        }
    }
}

/// Review request fields supplied by a client before the hub checks its binding.
#[derive(Clone, Debug, Default)]
pub struct ReviewInput {
    pub action: String,
    pub id: String,
    pub to: String,
    pub text: String,
    pub state: String,
    pub op: String,
    pub ttl: i64,
    pub revision: i64,
}

/// `decodeReview`: exact per-action field sets, no nulls, strict JSON, typed values.
pub fn parse_review(body: &[u8]) -> Option<ReviewInput> {
    let value = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    let fields = value.as_object()?;
    let action = fields
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let allowed: &[&str] = match action {
        "bind" | "inbox" => &[],
        "status" => &["id"],
        "request" => &["to", "text", "ttl", "op"],
        "cancel" => &["id", "revision", "op"],
        "respond" => &["id", "revision", "state", "op", "text"],
        _ => return None,
    };
    for (name, value) in fields {
        if (name != "action" && !allowed.contains(&name.as_str())) || value.is_null() {
            return None;
        }
    }
    let string = |key: &str| -> Option<String> {
        match fields.get(key) {
            None => Some(String::new()),
            Some(v) => v.as_str().map(str::to_owned),
        }
    };
    let int = |key: &str| -> Option<i64> {
        match fields.get(key) {
            None => Some(0),
            Some(v) => v.as_i64(),
        }
    };
    let mut input = ReviewInput {
        action: action.to_owned(),
        ..Default::default()
    };
    let valid_id = |id: &str| review_hex(id, 32);
    let valid_op = notice_label;
    match action {
        "bind" | "inbox" => {}
        "status" => {
            input.id = string("id")?;
            if !valid_id(&input.id) {
                return None;
            }
        }
        "request" => {
            input.to = string("to")?;
            input.text = string("text")?;
            input.op = string("op")?;
            input.ttl = int("ttl")?;
            if !valid_invitation(&input.to, &input.text, &input.op, input.ttl) {
                return None;
            }
        }
        "cancel" => {
            input.id = string("id")?;
            input.revision = int("revision")?;
            input.op = string("op")?;
            if !valid_id(&input.id) || input.revision <= 0 || !valid_op(&input.op) {
                return None;
            }
        }
        "respond" => {
            input.state = string("state")?;
            if !matches!(
                input.state.as_str(),
                "accepted" | "declined" | "progress" | "completed" | "failed"
            ) {
                return None;
            }
            input.id = string("id")?;
            input.revision = int("revision")?;
            input.op = string("op")?;
            input.text = string("text")?;
            if !valid_id(&input.id)
                || input.revision <= 0
                || !valid_op(&input.op)
                || (!input.text.is_empty() && !valid_review_text(&input.text))
            {
                return None;
            }
        }
        _ => return None,
    }
    Some(input)
}

/// `validReviewText`: non-blank after trim, at most 256 runes, all printable.
fn valid_review_text(text: &str) -> bool {
    !text.trim().is_empty() && text.chars().count() <= 256 && crate::core::printable(text)
}

/// `validInvitation`: valid peer name, text, TTL window and operation label.
fn valid_invitation(to: &str, text: &str, op: &str, ttl: i64) -> bool {
    crate::names::valid(to)
        && valid_review_text(text)
        && (1..=86400).contains(&ttl)
        && notice_label(op)
}

impl Hub {
    /// One MCP review-task operation, the port of `reviewTaskContext`'s closure.
    ///
    /// `sess.review_key` is the raw 64-hex `X-Mairc-Review` value and `sess.issuer` the
    /// `"<digest>:<machine>"` issuer the daemon validated for this request; both empty means a
    /// denied credential. `bound`, `task_status` and `task_cancel` pass through; `request`
    /// re-checks the invitation and live permission; everything else is denied.
    pub(crate) fn review_task(
        &mut self,
        sess: &Session,
        c: &ReviewCommand,
    ) -> Result<ReviewPage, CoordError> {
        if sess.review_key.is_empty() || sess.issuer.is_empty() {
            return Err(CoordError::ReviewDenied);
        }
        let issuer = sess.issuer.clone();
        match c.action.as_str() {
            "bound" | "task_status" | "task_cancel" => {}
            "request" => {
                if !valid_invitation(&c.to, &c.text, &c.op, c.ttl)
                    || c.text.chars().count() as i64 > self.settings.max_private_len
                {
                    return Err(CoordError::ReviewInput);
                }
                if !self.review_allowed(&issuer, &c.to) {
                    return Err(CoordError::ReviewDenied);
                }
            }
            _ => return Err(CoordError::ReviewDenied),
        }
        let mut cmd = c.clone();
        cmd.owner = review_owner(&sess.review_key);
        cmd.issuer = issuer;
        cmd.now = self.now;
        self.apply_review(&cmd, Allow::Policy)
    }
}
