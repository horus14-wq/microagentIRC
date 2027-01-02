//! A signed, expiring introduction. Republishing never changes its audience or lifetime.

use libp2p_identity::{Keypair, PeerId};
use serde::{Deserialize, Serialize};

use super::super::INVALID;
use super::auth::{Access, Member, Result, SKEW_MS, Scope, Signed, check, encode, hash};
use crate::contact::{lowercase_hex, onion};

const RECORD_DOMAIN: &[u8] = b"mairc/directory/contact/v3\0";
pub(super) const MAX_TTL_MS: u64 = 60 * 60 * 1000;

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(
    tag = "type",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(super) enum Contact {
    Onion(String),
    PublicKey(String),
}

#[derive(Debug, Clone, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Body {
    scope: String,
    pub(super) owner: Member,
    pub(super) issued_ms: u64,
    pub(super) expires_ms: u64,
    pub(super) contact: Contact,
}

pub(super) type Record = Signed<Body>;

impl Record {
    pub(super) fn issue(
        scope: &Scope,
        member: &Member,
        signer: &Keypair,
        contact: Contact,
        lifetime_secs: u64,
        now: u64,
    ) -> Result<Self> {
        check((1..=MAX_TTL_MS / 1000).contains(&lifetime_secs))?;
        let body = Body {
            scope: scope.id.clone(),
            owner: member.clone(),
            issued_ms: now,
            expires_ms: now.checked_add(lifetime_secs * 1000).ok_or(INVALID)?,
            contact,
        };
        let record = Signed::sign(body, RECORD_DOMAIN, signer)?;
        record.validate(scope, member.peer_id, now)?;
        Ok(record)
    }

    pub(super) fn validate(&self, scope: &Scope, subject: PeerId, now: u64) -> Result<()> {
        let b = &self.body;
        check(
            b.scope == scope.id
                && b.owner.peer_id == subject
                && self.live(now)
                && b.expires_ms <= b.owner.deadline()
                && (1000..=MAX_TTL_MS).contains(&b.expires_ms.saturating_sub(b.issued_ms)),
        )?;
        scope.validate(&b.owner, b.issued_ms.min(now))?;
        check(match &b.contact {
            Contact::Onion(value) => scope.access != Access::Public && onion(value),
            Contact::PublicKey(value) => {
                !matches!(scope.access, Access::Private { .. }) && lowercase_hex(value, 64)
            }
        })?;
        self.verify(RECORD_DOMAIN, subject)
    }

    pub(super) fn digest(&self) -> Result<String> {
        Ok(hex::encode(hash(&encode(self)?)))
    }

    pub(super) fn live(&self, now: u64) -> bool {
        self.body.issued_ms <= now.saturating_add(SKEW_MS) && now < self.body.expires_ms
    }
}

pub(super) enum Selection<'a> {
    Absent,
    Conflict,
    Live(&'a Record),
}

/// Compare only the newest live revisions. A later signature can resolve
/// an earlier conflict, but reply ordering must never break a tie.
pub(super) fn newest<'a>(records: impl IntoIterator<Item = &'a Record>, now: u64) -> Selection<'a> {
    let mut best: Option<&Record> = None;
    let mut conflicting = false;
    for r in records.into_iter().filter(|r| r.live(now)) {
        match best {
            Some(prev) if r.body.issued_ms < prev.body.issued_ms => {}
            Some(prev) if r.body.issued_ms == prev.body.issued_ms => {
                conflicting |= prev != r;
            }
            _ => {
                best = Some(r);
                conflicting = false;
            }
        }
    }
    match best {
        None => Selection::Absent,
        Some(_) if conflicting => Selection::Conflict,
        Some(record) => Selection::Live(record),
    }
}
