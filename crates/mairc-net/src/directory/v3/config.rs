//! Validate the operator's initial pins and bind an explicit DHT role.

use std::collections::HashSet;
use std::net::SocketAddr;

use libp2p_identity::PeerId;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::super::INVALID;
use super::auth::{Access, Member, Result, Scope, check};

const MAX_SEEDS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Role {
    Server,
    Client,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Input {
    version: u8,
    network: String,
    access: Access,
    role: Role,
    member: Member,
    #[serde(skip_serializing_if = "Option::is_none")]
    listen: Option<SocketAddr>,
    seeds: Vec<Member>,
}

/// Reject positional forms, unknown fields, duplicate keys and implicit defaults.
pub(super) fn parse<T: DeserializeOwned + Serialize>(bytes: &[u8]) -> Result<T> {
    let parsed: T = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    check(value.is_object() && serde_json::to_value(&parsed).map_err(|_| INVALID)? == value)?;
    Ok(parsed)
}

pub(super) struct Config {
    pub(super) scope: Scope,
    pub(super) local: Member,
    pub(super) bind: Option<SocketAddr>,
    pub(super) seeds: Vec<Member>,
}

impl Config {
    pub(super) fn parse(bytes: &[u8], local: PeerId, now: u64) -> Result<Self> {
        let input: Input = parse(bytes)?;
        check(
            input.version == 3 && input.member.peer_id == local && input.seeds.len() <= MAX_SEEDS,
        )?;
        let scope = Scope::new(input.network, input.access)?;
        scope.validate(&input.member, now)?;
        let bind = match (input.role, input.member.address) {
            (Role::Client, None) if input.listen.is_none() && !input.seeds.is_empty() => None,
            (Role::Server, Some(address)) => {
                let listen = input.listen.unwrap_or(address);
                check(
                    crate::paths::unicast(listen)
                        && (listen == address || input.access == Access::Public),
                )?;
                Some(listen)
            }
            _ => return Err(INVALID),
        };
        let mut peers = HashSet::from([local]);
        let mut addresses: HashSet<_> = input.member.address.into_iter().chain(bind).collect();
        for seed in &input.seeds {
            scope.validate(seed, now)?;
            check(peers.insert(seed.peer_id) && addresses.insert(seed.address.ok_or(INVALID)?))?;
        }
        Ok(Self {
            scope,
            local: input.member,
            bind,
            seeds: input.seeds,
        })
    }
}
