//! Serialize publications for the local subject and repair only the live revision.

use std::time::{Duration, Instant};

use futures_util::FutureExt;
use serde_json::json;

use super::record::{Floor, Signed};
use super::rpc::{Reply, Request};
use super::{INVALID, Jobs, Network, Output, Responses, send};

type Outcome = (Floor, Responses);

#[derive(Default)]
pub(super) struct Writer {
    pub(super) id: Option<u64>,
    pub(super) jobs: Jobs<(Signed, Outcome)>,
    pub(super) repairs: Jobs<Outcome>,
    retry: Option<Retry>,
}

struct Retry {
    record: Signed,
    floor: Floor,
    missing: Vec<String>,
    due: Instant,
    delay: Duration,
}

impl Writer {
    pub(super) fn has(&self, id: u64) -> bool {
        self.id == Some(id)
    }

    pub(super) fn start(
        &mut self,
        network: &Network,
        id: u64,
        onion: String,
        lifetime_secs: u64,
    ) -> Result<(), &'static str> {
        if self.id.is_some() {
            return Err("busy");
        }
        let now = network.clock.now()?;
        let mut store = network.store.borrow_mut();
        let revision = store.next_revision(&network.roster.local)?;
        let record = Signed::issue(
            &network.roster,
            &network.key,
            revision,
            onion,
            lifetime_secs,
            now,
        )?;
        let floor = record.verify(&network.roster, now)?;
        store.accept(record.clone(), floor.clone(), false, now)?;
        self.replicate(network, id, record, floor);
        Ok(())
    }

    pub(super) fn restore(
        &mut self,
        network: &Network,
        id: u64,
        expected: Floor,
    ) -> Result<(), &'static str> {
        if self.id.is_some() {
            return Err("busy");
        }
        let now = network.clock.now()?;
        let store = network.store.borrow();
        let (record, floor) = store.live(&network.roster.local, now).ok_or(INVALID)?;
        if *floor != expected {
            return Err(INVALID);
        }
        self.replicate(network, id, record.clone(), expected);
        Ok(())
    }

    fn replicate(&mut self, network: &Network, id: u64, record: Signed, floor: Floor) {
        self.retry = None;
        self.repairs = Jobs::new();
        self.id = Some(id);
        let targets = network.roster.replicas(&network.roster.local);
        let batch = network.batch(
            targets,
            Request::Put {
                record: record.clone(),
            },
        );
        self.jobs
            .push(async move { (record, (floor, batch.await)) }.boxed_local());
    }

    pub(super) fn complete(
        &mut self,
        network: &Network,
        (record, (floor, replies)): (Signed, Outcome),
        output: &Output,
    ) -> Result<(), &'static str> {
        let id = self.id.take().ok_or("directory unavailable")?;
        let now = network.clock.now()?;
        let (acks, missing) = partition(replies, &floor);
        let live = record.contact.live(now);
        let status = if live && acks.len() >= network.roster.confirmations {
            "published"
        } else {
            "unconfirmed"
        };
        send(
            output,
            json!({
                "id":id, "status":status, "scope":network.roster.scope,
                "revision":floor.revision, "digest":floor.digest,
                "acked":acks.len(), "acked_hubs":acks, "targets":network.roster.replicas(&network.roster.local),
                "confirmations":network.roster.confirmations
            }),
        )?;
        if live && !missing.is_empty() {
            let delay = Duration::from_secs(1);
            self.retry = Some(Retry {
                record,
                floor,
                missing,
                due: Instant::now() + delay,
                delay,
            });
        }
        Ok(())
    }

    pub(super) fn next_retry(&self) -> Option<Instant> {
        // The live local copy also has a store expiry deadline. While a
        // repair runs, waiting on its old retry deadline would spin.
        self.retry
            .as_ref()
            .filter(|_| self.repairs.is_empty())
            .map(|r| r.due)
    }

    pub(super) fn tick(&mut self, network: &Network, now: Instant) -> Result<(), &'static str> {
        let Some(retry) = &self.retry else {
            return Ok(());
        };
        if !retry.record.contact.live(network.clock.now()?) {
            self.retry = None;
            self.repairs = Jobs::new();
            return Ok(());
        }
        if self.repairs.is_empty() && now >= retry.due {
            let floor = retry.floor.clone();
            let batch = network.batch(
                retry.missing.clone(),
                Request::Put {
                    record: retry.record.clone(),
                },
            );
            self.repairs
                .push(async move { (floor, batch.await) }.boxed_local());
        }
        Ok(())
    }

    pub(super) fn repaired(&mut self, (floor, replies): Outcome) {
        let Some(retry) = self.retry.as_mut().filter(|retry| retry.floor == floor) else {
            return;
        };
        let (_, missing) = partition(replies, &floor);
        if missing.is_empty() {
            self.retry = None;
        } else {
            retry.missing = missing;
            retry.delay = (retry.delay * 2).min(Duration::from_secs(30));
            retry.due = Instant::now() + retry.delay;
        }
    }
}

fn partition(replies: Responses, expected: &Floor) -> (Vec<String>, Vec<String>) {
    let mut acked = Vec::new();
    let mut missing = Vec::new();
    for (hub, reply) in replies {
        if matches!(reply, Ok(Reply::Stored { floor }) if &floor == expected) {
            acked.push(hub);
        } else {
            missing.push(hub);
        }
    }
    (acked, missing)
}
