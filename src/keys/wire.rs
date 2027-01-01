//! Signed identity cards and authenticated single-recipient envelopes.
//!
//! Public metadata is deliberately small. Canonical serialization uses fixed
//! struct field order, ASCII identifiers, unsigned decimals and no maps.
//! Only the local service has access to the two distinct private keys.

use super::{Fault, KeySlot, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hpke::{
    Deserializable, Kem, OpModeR, OpModeS, Serializable, aead::ChaCha20Poly1305, kdf::HkdfSha256,
    kem::X25519HkdfSha256 as Dh,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const CARD_DOMAIN: &[u8] = b"mairc/agent-card/1\0";
const INFO: &[u8] = b"mairc/private/1/DHKEM-X25519-HKDF-SHA256/ChaCha20Poly1305";
pub(crate) const MAX_BODY: usize = 4096;
pub(crate) const MAX_AGE: u64 = 300;
pub(crate) const SKEW: u64 = 30;
const CARD_LIFETIME: u64 = 90 * 86400;

/// Require an exact lowercase encoding so values have one representation.
pub(crate) fn canonical(s: &str, bytes: usize) -> bool {
    s.len() == bytes * 2
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn fixed<const N: usize>(s: &str) -> Result<[u8; N]> {
    if !canonical(s, N) {
        return Err(Fault::Invalid);
    }
    let mut bytes = [0; N];
    hex::decode_to_slice(s, &mut bytes).map_err(|_| Fault::Invalid)?;
    Ok(bytes)
}

/// Public recipient binding certified by its own identity key.
///
/// Approval of the fingerprint is an independent, local owner operation.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub version: u8,
    pub hub: String,
    pub agent: String,
    pub name: String,
    pub generation: u64,
    pub proof: String,
    pub encryption: String,
    pub key_version: u32,
    pub issued: u64,
    pub expires: u64,
}

/// A self-signed assertion, with no implicit authorization to send or receive.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Card {
    pub binding: Binding,
    pub signature: String,
}

impl Card {
    fn signed_bytes(b: &Binding) -> Result<Vec<u8>> {
        let mut data = CARD_DOMAIN.to_vec();
        serde_json::to_writer(&mut data, b).map_err(|_| Fault::Invalid)?;
        Ok(data)
    }

    pub(super) fn issue(slot: &KeySlot, name: &str, now: u64) -> Result<Self> {
        if !crate::names::valid(name) || slot.revoked {
            return Err(Fault::Denied);
        }
        let signing = SigningKey::from_bytes(&slot.sign);
        let (_, public) = Dh::derive_keypair(&slot.secret);
        let binding = Binding {
            version: 1,
            hub: slot.hub.clone(),
            agent: slot.agent.clone(),
            name: name.into(),
            generation: slot.generation,
            proof: hex::encode(signing.verifying_key().to_bytes()),
            encryption: hex::encode(public.to_bytes()),
            key_version: slot.version,
            issued: now,
            expires: now.checked_add(CARD_LIFETIME).ok_or(Fault::Invalid)?,
        };
        let signature = hex::encode(signing.sign(&Self::signed_bytes(&binding)?).to_bytes());
        Ok(Self { binding, signature })
    }

    /// Check bounds and the certificate signature at the instant of use.
    pub(crate) fn verify(&self, now: u64) -> Result<()> {
        let b = &self.binding;
        if b.version != 1
            || !canonical(&b.hub, 16)
            || !canonical(&b.agent, 16)
            || !crate::names::valid(&b.name)
            || b.key_version == 0
            || b.generation == 0
            || b.issued > now.saturating_add(SKEW)
            || b.expires <= now
            || b.expires <= b.issued
            || b.expires - b.issued > CARD_LIFETIME
            || fixed::<32>(&b.encryption)? == [0; 32]
        {
            return Err(Fault::Invalid);
        }
        let vk = VerifyingKey::from_bytes(&fixed(&b.proof)?).map_err(|_| Fault::Invalid)?;
        vk.verify_strict(
            &Self::signed_bytes(b)?,
            &Signature::from_bytes(&fixed(&self.signature)?),
        )
        .map_err(|_| Fault::Invalid)
    }

    /// Fingerprint the entire assertion so approval is specific to this revision.
    pub(crate) fn fingerprint(&self) -> Result<String> {
        Ok(hex::encode(Sha256::digest(Self::signed_bytes(
            &self.binding,
        )?)))
    }
}

/// Encrypted data is never interchangeable between workflows.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Purpose {
    Private,
    Structured,
    Review,
    Notice,
}

/// Immutable routing data authenticated as HPKE associated data. Times are UTC seconds.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Header {
    pub v: u8,
    pub purpose: Purpose,
    pub source_hub: String,
    pub source: String,
    pub source_key: u32,
    pub destination_hub: String,
    pub recipient: String,
    pub recipient_key: u32,
    pub id: String,
    pub created: u64,
    pub expires: u64,
}

/// A private message for exactly one registered identity.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Envelope {
    pub header: Header,
    pub enc: String,
    pub body: String,
}

impl Envelope {
    /// Validate framing before allocating an inbox row. The hub has no decryption key.
    pub(crate) fn validate(&self, now: u64) -> Result<()> {
        let h = &self.header;
        if h.v != 1
            || h.source_key == 0
            || h.recipient_key == 0
            || ![
                &h.id,
                &h.source_hub,
                &h.source,
                &h.destination_hub,
                &h.recipient,
            ]
            .iter()
            .all(|s| canonical(s, 16))
            || h.created > now.saturating_add(SKEW)
            || h.expires <= now
            || h.expires <= h.created
            || h.expires - h.created > MAX_AGE
            || self.enc.len() != 43
            || self.body.len() > (MAX_BODY + 16).div_ceil(3) * 4
            || B64.decode(&self.enc).map_err(|_| Fault::Invalid)?.len() != 32
            || !(17..=MAX_BODY + 16)
                .contains(&B64.decode(&self.body).map_err(|_| Fault::Invalid)?.len())
        {
            return Err(Fault::Invalid);
        }
        Ok(())
    }

    /// Compute a stable receipt over all routing fields and ciphertext.
    pub(crate) fn digest(&self) -> Result<String> {
        Ok(hex::encode(Sha256::digest(
            serde_json::to_vec(self).map_err(|_| Fault::Invalid)?,
        )))
    }

    pub(super) fn seal(
        slot: &KeySlot,
        recipient: &Card,
        purpose: Purpose,
        text: &str,
        now: u64,
    ) -> Result<Self> {
        recipient.verify(now)?;
        if slot.revoked || !valid_text(text) {
            return Err(Fault::Invalid);
        }
        let target = &recipient.binding;
        let lifetime = if purpose == Purpose::Structured {
            match super::Structured::decode(text)?.message.ttl as u64 {
                0 => MAX_AGE,
                ttl => ttl.min(MAX_AGE),
            }
        } else {
            MAX_AGE
        };
        let header = Header {
            v: 1,
            purpose,
            source_hub: slot.hub.clone(),
            source: slot.agent.clone(),
            source_key: slot.version,
            destination_hub: target.hub.clone(),
            recipient: target.agent.clone(),
            recipient_key: target.key_version,
            id: hex::encode(rand::random::<[u8; 16]>()),
            created: now,
            expires: now
                .checked_add(lifetime)
                .ok_or(Fault::Invalid)?
                .min(target.expires),
        };
        let pk = <Dh as Kem>::PublicKey::from_bytes(&fixed::<32>(&target.encryption)?)
            .map_err(|_| Fault::Invalid)?;
        let aad = serde_json::to_vec(&header).map_err(|_| Fault::Invalid)?;
        let (enc, body) = hpke::single_shot_seal::<ChaCha20Poly1305, HkdfSha256, Dh>(
            &OpModeS::Auth(Dh::derive_keypair(&slot.secret)),
            &pk,
            INFO,
            text.as_bytes(),
            &aad,
        )
        .map_err(|_| Fault::Invalid)?;
        Ok(Self {
            header,
            enc: B64.encode(enc.to_bytes()),
            body: B64.encode(body),
        })
    }

    pub(super) fn open(&self, slot: &KeySlot, sender: &Card, now: u64) -> Result<String> {
        self.validate(now)?;
        sender.verify(now)?;
        let h = &self.header;
        let b = &sender.binding;
        if slot.revoked
            || h.source_hub != b.hub
            || h.source != b.agent
            || h.source_key != b.key_version
            || h.destination_hub != slot.hub
            || h.recipient != slot.agent
        {
            return Err(Fault::Denied);
        }
        let secret = slot.message_key(h.recipient_key, now)?;
        let pk = <Dh as Kem>::PublicKey::from_bytes(&fixed::<32>(&b.encryption)?)
            .map_err(|_| Fault::Invalid)?;
        let enc = <Dh as Kem>::EncappedKey::from_bytes(
            &B64.decode(&self.enc).map_err(|_| Fault::Invalid)?,
        )
        .map_err(|_| Fault::Invalid)?;
        let data = B64.decode(&self.body).map_err(|_| Fault::Invalid)?;
        let aad = serde_json::to_vec(h).map_err(|_| Fault::Invalid)?;
        let body = hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, Dh>(
            &OpModeR::Auth(pk),
            &Dh::derive_keypair(secret).0,
            &enc,
            INFO,
            &data,
            &aad,
        )
        .map_err(|_| Fault::Invalid)?;
        let text = String::from_utf8(body).map_err(|_| Fault::Invalid)?;
        if !valid_text(&text) {
            return Err(Fault::Invalid);
        }
        Ok(text)
    }
}

/// All content types use one bounded line of UTF-8; structured values are compact JSON.
fn valid_text(text: &str) -> bool {
    text.len() <= MAX_BODY
        && !text.trim().is_empty()
        && !text
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}
