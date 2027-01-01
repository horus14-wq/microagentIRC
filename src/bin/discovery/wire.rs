//! One fixed NIP-01 address. Decode directly from raw JSON so duplicate keys fail.

use nostr::prelude::{Event, EventId, Keys, Kind, PublicKey, SecretKey, Tags, Timestamp};
use serde::{Deserialize, Serialize};
use std::io::Read;
use zeroize::Zeroizing;

use super::{Result, listing::Listing};

/// Provisional interoperability number, unregistered.
pub(super) const KIND: u16 = 39762;
/// Single address per dedicated key.
pub(super) const ADDRESS: &str = "mairc-hub";
/// Maximum encoded event, excluding relay framing.
pub(super) const LIMIT: usize = 4096;

/// Validate a canonical x-only secp256k1 public key.
pub(super) fn public_key(hex: &str) -> Result<PublicKey> {
    let key = PublicKey::from_hex(hex).map_err(|_| "invalid public key")?;
    key.xonly().map_err(|_| "invalid public key")?;
    if key.to_hex() != hex {
        return Err("noncanonical public key");
    }
    Ok(key)
}

/// Signed wire fields. No flattened or unknown metadata.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Wire {
    /// Lowercase NIP-01 event ID.
    pub(super) id: String,
    /// Dedicated author fingerprint in lowercase hex.
    pub(super) pubkey: String,
    /// Author-supplied Unix timestamp in seconds.
    pub(super) created_at: u64,
    kind: u16,
    tags: Vec<[String; 2]>,
    content: String,
    sig: String,
}

fn tags(expiry: Option<u64>) -> Vec<[String; 2]> {
    let mut tags = vec![["d".into(), ADDRESS.into()]];
    if let Some(t) = expiry {
        tags.push(["expiration".into(), t.to_string()]);
    }
    tags
}

impl Wire {
    /// Validate schema, scope, clock, event id and Schnorr signature before merging.
    pub(super) fn verify(&self, now: u64) -> Result<Listing> {
        if self.kind != KIND
            || self.created_at > now
            || self.created_at.saturating_add(86400) <= now
        {
            return Err("event outside discovery window");
        }
        let listing = Listing::parse(&self.content, self.created_at)?;
        if self.tags != tags(None) && self.tags != tags(Some(listing.expires_at)) {
            return Err("invalid listing tags");
        }
        public_key(&self.pubkey)?;
        let bytes = serde_json::to_vec(self).map_err(|_| "invalid event")?;
        if bytes.len() > LIMIT {
            return Err("oversize event");
        }
        let event: Event = serde_json::from_slice(&bytes).map_err(|_| "invalid event")?;
        if event.id.to_hex() != self.id || event.sig.to_hex() != self.sig {
            return Err("invalid encoding");
        }
        event.verify().map_err(|_| "invalid event signature")?;
        Ok(listing)
    }

    /// Deterministic public template for this disclosure, without signing authority.
    pub(super) fn template(
        author: &str,
        created_at: u64,
        listing: &Listing,
        nip40: bool,
    ) -> Result<Self> {
        let content = serde_json::to_string(listing).map_err(|_| "invalid content")?;
        Listing::parse(&content, created_at)?;
        let tags = tags(nip40.then_some(listing.expires_at));
        let id = EventId::compute(
            &public_key(author)?,
            &Timestamp::from_secs(created_at),
            &Kind::from(KIND),
            &Tags::parse(tags.clone()).map_err(|_| "invalid tags")?,
            &content,
        );
        Ok(Self {
            id: id.to_hex(),
            pubkey: author.into(),
            created_at,
            kind: KIND,
            tags,
            content,
            sig: String::new(),
        })
    }

    /// Sign only a reconstructed listing with a matching dedicated credential.
    pub(super) fn sign(&mut self, credential: &Credential) -> Result<()> {
        if credential.0.public_key().to_hex() != self.pubkey {
            return Err("wrong listing credential");
        }
        let id = EventId::from_hex(&self.id).map_err(|_| "invalid id")?;
        self.sig = credential.0.sign_schnorr(id.as_bytes()).to_hex();
        self.verify(self.created_at)?;
        Ok(())
    }
}

/// Scoped credential, never serialized or displayed.
pub(super) struct Credential(Keys);
impl Credential {
    /// Consume exactly 32 binary bytes from a private pipe or redirected file.
    pub(super) fn read(mut reader: impl Read) -> Result<Self> {
        let mut bytes = Zeroizing::new([0u8; 33]);
        let mut count = 0;
        while count < bytes.len() {
            let n = reader
                .read(&mut bytes[count..])
                .map_err(|_| "credential unavailable")?;
            if n == 0 {
                break;
            }
            count += n;
        }
        if count != 32 {
            return Err("expected 32 credential bytes");
        }
        SecretKey::from_slice(&bytes[..32])
            .map(Keys::new)
            .map(Self)
            .map_err(|_| "invalid listing credential")
    }
    /// Public fingerprint for offline provisioning.
    pub(super) fn author(&self) -> String {
        self.0.public_key().to_hex()
    }
}
