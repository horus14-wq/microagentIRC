//! Bounded route refresh and redistribution of live, owner-signed records.

use std::collections::BTreeMap;
use std::time::Duration;

use libp2p_identity::PeerId;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::Node;
use super::auth::{Result, hash};
use super::record::{Selection, newest};
use super::routing::{self, node_key};
use super::rpc::Request;
use super::search::COPIES;
use super::store::Admission;

pub(super) const PERIOD: Duration = Duration::from_secs(15);
const RECHECK_MS: u64 = 2 * 60_000;
const MAX_REPAIRS: usize = 8;

#[derive(Default)]
pub(super) struct Maintenance {
    cycle: usize,
    cursor: usize,
    sent: BTreeMap<PeerId, Delivery>,
}

struct Delivery {
    revision: u64,
    generation: u64,
    checked_ms: u64,
}

impl Node {
    pub(super) async fn refresh(&self) -> Result<Value> {
        // One maintenance pass at a time, shared by the timer and manual repair.
        let mut state = self.maintenance.lock().await;
        let until = Instant::now() + PERIOD;
        let cycle = state.cycle;
        state.cycle = cycle.wrapping_add(1);
        let now = self.now()?;
        self.routes.borrow_mut().prune(now);
        let oldest = self.routes.borrow().probe(cycle);
        if let Some(peer) = oldest {
            let _ = self.call(&peer, Request::Ping).await;
        }
        // Alternate a neighborhood search with exploration of other prefixes.
        let target = if cycle.is_multiple_of(2) {
            node_key(self.local())
        } else {
            let entropy = hash(
                format!("mairc/directory/refresh/v3\0{}{now}/{cycle}", self.local()).as_bytes(),
            );
            self.routes.borrow().refresh_target(cycle / 2, entropy)
        };
        let discovered = self.walk(target, None).await?;
        let (checked, acked) = self.redistribute(&mut state, until).await?;
        Ok(
            json!({"status":"refreshed", "routes":self.routes.borrow().len(),
            "queries":discovered.queries, "checked":checked,"acked":acked}),
        )
    }

    async fn redistribute(
        &self,
        state: &mut Maintenance,
        until: Instant,
    ) -> Result<(usize, usize)> {
        let now = self.now()?;
        self.store.borrow_mut().sweep(now);
        let subjects = self.store.borrow().candidates();
        state
            .sent
            .retain(|id, _| subjects.binary_search(id).is_ok());
        let mut checked = 0;
        let mut acked = 0;
        for _ in 0..subjects.len() {
            if checked >= MAX_REPAIRS || Instant::now() >= until {
                break;
            }
            let subject = subjects[state.cursor % subjects.len()];
            state.cursor = state.cursor.wrapping_add(1);
            let now = self.now()?;
            let Some(record) = self.store.borrow().get(subject, now).cloned() else {
                continue;
            };
            let generation = self.routes.borrow().generation();
            if state.sent.get(&subject).is_some_and(|d| {
                d.generation == generation
                    && d.revision == record.body.issued_ms
                    && now.saturating_sub(d.checked_ms) < RECHECK_MS
            }) {
                continue;
            }
            checked += 1;
            let target = routing::record_key(&self.config.scope.id, subject);
            let walk = self.walk(target, Some(subject)).await?;
            // A replica may be farther from the subject than the copy that
            // went away. Rank all responsive servers, including ourselves.
            let mut available = walk.nearest;
            if self.local() != subject {
                available.push(self.config.local.clone());
            }
            available.retain(|peer| peer.peer_id != subject);
            available.sort_unstable_by_key(|m| {
                (routing::distance(&target, &node_key(m.peer_id)), m.peer_id)
            });
            available.truncate(COPIES);
            let now = self.now()?;
            if self.store.borrow().get(subject, now) != Some(&record) {
                // Another request changed this entry during the walk.
                continue;
            }
            let candidates = walk.records.iter().map(|(_, r)| r).chain([&record]);
            let Selection::Live(latest) = newest(candidates, now) else {
                continue;
            };
            // Learn a newer signed value before offering it to other servers.
            if latest != &record
                && self.store.borrow_mut().admit(latest.clone(), now, true)? != Admission::Stored
            {
                continue;
            }
            let pending: Vec<_> = available
                .iter()
                .filter(|m| {
                    m.peer_id != self.local()
                        && !walk
                            .records
                            .iter()
                            .any(|(id, r)| *id == m.peer_id && r == latest)
                })
                .cloned()
                .collect();
            let stored = self.replicate(latest, &pending).await?;
            acked += stored.len();
            if stored.len() == pending.len() && available.len() == COPIES {
                state.sent.insert(
                    subject,
                    Delivery {
                        revision: latest.body.issued_ms,
                        generation,
                        checked_ms: now,
                    },
                );
            }
        }
        Ok((checked, acked))
    }
}
