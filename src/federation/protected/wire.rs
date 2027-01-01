//! Canonical DM/2 routing, framing and receipts around an opaque Envelope.

use super::super::{outbox::HORIZON_MS, pairs, wire::Outcome};
use crate::keys::wire::{Envelope, Purpose, canonical};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

/// A distinct multistream protocol. The dialer offers exactly one DM version.
pub(super) const VERSION: &str = "/mairc/federation/dm/2";
const MAX_FRAME: usize = 8192;
pub(super) const LEASE_MS: i64 = 30_000;

/// Immutable federation routing context and the original client envelope.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Packet {
    pub origin: String,
    pub destination: String,
    pub envelope: Envelope,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    packet: Packet,
    remaining_ms: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    id: String,
    origin: String,
    destination: String,
    digest: String,
    outcome: Outcome,
}

fn encode(value: &impl Serialize) -> Option<String> {
    let raw = serde_json::to_vec(value).ok()?;
    (raw.len() <= MAX_FRAME).then(|| hex::encode(raw))
}

fn decode<T: DeserializeOwned + Serialize>(wire: &str) -> Option<T> {
    if wire.len() > MAX_FRAME * 2 || !canonical(wire, wire.len() / 2) {
        return None;
    }
    let raw = hex::decode(wire).ok()?;
    let value: T = serde_json::from_slice(&raw).ok()?;
    // Accept only the canonical bytes the sender's receipt digest identifies.
    (serde_json::to_vec(&value).ok()? == raw).then_some(value)
}

impl Packet {
    /// Check envelope shape, private purpose, route IDs and wall-clock expiry.
    pub fn valid(&self, now: i64) -> bool {
        let h = &self.envelope.header;
        pairs::valid_id(&self.origin)
            && pairs::valid_id(&self.destination)
            && self.origin != self.destination
            && h.source_hub != h.destination_hub
            && h.purpose == Purpose::Private
            && u64::try_from(now.div_euclid(1000))
                .ok()
                .is_some_and(|now| self.envelope.validate(now).is_ok())
    }

    /// Bind both outer endpoints and the canonical envelope to a receipt.
    pub fn digest(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(b"mairc/federation/dm/2\0");
        hash.update(serde_json::to_vec(self).expect("packet has only serializable fields"));
        hex::encode(hash.finalize())
    }

    /// Encode an attempt using a bounded, independently mutable lifetime.
    pub fn request(&self, remaining_ms: i64) -> Option<String> {
        if !(1..=HORIZON_MS).contains(&remaining_ms) {
            return None;
        }
        encode(&Request {
            packet: self.clone(),
            remaining_ms,
        })
    }

    /// Decode only the expected authenticated direction within its monotonic lease.
    pub fn receive(
        wire: &str,
        origin: &str,
        local: &str,
        now: i64,
        age: i64,
    ) -> Option<(Self, i64)> {
        if !(0..LEASE_MS).contains(&age) {
            return None;
        }
        let Request {
            packet,
            remaining_ms,
        } = decode(wire)?;
        if !(1..=HORIZON_MS).contains(&remaining_ms)
            || age >= remaining_ms
            || packet.origin != origin
            || packet.destination != local
            || !packet.valid(now)
        {
            return None;
        }
        Some((packet, now.saturating_add(remaining_ms - age)))
    }

    /// Encode a receipt associated with this exact immutable packet.
    pub fn acknowledge(&self, outcome: Outcome) -> Option<String> {
        encode(&Receipt {
            id: self.envelope.header.id.clone(),
            origin: self.destination.clone(),
            destination: self.origin.clone(),
            digest: self.digest(),
            outcome,
        })
    }

    /// Accept a receipt only when it binds the exact original packet and route.
    pub fn response(&self, wire: &str) -> Option<Outcome> {
        let ack: Receipt = decode(wire)?;
        (ack.id == self.envelope.header.id
            && ack.origin == self.destination
            && ack.destination == self.origin
            && ack.digest == self.digest())
        .then_some(ack.outcome)
    }
}
