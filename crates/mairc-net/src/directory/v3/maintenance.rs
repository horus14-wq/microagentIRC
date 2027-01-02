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

#[derive(PartialEq, Eq, Clone, Copy)]
pub(super) enum Trigger {
    Timer,
    Operator,
}

#[derive(Default)]
struct Schedule {
    probes: usize,
    walks: usize,
    next_ms: u64,
}

impl Schedule {
    // An idle client has no responsibility to maintain the routing fabric.
    // Its own record still receives repair checks on every tick.
    fn probe(&mut self, trigger: Trigger, server: bool) -> Option<usize> {
        if !server && trigger == Trigger::Timer {
            return None;
        }
        let index = self.probes;
        self.probes = self.probes.wrapping_add(1);
        Some(index)
    }

    fn walk(&mut self, trigger: Trigger, now: u64, healthy: bool, slot: u8) -> Option<usize> {
        if trigger == Trigger::Timer && healthy && now < self.next_ms {
            return None;
        }
        // Spread full walks across the next six to nine ticks by identity.
        // A failed probe or an empty table bypasses the normal schedule.
        self.next_ms = now.saturating_add(90_000 + u64::from(slot % 4) * 15_000);
        let index = self.walks;
        self.walks = self.walks.wrapping_add(1);
        Some(index)
    }
}

#[derive(Default)]
pub(super) struct Maintenance {
    schedule: Schedule,
    cursor: usize,
    sent: BTreeMap<PeerId, Delivery>,
}

struct Delivery {
    revision: u64,
    generation: u64,
    checked_ms: u64,
}

impl Node {
    pub(super) async fn refresh(&self, trigger: Trigger) -> Result<Value> {
        // One maintenance pass at a time, shared by the timer and manual repair.
        let mut state = self.maintenance.lock().await;
        let until = Instant::now() + PERIOD;
        self.routes.borrow_mut().prune(self.now()?);
        let queries = self.refresh_routes(&mut state.schedule, trigger).await?;
        let (checked, acked) = self.redistribute(&mut state, until).await?;
        Ok(
            json!({"status":"refreshed", "routes":self.routes.borrow().len(),
                  "queries":queries, "checked":checked,"acked":acked}),
        )
    }

    async fn refresh_routes(&self, schedule: &mut Schedule, trigger: Trigger) -> Result<usize> {
        let Some(index) = schedule.probe(trigger, self.config.bind.is_some()) else {
            return Ok(0);
        };
        let oldest = self.routes.borrow().probe(index);
        let healthy = match oldest {
            Some(peer) => self.call(&peer, Request::Ping).await.is_ok(),
            None => false,
        };
        let now = self.now()?;
        let key = node_key(self.local());
        let Some(cycle) = schedule.walk(trigger, now, healthy, key[0]) else {
            return Ok(0);
        };
        // Alternate a neighborhood search with exploration of other prefixes.
        let target = if cycle.is_multiple_of(2) {
            key
        } else {
            let entropy = hash(
                format!("mairc/directory/refresh/v3\0{}{now}/{cycle}", self.local()).as_bytes(),
            );
            self.routes.borrow().refresh_target(cycle / 2, entropy)
        };
        Ok(self.walk(target, None).await?.queries)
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

#[cfg(test)]
mod tests {
    use super::{
        Schedule,
        Trigger::{Operator, Timer},
    };

    #[test]
    fn idle_clients_wait_for_use_and_manual_walks_always_run() {
        let mut state = Schedule::default();
        assert_eq!(state.probe(Timer, false), None);
        assert_eq!(state.probe(Operator, false), Some(0));
        assert_eq!(state.walk(Operator, 100, true, 0), Some(0));
        assert_eq!(state.walk(Operator, 101, true, 0), Some(1));
        assert_eq!(state.probe(Timer, false), None);
    }

    #[test]
    fn probes_continue_between_walks_and_route_loss_triggers_discovery() {
        for slot in 0..4 {
            let mut schedule = Schedule::default();
            let ticks = 6 + usize::from(slot);
            assert_eq!(schedule.probe(Timer, true), Some(0));
            assert_eq!(schedule.walk(Timer, 0, true, slot), Some(0));
            for i in 1..ticks {
                assert_eq!(schedule.probe(Timer, true), Some(i));
                assert_eq!(schedule.walk(Timer, i as u64 * 15_000, true, slot), None);
            }
            let due = ticks as u64 * 15_000;
            assert_eq!(schedule.walk(Timer, due, true, slot), Some(1));
            assert_eq!(schedule.walk(Timer, due + 1, false, slot), Some(2));
            assert_eq!(schedule.walk(Timer, due + 2, true, slot), None);
        }
    }
}
