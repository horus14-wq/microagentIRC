//! Live data stays in memory. Persist replay protection before admitting a revision.

use std::collections::HashMap;

use super::super::INVALID;
use super::record::{Floor, Signed};
use super::replay::{Replay, STATE_ERROR};

pub(super) struct Store {
    replay: Replay,
    values: HashMap<String, Value>,
    // A replacement can leave an earlier deadline. One early sweep is cheaper
    // than scanning the full cache after every request.
    next_sweep: Option<u64>,
    failed: bool,
}

struct Value {
    record: Signed,
    floor: Floor,
    replica: bool,
}

impl Store {
    pub(super) fn new(replay: Replay) -> Self {
        Self {
            replay,
            values: HashMap::new(),
            next_sweep: None,
            failed: false,
        }
    }

    pub(super) fn next_revision(&self, hub: &str) -> Result<u64, &'static str> {
        self.replay
            .floor(hub)
            .map_or(Some(1), |floor| floor.revision.checked_add(1))
            .ok_or(INVALID)
    }

    pub(super) fn accept(
        &mut self,
        record: Signed,
        floor: Floor,
        replica: bool,
        now: u64,
    ) -> Result<(), &'static str> {
        self.healthy()?;
        let hub = &record.contact.hub_id;
        if !record.contact.live(now) {
            return Err(INVALID);
        }
        if let Some(latest) = self.replay.floor(hub) {
            if floor.revision < latest.revision
                || (floor.revision == latest.revision && &floor != latest)
            {
                return Err(INVALID);
            }
            if &floor == latest
                && let Some(value) = self.values.get_mut(hub)
            {
                value.replica |= replica;
                return Ok(());
            }
        }
        if self.replay.floor(hub) != Some(&floor)
            && self.replay.advance(hub, floor.clone()).is_err()
        {
            self.failed = true;
            return Err(STATE_ERROR);
        }
        let expires = record.contact.expires_ms;
        self.next_sweep = Some(self.next_sweep.map_or(expires, |old| old.min(expires)));
        self.values.insert(
            hub.clone(),
            Value {
                record,
                floor,
                replica,
            },
        );
        Ok(())
    }

    pub(super) fn healthy(&self) -> Result<(), &'static str> {
        if self.failed {
            return Err(STATE_ERROR);
        }
        Ok(())
    }

    pub(super) fn conflicts(&self, hub: &str, floor: &Floor) -> bool {
        self.replay
            .floor(hub)
            .is_some_and(|old| old.revision == floor.revision && old != floor)
    }

    pub(super) fn revision(&self, hub: &str) -> u64 {
        self.replay.floor(hub).map_or(0, |floor| floor.revision)
    }

    pub(super) fn live(&self, hub: &str, now: u64) -> Option<(&Signed, &Floor)> {
        self.values
            .get(hub)
            .filter(|value| value.record.contact.live(now))
            .map(|value| (&value.record, &value.floor))
    }

    pub(super) fn replica(&self, hub: &str, now: u64) -> Option<Signed> {
        self.values
            .get(hub)
            .filter(|value| value.replica && value.record.contact.live(now))
            .map(|value| value.record.clone())
    }

    pub(super) fn next_sweep(&self) -> Option<u64> {
        self.next_sweep
    }

    pub(super) fn sweep(&mut self, now: u64) {
        if self.next_sweep.is_none_or(|due| due > now) {
            return;
        }
        self.next_sweep = None;
        self.values.retain(|_, value| {
            let contact = &value.record.contact;
            if !contact.live(now) {
                return false;
            }
            let expires = contact.expires_ms;
            self.next_sweep = Some(self.next_sweep.map_or(expires, |old| old.min(expires)));
            true
        });
    }
}
