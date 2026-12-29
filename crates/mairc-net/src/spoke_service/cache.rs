//! Hook cadence, short-lived report capabilities, and read rendering.

use super::*;
use crate::buffer::Batch;
use rand_core::{OsRng, RngCore};
use serde::Deserialize;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Rooms {
    position: String,
    #[serde(default)]
    expires_in_ms: Option<u64>,
    #[serde(default)]
    topic_offset: usize,
    #[serde(default)]
    next_topic: usize,
    topics: Vec<String>,
    lines: Vec<String>,
    urgent: bool,
    check_private_every: u64,
    check_room_every: u64,
}

struct Reservation {
    secret: String,
    until: Instant,
    token: Option<u64>,
    topics: Option<Vec<String>>,
    position: Option<String>,
}

pub(super) struct Seat {
    /// Successful explicit reads for this local seat, excluding hooks.
    pub(super) read_sequence: u64,
    /// The last read returned at least one previously buffered private delivery.
    pub(super) buffered_delivery: bool,
    /// The last read performed a synchronous private delivery refresh.
    pub(super) hub_fetch: bool,
    pub(super) key: Key,
    pub(super) session: String,
    pub(super) until: Instant,
    pub(super) ack: Option<String>,
    pub(super) topic_offset: usize,
    room_until: Instant,
    rooms: Rooms,
    shown: Vec<String>,
    private_events: u64,
    room_events: u64,
    report: Option<Reservation>,
}

impl Seat {
    pub(super) fn new(key: Key, session: String, until: Instant) -> Self {
        Self {
            read_sequence: 0,
            buffered_delivery: false,
            hub_fetch: false,
            key,
            session,
            until,
            ack: None,
            topic_offset: 0,
            room_until: until,
            rooms: Rooms::default(),
            shown: vec![],
            private_events: 0,
            room_events: 0,
            report: None,
        }
    }

    pub(super) fn preview(
        &mut self,
        value: Option<Value>,
        start: Instant,
        lease: Duration,
    ) -> Outcome<()> {
        let Some(value) = value else {
            self.forget_rooms();
            return Ok(());
        };
        let mut rooms: Rooms = serde_json::from_value(value).map_err(|_| HUB)?;
        if rooms.position.len() > 512
            || rooms.topic_offset >= 32
            || rooms.next_topic >= 32
            || rooms.topics.len() > 32
            || (!rooms.lines.is_empty() && rooms.position.is_empty())
            || rooms.lines.len() + rooms.topics.len() > 128
            || rooms.topics.iter().chain(&rooms.lines).any(|line| {
                line.chars()
                    .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
            })
        {
            return Err(HUB);
        }
        if self.ack.as_ref() == Some(&rooms.position) {
            rooms.lines.clear();
        }
        self.room_until = start
            + lease.min(Duration::from_millis(
                rooms.expires_in_ms.unwrap_or(30_000).min(30_000),
            ));
        if rooms.topic_offset == 0 && rooms.next_topic == 0 {
            self.shown.retain(|topic| rooms.topics.contains(topic));
        }
        // Hold a page until all its changed topics made it to stdout.
        self.topic_offset = if rooms.topics.iter().all(|line| self.shown.contains(line)) {
            rooms.next_topic
        } else {
            rooms.topic_offset
        };
        self.rooms = rooms;
        Ok(())
    }

    /// A membership change invalidates even an otherwise fresh room offer.
    pub(super) fn forget_rooms(&mut self) {
        self.rooms = Rooms::default();
        self.shown.clear();
        self.topic_offset = 0;
    }

    pub(super) fn reserved(&mut self, now: Instant) -> bool {
        if self.report.as_ref().is_some_and(|r| now >= r.until) {
            self.report = None;
        }
        self.report.is_some()
    }

    fn reserve(
        &mut self,
        token: Option<u64>,
        topics: Option<Vec<String>>,
        position: Option<String>,
        now: Instant,
    ) -> Outcome<String> {
        let mut bytes = [0; 32];
        OsRng.try_fill_bytes(&mut bytes).map_err(|_| LOCAL)?;
        let secret = hex::encode(bytes);
        self.report = Some(Reservation {
            secret: secret.clone(),
            until: self.until.min(now + Duration::from_secs(5)),
            token,
            topics,
            position,
        });
        Ok(secret)
    }

    pub(super) fn read(
        &mut self,
        answer: &mut Value,
        batch: Option<&Batch>,
        position: Option<String>,
        now: Instant,
    ) -> Outcome<()> {
        let Some(batch) = batch else {
            if position.is_some() {
                answer["report"] = json!(self.reserve(None, None, position, now)?);
            }
            return Ok(());
        };
        let result = answer
            .pointer_mut("/body/result")
            .filter(|v| v.is_object())
            .ok_or(HUB)?;
        let text = result
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .ok_or(HUB)?;
        let mut lines: Vec<String> = if text == "nothing new" {
            vec![]
        } else {
            text.lines().map(str::to_owned).collect()
        };
        let offset = lines.iter().take_while(|s| s.starts_with("topic ")).count();
        lines.splice(offset..offset, batch.items.iter().map(|i| i.line.clone()));
        result["content"][0]["text"] = Value::String(lines.join("\n"));
        if let Some(fields) = result.get_mut("structuredContent") {
            if !fields.is_object() {
                return Err(HUB);
            }
            fields["lines"] = json!(lines);
            let origins: Vec<_> = batch
                .items
                .iter()
                .enumerate()
                .filter_map(|(i, item)| {
                    item.origin
                        .as_ref()
                        .map(|o| json!({"index":offset+i,"hubId":o.hub_id,"handle":o.handle}))
                })
                .collect();
            if !origins.is_empty() {
                fields["origins"] = json!(origins);
            }
        }
        answer["report"] = json!(self.reserve(Some(batch.token), None, position, now)?);
        Ok(())
    }
}

impl State {
    pub(super) fn hook(&mut self, seat: &str, start: bool, now: Instant) -> Outcome<Value> {
        let empty = json!({"ok":true,"lines":[]});
        let Some(lane) = self.seats.get_mut(seat) else {
            return Ok(empty);
        };
        if now >= lane.until || lane.reserved(now) || self.buffer.busy(&lane.key, now) {
            return Ok(empty);
        }
        lane.private_events = lane.private_events.saturating_add(1);
        lane.room_events = lane.room_events.saturating_add(1);
        let mut lines: Vec<String> = lane
            .rooms
            .topics
            .iter()
            .filter(|t| now < lane.room_until && (start || !lane.shown.contains(t)))
            .cloned()
            .collect();
        let topics = (!lines.is_empty()).then(|| lane.rooms.topics.clone());
        let mut token = None;
        if lane.private_events >= lane.rooms.check_private_every {
            lane.private_events = 0;
            if let Some(batch) = self.buffer.begin(&lane.key, now) {
                token = Some(batch.token);
                lines.extend(batch.items.into_iter().map(|i| i.line));
            }
        }
        let mut position = None;
        if now < lane.room_until
            && (lane.rooms.urgent || lane.room_events >= lane.rooms.check_room_every)
        {
            lane.room_events = 0;
            if lane.ack.is_none() && !lane.rooms.lines.is_empty() {
                position = Some(lane.rooms.position.clone());
                lines.extend(lane.rooms.lines.iter().cloned());
            }
        }
        if lines.is_empty() {
            return Ok(empty);
        }
        let report = lane.reserve(token, topics, position, now)?;
        Ok(json!({"ok":true,"report":report,"lines":lines}))
    }

    pub(super) fn report(&mut self, secret: &str, written: bool, now: Instant) -> Outcome<Value> {
        let lane = self
            .seats
            .values_mut()
            .find(|lane| lane.report.as_ref().is_some_and(|r| r.secret == secret))
            .ok_or(LOCAL)?;
        let report = lane.report.take().ok_or(LOCAL)?;
        let ok = written && now < report.until && now < lane.until;
        if let Some(token) = report.token {
            self.buffer.report(&lane.key, token, ok, now);
        }
        if !ok {
            return Err(LOCAL);
        }
        if let Some(topics) = report.topics {
            for topic in topics {
                lane.shown.retain(|line| line != &topic);
                lane.shown.push(topic);
            }
            if lane.shown.len() > 64 {
                lane.shown.drain(..lane.shown.len() - 64);
            }
            lane.topic_offset = lane.rooms.next_topic;
        }
        if let Some(position) = report.position {
            // A nonpaged read covers all earlier pending room history. The hub
            // reoffers any arrivals newer than the reported snapshot.
            lane.rooms.lines.clear();
            lane.ack = Some(position);
        }
        self.refresh.notify_one();
        Ok(json!({"ok":true}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared(now: Instant) -> (Shared, Key) {
        let hub = "a".repeat(32);
        let state = State::new(hub.clone());
        let key = Key::new(&hub, "s", "agent").unwrap();
        let mut seat = Seat::new(key.clone(), "sid".into(), now + Duration::from_secs(30));
        seat.preview(
            Some(
                json!({"position":"r","urgent":false,"topics":["topic bob: goal"],
            "lines":["room bob: hello"],"checkPrivateEvery":2,"checkRoomEvery":2}),
            ),
            now,
            Duration::from_secs(30),
        )
        .unwrap();
        let mut s = state.borrow_mut();
        s.seats.insert("s".into(), seat);
        s.buffer
            .store(
                &key,
                json!({"position":"d","expiresInMs":30000,"more":false,
            "items":[{"id":"pm:1","line":"pm bob [hub frog]: hi","expiresInMs":30000,
            "origin":{"hubId":"f".repeat(32),"handle":"frog"}}]}),
                now,
            )
            .unwrap();
        drop(s);
        (state, key)
    }

    #[test]
    fn unrelated_mcp_does_not_refresh_cached_room_lease() {
        let now = Instant::now();
        let (state, _) = prepared(now);
        let mut s = state.borrow_mut();
        let lane = s.seats.get_mut("s").unwrap();
        lane.preview(
            Some(
                json!({"position":"r","expiresInMs":5,"urgent":true,"topics":["topic bob: old"],
            "lines":["room bob: old"],"checkPrivateEvery":2,"checkRoomEvery":1}),
            ),
            now,
            Duration::from_secs(30),
        )
        .unwrap();
        lane.until = now + Duration::from_secs(60);
        assert_eq!(
            s.hook("s", true, now + Duration::from_millis(5)).unwrap()["lines"],
            json!([])
        );
    }

    #[test]
    fn read_without_private_mail_requires_a_successful_report_to_ack_rooms() {
        let now = Instant::now();
        let (state, _) = prepared(now);
        let mut s = state.borrow_mut();
        for success in [false, true] {
            let mut reply = json!({});
            s.seats
                .get_mut("s")
                .unwrap()
                .read(&mut reply, None, Some("cursor".into()), now)
                .unwrap();
            assert!(s.seats["s"].ack.is_none());
            assert_eq!(
                s.report(reply["report"].as_str().unwrap(), success, now)
                    .is_ok(),
                success
            );
            assert_eq!(s.seats["s"].rooms.lines.is_empty(), success);
        }
        assert_eq!(s.seats["s"].ack.as_deref(), Some("cursor"));
    }

    #[test]
    fn offline_hook_cadence_and_report_are_isolated() {
        let now = Instant::now();
        let (state, key) = prepared(now);
        let mut s = state.borrow_mut();
        assert_eq!(s.hook("other", true, now).unwrap()["lines"], json!([]));
        let initial = s.hook("s", false, now).unwrap();
        assert_eq!(initial["lines"], json!(["topic bob: goal"]));
        assert!(s.report("forged", true, now).is_err());
        s.report(initial["report"].as_str().unwrap(), true, now)
            .unwrap();
        let second = s.hook("s", false, now).unwrap();
        assert_eq!(
            second["lines"],
            json!(["pm bob [hub frog]: hi", "room bob: hello"])
        );
        assert!(s.buffer.pending(&key, now).is_none());
        let secret = second["report"].as_str().unwrap();
        assert_eq!(secret.len(), 64);
        assert!(s.seats["s"].ack.is_none());
        assert!(s.report(secret, true, now).is_ok());
        assert!(s.report(secret, true, now).is_err());
        assert_eq!(s.seats["s"].ack.as_deref(), Some("r"));
        assert_eq!(s.buffer.pending(&key, now).unwrap().ids, ["pm:1"]);
        assert_eq!(
            s.hook("s", true, now).unwrap()["lines"],
            json!(["topic bob: goal"])
        );
        s.reset("revoked");
        assert!(s.seats.is_empty());
        assert!(s.buffer.pending(&key, now).is_none());
    }

    #[test]
    fn explicit_read_preserves_topics_and_history_and_requires_stdout_report() {
        let now = Instant::now();
        let (state, key) = prepared(now);
        let mut s = state.borrow_mut();
        let batch = s.buffer.begin(&key, now).unwrap();
        let mut output = json!({"body":{"result":{"content":[{"type":"text","text":"topic bob: goal\nroom bob: hello"}],
            "structuredContent":{"lines":[]}}}});
        s.seats
            .get_mut("s")
            .unwrap()
            .read(&mut output, Some(&batch), None, now)
            .unwrap();
        assert_eq!(
            output["body"]["result"]["content"][0]["text"],
            "topic bob: goal\npm bob [hub frog]: hi\nroom bob: hello"
        );
        let typed = &output["body"]["result"]["structuredContent"];
        assert_eq!(typed["origins"][0]["index"], 1);
        assert_eq!(typed["origins"][0]["handle"], "frog");
        assert_eq!(typed["lines"][1], "pm bob [hub frog]: hi");
        assert_eq!(s.hook("s", true, now).unwrap()["lines"], json!([]));
        assert!(
            s.report(output["report"].as_str().unwrap(), false, now)
                .is_err()
        );
        assert!(s.buffer.pending(&key, now).is_none());
        assert!(s.buffer.begin(&key, now).is_some());
        assert_eq!(
            s.hook("s", true, now + Duration::from_secs(30)).unwrap()["lines"],
            json!([])
        );
    }
}
