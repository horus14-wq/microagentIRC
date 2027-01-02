//! Iterative, bounded Kademlia walks with parallel queries and exact signed readback.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use futures_util::future::join_all;
use libp2p_identity::PeerId;
use serde_json::{Value, json};
use tokio::time::{Instant, timeout_at};

use super::Node;
use super::auth::{Member, Result, key};
use super::record::{Record, Selection, newest};
use super::routing::{self, K, Key, distance, node_key};
use super::rpc::{Reply, Request};
use super::store::Admission;

const ALPHA: usize = 3;
const MAX_QUERIES: usize = 32;
const WINDOW: Duration = Duration::from_secs(8);
pub(super) const COPIES: usize = 5;
const ACKS: usize = 3;

pub(super) struct Walk {
    pub(super) nearest: Vec<Member>,
    pub(super) records: Vec<(PeerId, Record)>,
    pub(super) queries: usize,
    rounds: usize,
}

type Rank = (Key, PeerId);

/// One iterative query. Only authenticated responders contribute to the
/// termination condition, so a dead close peer cannot hide a usable one.
pub(super) struct Frontier {
    local: PeerId,
    target: Key,
    pool: BTreeMap<Rank, Member>,
    visited: HashSet<PeerId>,
    answers: BTreeMap<Rank, Member>,
}

impl Frontier {
    pub(super) fn new(local: PeerId, target: Key) -> Self {
        Self {
            local,
            target,
            pool: BTreeMap::new(),
            visited: HashSet::new(),
            answers: BTreeMap::new(),
        }
    }

    fn rank(&self, peer: PeerId) -> Rank {
        (distance(&self.target, &node_key(peer)), peer)
    }

    pub(super) fn offer(&mut self, member: Member) {
        if member.peer_id != self.local
            && member.address.is_some()
            && !self.visited.contains(&member.peer_id)
        {
            self.pool.entry(self.rank(member.peer_id)).or_insert(member);
        }
    }

    pub(super) fn batch(&mut self) -> Vec<Member> {
        let limit = self.answers.keys().nth(K - 1);
        let mut batch = Vec::new();
        while batch.len() < ALPHA && self.visited.len() < MAX_QUERIES {
            let Some((rank, peer)) = self.pool.pop_first() else {
                break;
            };
            if limit.is_some_and(|end| rank >= *end) {
                break;
            }
            self.visited.insert(peer.peer_id);
            batch.push(peer);
        }
        batch
    }

    pub(super) fn answered(&mut self, server: Member) {
        self.answers.insert(self.rank(server.peer_id), server);
    }

    pub(super) fn nearest(self) -> Vec<Member> {
        self.answers.into_values().take(K).collect()
    }
}

impl Node {
    pub(super) async fn walk(&self, target: Key, subject: Option<PeerId>) -> Result<Walk> {
        let mut frontier = Frontier::new(self.local(), target);
        let start = self.now()?;
        for ad in self.routes.borrow().closest(&target, self.local(), start) {
            frontier.offer(ad.body.member);
        }
        for peer in &self.config.seeds {
            if peer.deadline() > start {
                frontier.offer(peer.clone());
            }
        }
        let mut records = Vec::new();
        let deadline = Instant::now() + WINDOW;
        let mut rounds = 0;
        let request = subject.map_or(Request::Find { target }, |subject| Request::Get { subject });
        while Instant::now() < deadline {
            let batch = frontier.batch();
            if batch.is_empty() {
                break;
            }
            rounds += 1;
            let replies = join_all(
                batch
                    .iter()
                    .map(|m| timeout_at(deadline, self.call(m, request.clone()))),
            )
            .await;
            let now = self.now()?;
            for (server, reply) in batch.into_iter().zip(replies) {
                let Ok(Ok(Reply::Neighbors { nodes, record })) = reply else {
                    continue;
                };
                if now >= server.deadline() {
                    continue;
                }
                if let Some(record) = record {
                    records.push((server.peer_id, *record));
                }
                frontier.answered(server);
                for ad in nodes {
                    if self.config.scope.verify(&ad, now).is_ok() {
                        frontier.offer(ad.body.member);
                    }
                }
            }
        }
        Ok(Walk {
            queries: frontier.visited.len(),
            nearest: frontier.nearest(),
            records,
            rounds,
        })
    }

    pub(super) async fn lookup(&self, subject: PeerId) -> Result<Value> {
        key(subject)?;
        let target = routing::record_key(&self.config.scope.id, subject);
        let walk = self.walk(target, Some(subject)).await?;
        let now = self.now()?;
        let local = self.store.borrow().get(subject, now).cloned();
        let remote: Vec<_> = walk
            .records
            .into_iter()
            .map(|(_, r)| r)
            .filter(|r| r.live(now))
            .collect();
        let mut result = json!({"status":if walk.nearest.is_empty() {"unreachable"} else {"not_found"},
            "queries":walk.queries,"rounds":walk.rounds,"responders":walk.nearest.len()});
        let record = match newest(remote.iter().chain(&local), now) {
            Selection::Absent => return Ok(result),
            Selection::Conflict => {
                result["status"] = json!("conflict");
                return Ok(result);
            }
            Selection::Live(record) => record,
        };
        let admission = self
            .store
            .borrow_mut()
            .admit(record.clone(), now, local.is_some())?;
        result["status"] = match admission {
            Admission::Stored if record.live(self.now()?) => {
                let copies = remote.iter().filter(|r| *r == record).count();
                result["copies"] = json!(copies);
                result["record"] = json!(record);
                json!(if copies == 0 { "local_only" } else { "found" })
            }
            Admission::Conflict => json!("conflict"),
            Admission::Full => json!("full"),
            _ => json!("stale"),
        };
        Ok(result)
    }

    pub(super) async fn replicate(
        &self,
        record: &Record,
        targets: &[Member],
    ) -> Result<Vec<PeerId>> {
        let replies = join_all(targets.iter().map(|peer| {
            self.call(
                peer,
                Request::Put {
                    record: Box::new(record.clone()),
                },
            )
        }))
        .await;
        let now = self.now()?;
        Ok(targets
            .iter()
            .zip(replies)
            .filter_map(|(peer, result)| {
                (matches!(result, Ok(Reply::Stored { .. }))
                    && record.live(now)
                    && now < peer.deadline())
                .then_some(peer.peer_id)
            })
            .collect())
    }

    pub(super) async fn publish(&self, record: Record) -> Result<Value> {
        let digest = record.digest()?;
        let admission = self
            .store
            .borrow_mut()
            .admit(record.clone(), self.now()?, true)?;
        if admission != Admission::Stored {
            return Ok(json!({"status":"conflict"}));
        }
        let target = routing::record_key(&self.config.scope.id, self.local());
        let walk = self.walk(target, None).await?;
        let targets = &walk.nearest[..COPIES.min(walk.nearest.len())];
        let stored = self.replicate(&record, targets).await?;
        Ok(
            json!({"status":if stored.len()>=ACKS {"published"} else {"unconfirmed"},
            "digest":digest, "acked":stored, "targets":targets.iter().map(|m|m.peer_id).collect::<Vec<_>>(),
            "queries":walk.queries, "rounds":walk.rounds, "expires_ms":record.body.expires_ms}),
        )
    }
}
