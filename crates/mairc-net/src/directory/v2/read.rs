//! Coalesced member-only reads and independent exact-publication readback.

use std::collections::HashMap;

use futures_util::FutureExt;
use futures_util::future::{AbortHandle, Abortable};
use libp2p_identity::PeerId;
use serde_json::{Value, json};

use super::record::{Floor, Signed};
use super::rpc::{Reply, Request};
use super::{INVALID, Jobs, Network, Output, Responses, send};

const READS: usize = 8;
const WAITERS: usize = 24;

pub(super) enum ReadKind {
    Lookup,
    Readback(Floor),
}

struct Waiter {
    id: u64,
    kind: ReadKind,
}

struct Pending {
    seq: u64,
    abort: AbortHandle,
    waiters: Vec<Waiter>,
}

pub(super) struct Finished {
    seq: u64,
    hub: String,
    replies: Responses,
}

#[derive(Default)]
pub(super) struct Readers {
    next: u64,
    pending: HashMap<String, Pending>,
    pub(super) jobs: Jobs<Option<Finished>>,
}

struct Observation {
    target: String,
    value: Option<(Signed, Floor)>,
}

impl Readers {
    pub(super) fn has(&self, id: u64) -> bool {
        self.pending
            .values()
            .any(|pending| pending.waiters.iter().any(|waiter| waiter.id == id))
    }

    pub(super) fn len(&self) -> usize {
        self.pending
            .values()
            .map(|pending| pending.waiters.len())
            .sum()
    }

    pub(super) fn start(
        &mut self,
        network: &Network,
        id: u64,
        hub: String,
        peer_id: PeerId,
        kind: ReadKind,
    ) -> Result<(), &'static str> {
        network.roster.require_pin(&hub, peer_id)?;
        if self.len() >= WAITERS {
            return Err("busy");
        }
        let waiter = Waiter { id, kind };
        if let Some(pending) = self.pending.get_mut(&hub) {
            pending.waiters.push(waiter);
            return Ok(());
        }
        if self.jobs.len() >= READS {
            return Err("busy");
        }

        self.next = self.next.checked_add(1).ok_or("directory unavailable")?;
        let seq = self.next;
        let (abort, registration) = AbortHandle::new_pair();
        let request = Request::Get {
            hub_id: hub.clone(),
            peer_id,
        };
        let targets = network
            .roster
            .replicas(&hub)
            .iter()
            .filter(|target| **target != network.roster.local)
            .cloned()
            .collect();
        let batch = network.batch(targets, request);
        let subject = hub.clone();
        self.jobs.push(
            async move {
                Abortable::new(batch, registration)
                    .await
                    .ok()
                    .map(|replies| Finished {
                        seq,
                        hub: subject,
                        replies,
                    })
            }
            .boxed_local(),
        );
        self.pending.insert(
            hub,
            Pending {
                seq,
                abort,
                waiters: vec![waiter],
            },
        );
        Ok(())
    }

    pub(super) fn cancel(&mut self, id: u64) -> Result<(), &'static str> {
        let mut removed = false;
        self.pending.retain(|_, pending| {
            pending.waiters.retain(|waiter| {
                if waiter.id == id {
                    removed = true;
                }
                waiter.id != id
            });
            if pending.waiters.is_empty() {
                pending.abort.abort();
                return false;
            }
            true
        });
        if removed { Ok(()) } else { Err(INVALID) }
    }

    pub(super) fn complete(
        &mut self,
        network: &Network,
        result: Option<Finished>,
        output: &Output,
    ) -> Result<(), &'static str> {
        let Some(result) = result else { return Ok(()) };
        let hub = result.hub;
        if self
            .pending
            .get(&hub)
            .is_none_or(|pending| pending.seq != result.seq)
        {
            return Ok(());
        }
        let pending = self.pending.remove(&hub).ok_or(INVALID)?;
        let now = network.clock.now()?;
        let mut replies = result.replies;
        if network.roster.is_replica(&hub) {
            let record = network.store.borrow().replica(&hub, now);
            replies.push((network.roster.local.clone(), Ok(Reply::Read { record })));
        }
        let targets = network.roster.replicas(&hub);
        let mut observations = HashMap::new();
        for (target, reply) in replies {
            let Ok(Reply::Read { record }) = reply else {
                continue;
            };
            let value = match record {
                Some(record) if record.contact.hub_id == hub => {
                    let Ok(floor) = record.verify(&network.roster, now) else {
                        continue;
                    };
                    Some((record, floor))
                }
                Some(_) => continue,
                None => None,
            };
            observations.insert(target, value);
        }
        let observations: Vec<_> = targets
            .iter()
            .filter_map(|hub| {
                observations.remove(hub).map(|value| Observation {
                    target: hub.clone(),
                    value,
                })
            })
            .collect();
        let responses = observations.len();
        let coverage = if responses == targets.len() {
            "complete"
        } else {
            "partial"
        };
        let lookup = if pending
            .waiters
            .iter()
            .any(|waiter| matches!(waiter.kind, ReadKind::Lookup))
        {
            Some(lookup(network, &hub, &observations, coverage, now)?)
        } else {
            None
        };

        for waiter in pending.waiters {
            let mut result = match waiter.kind {
                ReadKind::Lookup => lookup.clone().ok_or(INVALID)?,
                ReadKind::Readback(expected) => {
                    let now = network.clock.now()?;
                    let copies: Vec<_> = observations
                        .iter()
                        .filter(|entry| {
                            entry.value.as_ref().is_some_and(|(record, floor)| {
                                *floor == expected && record.contact.live(now)
                            })
                        })
                        .map(|entry| &entry.target)
                        .collect();
                    json!({"status":"readback", "copies":copies.len(), "copy_hubs":copies})
                }
            };
            result["id"] = json!(waiter.id);
            result["responses"] = json!(responses);
            result["targets"] = json!(targets);
            result["coverage"] = json!(coverage);
            send(output, result)?;
        }
        Ok(())
    }
}

fn lookup(
    network: &Network,
    hub: &str,
    observations: &[Observation],
    coverage: &str,
    now: u64,
) -> Result<Value, &'static str> {
    let highest = network.store.borrow().revision(hub);
    let newest = observations
        .iter()
        .filter_map(|entry| entry.value.as_ref())
        .filter(|(_, floor)| floor.revision >= highest)
        .max_by_key(|(_, floor)| floor.revision);
    if let Some((record, floor)) = newest {
        let conflicting = observations
            .iter()
            .filter_map(|entry| entry.value.as_ref())
            .any(|(_, other)| other.revision == floor.revision && other != floor);
        let mut store = network.store.borrow_mut();
        if conflicting || store.conflicts(hub, floor) {
            return Ok(json!({"status":"conflict"}));
        }
        match store.accept(record.clone(), floor.clone(), false, now) {
            Ok(()) | Err(INVALID) => {}
            Err(error) => return Err(error),
        }
    }

    // A reply may have expired while the batch finished or the floor synced.
    let now = network.clock.now()?;
    let store = network.store.borrow();
    if let Some((record, floor)) = store.live(hub, now) {
        let supported = observations.iter().any(|entry| {
            entry
                .value
                .as_ref()
                .is_some_and(|(value, seen)| seen == floor && value.contact.live(now))
        });
        let status = if supported { "found" } else { "cached_only" };
        return Ok(json!({
            "status":status, "contact":record.contact, "revision":floor.revision, "digest":floor.digest
        }));
    }
    let status = if coverage == "complete" {
        "missing"
    } else {
        "insufficient"
    };
    Ok(json!({"status":status}))
}
