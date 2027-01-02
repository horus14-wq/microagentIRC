//! Network-scoped grants and authenticated directory roles, independent of paired DMs.

use std::net::SocketAddr;

use libp2p::kad::KBucketKey;
use libp2p_identity::{KeyType, Keypair, PeerId, PublicKey};
use serde::{Deserialize, Serialize};

use super::super::INVALID;
use super::endpoint;
use crate::contact::lowercase_hex;

const GRANT_DOMAIN: &[u8] = b"mairc/directory/grant/v3\0";
const ADVERT_DOMAIN: &[u8] = b"mairc/directory/advert/v3\0";
const WEEK: u64 = 7 * 24 * 60 * 60 * 1000;
// Allow small differences between machines' clocks on newly minted
// advertisements and contacts. Expirations and private grants stay strict.
pub(super) const SKEW_MS: u64 = 5_000;
const ADVERT_TTL: u64 = 30 * 60 * 1000;

pub(super) type Result<T> = std::result::Result<T, &'static str>;

pub(super) fn check(valid: bool) -> Result<()> {
    valid.then_some(()).ok_or(INVALID)
}

pub(super) fn key(id: PeerId) -> Result<PublicKey> {
    let key = PublicKey::try_decode_protobuf(id.as_ref().digest()).map_err(|_| INVALID)?;
    check(key.key_type() == KeyType::Ed25519 && key.to_peer_id() == id)?;
    Ok(key)
}

pub(super) fn hash(bytes: &[u8]) -> [u8; 32] {
    KBucketKey::new(bytes)
        .hashed_bytes()
        .try_into()
        .expect("256-bit Kademlia key")
}

pub(super) fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    serde_json::to_vec(value).map_err(|_| INVALID)
}

fn signed_bytes<T: Serialize>(domain: &[u8], value: &T) -> Result<Vec<u8>> {
    let mut bytes = domain.to_vec();
    serde_json::to_writer(&mut bytes, value).map_err(|_| INVALID)?;
    Ok(bytes)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Signed<T> {
    pub(super) body: T,
    signature: String,
}

impl<T: Serialize> Signed<T> {
    pub(super) fn sign(body: T, domain: &[u8], signer: &Keypair) -> Result<Self> {
        let bytes = signed_bytes(domain, &body)?;
        let signature = hex::encode(signer.sign(&bytes).map_err(|_| INVALID)?);
        Ok(Self { body, signature })
    }

    pub(super) fn verify(&self, domain: &[u8], signer: PeerId) -> Result<()> {
        check(lowercase_hex(&self.signature, 128))?;
        check(key(signer)?.verify(
            &signed_bytes(domain, &self.body)?,
            &hex::decode(&self.signature).map_err(|_| INVALID)?,
        ))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Access {
    Private { authority: PeerId },
    Public,
    Loopback,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Membership {
    network: String,
    peer_id: PeerId,
    address: Option<SocketAddr>,
    issued_ms: u64,
    expires_ms: u64,
}

pub(super) type Grant = Signed<Membership>;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Issue {
    network: String,
    peer_id: PeerId,
    #[serde(skip_serializing_if = "Option::is_none")]
    address: Option<SocketAddr>,
    lifetime_secs: u64,
}

impl Issue {
    pub(super) fn issue(self, signer: &Keypair, now: u64) -> Result<Member> {
        let authority = signer.public().to_peer_id();
        let scope = Scope::new(self.network.clone(), Access::Private { authority })?;
        check((1..=WEEK / 1000).contains(&self.lifetime_secs))?;
        let grant = Signed::sign(
            Membership {
                network: self.network,
                peer_id: self.peer_id,
                address: self.address,
                issued_ms: now,
                expires_ms: now.checked_add(self.lifetime_secs * 1000).ok_or(INVALID)?,
            },
            GRANT_DOMAIN,
            signer,
        )?;
        let member = Member {
            peer_id: self.peer_id,
            address: self.address,
            grant: Some(grant),
        };
        scope.validate(&member, now)?;
        Ok(member)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Member {
    pub(super) peer_id: PeerId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) address: Option<SocketAddr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) grant: Option<Grant>,
}

impl Member {
    pub(super) fn deadline(&self) -> u64 {
        self.grant
            .as_ref()
            .map_or(u64::MAX, |grant| grant.body.expires_ms)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Advertisement {
    scope: String,
    pub(super) member: Member,
    pub(super) expires_ms: u64,
}

pub(super) type Advert = Signed<Advertisement>;

pub(super) struct Scope {
    pub(super) network: String,
    pub(super) access: Access,
    pub(super) id: String,
}

impl Scope {
    pub(super) fn new(network: String, access: Access) -> Result<Self> {
        check(lowercase_hex(&network, 32))?;
        if let Access::Private { authority } = access {
            key(authority)?;
        }
        let id = hex::encode(hash(&encode(&(3, &network, access))?));
        Ok(Self {
            network,
            access,
            id,
        })
    }

    pub(super) fn validate(&self, member: &Member, now: u64) -> Result<()> {
        key(member.peer_id)?;
        if let Some(address) = member.address {
            check(endpoint::allowed(self.access, address))?;
        }
        match (self.access, &member.grant) {
            (Access::Private { authority }, Some(grant)) => {
                let body = &grant.body;
                check(
                    member.peer_id != authority
                        && body.network == self.network
                        && body.peer_id == member.peer_id
                        && body.address == member.address
                        && body.issued_ms <= now
                        && now < body.expires_ms
                        && body.expires_ms - body.issued_ms <= WEEK,
                )?;
                grant.verify(GRANT_DOMAIN, authority)
            }
            (Access::Public | Access::Loopback, None) => Ok(()),
            _ => Err(INVALID),
        }
    }

    pub(super) fn advertise(&self, key: &Keypair, member: &Member, now: u64) -> Result<Advert> {
        check(member.peer_id == key.public().to_peer_id())?;
        self.validate(member, now)?;
        Signed::sign(
            Advertisement {
                scope: self.id.clone(),
                member: member.clone(),
                expires_ms: now.saturating_add(ADVERT_TTL).min(member.deadline()),
            },
            ADVERT_DOMAIN,
            key,
        )
    }

    pub(super) fn verify(&self, advert: &Advert, now: u64) -> Result<()> {
        let ad = &advert.body;
        check(
            ad.scope == self.id
                && now < ad.expires_ms
                && ad.expires_ms <= now.saturating_add(ADVERT_TTL + SKEW_MS)
                && ad.expires_ms <= ad.member.deadline(),
        )?;
        self.validate(&ad.member, now)?;
        advert.verify(ADVERT_DOMAIN, ad.member.peer_id)
    }
}
