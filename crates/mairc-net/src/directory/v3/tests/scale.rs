//! In-memory routing study with idealized, populated Kademlia tables.
//!
//! Build the sorted population once. Materialize only tables that a real
//! frontier visits. No sockets, clock claims or storage throughput estimates.

use super::*;
use routing::{K, Key, distance, node_key, record_key};
use search::{COPIES, Frontier};
use std::collections::BinaryHeap;
use std::net::Ipv4Addr;

struct Server {
    key: Key,
    peer: PeerId,
    number: u32,
}

impl Server {
    fn new(number: u32) -> Self {
        let peer = peer(number);
        Self {
            key: node_key(peer),
            peer,
            number,
        }
    }

    fn member(&self) -> Member {
        let ip = Ipv4Addr::from(0x7f00_0000 | self.number);
        Member {
            peer_id: self.peer,
            address: Some(SocketAddr::from((ip, 19451))),
            grant: None,
        }
    }

    fn up(&self, outage: bool) -> bool {
        !outage || !self.number.is_multiple_of(7)
    }

    // The oracle knows all IDs. Each query participant receives only K
    // representative servers per populated distance bucket. An outage
    // removes responders after the routing tables have already formed.
    fn table(&self, mut range: &[Server], scope: &Scope, now: u64) -> Table {
        let mut routes = Table::new(self.peer, scope.access);
        while range.len() > 1 {
            let first = range.first().unwrap().key;
            let last = range.last().unwrap().key;
            let byte = first.iter().zip(last).position(|(a, b)| *a != b).unwrap();
            let bit = 0x80 >> (first[byte] ^ last[byte]).leading_zeros();
            let split = range.partition_point(|s| s.key[byte] & bit == 0);
            let (left, right) = range.split_at(split);
            let (own, others) = if self.key[byte] & bit == 0 {
                (left, right)
            } else {
                (right, left)
            };
            let size = K.min(others.len());
            for i in 0..size {
                let chosen = &others[(2 * i + 1) * others.len() / (2 * size)];
                let ad = scope
                    .advertise(&keys(chosen.number), &chosen.member(), now)
                    .unwrap();
                routes.observe(ad, now);
            }
            range = own;
        }
        routes
    }
}

fn reference(all: &[Server], target: &Key, outage: bool) -> Vec<PeerId> {
    let mut nearest = BinaryHeap::new();
    for s in all.iter().filter(|s| s.up(outage)) {
        let rank = (distance(target, &s.key), s.peer);
        if nearest.len() < COPIES || Some(&rank) < nearest.peek() {
            nearest.push(rank);
            if nearest.len() > COPIES {
                nearest.pop();
            }
        }
    }
    nearest
        .into_sorted_vec()
        .into_iter()
        .map(|(_, id)| id)
        .collect()
}

fn study(all: &[Server], samples: usize, outage: bool) {
    let now = 1_800_000_000_000;
    let scope = Scope::new("a1".repeat(16), Access::Loopback).unwrap();
    let local = peer(0);
    let mut sizes = Vec::new();
    let mut queries = Vec::new();
    let mut rounds = Vec::new();
    let mut exact = 0;
    for i in 0..samples {
        let subject = peer(3_000_000 + i as u32);
        let target = record_key(&scope.id, subject);
        let mut walk = Frontier::new(local, target);
        let seed = all[i * all.len() / samples..]
            .iter()
            .find(|s| s.up(outage))
            .unwrap();
        walk.offer(seed.member());
        let mut count = 0;
        let mut depth = 0;
        loop {
            let batch = walk.batch();
            if batch.is_empty() {
                break;
            }
            count += batch.len();
            depth += 1;
            for server in batch {
                let at = node_key(server.peer_id);
                let index = all.binary_search_by_key(&at, |s| s.key).unwrap();
                let s = &all[index];
                if !s.up(outage) {
                    continue;
                }
                let routes = s.table(all, &scope, now);
                sizes.push(routes.len());
                walk.answered(server);
                for ad in routes.closest(&target, local, now) {
                    walk.offer(ad.body.member);
                }
            }
        }
        assert!(count <= 32);
        queries.push(count);
        rounds.push(depth);
        let expected = reference(all, &target, outage);
        let actual: Vec<_> = walk
            .nearest()
            .into_iter()
            .take(COPIES)
            .map(|m| m.peer_id)
            .collect();
        assert_eq!(actual.len(), COPIES);
        if actual == expected {
            exact += 1;
        }
    }
    let stats = |mut rows: Vec<usize>| {
        rows.sort_unstable();
        let n = rows.len();
        json!({"min":rows[0],"p50":rows[(n-1)/2],"p95":rows[(95*n).div_ceil(100)-1],"max":rows[n-1]})
    };
    println!(
        "ROUTING_SIM {}",
        json!({"identities":all.len(), "samples":samples,
        "unreachable":if outage {all.len()/7} else {0},"exact_top_five":exact,
        "queried_tables":sizes.len(),"routes":stats(sizes),"queries":stats(queries),"rounds":stats(rounds)})
    );
    if !outage {
        assert_eq!(exact, samples);
    }
}

#[test]
#[ignore = "explicit release benchmark with up to one million synthetic identities"]
fn large_idealized_tables() {
    for size in [4096, 65_536, 1_048_576] {
        let mut population: Vec<_> = (1..=size).map(Server::new).collect();
        population.sort_unstable_by_key(|s| s.key);
        study(&population, 32, false);
        study(&population, 32, true);
    }
}
