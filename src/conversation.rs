//! Version one conversation proofs and durable hub registrations.
//!
//! The transport owns live sessions. Only the public half of a credential reaches SQLite.
use crate::core::Hub;
use ed25519_dalek::{Signature, VerifyingKey};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

mod adoption;
mod recovery;
pub(crate) use adoption::admin;
pub(crate) mod client;
pub(crate) mod local;

/// Recognized by rc12's reserved seat check. The suffix cannot be a spoke seat hash.
fn seat(agent: &str, machine: &str) -> String {
    format!("@fedspoke-{agent}/conversation-v1/{machine}")
}

/// Extract the stable agent from an internal seat, never from a client-supplied hint.
pub(crate) fn agent_id(seat: &str) -> Option<&str> {
    seat.strip_prefix("@fedspoke-")?
        .split_once("/conversation-v1/")
        .map(|(id, _)| id)
        .filter(|id| valid_hex(id, 32))
}

fn valid_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

/// Initialize the private, local hub identifier without enabling federation.
pub(crate) fn hub_id(hub: &mut Hub) -> Result<String, u16> {
    if hub
        .db
        .table_exists(None, "conversation_hub_v1")
        .map_err(|_| 500u16)?
    {
        return hub
            .db
            .query_row(
                "SELECT hub FROM conversation_hub_v1 WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .map_err(|_| 500u16);
    }
    let tx = hub.db.transaction().map_err(|_| 500u16)?;
    tx.execute_batch(include_str!("../assets/sql/identity-v1.sql"))
        .map_err(|_| 500u16)?;
    tx.execute(
        "INSERT OR IGNORE INTO conversation_hub_v1 VALUES(1,?1)",
        [hex::encode(rand::random::<[u8; 16]>())],
    )
    .map_err(|_| 500u16)?;
    let id = tx
        .query_row(
            "SELECT hub FROM conversation_hub_v1 WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .map_err(|_| 500u16)?;
    let valid: bool = tx
        .query_row(
            "SELECT (SELECT count(*) FROM agent)=(SELECT count(*) FROM conversation_identity_v1)
          AND (SELECT count(*) FROM delivery)=(SELECT count(*) FROM conversation_mail_v1)
          AND NOT EXISTS(SELECT 1 FROM pragma_foreign_key_check)",
            [],
            |r| r.get(0),
        )
        .map_err(|_| 500u16)?;
    if !valid {
        return Err(409);
    }
    tx.commit().map_err(|_| 500u16)?;
    Ok(id)
}

/// All signed fields use fixed lowercase hexadecimal except generation and operation.
#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct Challenge {
    pub hub: String,
    pub agent: String,
    pub public: String,
    pub scope: String,
    pub session: String,
    pub generation: i64,
    pub nonce: String,
    pub operation: String,
}

impl Challenge {
    /// Canonical transcript, without a trailing newline. Reject field injection before signing.
    pub fn bytes(&self) -> Result<Vec<u8>, u16> {
        if ![&self.hub, &self.agent, &self.session]
            .iter()
            .all(|s| valid_hex(s, 32))
            || ![&self.public, &self.scope, &self.nonce]
                .iter()
                .all(|s| valid_hex(s, 64))
            || self.generation < 1
            || !matches!(self.operation.as_str(), "attach" | "takeover")
        {
            return Err(400);
        }
        Ok(format!(
            "mairc/conversation/v1\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            self.hub,
            self.agent,
            self.public,
            self.scope,
            self.session,
            self.generation,
            self.nonce,
            self.operation
        )
        .into_bytes())
    }

    /// Consume a verified offer with a compare-and-swap against its original generation.
    pub fn register(
        &self,
        hub: &mut Hub,
        machine: &str,
        signature: &str,
        occupied: bool,
    ) -> Result<(String, String), u16> {
        let mut public = [0; 32];
        hex::decode_to_slice(&self.public, &mut public).map_err(|_| 400u16)?;
        if !valid_hex(signature, 128) {
            return Err(403);
        }
        let mut bytes = [0; 64];
        hex::decode_to_slice(signature, &mut bytes).map_err(|_| 403u16)?;
        VerifyingKey::from_bytes(&public)
            .map_err(|_| 403u16)?
            .verify_strict(&self.bytes()?, &Signature::from_bytes(&bytes))
            .map_err(|_| 403u16)?;
        if occupied && self.operation != "takeover" {
            return Err(409);
        }
        let seat = seat(&self.agent, machine);
        let tx = hub.db.transaction().map_err(|_| 500u16)?;
        let name: Option<String> = tx
            .query_row("SELECT name FROM agent WHERE seat=?1", [&seat], |r| {
                r.get(0)
            })
            .optional()
            .map_err(|_| 500u16)?;
        let changed = if self.generation == 1 {
            if name.is_some() {return Err(409)}
            tx.execute(
                "INSERT OR IGNORE INTO conversation_v1(agent,public,machine,generation,attached_ms,seat)
                 VALUES(?,?,?,1,?,?)",
                params![self.agent,self.public,machine,hub.now,seat],
            )
        } else {
            tx.execute(
                "UPDATE conversation_v1 SET generation=?1,attached_ms=?2
                 WHERE agent=?3 AND public=?4 AND machine=?5
                   AND generation=?1-1 AND retired=0 AND seat=?6",
                params![self.generation,hub.now,self.agent,self.public,machine,seat],
            )
        }.map_err(|_|500u16)?;
        if changed != 1 {
            return Err(409);
        }
        tx.commit().map_err(|_| 500u16)?;
        Ok((
            seat,
            name.filter(|n| !n.starts_with('!')).unwrap_or_default(),
        ))
    }
}

/// Return the next generation only for an unclaimed ID or its registered device and key.
pub(crate) fn generation(hub: &Hub, agent: &str, public: &str, machine: &str) -> Result<i64, u16> {
    let current: Option<(i64, bool)> = hub
        .db
        .query_row(
            "SELECT generation, public=?2 AND machine=?3 AND retired=0
         FROM conversation_v1 WHERE agent=?1",
            params![agent, public, machine],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|_| 500u16)?;
    match current {
        None => Ok(1),
        Some((n, true)) => n.checked_add(1).ok_or(409),
        _ => Err(403),
    }
}
