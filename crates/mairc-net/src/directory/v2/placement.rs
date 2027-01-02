//! Rank a fixed roster by exact XOR distance without sorting all peers per subject.

use std::collections::BTreeMap;
use std::rc::Rc;

use libp2p::kad::KBucketKey;

use super::roster::Member;

type Key = [u8; 32];

fn key(bytes: &[u8]) -> Key {
    KBucketKey::new(bytes)
        .hashed_bytes()
        .try_into()
        .expect("Kademlia keys contain exactly 256 bits")
}

/// The same canonical order indexes replica rows, targets and replay partitions.
pub(super) struct Placements {
    pub(super) hubs: Rc<[String]>,
    width: usize,
    targets: Vec<usize>,
}

impl Placements {
    fn row(&self, subject: &str) -> Option<&[usize]> {
        let index = self
            .hubs
            .binary_search_by(|h| h.as_str().cmp(subject))
            .ok()?;
        let start = index * self.width;
        Some(&self.targets[start..start + self.width])
    }

    pub(super) fn replicas(&self, subject: &str) -> Vec<String> {
        self.row(subject)
            .expect("validated roster subject")
            .iter()
            .map(|i| self.hubs[*i].clone())
            .collect()
    }

    pub(super) fn includes(&self, subject: &str, local: &str) -> bool {
        self.row(subject)
            .is_some_and(|row| row.iter().any(|i| self.hubs[*i] == local))
    }
}

/// Compute the same ordered targets as sorting by (distance, hub ID).
pub(super) fn build(
    scope: &str,
    members: &BTreeMap<String, Member>,
    replicas: usize,
) -> Placements {
    // Sort by hash then canonical ordinal. Ties still use hub ID order.
    let mut peers: Vec<_> = members
        .values()
        .enumerate()
        .map(|(i, member)| (key(&member.peer_id.to_bytes()), i))
        .collect();
    peers.sort_unstable();
    let index = Prefix::new(&peers);
    let hubs: Rc<[String]> = members.keys().cloned().collect();
    // Store one contiguous row of ordinals per subject. Clone at most
    // seven hub IDs when an actual request needs an owned target list.
    let mut targets = Vec::with_capacity(replicas * hubs.len());
    for (i, subject) in hubs.iter().enumerate() {
        let subject_key = key(format!("mairc/directory/key/v2\0{scope}{subject}").as_bytes());
        index.take(&subject_key, i, (i + 1) * replicas, &mut targets);
        debug_assert_eq!(targets.len(), (i + 1) * replicas);
    }
    Placements {
        hubs,
        width: replicas,
        targets,
    }
}

// Every split consumes a distinct bit. Even degenerate input has depth <= 256.
enum Prefix<'a> {
    Leaf(&'a [(Key, usize)]),
    Branch {
        byte: usize,
        mask: u8,
        children: Box<[Self; 2]>,
    },
}

impl<'a> Prefix<'a> {
    fn new(peers: &'a [(Key, usize)]) -> Self {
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

    fn take(&self, target: &Key, subject: usize, limit: usize, out: &mut Vec<usize>) {
        match self {
            Self::Leaf(peers) => out.extend(
                peers
                    .iter()
                    .map(|(_, hub)| *hub)
                    .filter(|hub| *hub != subject)
                    .take(limit - out.len()),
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
        let rows = [([0; 32], 0), ([0; 32], 1), ([0; 32], 2), ([1; 32], 3)];
        let mut out = Vec::new();
        Prefix::new(&rows).take(&[0; 32], 1, 3, &mut out);
        assert_eq!(out, [0, 2, 3]);
    }
}
