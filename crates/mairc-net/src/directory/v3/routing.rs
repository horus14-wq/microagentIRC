//! Bounded Kademlia buckets. Only a successful outbound Noise RPC admits a route.

use std::collections::{BTreeMap, VecDeque};
use std::net::IpAddr;

use libp2p_identity::PeerId;

use super::auth::{Access, Advert, Member, hash};

pub(super) type Key = [u8; 32];
pub(super) const K: usize = 8;
const FAILURE_LIMIT: u8 = 2;

pub(super) fn node_key(peer: PeerId) -> Key {
    hash(&peer.to_bytes())
}

pub(super) fn record_key(scope: &str, peer: PeerId) -> Key {
    hash(format!("mairc/directory/key/v3\0{scope}{peer}").as_bytes())
}

pub(super) fn distance(a: &Key, b: &Key) -> Key {
    std::array::from_fn(|i| a[i] ^ b[i])
}

fn bucket(a: &Key, b: &Key) -> Option<usize> {
    let i = a.iter().zip(b).position(|(x, y)| x != y)?;
    Some(i * 8 + (a[i] ^ b[i]).leading_zeros() as usize)
}

struct Route {
    key: Key,
    advert: Advert,
    failures: u8,
}

impl Route {
    fn member(&self) -> &Member {
        &self.advert.body.member
    }
}

// Public peers from a single IPv4 /24 or IPv6 /48 share a budget.
fn prefix(member: &Member) -> Option<[u8; 7]> {
    match member.address?.ip() {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            Some([4, a, b, c, 0, 0, 0])
        }
        IpAddr::V6(ip) => {
            let [a, b, c, d, e, f, ..] = ip.octets();
            Some([6, a, b, c, d, e, f])
        }
    }
}

pub(super) struct Table {
    local: Key,
    access: Access,
    buckets: BTreeMap<usize, VecDeque<Route>>,
    generation: u64,
}

impl Table {
    pub(super) fn new(local: PeerId, access: Access) -> Self {
        Self {
            local: node_key(local),
            access,
            buckets: BTreeMap::new(),
            generation: 0,
        }
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    pub(super) fn len(&self) -> usize {
        self.buckets.values().map(VecDeque::len).sum()
    }

    pub(super) fn contains(&self, peer: PeerId, now: u64) -> bool {
        bucket(&self.local, &node_key(peer))
            .and_then(|b| self.buckets.get(&b))
            .is_some_and(|entries| {
                entries
                    .iter()
                    .any(|r| r.member().peer_id == peer && r.advert.body.expires_ms > now)
            })
    }

    pub(super) fn observe(&mut self, advert: Advert, now: u64) {
        let member = &advert.body.member;
        let key = node_key(member.peer_id);
        let Some(b) = bucket(&self.local, &key) else {
            return;
        };
        if member.address.is_none() || advert.body.expires_ms <= now {
            return;
        }
        let entries = self.buckets.entry(b).or_default();
        let old = entries
            .iter()
            .position(|r| r.member().peer_id == member.peer_id);
        if self.access == Access::Public
            && entries
                .iter()
                .filter(|r| {
                    r.member().peer_id != member.peer_id && prefix(r.member()) == prefix(member)
                })
                .count()
                >= 2
        {
            return;
        }
        if let Some(index) = old {
            let previous = entries.remove(index).expect("known route");
            if previous.member().address != member.address {
                self.generation += 1;
            }
        } else {
            // Prefer peers with established availability over fresh arrivals.
            if entries.len() == K {
                return;
            }
            self.generation += 1;
        }
        entries.push_back(Route {
            key,
            advert,
            failures: 0,
        });
    }

    pub(super) fn failed(&mut self, peer: &Member) {
        let Some(entries) =
            bucket(&self.local, &node_key(peer.peer_id)).and_then(|b| self.buckets.get_mut(&b))
        else {
            return;
        };
        if let Some(i) = entries.iter().position(|r| r.member() == peer) {
            entries[i].failures += 1;
            if entries[i].failures >= FAILURE_LIMIT {
                entries.remove(i);
                self.generation += 1;
            }
        }
    }

    pub(super) fn prune(&mut self, now: u64) {
        self.buckets.retain(|_, entries| {
            let before = entries.len();
            entries.retain(|r| now < r.advert.body.expires_ms);
            if entries.len() != before {
                self.generation += 1;
            }
            !entries.is_empty()
        });
    }

    pub(super) fn closest(&self, target: &Key, skip: PeerId, now: u64) -> Vec<Advert> {
        let mut choices: Vec<_> = self
            .buckets
            .values()
            .flatten()
            .filter(|r| r.member().peer_id != skip && r.advert.body.expires_ms > now)
            .map(|r| ((distance(target, &r.key), r.member().peer_id), &r.advert))
            .collect();
        choices.sort_unstable_by_key(|(rank, _)| *rank);
        choices
            .into_iter()
            .take(K)
            .map(|(_, a)| a.clone())
            .collect()
    }

    /// Sample every populated bucket in turn. A uniformly random target
    /// alone would almost never refresh a long shared prefix.
    pub(super) fn refresh_target(&self, rotation: usize, mut entropy: Key) -> Key {
        let Some(&bit) = self
            .buckets
            .keys()
            .nth(rotation % self.buckets.len().max(1))
        else {
            return entropy;
        };
        let byte = bit / 8;
        let mask = 0x80 >> (bit % 8);
        entropy[..byte].copy_from_slice(&self.local[..byte]);
        entropy[byte] = ((self.local[byte] ^ mask) & !(mask - 1)) | (entropy[byte] & (mask - 1));
        entropy
    }

    pub(super) fn probe(&self, rotation: usize) -> Option<Member> {
        let n = self.buckets.len();
        if n == 0 {
            return None;
        }
        self.buckets
            .values()
            .nth(rotation % n)?
            .front()
            .map(|r| r.member().clone())
    }
}
