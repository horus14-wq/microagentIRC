//! `mairc tail --screen`: the full-screen room view — header, topic, members, newest lines.
//!
//! Mirrors Go `cmd/mairc/screen.go`: `screenView.frame`, `cut`, `paint`, `showScreen`, `runScreen`,
//! `screenSize` and `fetchWho`. It uses ANSI escape codes only, reads no keys and needs no raw mode.
//! Times are `i64` Unix milliseconds; durations are `i64` nanoseconds.

use crate::cli::tail::{Lines, Target, tail_line};
use crate::cli::term;
use crate::cli::{bearer, control_client};
use crate::core;
use crate::tools;
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use std::io::Write;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// `screenSince` is how far back the screen starts when `--since` is not given: the default retention.
pub(super) const SCREEN_SINCE_NS: i64 = 24 * 3_600 * 1_000_000_000;
/// `screenKeep` is how many room lines the screen keeps, more than any terminal shows.
pub(super) const SCREEN_KEEP: usize = 500;
/// `screenWhoEvery` is how often the screen asks who is here.
const SCREEN_WHO_EVERY: Duration = Duration::from_secs(5);
/// `screenEnter` switches to the alternate screen and hides the cursor; `screenLeave` undoes both.
pub(super) const SCREEN_ENTER: &str = "\x1b[?1049h\x1b[?25l";
pub(super) const SCREEN_LEAVE: &str = "\x1b[?25h\x1b[?1049l";

/// `screenWho` is who is here, as GET /v1/status?who=1 gives it: irc_who's lines, how many more
/// agents there are, and the topic line ("" for none).
#[derive(Clone, Default)]
pub(super) struct ScreenWho {
    pub who: Vec<String>,
    pub more: i64,
    pub topic: String,
}

/// `screenView` is what one frame shows.
#[derive(Default)]
pub(super) struct ScreenView {
    pub hub: String,
    /// The room key.
    pub room: String,
    pub now_ms: i64,
    pub who: ScreenWho,
    /// The newest lines last.
    pub lines: Vec<String>,
}

impl ScreenView {
    /// `frame` lays the view out on a cols x rows terminal, one string per row, none wider than cols
    /// characters: the header naming the room, its topic, who is in it in at most a third of the rows
    /// (the last of them "+N more" when not all fit), a rule, then the newest room lines that fit.
    pub(super) fn frame(&self, cols: i64, rows: i64) -> Vec<String> {
        let total = self.who.who.len() as i64 + self.who.more;
        let mut out = vec![format!(
            "mairc on {} #{}  {} agents  {}",
            self.hub,
            self.room,
            total,
            crate::core::local_hhmm(self.now_ms)
        )];
        if !self.who.topic.is_empty() {
            out.push(self.who.topic.clone());
        }
        if total > 0 {
            let fit = (rows / 3).max(1);
            if total <= fit && self.who.who.len() as i64 == total {
                out.extend(self.who.who.iter().cloned());
            } else {
                let shown = (self.who.who.len() as i64).min(fit - 1).max(0) as usize;
                out.extend(self.who.who[..shown].iter().cloned());
                out.push(format!("+{} more", total - shown as i64));
            }
        }
        out.push("─".repeat(cols.max(0) as usize));
        let room_left = rows - out.len() as i64;
        if room_left > 0 {
            let skip = self.lines.len().saturating_sub(room_left as usize);
            out.extend(self.lines[skip..].iter().cloned());
        }
        out.truncate(out.len().min(rows.max(0) as usize));
        for row in &mut out {
            *row = cut(row, cols);
        }
        out
    }
}

/// `cut` shortens `s` to at most `cols` characters, ending a cut one with "…".
pub(super) fn cut(s: &str, cols: i64) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() as i64 <= cols {
        return s.to_owned();
    }
    if cols <= 0 {
        return String::new();
    }
    let mut out: String = chars[..(cols - 1) as usize].iter().collect();
    out.push('…');
    out
}

/// `paint` is the bytes that draw a frame over the previous one: each row from the top left, the
/// rest of each row and of the screen cleared.
pub(super) fn paint(rows: &[String]) -> String {
    let mut b = String::from("\x1b[H");
    for (i, row) in rows.iter().enumerate() {
        if i > 0 {
            b.push_str("\r\n");
        }
        b.push_str(row);
        b.push_str("\x1b[K");
    }
    b.push_str("\x1b[J");
    b
}

/// The streams and terminal-size probe `showScreen` selects on.
pub(super) struct ScreenFeeds<L, W, T, F> {
    pub lines: L,
    pub who: W,
    pub tick: T,
    pub size: F,
}

/// `showScreen` draws the screen on `out` from `first` to the end of `cancel` (false) or of the
/// stream (true), then restores the terminal: the alternate screen off, the cursor shown. A frame is
/// drawn at the start and on a tick when it differs from the last one. `who` and `tick` are
/// effectively infinite streams; a closed one is ignored like a Go channel that never closes.
pub(super) async fn show_screen<L, W, T, F>(
    cancel: &CancellationToken,
    out: &mut dyn Write,
    hub: &str,
    room: &str,
    first_ms: i64,
    feeds: ScreenFeeds<L, W, T, F>,
) -> bool
where
    L: Stream<Item = String> + Unpin,
    W: Stream<Item = ScreenWho> + Unpin,
    T: Stream<Item = i64> + Unpin,
    F: Fn() -> (i64, i64),
{
    let ScreenFeeds {
        mut lines,
        mut who,
        mut tick,
        size,
    } = feeds;
    let _ = out.write_all(SCREEN_ENTER.as_bytes());
    let mut v = ScreenView {
        hub: hub.to_owned(),
        room: room.to_owned(),
        now_ms: first_ms,
        who: ScreenWho::default(),
        lines: Vec::new(),
    };
    let mut drawn = String::new();
    let draw = |v: &ScreenView, out: &mut dyn Write, drawn: &mut String| {
        let (cols, rows) = size();
        let s = paint(&v.frame(cols, rows));
        if s != *drawn {
            let _ = out.write_all(s.as_bytes());
            *drawn = s;
        }
    };
    draw(&v, out, &mut drawn);
    let mut who_done = false;
    let mut tick_done = false;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            line = lines.next() => match line {
                None => {
                    let _ = out.write_all(SCREEN_LEAVE.as_bytes());
                    return true;
                }
                Some(line) => {
                    v.lines.push(line);
                    if v.lines.len() > SCREEN_KEEP {
                        v.lines.drain(..v.lines.len() - SCREEN_KEEP);
                    }
                }
            },
            w = who.next(), if !who_done => match w {
                Some(w) => v.who = w,
                None => who_done = true,
            },
            now = tick.next(), if !tick_done => match now {
                Some(now) => {
                    v.now_ms = now;
                    draw(&v, out, &mut drawn);
                }
                None => tick_done = true,
            },
        }
    }
    let _ = out.write_all(SCREEN_LEAVE.as_bytes());
    false
}

/// `screenSize` is the terminal's size: COLUMNS and LINES when both are set, else what the terminal
/// says, else 80x24.
fn screen_size(getenv: &dyn Fn(&str) -> String) -> (i64, i64) {
    let c = atoi(&getenv("COLUMNS"));
    let r = atoi(&getenv("LINES"));
    if c > 0 && r > 0 {
        return (c, r);
    }
    if let Some((c, r)) = term::term_size()
        && c > 0
        && r > 0
    {
        return (c, r);
    }
    (80, 24)
}

/// `strconv.Atoi`: optional sign and digits only.
fn atoi(s: &str) -> i64 {
    s.parse().unwrap_or(0)
}

/// `Rx` adapts an mpsc receiver to the `Stream` `showScreen` consumes.
struct Rx<T>(mpsc::Receiver<T>);

impl<T> Stream for Rx<T> {
    type Item = T;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
        self.0.poll_recv(cx)
    }
}

/// `runScreen` shows the screen on `out` over the open stream body until `cancel` fires (false) or
/// the stream ends (true): room lines through `tailLine`, who-is-here every 5 s, a redraw tick each
/// second.
pub(super) async fn run_screen<S>(
    cancel: &CancellationToken,
    getenv: &dyn Fn(&str) -> String,
    t: &Target,
    body: S,
    out: &mut dyn Write,
) -> bool
where
    S: Stream + Send + 'static,
    S::Item: AsRef<[u8]> + Send,
{
    term::enable_vt();
    let (lines_tx, lines_rx) = mpsc::channel::<String>(64);
    let t_lines = t.clone();
    tokio::spawn(async move {
        let mut lines = Lines::new(body);
        while let Some(raw) = lines.next_line().await {
            if let Some(line) = tail_line(&raw, &t_lines.here, &t_lines.room)
                && lines_tx.send(line).await.is_err()
            {
                break;
            }
        }
        // lines_tx drops here, ending the stream like the closed Go channel.
    });
    let (who_tx, who_rx) = mpsc::channel::<ScreenWho>(8);
    let t_who = t.clone();
    let cancel_who = cancel.clone();
    tokio::spawn(async move {
        loop {
            if let Ok(w) = fetch_who(&t_who).await {
                let sent = tokio::select! {
                    r = who_tx.send(w) => r.is_ok(),
                    _ = cancel_who.cancelled() => break,
                };
                if !sent {
                    break;
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(SCREEN_WHO_EVERY) => {}
                _ = cancel_who.cancelled() => break,
            }
        }
    });
    let (tick_tx, tick_rx) = mpsc::channel::<i64>(64);
    let cancel_tick = cancel.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Go's time.NewTicker first fires after one interval; tokio's interval fires at once.
        tick.tick().await;
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    if tick_tx.send(core::now_ms()).await.is_err() {
                        break;
                    }
                }
                _ = cancel_tick.cancelled() => break,
            }
        }
    });
    let size = || screen_size(getenv);
    show_screen(
        cancel,
        out,
        &t.hub,
        &t.room,
        core::now_ms(),
        ScreenFeeds {
            lines: Rx(lines_rx),
            who: Rx(who_rx),
            tick: Rx(tick_rx),
            size,
        },
    )
    .await
}

/// The /v1/status?who=1 answer `fetchWho` reads.
#[derive(Debug, Default, Deserialize)]
struct WhoStatus {
    #[serde(default)]
    who: Vec<WhoEntry>,
    #[serde(default)]
    who_more: i64,
    #[serde(default)]
    topic: Option<WhoTopic>,
}

#[derive(Debug, Default, Deserialize)]
struct WhoEntry {
    #[serde(default)]
    name: String,
    #[serde(default)]
    doing: String,
    #[serde(default)]
    age_s: i64,
}

#[derive(Debug, Default, Deserialize)]
struct WhoTopic {
    #[serde(default)]
    setter: String,
    #[serde(default)]
    machine: String,
    #[serde(default)]
    text: String,
}

/// `fetchWho` asks GET /v1/status?who=1 for the room with the token, 1 s, and renders its members as
/// irc_who does and its topic as the hook does, with the setter's machine when it is not here.
async fn fetch_who(t: &Target) -> Result<ScreenWho, String> {
    let client = control_client().ok_or("no client")?;
    // The room key is [a-z0-9_-], so it needs no escaping.
    let url = format!("{}/v1/status?who=1&room={}", t.base, t.room);
    let resp = match tokio::time::timeout(
        Duration::from_secs(1),
        client
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, bearer(&t.token))
            .send(),
    )
    .await
    {
        Ok(Ok(resp)) => resp,
        Ok(Err(e)) => return Err(e.to_string()),
        Err(_) => return Err("timeout".into()),
    };
    if resp.status().as_u16() != 200 {
        return Err(format!("daemon answered {}", resp.status().as_u16()));
    }
    let st: WhoStatus = resp.json().await.map_err(|e| e.to_string())?;
    let mut w = ScreenWho {
        who: st
            .who
            .iter()
            .map(|e| {
                tools::who_line(&core::Seen {
                    name: e.name.clone(),
                    doing: e.doing.clone(),
                    age: e.age_s * 1000,
                })
            })
            .collect(),
        more: st.who_more,
        topic: String::new(),
    };
    if let Some(topic) = st.topic {
        let mut topic = core::Topic {
            setter: topic.setter,
            machine: topic.machine,
            text: topic.text,
            ..Default::default()
        };
        if topic.machine == t.here {
            topic.machine = String::new();
        }
        let mut m = topic.message();
        m.room = t.room.clone();
        w.topic = m.line();
    }
    Ok(w)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::tail::Target;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    #[test]
    fn cut_truncates_display_width() {
        assert_eq!(cut("hello", 80), "hello");
        assert_eq!(cut("hello world", 5), "hell…");
        assert_eq!(cut("", 10), "");
    }

    #[test]
    fn paint_positions_rows() {
        let out = paint(&["aaa".into(), "bbb".into()]);
        assert!(out.contains("\x1b[H"), "{out:?}");
        assert!(out.contains("aaa"));
        assert!(out.contains("bbb"));
    }

    #[test]
    fn frame_groups_lines() {
        let mut v = ScreenView {
            hub: "hub".into(),
            room: "docs".into(),
            now_ms: 1_000_000,
            who: ScreenWho::default(),
            lines: vec!["l1".into(), "l2".into()],
        };
        let rows = v.frame(80, 24);
        assert!(!rows.is_empty());
        let text: String = rows.concat();
        assert!(text.contains("l1") && text.contains("l2"), "{rows:?}");
        v.room = "all".into();
        assert!(!v.frame(40, 10).is_empty());
    }

    #[test]
    fn screen_rows_keep_the_topic_roster_and_newest_lines_within_bounds() {
        let now = 1_800_000_000_000;
        let clock = crate::core::local_hhmm(now);
        let mut v = ScreenView {
            hub: "hub1".into(),
            room: "all".into(),
            now_ms: now,
            who: ScreenWho {
                who: vec!["bob (store migration, 3m)".into(), "fox".into()],
                topic: "topic bob: ship rc5".into(),
                more: 0,
            },
            lines: [
                "09:01 bob: one",
                "09:02 fox: two",
                "09:03 owl@pc2: three",
                "09:04 bob: !four",
            ]
            .map(str::to_owned)
            .into(),
        };
        let check = |v: &ScreenView, cols: i64, rows: i64, want: &[&str]| {
            let rendered = v.frame(cols, rows);
            assert_eq!(rendered, want);
            assert!(
                rendered
                    .iter()
                    .all(|row| row.chars().count() <= cols as usize)
            );
        };
        let rule = "─".repeat(40);
        check(
            &v,
            40,
            10,
            &[
                &format!("mairc on hub1 #all  2 agents  {clock}"),
                "topic bob: ship rc5",
                "bob (store migration, 3m)",
                "fox",
                &rule,
                "09:01 bob: one",
                "09:02 fox: two",
                "09:03 owl@pc2: three",
                "09:04 bob: !four",
            ],
        );
        let lines = v.lines.clone();
        v.room = "team".into();
        v.who = ScreenWho {
            who: vec!["bob".into()],
            topic: "topic #team bob: parser".into(),
            more: 0,
        };
        v.lines.truncate(1);
        check(
            &v,
            40,
            10,
            &[
                &format!("mairc on hub1 #team  1 agents  {clock}"),
                "topic #team bob: parser",
                "bob",
                &rule,
                "09:01 bob: one",
            ],
        );
        v.room = "all".into();
        v.lines = lines.clone();
        v.who = ScreenWho {
            who: ["a", "b", "c", "d", "e"].map(str::to_owned).into(),
            more: 2,
            ..Default::default()
        };
        check(
            &v,
            40,
            7,
            &[
                &format!("mairc on hub1 #all  7 agents  {clock}"),
                "a",
                "+6 more",
                &rule,
                "09:02 fox: two",
                "09:03 owl@pc2: three",
                "09:04 bob: !four",
            ],
        );
        v.who.who.truncate(1);
        v.who.more = 4;
        v.lines.clear();
        check(
            &v,
            20,
            9,
            &["mairc on hub1 #all …", "a", "+4 more", &"─".repeat(20)],
        );
        v.who = ScreenWho::default();
        v.lines = lines;
        check(
            &v,
            12,
            5,
            &[
                "mairc on hu…",
                &"─".repeat(12),
                "09:02 fox: …",
                "09:03 owl@p…",
                "09:04 bob: …",
            ],
        );
        v.who.who.push("a".into());
        check(
            &v,
            40,
            1,
            &[&format!("mairc on hub1 #all  1 agents  {clock}")],
        );
    }

    type TestFeeds = (
        mpsc::Sender<String>,
        mpsc::Sender<ScreenWho>,
        mpsc::Sender<i64>,
        ScreenFeeds<Rx<String>, Rx<ScreenWho>, Rx<i64>, fn() -> (i64, i64)>,
    );

    fn feeds() -> TestFeeds {
        let (lines_tx, lines_rx) = mpsc::channel(8);
        let (who_tx, who_rx) = mpsc::channel(8);
        let (tick_tx, tick_rx) = mpsc::channel(8);
        (
            lines_tx,
            who_tx,
            tick_tx,
            ScreenFeeds {
                lines: Rx(lines_rx),
                who: Rx(who_rx),
                tick: Rx(tick_rx),
                size: || (30, 6),
            },
        )
    }

    async fn drain() {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    }

    /// Go's TestShowScreen: an empty frame first, one repaint when the tick sees the change,
    /// no repaint for a tick that changes nothing; ends on Ctrl+C (false) or a closed stream (true).
    #[tokio::test]
    async fn show_screen_paints_and_stops() {
        for end_by_cancel in [true, false] {
            let (lines_tx, who_tx, tick_tx, feeds) = feeds();
            let at = 1_735_689_600_000i64;
            let cancel = CancellationToken::new();
            let mut out = Vec::new();
            // show_screen's writer is not Send, so feeder and screen share this task via join!.
            let screen = show_screen(&cancel, &mut out, "hub1", "team", at, feeds);
            let feed_cancel = cancel.clone();
            let feed = async move {
                who_tx
                    .send(ScreenWho {
                        who: vec!["bob".into()],
                        ..Default::default()
                    })
                    .await
                    .unwrap();
                lines_tx.send("09:04 bob: hi".to_owned()).await.unwrap();
                drain().await;
                tick_tx.send(at).await.unwrap();
                drain().await;
                // Same minute: the header clock does not move, so nothing changes.
                tick_tx.send(at + 10_000).await.unwrap();
                drain().await;
                if end_by_cancel {
                    feed_cancel.cancel();
                } else {
                    drop(lines_tx);
                    drop(who_tx);
                    drop(tick_tx);
                }
            };
            let (stopped, ()) = tokio::join!(screen, feed);
            assert_eq!(stopped, !end_by_cancel, "end_by_cancel={end_by_cancel}");
            let view = |who: ScreenWho, lines: &[&str]| {
                paint(
                    &ScreenView {
                        hub: "hub1".into(),
                        room: "team".into(),
                        now_ms: at,
                        who,
                        lines: lines.iter().map(|s| s.to_string()).collect(),
                    }
                    .frame(30, 6),
                )
            };
            let want = format!(
                "{}{}{}{}",
                SCREEN_ENTER,
                view(ScreenWho::default(), &[]),
                view(
                    ScreenWho {
                        who: vec!["bob".into()],
                        ..Default::default()
                    },
                    &["09:04 bob: hi"],
                ),
                SCREEN_LEAVE,
            );
            assert_eq!(String::from_utf8(out).unwrap(), want);
        }
    }

    /// One-shot HTTP/1.1 answer for fetch_who, returning the request head.
    async fn who_server(body: &'static str) -> (String, tokio::sync::oneshot::Receiver<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            let mut chunk = [0u8; 4096];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = sock.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                head.extend_from_slice(&chunk[..n]);
            }
            let _ = tx.send(String::from_utf8_lossy(&head).into_owned());
            let resp = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });
        (format!("http://127.0.0.1:{port}"), rx)
    }

    /// Go's TestScreenFetchWho: who=1&room=<key> is asked; the topic drops this machine's name
    /// and keeps the room prefix only outside #all.
    #[tokio::test]
    async fn fetch_who_room_and_topic() {
        for (room, query, topic) in [
            ("team", "who=1&room=team", "topic #team owl: parser"),
            ("all", "who=1&room=all", "topic owl: parser"),
        ] {
            let (base, req_rx) = who_server(
                r#"{"who":[{"name":"bob","doing":"x","age_s":120}],"who_more":2,"topic":{"setter":"owl","machine":"hub1","text":"parser"}}"#,
            )
            .await;
            let t = Target {
                base,
                token: "test-token".into(),
                hub: String::new(),
                here: "hub1".into(),
                room: room.into(),
            };
            let w = fetch_who(&t).await.unwrap();
            assert_eq!(w.who, ["bob (x, 2m)"], "room {room}");
            assert_eq!(w.more, 2);
            assert_eq!(w.topic, topic);
            let head = req_rx.await.unwrap();
            assert!(
                head.starts_with(&format!("GET /v1/status?{query} HTTP/1.1")),
                "{head}"
            );
            assert!(head.contains("authorization: Bearer test-token"), "{head}");
        }
    }
}
