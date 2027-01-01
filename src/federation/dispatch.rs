//! Drive bounded exchanges on the SQLite owner without waiting for network I/O.

use super::{
    inbox::{self, InboxOutcome},
    outbox::{self, Pending, Settlement},
    pairs::{self, DbResult, Pair},
    wire::{self, Outcome},
};
use crate::core::Hub;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

const SLOTS: usize = 32;
const PER_PEER: usize = 4;
// mairc-net allows 120s for SOCKS and Noise/Yamux, then 30s to negotiate
// the DM stream and exchange frames. Allow 5s on each IPC leg as well.
const OPEN_MS: i64 = 120_000 + 30_000 + 2 * 5_000;
const REPLY_MS: i64 = 30_000;
const VERSION: &str = "/mairc/federation/dm/1";

struct Flight {
    pending: Pending,
    timeout: i64,
    sent: bool,
}

/// Volatile child bindings. Durable message identity and deadlines remain solely in SQLite.
#[derive(Default)]
pub(crate) struct Driver {
    ready: bool,
    machines: BTreeMap<String, i64>,
    sessions: super::machine::Sessions,
    protected: super::protected::Driver,
    routes: BTreeMap<String, Pair>,
    flights: HashMap<String, Flight>,
    unavailable: HashMap<String, (u32, i64)>,
    just_committed: bool,
    last_prune: Option<i64>,
}

fn matches_route(event: &Value, route: &Pair) -> bool {
    event["hub"] == route.hub_id
        && event["peer"] == route.peer_id
        && event["generation"].as_i64() == Some(route.generation)
}

fn defer_peer(failed: &mut (u32, i64), hub: &Hub) {
    // Several concurrent flights can fail for one peer during one cooldown.
    if hub.now >= failed.1 {
        failed.1 = hub
            .now
            .saturating_add(crate::config::federation::retry_ms(&hub.settings, failed.0));
        failed.0 = failed.0.saturating_add(1);
    }
}

impl Driver {
    /// Forget ephemeral streams on child exit. SQLite retains all possible deliveries.
    pub(crate) fn reset(&mut self) {
        let sessions = std::mem::take(&mut self.sessions);
        *self = Self {
            sessions,
            ..Self::default()
        };
    }

    /// Report a newly committed inbox message for this poll, excluding replays.
    pub(crate) fn committed(&self) -> bool {
        self.just_committed
    }

    /// Process a tick or authenticated child event. Every returned command follows its commit.
    pub(crate) fn poll(&mut self, hub: &mut Hub, event: Option<Value>) -> DbResult<Vec<Value>> {
        self.just_committed = false;
        let mut commands = Vec::new();
        if !hub.federation_enabled {
            return Ok(commands);
        }
        if self
            .last_prune
            .is_none_or(|then| then > hub.now || hub.now - then >= 1000)
        {
            super::maintain(hub)?;
            self.sessions.prune(hub)?;
            self.last_prune = Some(hub.now);
        }
        let op = event
            .as_ref()
            .and_then(|e| e["op"].as_str())
            .unwrap_or_default();
        let startup = op == "ready";
        if startup {
            self.ready = true;
        }
        if !self.ready {
            return Ok(commands);
        }
        let current: BTreeMap<_, _> = pairs::list(&hub.db)?
            .into_iter()
            .filter(|p| p.active)
            .map(|p| (p.hub_id.clone(), p))
            .collect();
        if startup || current != self.routes {
            let routes: Vec<_> = current.values().map(|p| {
                json!({"hub":p.hub_id,"generation":p.generation,"peer":p.peer_id,"onion":p.onion})
            }).collect();
            commands.push(json!({"op":"routes","routes":routes}));
            self.unavailable.retain(|id, _| {
                current
                    .get(id)
                    .is_some_and(|p| self.routes.get(id) == Some(p))
            });
            self.routes = current;
        }
        let machines = if hub.legacy_restricted {
            BTreeMap::new()
        } else {
            super::grants::pins(&hub.db, hub.now)?
        };
        if self.machines != machines || (startup && !machines.is_empty()) {
            let routes = machines
                .iter()
                .map(|(peer, generation)| json!({"peer":peer,"generation":generation}))
                .collect::<Vec<_>>();
            commands.push(json!({"op":"machines","machines":routes}));
            self.machines = machines;
        }
        self.flights.retain(|token, flight| {
            let work = &flight.pending;
            let live = self
                .routes
                .get(&work.dm.destination)
                .is_some_and(|p| !p.incompatible && p.generation == work.generation)
                && hub.now < work.deadline_ms;
            let timed_out = hub.now >= flight.timeout;
            if live && timed_out && !flight.sent {
                defer_peer(
                    self.unavailable
                        .entry(work.dm.destination.clone())
                        .or_default(),
                    hub,
                );
            }
            if !live || timed_out {
                commands.push(json!({"op":"cancel","id":token}));
            }
            live && !timed_out
        });
        if let Some(ref value) = event {
            match op {
                "machine" => {
                    if let (Some(stream), Some(peer), Some(generation), Some(body)) = (
                        value["stream"].as_u64(),
                        value["peer"].as_str(),
                        value["generation"].as_i64(),
                        value.get("body"),
                    ) && stream != 0
                        && self.machines.get(peer) == Some(&generation)
                    {
                        let reply = self.sessions.handle(hub, peer, generation, body.clone())?;
                        self.just_committed =
                            body.pointer("/body/params/name").and_then(Value::as_str)
                                == Some("irc_send")
                                && reply.pointer("/body/result/isError").is_none()
                                && reply.pointer("/body/result").is_some();
                        commands.push(json!({"op":"machine_reply","stream":stream,"body":reply}));
                    }
                }
                "incoming" if value["version"] == VERSION => {
                    self.incoming(hub, value, &mut commands)?
                }
                "opened" | "result" => self.completion(hub, value, &mut commands)?,
                _ => {}
            }
        }
        self.protected
            .poll(hub, &self.routes, event.as_ref(), &mut commands)?;
        self.schedule(hub, &mut commands)?;
        Ok(commands)
    }

    fn incoming(
        &mut self,
        hub: &mut Hub,
        event: &Value,
        commands: &mut Vec<Value>,
    ) -> DbResult<()> {
        let (Some(stream), Some(peer), Some(age), Some(payload)) = (
            event["stream"].as_u64(),
            event["peer"].as_str(),
            event["age_ms"].as_u64(),
            event["wire"].as_str(),
        ) else {
            return Ok(());
        };
        if stream == 0 {
            return Ok(());
        }
        let Some(pair) = pairs::by_peer(&hub.db, peer)?.filter(|p| matches_route(event, p)) else {
            return Ok(());
        };
        let Some(local) = pairs::local(&hub.db)? else {
            return Ok(());
        };
        let Some(dm) = wire::receive(payload, &pair.hub_id, &local.hub_id, age) else {
            return Ok(());
        };
        if pair.incompatible {
            pairs::set_incompatible(&mut hub.db, &pair.hub_id, pair.generation, false)?;
        }
        let limit = if hub.settings.private_enabled {
            hub.settings.max_private_len.max(0) as usize
        } else {
            0
        };
        let receipt = inbox::ingest(
            &mut hub.db,
            hub.now,
            peer,
            pair.generation,
            &dm,
            limit,
            &hub.settings,
        )?;
        let outcome = match receipt.outcome {
            InboxOutcome::Accepted if receipt.durable && receipt.message_id.is_some() => {
                if receipt.new_message {
                    hub.mark_inbox_pending(&dm.recipient);
                    self.just_committed = true;
                }
                Outcome::Accepted
            }
            InboxOutcome::Rejected if receipt.durable => Outcome::Rejected,
            InboxOutcome::Conflict => Outcome::Conflict,
            _ => Outcome::Retry,
        };
        if let Some(wire) = wire::acknowledge(&dm, outcome) {
            commands.push(json!({"op":"reply","stream":stream,"wire":wire}));
        }
        Ok(())
    }

    fn completion(
        &mut self,
        hub: &mut Hub,
        event: &Value,
        commands: &mut Vec<Value>,
    ) -> DbResult<()> {
        let Some(token) = event["id"].as_str() else {
            return Ok(());
        };
        let Some(flight) = self.flights.get(token) else {
            return Ok(());
        };
        let work = &flight.pending;
        let Some(route) = self
            .routes
            .get(&work.dm.destination)
            .filter(|p| matches_route(event, p))
        else {
            return Ok(());
        };
        if event["op"] == "opened" {
            if flight.sent || event["version"] != VERSION {
                return Ok(());
            }
            let next = hub.now.saturating_add(REPLY_MS);
            let pending =
                outbox::mark_attempt(&mut hub.db, &work.dm.id, work.generation, hub.now, next)?;
            if let Some(pending) = pending
                && pending.possible_delivery
                && let Some(wire) = wire::request(&pending.dm)
            {
                self.unavailable.remove(&route.hub_id);
                self.flights.insert(
                    token.into(),
                    Flight {
                        pending,
                        timeout: next,
                        sent: true,
                    },
                );
                commands.push(json!({"op":"send","id":token,"wire":wire}));
            } else {
                self.flights.remove(token);
                commands.push(json!({"op":"cancel","id":token}));
            }
            return Ok(());
        }
        if !flight.sent {
            match event["result"].as_str() {
                Some("incompatible") => {
                    pairs::set_incompatible(&mut hub.db, &route.hub_id, route.generation, true)?;
                }
                Some("unavailable") => {
                    defer_peer(
                        self.unavailable.entry(route.hub_id.clone()).or_default(),
                        hub,
                    );
                }
                _ => return Ok(()),
            }
        } else {
            let next = hub.now.saturating_add(crate::config::federation::retry_ms(
                &hub.settings,
                work.attempts.saturating_sub(1).clamp(0, 4) as u32,
            ));
            let reply = if event["result"] == "reply" {
                event["wire"]
                    .as_str()
                    .and_then(|wire| wire::response(wire, &work.dm))
            } else {
                None
            };
            let settlement = match reply {
                Some(Outcome::Accepted) => Settlement::Accepted,
                Some(Outcome::Rejected) => Settlement::DefinitivelyRejected,
                Some(Outcome::Conflict) => Settlement::Rejected,
                Some(Outcome::Retry) => Settlement::NotSent(next),
                None => Settlement::RetryAt(next),
            };
            outbox::settle(
                &mut hub.db,
                &work.dm.id,
                work.generation,
                hub.now,
                settlement,
            )?;
        }
        self.flights.remove(token);
        Ok(())
    }

    fn schedule(&mut self, hub: &Hub, commands: &mut Vec<Value>) -> DbResult<()> {
        if self.flights.len() >= SLOTS {
            return Ok(());
        }
        // Scan through the bounded queue so a saturated peer cannot hide a healthy peer.
        for work in outbox::due(&hub.db, hub.now, 512)? {
            if self.flights.len() >= SLOTS {
                break;
            }
            let id = &work.dm.destination;
            if self
                .unavailable
                .get(id)
                .is_some_and(|(_, next)| *next > hub.now)
                || self.flights.values().any(|f| f.pending.dm.id == work.dm.id)
                || self
                    .flights
                    .values()
                    .filter(|f| f.pending.dm.destination == *id)
                    .count()
                    >= PER_PEER
            {
                continue;
            }
            // Give every attempt a separate local token, even on a same-generation reconnect.
            let token = pairs::random_id();
            commands.push(json!({"op":"open","id":token,"hub":id,"generation":work.generation}));
            self.flights.insert(
                token,
                Flight {
                    pending: work,
                    timeout: hub.now.saturating_add(OPEN_MS),
                    sent: false,
                },
            );
        }
        Ok(())
    }
}

/// Create approved input for daemon tests at the private IPC boundary.
/// The caller owns an isolated database with an existing Bob recipient.
#[cfg(test)]
pub(crate) fn fixture_ingress(hub: &mut Hub, driver: &mut Driver, count: u64) -> Vec<Value> {
    crate::federation::migrate(&hub.db).unwrap();
    let local = pairs::initialize(&mut hub.db, "LocalHub").unwrap();
    let pair = pairs::approve(&mut hub.db, &pairs::tests::approval(1)).unwrap();
    hub.federation_enabled = true;
    driver.poll(hub, Some(json!({"op":"ready"}))).unwrap();
    (1..=count)
        .map(|index| {
            let dm = crate::core::FederatedDm {
                id: format!("{index:032x}"),
                origin: pair.hub_id.clone(),
                destination: local.hub_id.clone(),
                sender: "Alice".into(),
                recipient: "bob".into(),
                text: format!("remote {index}"),
                remaining_ms: 8000,
            };
            json!({"op":"incoming","version":VERSION,"stream":index,"generation":pair.generation,
            "peer":pair.peer_id,"hub":pair.hub_id,"wire":wire::request(&dm).unwrap(),"age_ms":0})
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{FederatedDm, Settings};
    use crate::federation::{
        pairs::tests::{add_agent, approval, fixture},
        status::{self, State},
    };

    const NOW: i64 = 1_800_000_000_000;

    fn setup() -> (Hub, Driver, Pair, String) {
        let mut db = fixture();
        crate::federation::migrate(&db).unwrap();
        add_agent(&db, "Alice");
        add_agent(&db, "Bob");
        let pair = pairs::approve(&mut db, &approval(1)).unwrap();
        let id = outbox::enqueue(&mut db, NOW, &pair.hub_id, "Alice", "Bob", "secret", 0).unwrap();
        let mut hub = Hub::new(db, Settings::default());
        hub.now = NOW;
        hub.federation_enabled = true;
        (hub, Driver::default(), pair, id)
    }

    fn start(driver: &mut Driver, hub: &mut Hub) -> Value {
        let commands = driver.poll(hub, Some(json!({"op":"ready"}))).unwrap();
        assert_eq!(commands[0]["op"], "routes");
        assert_eq!(commands[1]["op"], "open");
        assert!(!commands[1].to_string().contains("secret"));
        commands[1].clone()
    }

    fn event(open: &Value, pair: &Pair, kind: &str) -> Value {
        json!({"op":kind,"version":VERSION,"peer":pair.peer_id,"generation":pair.generation,"hub":pair.hub_id,"id":open["id"]})
    }

    fn sent(driver: &mut Driver, hub: &mut Hub, open: &Value, pair: &Pair) -> FederatedDm {
        let commands = driver.poll(hub, Some(event(open, pair, "opened"))).unwrap();
        assert_eq!(commands[0]["op"], "send");
        serde_json::from_slice(&hex::decode(commands[0]["wire"].as_str().unwrap()).unwrap())
            .unwrap()
    }

    fn state(hub: &Hub, id: &str) -> State {
        status::get(&hub.db, hub.now, "Alice", id).unwrap().unwrap()
    }

    #[test]
    fn preopen_wait_includes_child_negotiation_and_controller_latency() {
        let (mut hub, mut driver, pair, id) = setup();
        let open = start(&mut driver, &mut hub);
        // The child's negotiation may finish near 150s and its event can
        // still be in transit when the parent ticks.
        hub.now += 150_000;
        assert!(driver.poll(&mut hub, None).unwrap().is_empty());
        hub.now = NOW + OPEN_MS - 1;
        let dm = sent(&mut driver, &mut hub, &open, &pair);
        assert_eq!(dm.id, id);
        assert_eq!(dm.remaining_ms, (outbox::HORIZON_MS - OPEN_MS + 1) as u64);
    }

    #[test]
    fn preopen_timeout_backs_off_only_its_peer_and_ignores_a_late_event() {
        let (mut hub, mut driver, pair, id) = setup();
        // Cap the initial delay to make the retry boundary independent of jitter.
        hub.settings.federation_retry_max_ms = hub.settings.federation_retry_initial_ms;
        let other = pairs::approve(&mut hub.db, &approval(2)).unwrap();
        let open = start(&mut driver, &mut hub);
        hub.now = NOW + OPEN_MS;
        let other_id = outbox::enqueue(
            &mut hub.db,
            hub.now,
            &other.hub_id,
            "Alice",
            "Bob",
            "test",
            0,
        )
        .unwrap();
        let commands = driver
            .poll(&mut hub, Some(event(&open, &pair, "opened")))
            .unwrap();
        assert_eq!(commands[0], json!({"op":"cancel","id":open["id"]}));
        assert_eq!(commands[1]["op"], "open");
        assert_eq!(commands[1]["hub"], other.hub_id);
        assert_eq!(commands.len(), 2);
        assert_eq!(
            sent(&mut driver, &mut hub, &commands[1], &other).id,
            other_id
        );
        let pending = &outbox::due(&hub.db, hub.now, 1).unwrap()[0];
        assert_eq!(pending.dm.id, id);
        assert_eq!(pending.attempts, 0);
        assert!(!pending.possible_delivery);

        hub.now += hub.settings.federation_retry_initial_ms - 1;
        assert!(driver.poll(&mut hub, None).unwrap().is_empty());
        hub.now += 1;
        let commands = driver.poll(&mut hub, None).unwrap();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0]["op"], "open");
        assert_eq!(commands[0]["hub"], pair.hub_id);
        assert_ne!(commands[0]["id"], open["id"]);
    }

    #[test]
    fn expired_or_revoked_preopen_flight_cannot_send_or_back_off_the_route() {
        for revoke in [false, true] {
            let (mut hub, mut driver, pair, id) = setup();
            let open = start(&mut driver, &mut hub);
            hub.now = NOW + outbox::HORIZON_MS;
            if revoke {
                hub.now = NOW + OPEN_MS;
                pairs::revoke(&mut hub.db, &pair.hub_id).unwrap();
            }
            let commands = driver
                .poll(&mut hub, Some(event(&open, &pair, "opened")))
                .unwrap();
            assert!(commands.iter().any(|c| c["op"] == "cancel"));
            assert!(
                commands
                    .iter()
                    .all(|c| c["op"] != "send" && c["op"] != "open")
            );
            assert!(driver.unavailable.is_empty());
            if !revoke {
                assert_eq!(state(&hub, &id), State::Expired);
            }
        }
    }

    #[test]
    fn lost_ack_restart_reuses_immutable_bytes_and_invalidates_attempt_tokens() {
        let (mut hub, mut driver, pair, id) = setup();
        let open = start(&mut driver, &mut hub);
        let mut obsolete = event(&open, &pair, "opened");
        obsolete["version"] = "unknown".into();
        assert!(driver.poll(&mut hub, Some(obsolete)).unwrap().is_empty());
        assert!(!outbox::due(&hub.db, hub.now, 1).unwrap()[0].possible_delivery);
        let mut forged = event(&open, &pair, "opened");
        forged["peer"] = "other".into();
        assert!(driver.poll(&mut hub, Some(forged)).unwrap().is_empty());
        hub.now += 81;
        let dm = sent(&mut driver, &mut hub, &open, &pair);
        assert_eq!(dm.id, id);
        assert_eq!(dm.remaining_ms, 299_919);
        driver.reset();
        hub.now += REPLY_MS;
        let next = start(&mut driver, &mut hub);
        assert_ne!(open["id"], next["id"]);
        let retry = sent(&mut driver, &mut hub, &next, &pair);
        assert_eq!(retry.digest(), dm.digest());
        assert_eq!(retry.remaining_ms + REPLY_MS as u64, dm.remaining_ms);
        let mut accepted = event(&open, &pair, "result");
        accepted["result"] = "reply".into();
        accepted["wire"] = wire::acknowledge(&dm, Outcome::Accepted).unwrap().into();
        driver.poll(&mut hub, Some(accepted.clone())).unwrap();
        assert_eq!(state(&hub, &id), State::Queued);
        accepted["id"] = next["id"].clone();
        driver.poll(&mut hub, Some(accepted)).unwrap();
        assert_eq!(state(&hub, &id), State::Accepted);
    }

    #[test]
    fn expiry_respects_commit_uncertainty_and_ack_correlation() {
        let vectors: Value = serde_json::from_str(include_str!(
            "../../testdata/vectors/federation/dispatch.json"
        ))
        .unwrap();
        assert_eq!(vectors["maxStreams"], SLOTS);
        assert_eq!(vectors["maxPeerStreams"], PER_PEER);
        assert_eq!(vectors["streamLeaseMs"], REPLY_MS);
        assert_eq!(vectors["retryHorizonMs"], outbox::HORIZON_MS);
        assert_eq!(vectors["receiptRetentionMs"], inbox::RECEIPT_KEEP_MS);
        const { assert!(inbox::RECEIPT_KEEP_MS >= outbox::HORIZON_MS + REPLY_MS + 2000) };
        for case in vectors["attempts"].as_array().unwrap() {
            let (mut hub, mut driver, pair, id) = setup();
            let open = start(&mut driver, &mut hub);
            let mut dm = sent(&mut driver, &mut hub, &open, &pair);
            let mut value = event(&open, &pair, "result");
            value["result"] = "reply".into();
            let outcome = match case["reply"].as_str().unwrap() {
                "retry" => Outcome::Retry,
                "accepted" => Outcome::Accepted,
                "rejected" => Outcome::Rejected,
                _ => {
                    dm.id = "0".repeat(32);
                    Outcome::Accepted
                }
            };
            value["wire"] = wire::acknowledge(&dm, outcome).unwrap().into();
            driver.poll(&mut hub, Some(value)).unwrap();
            hub.now += outbox::HORIZON_MS;
            driver.poll(&mut hub, None).unwrap();
            assert_eq!(state(&hub, &id).as_str(), case["afterExpiry"]);
        }
    }

    #[test]
    fn authenticated_mismatch_pauses_until_recheck_and_never_freezes_expiry() {
        for resume in ["retry", "incoming", "expire"] {
            let (mut hub, mut driver, pair, id) = setup();
            let open = start(&mut driver, &mut hub);
            let mut mismatch = event(&open, &pair, "result");
            mismatch["result"] = "incompatible".into();
            driver.poll(&mut hub, Some(mismatch)).unwrap();
            hub.now += 10_000;
            assert!(
                driver
                    .poll(&mut hub, None)
                    .unwrap()
                    .iter()
                    .all(|c| c["op"] != "open")
            );
            let event = match resume {
                "retry" => {
                    pairs::set_incompatible(&mut hub.db, &pair.hub_id, pair.generation, false)
                        .unwrap();
                    None
                }
                "incoming" => Some(inbound(&hub, &pair, 0)),
                _ => {
                    hub.now += outbox::HORIZON_MS;
                    driver.poll(&mut hub, None).unwrap();
                    assert_eq!(state(&hub, &id), State::Expired);
                    continue;
                }
            };
            let commands = driver.poll(&mut hub, event).unwrap();
            assert!(commands.iter().any(|c| c["op"] == "open"));
        }
    }

    fn inbound(hub: &Hub, pair: &Pair, age: u64) -> Value {
        let dm = FederatedDm {
            id: "a".repeat(32),
            origin: pair.hub_id.clone(),
            destination: pairs::local(&hub.db).unwrap().unwrap().hub_id,
            sender: "Alice".into(),
            recipient: "bob".into(),
            text: "hello".into(),
            remaining_ms: 8000,
        };
        json!({"op":"incoming","version":VERSION,"stream":4,"generation":pair.generation,"peer":pair.peer_id,
            "hub":pair.hub_id,"wire":wire::request(&dm).unwrap(),"age_ms":age})
    }

    #[test]
    fn ingress_requires_a_live_child_and_current_nonzero_stream_context() {
        let (mut hub, mut driver, pair, _) = setup();
        let valid = inbound(&hub, &pair, 0);
        start(&mut driver, &mut hub);
        for (key, bad) in [
            ("stream", json!(0)),
            ("peer", json!("Unpaired")),
            ("hub", json!("f".repeat(32))),
            ("generation", json!(pair.generation + 1)),
        ] {
            let mut event = valid.clone();
            event[key] = bad;
            assert!(driver.poll(&mut hub, Some(event)).unwrap().is_empty());
            assert!(!driver.committed());
        }
        driver.reset();
        assert!(
            driver
                .poll(&mut hub, Some(valid.clone()))
                .unwrap()
                .is_empty()
        );
        assert!(!driver.committed());
        start(&mut driver, &mut hub);
        assert!(
            driver
                .poll(&mut hub, Some(valid))
                .unwrap()
                .iter()
                .any(|m| m["op"] == "reply")
        );
        assert!(driver.committed());
    }

    #[test]
    fn ingress_has_one_wake_and_rejects_stale_lease_and_replaced_peer() {
        let (mut hub, mut driver, pair, _) = setup();
        let open = start(&mut driver, &mut hub);
        let mut wrong_version = inbound(&hub, &pair, 0);
        wrong_version["version"] = "/mairc/federation/dm/2".into();
        assert!(
            driver
                .poll(&mut hub, Some(wrong_version))
                .unwrap()
                .is_empty()
        );
        assert!(!driver.committed());
        let stale = inbound(&hub, &pair, 30_000);
        assert!(driver.poll(&mut hub, Some(stale)).unwrap().is_empty());
        assert!(!driver.committed());
        let valid = inbound(&hub, &pair, 29_999);
        for fresh in [true, false] {
            let response = driver.poll(&mut hub, Some(valid.clone())).unwrap();
            assert_eq!(response[0]["op"], "reply");
            assert_eq!(driver.committed(), fresh);
        }
        pairs::revoke(&mut hub.db, &pair.hub_id).unwrap();
        let commands = driver
            .poll(&mut hub, Some(event(&open, &pair, "opened")))
            .unwrap();
        assert!(commands.iter().any(|c| c["op"] == "cancel"));
        assert!(commands.iter().all(|c| c["op"] != "send"));
        assert!(driver.poll(&mut hub, Some(valid)).unwrap().is_empty());
        assert!(!driver.committed());
    }

    #[test]
    fn saturated_or_offline_pair_does_not_block_another_destination() {
        let (mut hub, mut driver, pair, _) = setup();
        for _ in 0..5 {
            outbox::enqueue(&mut hub.db, NOW, &pair.hub_id, "Alice", "Bob", "test", 0).unwrap();
        }
        let other = pairs::approve(&mut hub.db, &approval(2)).unwrap();
        outbox::enqueue(
            &mut hub.db,
            NOW + 1,
            &other.hub_id,
            "Alice",
            "Bob",
            "test",
            0,
        )
        .unwrap();
        hub.now += 2;
        let commands = driver.poll(&mut hub, Some(json!({"op":"ready"}))).unwrap();
        assert_eq!(
            commands.iter().filter(|c| c["hub"] == pair.hub_id).count(),
            PER_PEER
        );
        assert!(commands.iter().any(|c| c["hub"] == other.hub_id));
        let mut error = event(&commands[1], &pair, "result");
        error["result"] = "unavailable".into();
        assert!(driver.poll(&mut hub, Some(error)).unwrap().is_empty());
        hub.now += 1600;
        assert_eq!(driver.poll(&mut hub, None).unwrap()[0]["op"], "open");
    }
}
