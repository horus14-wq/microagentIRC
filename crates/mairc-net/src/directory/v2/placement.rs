//! Rank a fixed roster by exact XOR distance without sorting all peers per subject.

use std::collections::BTreeMap;

use libp2p::kad::KBucketKey;

use super::roster::Member;

type Key = [u8; 32];

fn key(bytes: &[u8]) -> Key {
    KBucketKey::new(bytes)
        .hashed_bytes()
        .try_into()
        .expect("Kademlia keys contain exactly 256 bits")
}

/// Compute the same ordered targets as sorting by (distance, hub ID).
pub(super) fn build(
    scope: &str,
    members: &BTreeMap<String, Member>,
    replicas: usize,
) -> BTreeMap<String, Vec<String>> {
    // Sort the hashed peer keys once. Ties at a leaf use the canonical hub ID.
    let mut peers: Vec<_> = members
        .iter()
        .map(|(hub, member)| (key(&member.peer_id.to_bytes()), hub.as_str()))
        .collect();
    peers.sort_unstable();
    let index = Prefix::new(&peers);
    members
        .keys()
        .map(|subject| {
            let subject_key = key(format!("mairc/directory/key/v2\0{scope}{subject}").as_bytes());
            let mut targets = Vec::with_capacity(replicas);
            index.take(&subject_key, subject, replicas, &mut targets);
            (subject.clone(), targets)
        })
        .collect()
}

// Every split consumes a distinct bit. Even degenerate input has depth <= 256.
enum Prefix<'a> {
    Leaf(&'a [(Key, &'a str)]),
    Branch {
        byte: usize,
        mask: u8,
        children: Box<[Self; 2]>,
    },
}

impl<'a> Prefix<'a> {
    fn new(peers: &'a [(Key, &'a str)]) -> Self {
        let first = &peers[0].0;
        let last = &peers[peers.len() - 1].0;
        let Some(byte) = first.iter().zip(last).position(|(a, b)| a != b) else {
            return Self::Leaf(peers);
        };
        let mask = 0x80u8 >> (first[byte] ^ last[byte]).leading_zeros();
        let cut = peers.partition_point(|(value, _)| value[byte] & mask == 0);
        let (zero, one) = peers.split_at(cut);
        Self::Branch {
            byte,
            mask,
            children: Box::new([Self::new(zero), Self::new(one)]),
        }
    }

    fn take(&self, target: &Key, subject: &str, limit: usize, out: &mut Vec<String>) {
        match self {
            Self::Leaf(peers) => out.extend(
                peers
                    .iter()
                    .map(|(_, hub)| *hub)
                    .filter(|hub| *hub != subject)
                    .take(limit - out.len())
                    .map(str::to_owned),
            ),
            Self::Branch {
                byte,
                mask,
                children,
            } => {
                // The highest differing bit dominates every lower bit of the XOR.
                let near = usize::from(target[*byte] & *mask != 0);
                children[near].take(target, subject, limit, out);
                if out.len() < limit {
                    children[1 - near].take(target, subject, limit, out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_keys_keep_hub_order_and_skip_self() {
        let rows = [
            ([0; 32], "a"),
            ([0; 32], "b"),
            ([0; 32], "c"),
            ([1; 32], "d"),
        ];
        let mut out = Vec::new();
        Prefix::new(&rows).take(&[0; 32], "b", 3, &mut out);
        assert_eq!(out, ["a", "c", "d"]);
    }
}
