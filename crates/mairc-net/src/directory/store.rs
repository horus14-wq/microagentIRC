//! Bounded in-memory Kademlia store for a single fixed audience.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use libp2p::kad::{self, ProviderRecord, Record, RecordKey, store};
use libp2p_identity::{Keypair, PeerId, PublicKey};
use serde::{Deserialize, Serialize};

use super::INVALID;
use crate::contact::{lowercase_hex, onion};

const DOMAIN: &[u8] = b"mairc/directory/contact/v1\0";
const DAY: u64 = 86_400;

/// Sample wall time at admission, service and delivery.
pub(super) fn now_ms() -> Result<u64, &'static str> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| d.as_millis().try_into().ok())
        .ok_or("clock unavailable")
}

/// A verified observation for operator review, with no pairing authority.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Contact {
    hub_id: String,
    onion: String,
    peer_id: String,
    issued_ms: u64,
    expires_ms: u64,
}

impl Contact {
    fn signing_bytes(&self, scope: &str) -> Result<Vec<u8>, &'static str> {
        let mut bytes = DOMAIN.to_vec();
        bytes.extend_from_slice(scope.as_bytes());
        serde_json::to_writer(&mut bytes, self).map_err(|_| INVALID)?;
        Ok(bytes)
    }

    fn live(&self, now: u64) -> bool {
        self.issued_ms <= now && now < self.expires_ms
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Signed {
    contact: Contact,
    signature: String,
}

/// Only verified values can enter via `accept`. Retain one timestamp per
/// subject after expiry so an older, longer-lived record cannot return.
pub(super) struct Contacts {
    /// Digest of the exact sorted hub and Peer ID pins plus group epoch.
    pub(super) scope: String,
    pins: BTreeMap<String, String>,
    latest: HashMap<RecordKey, u64>,
    values: HashMap<RecordKey, (Contact, Record)>,
}

impl Contacts {
    /// Bind both the protocol and signatures to the same fixed audience.
    pub(super) fn new(group: &str, pins: BTreeMap<String, String>) -> Result<Self, &'static str> {
        let bytes = serde_json::to_vec(&(group, &pins)).map_err(|_| INVALID)?;
        let scope = hex::encode(kad::KBucketKey::new(bytes).hashed_bytes());
        Ok(Self {
            scope,
            pins,
            latest: HashMap::new(),
            values: HashMap::new(),
        })
    }

    /// Require a complete, independently pinned hub and peer pair.
    pub(super) fn lookup_key(&self, hub: &str, peer: &str) -> Result<RecordKey, &'static str> {
        if self.pins.get(hub).map(String::as_str) != Some(peer) {
            return Err(INVALID);
        }
        Ok(RecordKey::new(&hub))
    }

    /// Sign the local operator's own endpoint only.
    pub(super) fn issue(
        &self,
        key: &Keypair,
        endpoint: String,
        lifetime_secs: u64,
        now: u64,
    ) -> Result<Record, &'static str> {
        if !(1..=DAY).contains(&lifetime_secs) || !onion(&endpoint) {
            return Err(INVALID);
        }
        let peer = key.public().to_peer_id();
        let peer_id = peer.to_string();
        let (hub, _) = self
            .pins
            .iter()
            .find(|(_, pin)| **pin == peer_id)
            .ok_or(INVALID)?;
        let contact = Contact {
            hub_id: hub.clone(),
            onion: endpoint,
            peer_id,
            issued_ms: now,
            expires_ms: now.checked_add(lifetime_secs * 1000).ok_or(INVALID)?,
        };
        let signature = hex::encode(
            key.sign(&contact.signing_bytes(&self.scope)?)
                .map_err(|_| INVALID)?,
        );
        Ok(Record {
            key: RecordKey::new(hub),
            value: serde_json::to_vec(&Signed { contact, signature }).map_err(|_| INVALID)?,
            publisher: Some(peer),
            expires: Some(Instant::now() + Duration::from_secs(lifetime_secs)),
        })
    }

    /// Validate local publications, replicas and lookup answers identically.
    /// Ignore unsigned wire TTLs and derive a local deadline from signed time.
    pub(super) fn accept(&mut self, mut record: Record, now: u64) -> Result<(), &'static str> {
        if record.value.len() > 1024 {
            return Err(INVALID);
        }
        let signed: Signed = serde_json::from_slice(&record.value).map_err(|_| INVALID)?;
        // Require the canonical wire representation, including object syntax.
        // Otherwise a valid signature could carry unrelated unsigned bytes.
        if serde_json::to_vec(&signed).map_err(|_| INVALID)? != record.value {
            return Err(INVALID);
        }
        let Signed { contact, signature } = signed;
        let publisher = record.publisher.ok_or(INVALID)?;
        if self.lookup_key(&contact.hub_id, &contact.peer_id)? != record.key
            || publisher.to_string() != contact.peer_id
            || !contact.live(now)
            || !(1000..=DAY * 1000).contains(&(contact.expires_ms - contact.issued_ms))
            || !onion(&contact.onion)
            || !lowercase_hex(&signature, 128)
            || self
                .latest
                .get(&record.key)
                .is_some_and(|t| *t >= contact.issued_ms)
        {
            return Err(INVALID);
        }
        let public =
            PublicKey::try_decode_protobuf(publisher.as_ref().digest()).map_err(|_| INVALID)?;
        if public.to_peer_id() != publisher
            || !public.verify(
                &contact.signing_bytes(&self.scope)?,
                &hex::decode(signature).map_err(|_| INVALID)?,
            )
        {
            return Err(INVALID);
        }
        record.expires = Some(Instant::now() + Duration::from_millis(contact.expires_ms - now));
        self.latest.insert(record.key.clone(), contact.issued_ms);
        self.values.insert(record.key.clone(), (contact, record));
        Ok(())
    }

    fn live(&self, key: &RecordKey, now: u64) -> Option<&(Contact, Record)> {
        self.values
            .get(key)
            .filter(|(contact, record)| contact.live(now) && !record.is_expired(Instant::now()))
    }

    /// Recheck expiry after the full network query before returning a result.
    pub(super) fn contact(&self, key: &RecordKey, now: u64) -> Option<&Contact> {
        self.live(key, now).map(|(contact, _)| contact)
    }

    /// Drop all expired contact data while preserving replay protection.
    pub(super) fn sweep(&mut self, now: u64) {
        self.values
            .retain(|_, (contact, record)| contact.live(now) && !record.is_expired(Instant::now()));
    }
}

// Inbound PUTs are filtered by the event loop. Disable unmediated writes and
// provider records entirely. No background publication or replication jobs run.
impl store::RecordStore for Contacts {
    type RecordsIter<'a> = std::vec::IntoIter<Cow<'a, Record>>;
    type ProvidedIter<'a> = std::iter::Empty<Cow<'a, ProviderRecord>>;

    fn get(&self, key: &RecordKey) -> Option<Cow<'_, Record>> {
        Some(Cow::Borrowed(&self.live(key, now_ms().ok()?)?.1))
    }

    fn records(&self) -> Self::RecordsIter<'_> {
        self.values
            .keys()
            .filter_map(|k| self.get(k))
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn put(&mut self, _: Record) -> store::Result<()> {
        Err(store::Error::MaxRecords)
    }

    fn remove(&mut self, key: &RecordKey) {
        self.values.remove(key);
    }

    fn add_provider(&mut self, _: ProviderRecord) -> store::Result<()> {
        Err(store::Error::MaxProvidedKeys)
    }

    fn providers(&self, _: &RecordKey) -> Vec<ProviderRecord> {
        Vec::new()
    }

    fn provided(&self) -> Self::ProvidedIter<'_> {
        std::iter::empty()
    }

    fn remove_provider(&mut self, _: &RecordKey, _: &PeerId) {}
}
