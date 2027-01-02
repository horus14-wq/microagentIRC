//! Bind placement and authorization to one explicitly configured roster.

use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, SocketAddr};

use libp2p::kad::KBucketKey;
use libp2p_identity::{KeyType, PeerId, PublicKey};
use serde::{Deserialize, Serialize};

use super::super::INVALID;
use crate::contact::{lowercase_hex, peer};

pub(super) const MAX_MEMBERS: usize = 4096;
pub(super) const MAX_REPLICAS: usize = 7;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    version: u8,
    group: String,
    replicas: usize,
    confirmations: usize,
    members: Vec<InputMember>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputMember {
    hub_id: String,
    peer_id: String,
    address: SocketAddr,
}

#[derive(Serialize)]
pub(super) struct Member {
    pub(super) peer_id: PeerId,
    pub(super) address: SocketAddr,
}

pub(super) struct Roster {
    pub(super) group: String,
    pub(super) scope: String,
    pub(super) local: String,
    pub(super) confirmations: usize,
    pub(super) members: BTreeMap<String, Member>,
    peers: HashSet<PeerId>,
    placements: BTreeMap<String, Vec<String>>,
}

pub(super) fn digest(bytes: &[u8]) -> String {
    hex::encode(KBucketKey::new(bytes).hashed_bytes())
}

impl Roster {
    pub(super) fn parse(bytes: &[u8], local: PeerId) -> Result<Self, &'static str> {
        let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
        if !value.as_object().is_some_and(|object| {
            object
                .get("members")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|members| members.iter().all(serde_json::Value::is_object))
        }) {
            return Err(INVALID);
        }
        let config: Config = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
        let size = config.members.len();
        if config.version != 2
            || !lowercase_hex(&config.group, 32)
            || !(2..=MAX_MEMBERS).contains(&size)
            || !(1..=MAX_REPLICAS.min(size - 1)).contains(&config.replicas)
            || !(1..=config.replicas).contains(&config.confirmations)
        {
            return Err(INVALID);
        }
        let mut members = BTreeMap::new();
        let mut peers = HashSet::new();
        let mut addresses = HashSet::new();
        let mut own = None;
        for member in config.members {
            let id = peer(&member.peer_id).map_err(|_| INVALID)?;
            public_key(id)?;
            let address = member.address;
            let private = match address.ip() {
                IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
                IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
            };
            if !private
                || !crate::paths::unicast(address)
                || !lowercase_hex(&member.hub_id, 32)
                || !peers.insert(id)
                || !addresses.insert(address)
            {
                return Err(INVALID);
            }
            if id == local {
                own = Some(member.hub_id.clone());
            }
            if members
                .insert(
                    member.hub_id,
                    Member {
                        peer_id: id,
                        address,
                    },
                )
                .is_some()
            {
                return Err(INVALID);
            }
        }

        let scope_bytes = serde_json::to_vec(&(
            config.version,
            &config.group,
            config.replicas,
            config.confirmations,
            &members,
        ))
        .map_err(|_| INVALID)?;
        let scope = digest(&scope_bytes);
        let placements = super::placement::build(&scope, &members, config.replicas);
        Ok(Self {
            group: config.group,
            scope,
            local: own.ok_or(INVALID)?,
            confirmations: config.confirmations,
            members,
            peers,
            placements,
        })
    }

    pub(super) fn replicas(&self, subject: &str) -> &[String] {
        &self.placements[subject]
    }

    pub(super) fn allows(&self, peer: PeerId) -> bool {
        self.peers.contains(&peer) && peer != self.members[&self.local].peer_id
    }

    pub(super) fn require_pin(&self, hub: &str, pin: PeerId) -> Result<(), &'static str> {
        if self
            .members
            .get(hub)
            .is_some_and(|member| member.peer_id == pin)
        {
            return Ok(());
        }
        Err(INVALID)
    }

    pub(super) fn is_replica(&self, subject: &str) -> bool {
        self.placements
            .get(subject)
            .is_some_and(|targets| targets.contains(&self.local))
    }
}

pub(super) fn public_key(id: PeerId) -> Result<PublicKey, &'static str> {
    let key = PublicKey::try_decode_protobuf(id.as_ref().digest()).map_err(|_| INVALID)?;
    if key.key_type() != KeyType::Ed25519 || key.to_peer_id() != id {
        return Err(INVALID);
    }
    Ok(key)
}
