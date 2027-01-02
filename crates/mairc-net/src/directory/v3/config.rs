//! Validate the operator's initial pins and bind an explicit DHT role.

use std::collections::HashSet;
use std::net::SocketAddr;

use libp2p_identity::PeerId;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::super::{INVALID, public_seed::Approved};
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
    #[serde(skip_serializing_if = "Option::is_none")]
    nostr_seeds: Option<Vec<Approved>>,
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
    nostr: Vec<Approved>,
}

impl Config {
    pub(super) fn parse(bytes: &[u8], local: PeerId, now: u64) -> Result<Self> {
        let input: Input = parse(bytes)?;
        if let Some(imports) = &input.nostr_seeds {
            check(input.access == Access::Public && !imports.is_empty())?;
        }
        let nostr = input.nostr_seeds.unwrap_or_default();
        let count = input.seeds.len() + nostr.len();
        check(input.version == 3 && input.member.peer_id == local && count <= MAX_SEEDS)?;
        let scope = Scope::new(input.network, input.access)?;
        scope.validate(&input.member, now)?;
        let bind = match (input.role, input.member.address) {
            (Role::Client, None) if input.listen.is_none() && count > 0 => None,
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
        for import in &nostr {
            let seed = &import.seed;
            let seconds = now / 1000;
            check(
                seed.network == scope.network
                    && seed.valid()
                    && seconds < import.expires_at
                    && import.expires_at <= seconds.saturating_add(86_400)
                    && peers.insert(seed.peer_id)
                    && addresses.insert(seed.address),
            )?;
        }
        Ok(Self {
            scope,
            nostr,
            local: input.member,
            bind,
            seeds: input.seeds,
        })
    }

    /// Project only still-current bootstrap hints into the public routing scope.
    /// A confirmed server subsequently has its own signed route deadline.
    pub(super) fn bootstrap(&self, now: u64) -> impl Iterator<Item = Member> + '_ {
        self.seeds
            .iter()
            .filter(move |m| now < m.deadline())
            .cloned()
            .chain(
                self.nostr
                    .iter()
                    .filter(move |n| now / 1000 < n.expires_at)
                    .map(|n| Member {
                        peer_id: n.seed.peer_id,
                        address: Some(n.seed.address),
                        grant: None,
                    }),
            )
    }
}
