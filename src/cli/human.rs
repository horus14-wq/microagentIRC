//! `mairc tail --human`: the attention digest — open reports grouped by room and correlation.
//!
//! Mirrors Go `cmd/mairc/human.go`: `quietHours`, `attentionView` (`apply`, `expire`, `frame`) and
//! `runHuman`. Times are `i64` Unix milliseconds; ages print like `time.Duration.String` for whole
//! seconds and minutes.

use crate::cli::go_duration_secs;
use crate::cli::screen;
use crate::cli::tail::{Lines, Target};
use crate::cli::term;
use crate::core;
use crate::names;
use futures_util::Stream;
use serde::Deserialize;
use std::collections::HashMap;
use std::io::Write;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// `screenKeep` is how many attention items the view keeps (shared with `screen.go`).
use super::screen::SCREEN_KEEP;

/// `quietHours` compares local wall minutes so both occurrences of a repeated hour are quiet.
#[derive(Clone, Copy, Default)]
pub(super) struct QuietHours {
    start: i64,
    end: i64,
}

/// `parseQuietHours` parses "HH:MM-HH:MM" local wall time; "" is no quiet hours and always parses.
/// Equal endpoints are refused, like Go's `a.Equal(b)`.
pub(super) fn parse_quiet_hours(value: &str) -> (QuietHours, bool) {
    if value.is_empty() {
        return (QuietHours::default(), true);
    }
    let Some((start, end)) = value.split_once('-') else {
        return (QuietHours::default(), false);
    };
    let (Some(a), Some(b)) = (hhmm(start), hhmm(end)) else {
        return (QuietHours::default(), false);
    };
    if start.len() != 5 || end.len() != 5 || a == b {
        return (QuietHours::default(), false);
    }
    (QuietHours { start: a, end: b }, true)
}

/// One "HH:MM" as minutes since midnight, or `None` when it is not a valid 24-hour clock time.
fn hhmm(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 5 || b[2] != b':' {
        return None;
    }
    if !b
        .iter()
        .enumerate()
        .all(|(i, c)| i == 2 || c.is_ascii_digit())
    {
        return None;
    }
    let h: i64 = s[..2].parse().ok()?;
    let m: i64 = s[3..].parse().ok()?;
    if !(0..=23).contains(&h) || !(0..=59).contains(&m) {
        return None;
    }
    Some(h * 60 + m)
}

impl QuietHours {
    /// `contains` reports whether local `now` (Unix ms) falls inside the quiet window; a window that
    /// wraps midnight covers both ends.
    pub(super) fn contains(&self, now_ms: i64) -> bool {
        self.contains_minute(crate::core::local_minute_of_day(now_ms))
    }

    fn contains_minute(&self, minute: i64) -> bool {
        if self.start > self.end {
            return minute >= self.start || minute < self.end;
        }
        minute >= self.start && minute < self.end
    }
}

/// `attentionKey` identifies one open report: room, correlation, normalized sender, machine, id.
#[derive(Clone, Debug, PartialEq, Eq)]
struct AttentionKey {
    room: String,
    corr: String,
    sender: String,
    machine: String,
    id: String,
}

/// `attentionItem` is one open report with its rendered text and expiry (0 = none).
#[derive(Clone, Debug, PartialEq)]
struct AttentionItem {
    key: AttentionKey,
    kind: String,
    text: String,
    ref_: String,
    at: i64,
    expires: i64,
}

/// `attentionView` keeps the latest unresolved reports in arrival order, independent of chat read state.
#[derive(Default)]
pub(super) struct AttentionView {
    items: Vec<AttentionItem>,
}

/// The tail line fields `apply` reads (the same shape as `tailLine`'s JSON).
#[derive(Debug, Default, Deserialize)]
struct AttentionLine {
    #[serde(default)]
    at_ms: i64,
    #[serde(default)]
    room: String,
    #[serde(default)]
    sender: String,
    #[serde(default)]
    machine: String,
    #[serde(default)]
    body: String,
}

impl AttentionView {
    /// `apply` folds one raw tail line into the view; it reports whether the view changed.
    pub(super) fn apply(&mut self, raw: &[u8], room: &str) -> bool {
        let Ok(line) = serde_json::from_slice::<AttentionLine>(raw) else {
            return false;
        };
        if !names::valid(&line.sender)
            || !core::valid_room(&format!("#{}", line.room))
            || (!room.is_empty() && line.room != room)
            || !core::printable(&line.machine)
        {
            return false;
        }
        let Some((mut e, text)) = core::parse_envelope(&line.body) else {
            return false;
        };
        let mut key = AttentionKey {
            room: line.room.clone(),
            corr: e.correlation.clone(),
            sender: names::key(&line.sender),
            machine: line.machine.clone(),
            id: e.id.clone(),
        };
        match e.kind.as_str() {
            "done" | "answer" | "correction" => {
                if e.reply_to.is_empty() {
                    return false;
                }
                key.id = e.reply_to.clone();
                let before = self.items.len();
                self.items.retain(|item| item.key != key);
                return self.items.len() != before;
            }
            "verify" => {
                if e.state != "failed" {
                    return false;
                }
                e.kind = "verify failed".into();
            }
            "decision" | "blocked" | "handoff" | "ask" => {}
            _ => return false,
        }
        let at = line.at_ms;
        let mut item = AttentionItem {
            key,
            kind: e.kind.clone(),
            text,
            ref_: e.r#ref.clone(),
            at,
            expires: 0,
        };
        if e.ttl > 0 {
            item.expires = at + e.ttl * 1000;
        }
        if self.items.contains(&item) {
            return false;
        }
        self.items.retain(|old| old.key != item.key);
        if self.items.len() >= SCREEN_KEEP {
            self.items.remove(0);
        }
        self.items.push(item);
        true
    }

    /// `expire` drops items whose TTL has passed at `now` (Unix ms); reports whether anything left.
    pub(super) fn expire(&mut self, now_ms: i64) -> bool {
        let before = self.items.len();
        self.items
            .retain(|item| item.expires == 0 || item.expires > now_ms);
        self.items.len() != before
    }

    /// `frame` lays the view out as text rows: a header, then each (room, correlation) group newest
    /// report first.
    pub(super) fn frame(&self, now_ms: i64, here: &str) -> Vec<String> {
        let mut order: Vec<(String, String)> = Vec::new();
        let mut items: HashMap<(String, String), Vec<String>> = HashMap::new();
        for item in self.items.iter().rev() {
            let g = (item.key.room.clone(), item.key.corr.clone());
            if !items.contains_key(&g) {
                order.push(g.clone());
                items.insert(g.clone(), Vec::new());
            }
            let mut author = item.key.sender.clone();
            if !item.key.machine.is_empty() && item.key.machine != here {
                author.push('@');
                author.push_str(&item.key.machine);
            }
            // age is truncated to whole seconds, then to whole minutes once it reaches one.
            let mut age = ((now_ms - item.at).max(0)) / 1000;
            if age >= 60 {
                age -= age % 60;
            }
            let mut line = format!(
                "  {}  {}  {} ago  id={}  {}",
                item.kind,
                author,
                go_duration_secs(age),
                item.key.id,
                item.text
            );
            if !item.ref_.is_empty() {
                line.push_str("  ref=");
                line.push_str(&item.ref_);
            }
            items.get_mut(&g).unwrap().push(line);
        }
        let mut out = vec![format!(
            "mairc  {} open reports  ·  peer messages only",
            self.items.len()
        )];
        for g in order {
            out.push(format!("#{}  {}", g.0, g.1));
            out.extend(items.remove(&g).unwrap());
        }
        out
    }
}

/// `draw` is one redraw of the human view: expire, honor quiet hours, then paint the frame — cut to
/// the terminal or joined for a pipe. `dirty` stays set when nothing was drawn, like Go's early returns.
#[allow(clippy::too_many_arguments)]
fn draw<W: Write + ?Sized>(
    now_ms: i64,
    view: &mut AttentionView,
    dirty: &mut bool,
    quiet: &QuietHours,
    term: bool,
    here: &str,
    out: &mut W,
) {
    *dirty = view.expire(now_ms) || *dirty;
    if quiet.contains(now_ms) || (!*dirty && !term) {
        return;
    }
    let frame = view.frame(now_ms, here);
    if term {
        let Some((cols, rows)) = term::term_size() else {
            return;
        };
        if cols < 1 || rows < 1 {
            return;
        }
        let keep = frame.len().min(rows as usize);
        let cut: Vec<String> = frame[..keep].iter().map(|r| screen::cut(r, cols)).collect();
        let _ = out.write_all(screen::paint(&cut).as_bytes());
    } else {
        let _ = writeln!(out, "{}", frame.join("\n"));
    }
    *dirty = false;
}

/// `runHuman` reads only the existing room tail. A pipe gets one snapshot per changed digest; a
/// terminal gets the alternate-screen paint. It returns when `cancel` fires or the stream ends.
pub(super) async fn run_human<S>(
    cancel: &CancellationToken,
    out: &mut dyn Write,
    tty: bool,
    body: S,
    t: &Target,
    digest_ns: i64,
    quiet: QuietHours,
) where
    S: Stream + Send + 'static,
    S::Item: AsRef<[u8]> + Send,
{
    let term = tty && term::term_size().is_some();
    if term {
        term::enable_vt();
        let _ = out.write_all(screen::SCREEN_ENTER.as_bytes());
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
    tokio::spawn(async move {
        let mut lines = Lines::new(body);
        while let Some(raw) = lines.next_line().await {
            if tx.send(raw).await.is_err() {
                break;
            }
        }
    });
    let digest = if digest_ns == 0 {
        1_000_000_000i64
    } else {
        digest_ns
    };
    let mut ticker = tokio::time::interval(Duration::from_nanos(digest.max(1_000_000) as u64));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut view = AttentionView::default();
    let mut dirty = term;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            raw = rx.recv() => match raw {
                None => {
                    draw(core::now_ms(), &mut view, &mut dirty, &quiet, term, &t.here, out);
                    break;
                }
                Some(raw) => {
                    dirty = view.apply(&raw, &t.room) || dirty;
                }
            },
            _ = ticker.tick() => {
                draw(core::now_ms(), &mut view, &mut dirty, &quiet, term, &t.here, out);
            }
        }
    }
    if term {
        let _ = out.write_all(screen::SCREEN_LEAVE.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_windows_follow_wall_time_through_repeated_hours() {
        for (window, hour, minute, inside) in [
            ("", 0, 0, false),
            ("22:30-07:00", 22, 29, false),
            ("22:30-07:00", 22, 30, true),
            ("22:30-07:00", 1, 30, true),
            ("22:30-07:00", 7, 0, false),
            ("09:00-12:00", 11, 59, true),
            ("09:00-12:00", 12, 0, false),
        ] {
            let (hours, valid) = parse_quiet_hours(window);
            assert!(valid);
            assert_eq!(hours.contains_minute(hour * 60 + minute), inside);
        }
        let (hours, _) = parse_quiet_hours("22:30-07:00");
        for instant in ["2026-11-01T01:30:00-04:00", "2026-11-01T01:30:00-05:00"] {
            let local = time::OffsetDateTime::parse(
                instant,
                &time::format_description::well_known::Rfc3339,
            )
            .unwrap();
            assert!(
                hours.contains_minute(i64::from(local.hour()) * 60 + i64::from(local.minute()))
            );
        }
    }

    #[test]
    fn quiet_hours_parse() {
        let (q, ok) = parse_quiet_hours("22:00-07:00");
        assert!(ok);
        assert_eq!(q.start, 22 * 60);
        assert_eq!(q.end, 7 * 60);
        // "" means no quiet hours and parses fine.
        assert!(parse_quiet_hours("").1);
        for bad in [
            "22:00",
            "22:00-",
            "25:00-07:00",
            "22:60-07:00",
            "aa:bb-cc:dd",
            "22:00-07:00-x",
        ] {
            assert!(!parse_quiet_hours(bad).1, "{bad}");
        }
        let (q, ok) = parse_quiet_hours("07:00-22:00");
        assert!(ok && q.start == 7 * 60 && q.end == 22 * 60);
    }

    /// `attentionLine` builds the tail-line JSON of Go's human_test.go.
    fn attention_line(room: &str, sender: &str, body: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "room": room,
            "sender": sender,
            "body": body,
            "at_ms": 1000,
        }))
        .unwrap()
    }

    /// The table of Go's TestHumanAttention, then its frame and TTL boundary checks.
    #[test]
    fn attention_apply_and_frame() {
        let mut v = AttentionView::default();
        for (room, sender, body, change) in [
            ("docs", "owl", "ordinary chat", false),
            (
                "docs",
                "owl",
                "v=1 kind=ask id=m1 corr=build | Which files?",
                true,
            ),
            (
                "docs",
                "owl",
                "v=1 kind=answer id=m2 corr=build reply_to=m1 | Only notes",
                true,
            ),
            (
                "test",
                "dog",
                "v=1 kind=blocked id=m1 corr=build | Waiting",
                true,
            ),
            (
                "test",
                "dog",
                "v=1 kind=done id=m2 corr=build reply_to=m1 | Ready",
                true,
            ),
            (
                "team",
                "fox",
                "v=1 kind=verify id=m2 corr=build state=passed | OK",
                false,
            ),
            (
                "team",
                "fox",
                "v=1 kind=verify id=m3 corr=build state=failed ttl=5 | Failed",
                true,
            ),
            (
                "team",
                "fox",
                "v=1 kind=handoff id=m4 corr=build | Prior notes",
                true,
            ),
            (
                "team",
                "fox",
                "v=1 kind=correction id=m5 corr=build reply_to=m4 | Superseded",
                true,
            ),
            (
                "team",
                "fox",
                "v=1 kind=decision id=m1 corr=build ref=docs/test.md | Pick a limit",
                true,
            ),
            (
                "team",
                "fox",
                "v=1 kind=decision id=m1 corr=build ref=docs/test.md | Pick a limit",
                false,
            ),
            (
                "team",
                "owl",
                "v=1 kind=done id=m2 corr=build reply_to=m1 | Not the author",
                false,
            ),
            (
                "test",
                "fox",
                "v=1 kind=answer id=m6 corr=build reply_to=m1 | Wrong room",
                false,
            ),
            (
                "team",
                "fox",
                "v=1 kind=answer id=m7 corr=other reply_to=m1 | Other group",
                false,
            ),
            (
                "team",
                "fox",
                "v=1 kind=done id=m8 corr=build reply_to=m1 id=m9 | Duplicate field",
                false,
            ),
            (
                "team",
                "fox",
                "v=2 kind=done id=m9 corr=build reply_to=m1 | Unsupported",
                false,
            ),
            (
                "team",
                "fox",
                "v=1 kind=ask id=m10 corr=build | \u{1b}[2J",
                false,
            ),
            (
                "team",
                "fox",
                "v=1 kind=ask id=m10 corr=build | \u{202e}",
                false,
            ),
            (
                "team",
                "fox",
                "v=1 kind=ask id=m10 corr=build ttl=-1 | Expired",
                false,
            ),
        ] {
            let raw = attention_line(room, sender, body);
            assert_eq!(v.apply(&raw, ""), change, "{body}");
        }
        // now = Unix 5s; at_ms is 1000 for every line, so ages are 4s.
        let now = 5_000;
        let want = [
            "mairc  2 open reports  ·  peer messages only",
            "#team  build",
            "  decision  fox  4s ago  id=m1  Pick a limit  ref=docs/test.md",
            "  verify failed  fox  4s ago  id=m3  Failed",
        ];
        assert_eq!(v.frame(now, ""), want);
        // The TTL boundary: expires == now counts as expired.
        assert!(!v.expire(now));
        assert!(v.expire(now + 1000));
        assert_eq!(v.items.len(), 1);
        assert_eq!(v.items[0].key.id, "m1");
    }

    #[test]
    fn go_duration_text() {
        assert_eq!(go_duration_secs(0), "0s");
        assert_eq!(go_duration_secs(30), "30s");
        assert_eq!(go_duration_secs(90), "1m30s");
        assert_eq!(go_duration_secs(3600), "1h0m0s");
    }

    /// Go's TestHumanTail, offline: the tail body is a stream of two lines; the room filter keeps
    /// only #team, the ask renders as a frame row, and a non-terminal writes no escape codes.
    #[tokio::test]
    async fn human_tail() {
        let line = |room: &str, sender: &str, body: &str| -> Vec<u8> {
            let mut record = serde_json::to_vec(&serde_json::json!({
                "room": room,
                "sender": sender,
                "body": body,
                "at_ms": 1_000,
            }))
            .unwrap();
            record.push(b'\n');
            record
        };
        let body = futures_util::stream::iter(vec![
            line("team", "fox", "v=1 kind=ask id=a corr=b | Which limit?"),
            line("other", "fox", "v=1 kind=ask id=c corr=b | Wrong room"),
        ]);
        let mut out = Vec::new();
        let t = crate::cli::tail::Target {
            base: String::new(),
            token: String::new(),
            hub: String::new(),
            here: "hub1".into(),
            room: "team".into(),
        };
        let cancel = tokio_util::sync::CancellationToken::new();
        run_human(
            &cancel,
            &mut out,
            false,
            body,
            &t,
            300_000_000_000,
            QuietHours::default(),
        )
        .await;
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("#team  b\n  ask  fox"), "{out}");
        assert!(out.contains("Which limit?"), "{out}");
        assert!(!out.contains("Wrong room"), "{out}");
        assert!(!out.contains('\u{1b}'), "{out}");
    }
}
