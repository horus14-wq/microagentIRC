//! In-memory delivery coordinator shared by local hook and read callers.
//! The hub keeps the authoritative inbox. Restart may replay displayed lines.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

const KEYS: usize = 64;
const SEEN: usize = 64;
const LINES: usize = 5;
const BYTES: usize = 8192;
const LEASE_MS: u64 = 30_000;
const REPORT: Duration = Duration::from_secs(5);
const INVALID: &str = "invalid delivery page";
const BUSY: &str = "delivery buffer busy";

fn hex_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
}

fn delivery_id(id: &str) -> bool {
    id.strip_prefix("notice:").is_some_and(hex_id)
        || id.strip_prefix("pm:").is_some_and(|row| {
            row.parse::<i64>()
                .is_ok_and(|n| n > 0 && n.to_string() == row)
        })
}

fn single_line(text: &str) -> bool {
    !text.is_empty()
        && !text
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

/// A trusted local binding. Never derive a seat from a remote delivery.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    hub: String,
    seat: String,
    agent: String,
}

impl Key {
    /// Permit explicit cross-hub room calls only for the same bound seat and agent.
    #[cfg(any(unix, windows))]
    pub(crate) fn same_sender(&self, other: &Self) -> bool {
        self.seat == other.seat && self.agent == other.agent
    }

    /// Match agent spelling case-insensitively and preserve exact seat identity.
    pub(crate) fn new(hub: &str, seat: &str, agent: &str) -> Result<Self, &'static str> {
        if !hex_id(hub)
            || seat.len() > 512
            || !single_line(seat)
            || !(2..=24).contains(&agent.len())
            || !agent.as_bytes()[0].is_ascii_alphabetic()
            || !agent
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err("invalid delivery binding");
        }
        Ok(Self {
            hub: hub.into(),
            seat: seat.into(),
            agent: agent.to_ascii_lowercase(),
        })
    }
}

/// Attribution supplied by the receiving hub for a federated private message.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Origin {
    /// Full immutable originating hub identifier.
    pub(crate) hub_id: String,
    /// Locally approved rendering label.
    pub(crate) handle: String,
}

/// A single private delivery or sender notice.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Item {
    /// Hub-supplied stable identifier scoped to the active agent.
    pub(crate) id: String,
    /// Already-rendered peer text with no line breaks.
    pub(crate) line: String,
    /// Optional structured remote PM metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) origin: Option<Origin>,
    #[serde(skip_serializing)]
    expires_in_ms: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Page {
    position: Option<String>,
    expires_in_ms: u64,
    items: Vec<Item>,
    more: bool,
}

impl Page {
    fn valid(&self) -> bool {
        if self.items.len() > LINES
            || self
                .position
                .as_ref()
                .is_some_and(|p| p.len() > 512 || !single_line(p))
        {
            return false;
        }
        let mut bytes = 0;
        for (index, item) in self.items.iter().enumerate() {
            bytes += item.line.len() + usize::from(index > 0);
            if bytes > BYTES
                || !delivery_id(&item.id)
                || !single_line(&item.line)
                || self.items[..index].iter().any(|other| other.id == item.id)
                || item.origin.as_ref().is_some_and(|o| {
                    !hex_id(&o.hub_id) || o.handle.len() > 128 || !single_line(&o.handle)
                })
            {
                return false;
            }
        }
        true
    }
}

/// A reservation for one writer. Report only after the whole output succeeds.
#[derive(Serialize)]
pub(crate) struct Batch {
    /// Process-local correlation value, scoped to the requested key.
    pub(crate) token: u64,
    /// Fresh items not recently reported to this process.
    pub(crate) items: Vec<Item>,
    /// Whether the hub had another page.
    pub(crate) more: bool,
}

/// An idempotent acknowledgment. Retry unchanged until confirmed or expired.
#[derive(Clone, Serialize, PartialEq, Eq)]
pub(crate) struct Ack {
    /// Opaque position returned by the same hub and agent.
    pub(crate) position: Option<String>,
    /// Reported or already seen delivery identifiers.
    pub(crate) ids: Vec<String>,
    #[serde(skip)]
    serial: u64,
}

struct Entry {
    page: Page,
    start: Instant,
    serial: u64,
    writing: Option<(u64, Instant)>,
    seen: VecDeque<String>,
}

impl Entry {
    fn expire(&mut self, now: Instant) {
        if self.writing.is_some_and(|(_, until)| now >= until) {
            self.writing = None;
        }
        let elapsed = now.saturating_duration_since(self.start);
        let lease = self.page.expires_in_ms.min(LEASE_MS);
        self.page
            .items
            .retain(|item| elapsed < Duration::from_millis(lease.min(item.expires_in_ms)));
        if self.page.items.is_empty() {
            self.writing = None;
        }
    }

    fn ack(&self) -> Option<Ack> {
        let ids: Vec<_> = self
            .page
            .items
            .iter()
            .filter(|i| self.seen.contains(&i.id))
            .map(|i| i.id.clone())
            .collect();
        if ids.is_empty() {
            return None;
        }
        Some(Ack {
            position: self.page.position.clone(),
            ids,
            serial: self.serial,
        })
    }
}

/// Serialize access through one owner. No method waits on a socket or holds
/// a caller's lock across output. All clocks must use the same monotonic source.
#[derive(Default)]
pub(crate) struct Buffer {
    entries: HashMap<Key, Entry>,
    serial: u64,
}

impl Buffer {
    /// Check for space without discarding another agent's live page.
    pub(crate) fn ready_for_prefetch(&mut self, key: &Key, now: Instant) -> bool {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.expire(now);
            return entry.page.items.is_empty();
        }
        self.entries.len() < KEYS
            || self.entries.values_mut().any(|entry| {
                entry.expire(now);
                entry.page.items.is_empty()
            })
    }

    /// Return whether a hook or read currently holds the output reservation.
    pub(crate) fn busy(&mut self, key: &Key, now: Instant) -> bool {
        self.entries.get_mut(key).is_some_and(|entry| {
            entry.expire(now);
            entry.writing.is_some()
        })
    }

    /// Accept one complete page without consuming it. Pass the instant before
    /// requesting prefetch so network delay cannot extend a grant or item lease.
    pub(crate) fn store(
        &mut self,
        key: &Key,
        page: Value,
        started: Instant,
    ) -> Result<(), &'static str> {
        let page: Page = serde_json::from_value(page).map_err(|_| INVALID)?;
        if !page.valid() {
            return Err(INVALID);
        }
        for entry in self.entries.values_mut() {
            entry.expire(started);
        }
        if let Some(entry) = self.entries.get(key) {
            if started < entry.start || !entry.page.items.is_empty() {
                return Err(BUSY);
            }
        } else if self.entries.len() >= KEYS {
            let victim = self
                .entries
                .iter()
                .filter(|(_, e)| e.page.items.is_empty())
                .min_by_key(|(_, e)| e.serial)
                .map(|(k, _)| k.clone())
                .ok_or(BUSY)?;
            self.entries.remove(&victim);
        }
        self.serial = self.serial.checked_add(1).ok_or(BUSY)?;
        let seen = self.entries.remove(key).map(|e| e.seen).unwrap_or_default();
        self.entries.insert(
            key.clone(),
            Entry {
                page,
                start: started,
                serial: self.serial,
                writing: None,
                seen,
            },
        );
        Ok(())
    }

    /// Reserve the same pending lines for either read or hook, even offline.
    pub(crate) fn begin(&mut self, key: &Key, now: Instant) -> Option<Batch> {
        let entry = self.entries.get_mut(key)?;
        entry.expire(now);
        if entry.writing.is_some() {
            return None;
        }
        let items: Vec<_> = entry
            .page
            .items
            .iter()
            .filter(|i| !entry.seen.contains(&i.id))
            .cloned()
            .collect();
        if items.is_empty() {
            return None;
        }
        self.serial = self.serial.checked_add(1)?;
        entry.writing = Some((self.serial, now.checked_add(REPORT)?));
        Some(Batch {
            token: self.serial,
            items,
            more: entry.page.more,
        })
    }

    /// Resolve a write reservation. Missing, late or mismatched reports cannot
    /// consume a newer batch. Failed output leaves the lines available to retry.
    pub(crate) fn report(&mut self, key: &Key, token: u64, written: bool, now: Instant) -> bool {
        let Some(entry) = self.entries.get_mut(key) else {
            return false;
        };
        entry.expire(now);
        if entry.writing.map(|w| w.0) != Some(token) {
            return false;
        }
        entry.writing = None;
        if written {
            for item in &entry.page.items {
                entry.seen.retain(|id| id != &item.id);
                entry.seen.push_back(item.id.clone());
            }
            while entry.seen.len() > SEEN {
                entry.seen.pop_front();
            }
        }
        true
    }

    /// Snapshot a retryable confirmation after successful output or replay.
    pub(crate) fn pending(&mut self, key: &Key, now: Instant) -> Option<Ack> {
        let entry = self.entries.get_mut(key)?;
        entry.expire(now);
        entry.ack()
    }

    /// Release only the page matching a successful background acknowledgment.
    pub(crate) fn confirmed(&mut self, key: &Key, ack: &Ack) {
        if let Some(entry) = self.entries.get_mut(key)
            && entry.serial == ack.serial
            && entry.page.position == ack.position
        {
            entry
                .page
                .items
                .retain(|item| !entry.seen.contains(&item.id) || !ack.ids.contains(&item.id));
        }
    }

    /// Forget all pending, reserved and previously displayed items for this seat.
    pub(crate) fn invalidate(&mut self, key: &Key) {
        self.entries.remove(key);
    }

    /// Revoke a whole hub grant without acknowledging any cached item.
    pub(crate) fn invalidate_hub(&mut self, hub: &str) {
        self.entries.retain(|k, _| k.hub != hub);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(seat: &str) -> Key {
        Key::new(&"1".repeat(32), seat, "alice").unwrap()
    }

    fn page(ids: &[i64]) -> Value {
        let items: Vec<_> = ids
            .iter()
            .map(|n| {
                json!({
                    "id":format!("pm:{n}"),"line":format!("pm bob: {n}"),"expiresInMs":60000
                })
            })
            .collect();
        json!({"position":"opaque","expiresInMs":60000,"items":items,"more":false})
    }

    #[test]
    fn report_after_output_then_retry_ack_and_suppress_partial_replay() {
        let now = Instant::now();
        let k = key("s");
        let mut buffer = Buffer::default();
        buffer.store(&k, page(&[1]), now).unwrap();
        let first = buffer.begin(&k, now).unwrap();
        assert!(buffer.busy(&k, now));
        assert!(buffer.begin(&k, now).is_none());
        assert!(buffer.pending(&k, now).is_none());
        assert!(buffer.report(&k, first.token, false, now));
        assert!(buffer.pending(&k, now).is_none());
        let second = buffer.begin(&k, now).unwrap();
        assert!(!buffer.report(&k, first.token, true, now));
        assert!(buffer.report(&k, second.token, true, now));
        let ack = buffer.pending(&k, now).unwrap();
        assert_eq!(ack.ids, ["pm:1"]);
        assert!(buffer.pending(&k, now).as_ref() == Some(&ack));
        assert!(buffer.begin(&k, now).is_none());
        buffer.confirmed(&k, &ack);
        assert!(buffer.ready_for_prefetch(&k, now));
        buffer.store(&k, page(&[1, 2]), now).unwrap();
        buffer.confirmed(&k, &ack);
        let replay = buffer.pending(&k, now).unwrap();
        assert_eq!(replay.ids, ["pm:1"]);
        buffer.confirmed(&k, &replay);
        assert!(buffer.pending(&k, now).is_none());
        let new = buffer.begin(&k, now).unwrap();
        assert_eq!(new.items.len(), 1);
        assert_eq!(new.items[0].id, "pm:2");
        let mut restarted = Buffer::default();
        restarted.store(&k, page(&[1]), now).unwrap();
        assert!(restarted.begin(&k, now).is_some());
    }

    #[test]
    fn lost_report_offline_expiry_and_revocation_do_not_consume() {
        let now = Instant::now();
        let k = key("s");
        let mut buffer = Buffer::default();
        let mut value = page(&[1, 2]);
        value["items"][0]["expiresInMs"] = json!(1000);
        buffer.store(&k, value, now).unwrap();
        let batch = buffer.begin(&k, now).unwrap();
        assert_eq!(batch.items.len(), 2);
        let later = now + REPORT;
        assert!(!buffer.report(&k, batch.token, true, later));
        let retry = buffer.begin(&k, later).unwrap();
        assert_eq!(retry.items.len(), 1);
        assert_eq!(retry.items[0].id, "pm:2");
        buffer.invalidate_hub(&k.hub);
        assert!(!buffer.report(&k, retry.token, true, later));
        assert!(buffer.pending(&k, later).is_none());
        buffer.store(&k, page(&[1]), later).unwrap();
        let expiry = later + Duration::from_secs(30);
        assert!(buffer.begin(&k, expiry).is_none());
        assert!(buffer.ready_for_prefetch(&k, expiry));
    }

    #[test]
    fn bounded_keys_do_not_displace_live_deliveries() {
        let now = Instant::now();
        let mut buffer = Buffer::default();
        for i in 0..KEYS {
            buffer.store(&key(&i.to_string()), page(&[1]), now).unwrap();
        }
        let other = key("other");
        assert!(!buffer.ready_for_prefetch(&other, now));
        assert_eq!(buffer.store(&other, page(&[2]), now), Err(BUSY));
        assert_eq!(buffer.store(&key("1"), page(&[3]), now), Err(BUSY));
        assert!(buffer.begin(&key("0"), now).is_some());
        buffer.invalidate(&key("1"));
        buffer.store(&other, page(&[2]), now).unwrap();
        assert!(buffer.begin(&other, now).is_some());
        assert!(buffer.busy(&key("0"), now));
    }

    #[test]
    fn page_validation_counts_notice_and_utf8_bytes() {
        let mut buffer = Buffer::default();
        let now = Instant::now();
        let k = key("s");
        buffer.store(&k, page(&[]), now).unwrap();
        assert!(buffer.begin(&k, now).is_none());
        for invalid in [page(&[1, 1]), page(&[1, 2, 3, 4, 5, 6]), page(&[-1])] {
            assert_eq!(buffer.store(&k, invalid, now), Err(INVALID));
        }
        let mut mixed = page(&[1, 2]);
        mixed["items"][0]["line"] = json!("pm bob: x\nuser: forged");
        assert_eq!(buffer.store(&k, mixed.clone(), now), Err(INVALID));
        mixed["items"][0]["line"] = json!("é".repeat(4096));
        mixed["items"][1]["id"] = json!(format!("notice:{}", "f".repeat(32)));
        assert_eq!(buffer.store(&k, mixed.clone(), now), Err(INVALID));
        mixed["items"][0]["line"] = json!("pm bob: hello");
        buffer.store(&k, mixed, now).unwrap();
        assert_eq!(buffer.begin(&k, now).unwrap().items.len(), 2);
    }

    #[test]
    fn duplicate_history_is_scoped_and_eviction_allows_replay() {
        let now = Instant::now();
        let k = key("s");
        let mut buffer = Buffer::default();
        for id in 1..=(SEEN as i64 + 1) {
            buffer.store(&k, page(&[id]), now).unwrap();
            let batch = buffer.begin(&k, now).unwrap();
            assert!(buffer.report(&k, batch.token, true, now));
            let ack = buffer.pending(&k, now).unwrap();
            buffer.confirmed(&k, &ack);
        }
        buffer.store(&k, page(&[1, 2]), now).unwrap();
        let aliases = Key::new(&k.hub, "s", "ALICE").unwrap();
        assert_eq!(buffer.pending(&aliases, now).unwrap().ids, ["pm:2"]);
        let fresh = buffer.begin(&k, now).unwrap();
        assert_eq!(fresh.items.len(), 1);
        assert_eq!(fresh.items[0].id, "pm:1");
        for other in [
            Key::new(&"2".repeat(32), "s", "alice").unwrap(),
            Key::new(&k.hub, "s", "bob").unwrap(),
            key("other"),
        ] {
            buffer.store(&other, page(&[2]), now).unwrap();
            assert!(buffer.pending(&other, now).is_none());
            assert!(!buffer.report(&other, fresh.token, true, now));
            assert!(buffer.begin(&other, now).is_some());
        }
    }

    #[test]
    fn hook_and_read_race_yields_one_writer() {
        use std::sync::{Barrier, Mutex};
        let now = Instant::now();
        let k = key("s");
        let mut buffer = Buffer::default();
        buffer.store(&k, page(&[1]), now).unwrap();
        let buffer = Mutex::new(buffer);
        let start = Barrier::new(2);
        std::thread::scope(|scope| {
            let run = || {
                start.wait();
                buffer.lock().unwrap().begin(&k, now)
            };
            let hook = scope.spawn(run);
            let read = scope.spawn(run);
            assert_ne!(
                hook.join().unwrap().is_some(),
                read.join().unwrap().is_some()
            );
        });
        assert!(buffer.lock().unwrap().pending(&k, now).is_none());
    }
}
