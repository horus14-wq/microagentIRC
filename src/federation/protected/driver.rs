//! Run DM/2 on the existing paired child with per-flight authorization fences.

use super::{
    inbox, outbox,
    wire::{LEASE_MS, Packet, VERSION},
};
use crate::{
    core::Hub,
    federation::pairs::{self, DbResult, Pair},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

const SLOTS: usize = 8;
const PER_PEER: usize = 2;
// Match the paired child: SOCKS/Noise opening, stream lease and two IPC legs.
const OPEN_MS: i64 = 120_000 + LEASE_MS + 2 * 5000;

struct Flight {
    pending: outbox::Pending,
    until: i64,
    sent: bool,
}

struct OpeningFailure {
    generation: i64,
    attempts: u32,
    retry_at: i64,
}

/// Volatile stream leases and opening backoff for protected attempts.
#[derive(Default)]
pub(in crate::federation) struct Driver {
    capable: bool,
    flights: HashMap<String, Flight>,
    unavailable: HashMap<String, OpeningFailure>,
}

impl Driver {
    /// Poll the protected feature independently of legacy compatibility state.
    pub(in crate::federation) fn poll(
        &mut self,
        hub: &mut Hub,
        routes: &BTreeMap<String, Pair>,
        event: Option<&Value>,
        commands: &mut Vec<Value>,
    ) -> DbResult<()> {
        let op = event
            .and_then(|event| event["op"].as_str())
            .unwrap_or_default();
        if op == "ready" {
            self.capable = event.is_some_and(|event| event["protectedDm"] == 2);
        }
        if !self.capable {
            return Ok(());
        }
        self.unavailable.retain(|id, failure| {
            routes
                .get(id)
                .is_some_and(|pair| pair.generation == failure.generation)
        });
        let mut cancelled = Vec::new();
        for (token, flight) in &self.flights {
            let work = &flight.pending;
            let valid = if let Some(pair) = routes.get(&work.packet.destination) {
                work.allowed(&hub.db, pair, hub.now)?
            } else {
                false
            };
            if !valid || hub.now >= flight.until || !hub.settings.private_enabled {
                cancelled.push((token.clone(), valid));
                commands.push(json!({"op":"cancel","id":token}));
            }
        }
        for (token, valid) in cancelled {
            if let Some(flight) = self.flights.remove(&token)
                && valid
                && !flight.sent
            {
                self.defer(hub, &flight, false, None)?;
            }
        }
        if let Some(event) = event {
            match op {
                "incoming" if event["version"] == VERSION => {
                    self.incoming(hub, routes, event, commands)?
                }
                "opened" | "result" => self.completion(hub, routes, event, commands)?,
                _ => (),
            }
        }
        if hub.settings.private_enabled {
            self.schedule(hub, routes, commands)?;
        }
        Ok(())
    }

    fn incoming(
        &self,
        hub: &mut Hub,
        routes: &BTreeMap<String, Pair>,
        event: &Value,
        commands: &mut Vec<Value>,
    ) -> DbResult<()> {
        let (Some(stream), Some(origin), Some(wire), Some(age)) = (
            event["stream"].as_u64().filter(|n| *n != 0),
            event["hub"].as_str(),
            event["wire"].as_str(),
            event["age_ms"].as_i64(),
        ) else {
            return Ok(());
        };
        let Some(pair) = routes.get(origin).filter(|pair| matches_route(event, pair)) else {
            return Ok(());
        };
        let Some(local) = pairs::local(&hub.db)? else {
            return Ok(());
        };
        let Some((packet, deadline)) = Packet::receive(wire, origin, &local.hub_id, hub.now, age)
        else {
            return Ok(());
        };
        let outcome = inbox::ingest(hub, pair, &packet, deadline)?;
        if let Some(wire) = packet.acknowledge(outcome) {
            commands.push(json!({"op":"reply","stream":stream,"wire":wire}));
        }
        Ok(())
    }

    fn completion(
        &mut self,
        hub: &Hub,
        routes: &BTreeMap<String, Pair>,
        event: &Value,
        commands: &mut Vec<Value>,
    ) -> DbResult<()> {
        let Some(token) = event["id"].as_str() else {
            return Ok(());
        };
        let Some(flight) = self.flights.get_mut(token) else {
            return Ok(());
        };
        let work = &flight.pending;
        if !routes
            .get(&work.packet.destination)
            .is_some_and(|pair| matches_route(event, pair))
        {
            return Ok(());
        }
        if event["op"] == "opened" {
            if flight.sent || event["version"] != VERSION {
                return Ok(());
            }
            let until = hub.now.saturating_add(LEASE_MS);
            if let Some(wire) = work.packet.request(work.deadline.saturating_sub(hub.now))
                && outbox::attempt(&hub.db, work, hub.now, until)?
            {
                self.unavailable.remove(&work.packet.destination);
                flight.until = until;
                flight.sent = true;
                flight.pending.attempts += 1;
                commands.push(json!({"op":"send","id":token,"wire":wire}));
            } else {
                self.flights.remove(token);
                commands.push(json!({"op":"cancel","id":token}));
            }
        } else if let Some(flight) = self.flights.remove(token) {
            let response = (flight.sent && event["result"] == "reply")
                .then(|| event["wire"].as_str())
                .flatten()
                .and_then(|wire| flight.pending.packet.response(wire));
            self.defer(hub, &flight, event["result"] == "incompatible", response)?;
        }
        Ok(())
    }

    fn defer(
        &mut self,
        hub: &Hub,
        flight: &Flight,
        unsupported: bool,
        response: Option<crate::federation::wire::Outcome>,
    ) -> DbResult<()> {
        let tries = flight.pending.attempts.saturating_sub(1).clamp(0, 4) as u32;
        let retry = |attempt| {
            hub.now
                .saturating_add(crate::config::federation::retry_ms(&hub.settings, attempt))
        };
        let next = if flight.sent || unsupported {
            retry(tries)
        } else {
            let failure = self
                .unavailable
                .entry(flight.pending.packet.destination.clone())
                .or_insert(OpeningFailure {
                    generation: flight.pending.generation,
                    attempts: 0,
                    retry_at: hub.now,
                });
            if failure.retry_at <= hub.now {
                failure.retry_at = retry(failure.attempts);
                failure.attempts = failure.attempts.saturating_add(1);
            }
            failure.retry_at
        };
        outbox::complete(
            &hub.db,
            &flight.pending,
            hub.now,
            next,
            flight.sent,
            unsupported,
            response,
        )
    }

    fn schedule(
        &mut self,
        hub: &Hub,
        routes: &BTreeMap<String, Pair>,
        commands: &mut Vec<Value>,
    ) -> DbResult<()> {
        if self.flights.len() >= SLOTS {
            return Ok(());
        }
        for work in outbox::due(&hub.db, hub.now)? {
            if self.flights.len() >= SLOTS {
                break;
            }
            let h = &work.packet.envelope.header;
            let destination = &work.packet.destination;
            let Some(pair) = routes.get(destination) else {
                continue;
            };
            if self
                .unavailable
                .get(destination)
                .is_some_and(|failure| failure.retry_at > hub.now)
                || !work.allowed(&hub.db, pair, hub.now)?
                || self.flights.values().any(|f| {
                    let pending = &f.pending.packet.envelope.header;
                    pending.source == h.source && pending.id == h.id
                })
                || self
                    .flights
                    .values()
                    .filter(|f| f.pending.packet.destination == *destination)
                    .count()
                    >= PER_PEER
            {
                continue;
            }
            let token = pairs::random_id();
            commands.push(json!({"op":"open_protected","id":token,"hub":destination,"generation":work.generation}));
            self.flights.insert(
                token,
                Flight {
                    pending: work,
                    until: hub.now.saturating_add(OPEN_MS),
                    sent: false,
                },
            );
        }
        Ok(())
    }
}

fn matches_route(event: &Value, pair: &Pair) -> bool {
    event["hub"] == pair.hub_id
        && event["peer"] == pair.peer_id
        && event["generation"] == pair.generation
}
