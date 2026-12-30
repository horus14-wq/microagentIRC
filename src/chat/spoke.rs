//! Bounded room previews and read receipts for successfully reported spoke output.

use super::*;
use serde_json::{Value, json};

const LEASE_MS: i64 = 30_000;

pub(super) struct Offer {
    position: String,
    until: i64,
    cursors: HashMap<String, i64>,
    lines: Vec<String>,
}

fn fits(payload: &Value, budget: usize) -> bool {
    serde_json::to_vec(payload).is_ok_and(|bytes| bytes.len() <= budget)
}

impl Hub {
    /// Reload cursors and unread state when the receiving seat changes ownership.
    #[cfg(any(unix, windows))]
    pub(crate) fn forget_recovered(&mut self, name: &str) {
        self.chat.agents.remove(&names::key(name));
    }

    /// Capture only the cursors covered by this explicit non-paged read.
    pub(super) fn offer_spoke_read(
        &mut self,
        name: &str,
        mut cursors: HashMap<String, i64>,
    ) -> Result<(), String> {
        let until = self.now.saturating_add(LEASE_MS);
        let state = self.state_mut(name)?;
        cursors.retain(|room, id| {
            state
                .cursors
                .get(room)
                .is_some_and(|previous| *previous < *id)
        });
        state.spoke_read = (!cursors.is_empty()).then(|| Offer {
            position: hex::encode(rand::random::<[u8; 16]>()),
            until,
            cursors,
            lines: vec![],
        });
        Ok(())
    }

    /// Return the position for the read just served on this serialized hub.
    pub(crate) fn spoke_read_position(&self, name: &str) -> Option<&str> {
        self.chat
            .agents
            .get(&names::key(name))?
            .spoke_read
            .as_ref()
            .map(|offer| offer.position.as_str())
    }

    /// Repeat unreported room lines but rebuild topics, urgency and cadence
    /// from current memberships. Reserve room for at least one pending topic
    /// so a busy room cannot permanently hide a later topic page.
    pub(crate) fn spoke_rooms(
        &mut self,
        name: &str,
        offset: usize,
        budget: usize,
    ) -> Result<Value, String> {
        let now = self.now;
        let previous = self.state_mut(name)?.cursors.clone();
        let rooms = ordered_rooms(&previous, &self.policy);
        let machine = self.machine_of(name)?;
        let mut due = Vec::new();
        let mut urgent = false;
        let mut topics = Vec::new();
        for room in &rooms {
            self.ensure_room(room)?;
            let room_state = &self.chat.rooms[room];
            if room_state.max_id > previous[room] {
                due.push(room.clone());
                urgent |= room_state.urgent_id > previous[room];
            }
            if !room_state.topic.text.is_empty() {
                let mut item = room_state.topic.message();
                item.room.clone_from(room);
                local(std::slice::from_mut(&mut item), &machine);
                topics.push(item.line());
            }
        }
        let start = if offset < topics.len() { offset } else { 0 };
        let position = hex::encode(rand::random::<[u8; 16]>());
        let mut payload = json!({"position":position,"expiresInMs":LEASE_MS,"topics":[],"lines":[],"urgent":urgent,
            "topicOffset":start,"nextTopic":topics.len(),
            "checkPrivateEvery":self.settings.check_private_every,"checkRoomEvery":self.settings.check_room_every});
        let mut end = (start + 1).min(topics.len());
        payload["topics"] = json!(&topics[start..end]);
        if !fits(&payload, budget) {
            return Err("room preview too large".into());
        }
        let cached = self
            .state_mut(name)?
            .spoke_offer
            .take()
            .filter(|offer| offer.until > now);
        if let Some(offer) = cached {
            payload["lines"] = json!(offer.lines);
            if fits(&payload, budget) {
                payload["position"] = json!(offer.position);
                payload["expiresInMs"] = json!(offer.until.saturating_sub(now));
                self.state_mut(name)?.spoke_offer = Some(offer);
            } else {
                payload["lines"] = json!([]);
            }
        }
        if self.state_mut(name)?.spoke_offer.is_none() {
            let mut lines = self.room_since(name, &due, &previous)?;
            local(&mut lines, &machine);
            let mut cursors = HashMap::new();
            let mut rendered = Vec::new();
            for item in &lines {
                if rendered.len() == 96 {
                    break;
                }
                rendered.push(item.line());
                payload["lines"] = json!(rendered);
                if !fits(&payload, budget) {
                    rendered.pop();
                    payload["lines"] = json!(rendered);
                    break;
                }
                if item.id > 0 && previous.contains_key(&item.room) {
                    let newest = cursors.entry(item.room.clone()).or_insert(0);
                    *newest = (*newest).max(item.id);
                }
            }
            if rendered.len() == lines.len() && !rendered.is_empty() {
                for room in &due {
                    cursors.insert(room.clone(), self.chat.rooms[room].max_id);
                }
            }
            if !cursors.is_empty() {
                self.state_mut(name)?.spoke_offer = Some(Offer {
                    position,
                    until: now.saturating_add(LEASE_MS),
                    cursors,
                    lines: rendered,
                });
            }
        }
        while end < topics.len() {
            payload["topics"] = json!(&topics[start..=end]);
            if !fits(&payload, budget) {
                payload["topics"] = json!(&topics[start..end]);
                break;
            }
            end += 1;
        }
        payload["nextTopic"] = json!(if end < topics.len() { end } else { 0 });
        Ok(payload)
    }

    /// Accept the current hook or explicit read receipt, never an expired
    /// or superseded position. Neither can advance beyond its own snapshot.
    pub(crate) fn ack_spoke_rooms(&mut self, name: &str, position: &str) -> Result<(), String> {
        let now = self.now;
        let state = self.state_mut(name)?;
        let read = state
            .spoke_read
            .as_ref()
            .is_some_and(|offer| offer.position == position);
        let pending = if read {
            &state.spoke_read
        } else {
            &state.spoke_offer
        };
        let Some(offer) = pending
            .as_ref()
            .filter(|offer| offer.position == position && offer.until > now)
        else {
            return Ok(());
        };
        let updates = offer
            .cursors
            .iter()
            .filter(|(room, id)| state.cursors.get(*room).is_some_and(|cursor| cursor < *id))
            .map(|(room, id)| (room.clone(), *id))
            .collect::<Vec<_>>();
        for (room, id) in updates {
            self.db_set_room_cursor(name, &room, id)?;
            self.state_mut(name)?.cursors.insert(room, id);
        }
        let state = self.state_mut(name)?;
        state.spoke_offer = None;
        if read {
            state.spoke_read = None;
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_reported_unpaged_read_advances_its_room_snapshot() {
        let mut hub = Hub::open_memory(Settings {
            public_cooldown_s: 0,
            ..Default::default()
        })
        .unwrap();
        hub.now = 1_800_000_000_000;
        for name in ["Alice", "Bob"] {
            hub.set_name(name, name, None).unwrap();
        }
        hub.send("Alice", &[], "first").unwrap();
        hub.spoke_room_only = true;
        hub.read("Bob", 1, 1).unwrap();
        assert!(hub.spoke_read_position("Bob").is_none());
        hub.read("Bob", 1, 0).unwrap();
        let expired = hub.spoke_read_position("Bob").unwrap().to_owned();
        hub.now += LEASE_MS;
        hub.ack_spoke_rooms("Bob", &expired).unwrap();
        assert_eq!(
            hub.spoke_rooms("Bob", 0, 4096).unwrap()["lines"],
            json!(["room Alice: first"])
        );
        hub.read("Bob", 1, 0).unwrap();
        let receipt = hub.spoke_read_position("Bob").unwrap().to_owned();
        hub.send("Alice", &[], "second").unwrap();
        hub.ack_spoke_rooms("Bob", &receipt).unwrap();
        assert_eq!(
            hub.spoke_rooms("Bob", 0, 4096).unwrap()["lines"],
            json!(["room Alice: second"])
        );
    }

    #[test]
    fn topics_page_and_refresh_even_while_room_lines_are_unreported() {
        let mut hub = Hub::open_memory(Settings {
            public_cooldown_s: 0,
            ..Default::default()
        })
        .unwrap();
        hub.now = 1_800_000_000_000;
        let rooms = vec!["#all".to_owned(), "#team".to_owned()];
        for name in ["Alice", "Bob"] {
            hub.set_name(name, name, Some(&rooms)).unwrap();
        }
        hub.set_topic("Alice", "#all", &"a".repeat(180)).unwrap();
        hub.set_topic("Alice", "#team", &"b".repeat(180)).unwrap();
        let first = hub.spoke_rooms("Bob", 0, 520).unwrap();
        assert_eq!(first["nextTopic"], 1);
        let second = hub.spoke_rooms("Bob", 1, 520).unwrap();
        assert_eq!(second["nextTopic"], 0);
        assert_ne!(first["topics"], second["topics"]);
        let full = hub.spoke_rooms("Bob", 0, 4096).unwrap();
        assert!(!full["lines"].as_array().unwrap().is_empty());
        hub.now += 100;
        hub.set_topic("Alice", "#team", "changed").unwrap();
        hub.settings.check_room_every = 7;
        let refresh = hub.spoke_rooms("Bob", 0, 4096).unwrap();
        assert_eq!(refresh["position"], full["position"]);
        assert_eq!(refresh["expiresInMs"], LEASE_MS - 100);
        assert_eq!(refresh["checkRoomEvery"], 7);
        assert_eq!(refresh["topics"][1], "topic #team Alice: changed");
        hub.set_name("Bob", "Bob", Some(&rooms[..1])).unwrap();
        assert_eq!(
            hub.spoke_rooms("Bob", 0, 4096).unwrap()["topics"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn room_preview_needs_the_matching_receipt_and_preserves_newer_arrivals() {
        let mut hub = Hub::open_memory(Settings {
            public_cooldown_s: 0,
            ..Default::default()
        })
        .unwrap();
        hub.now = 1_800_000_000_000;
        for name in ["Alice", "Bob"] {
            hub.set_name(name, name, None).unwrap();
        }
        hub.send("Alice", &[], "one").unwrap();
        let first = hub.spoke_rooms("Bob", 0, 4096).unwrap();
        let token = first["position"].as_str().unwrap();
        assert_eq!(first["lines"], json!(["room Alice: one"]));
        hub.ack_spoke_rooms("Bob", "other").unwrap();
        hub.send("Alice", &[], "two").unwrap();
        assert_eq!(hub.spoke_rooms("Bob", 0, 4096).unwrap(), first);
        hub.ack_spoke_rooms("Bob", token).unwrap();
        let second = hub.spoke_rooms("Bob", 0, 4096).unwrap();
        assert_eq!(second["lines"], json!(["room Alice: two"]));
        hub.ack_spoke_rooms("Bob", token).unwrap();
        hub.now += LEASE_MS;
        hub.ack_spoke_rooms("Bob", second["position"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            hub.spoke_rooms("Bob", 0, 4096).unwrap()["lines"],
            second["lines"]
        );
    }
}
