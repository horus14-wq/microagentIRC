//! Canonical signed v2 contact and its replay identity.

use libp2p_identity::{Keypair, PeerId};
use serde::{Deserialize, Serialize};

use super::super::INVALID;
use super::roster::{Roster, digest, public_key};
use crate::contact::{lowercase_hex, onion};

const DOMAIN: &[u8] = b"mairc/directory/contact/v2\0";
const RECORD_LIMIT: usize = 1024;
pub(super) const MAX_LIFETIME: u64 = 86_400;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Contact {
    pub(super) scope: String,
    pub(super) hub_id: String,
    pub(super) peer_id: PeerId,
    pub(super) revision: u64,
    pub(super) onion: String,
    pub(super) issued_ms: u64,
    pub(super) expires_ms: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Signed {
    pub(super) contact: Contact,
    signature: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Floor {
    pub(super) revision: u64,
    pub(super) digest: String,
}

impl Signed {
    fn signing_bytes(contact: &Contact) -> Result<Vec<u8>, &'static str> {
        let mut bytes = DOMAIN.to_vec();
        serde_json::to_writer(&mut bytes, contact).map_err(|_| INVALID)?;
        Ok(bytes)
    }

    pub(super) fn issue(
        roster: &Roster,
        key: &Keypair,
        revision: u64,
        endpoint: String,
        lifetime_secs: u64,
        now: u64,
    ) -> Result<Self, &'static str> {
        if !(1..=MAX_LIFETIME).contains(&lifetime_secs) || !onion(&endpoint) || revision == 0 {
            return Err(INVALID);
        }
        let contact = Contact {
            scope: roster.scope.clone(),
            hub_id: roster.local.clone(),
            peer_id: key.public().to_peer_id(),
            revision,
            onion: endpoint,
            issued_ms: now,
            expires_ms: now.checked_add(lifetime_secs * 1000).ok_or(INVALID)?,
        };
        let signature = hex::encode(
            key.sign(&Self::signing_bytes(&contact)?)
                .map_err(|_| INVALID)?,
        );
        Ok(Self { contact, signature })
    }

    pub(super) fn verify(&self, roster: &Roster, now: u64) -> Result<Floor, &'static str> {
        let contact = &self.contact;
        roster.require_pin(&contact.hub_id, contact.peer_id)?;
        if contact.scope != roster.scope
            || contact.revision == 0
            || !contact.live(now)
            || !(1_000..=MAX_LIFETIME * 1_000).contains(&(contact.expires_ms - contact.issued_ms))
            || !onion(&contact.onion)
            || !lowercase_hex(&self.signature, 128)
            || !public_key(contact.peer_id)?.verify(
                &Self::signing_bytes(contact)?,
                &hex::decode(&self.signature).map_err(|_| INVALID)?,
            )
        {
            return Err(INVALID);
        }
        let bytes = serde_json::to_vec(self).map_err(|_| INVALID)?;
        if bytes.len() > RECORD_LIMIT {
            return Err(INVALID);
        }
        Ok(Floor {
            revision: contact.revision,
            digest: digest(&bytes),
        })
    }
}

impl Contact {
    pub(super) fn live(&self, now: u64) -> bool {
        self.issued_ms <= now && now < self.expires_ms
    }
}
