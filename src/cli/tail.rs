//! `mairc tail`: the room stream of GET /v1/tail, plain, `--human` and `--screen`.
//!
//! Mirrors Go `cmd/mairc/main.go`'s `runTail`, `tailLine`, `tailTarget`, `openTail` and the flag
//! parsing of `flag.NewFlagSet`. Times are `i64` Unix milliseconds; durations are `i64` nanoseconds,
//! like `time.Duration`.

use crate::cli::bearer;
use crate::cli::human;
use crate::cli::screen;
use crate::cli::term;
use crate::config;
use crate::core;
use crate::identity;
use futures_util::stream;
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use std::io::Write;
use std::pin::Pin;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// `tailUsage` is the usage line of `mairc tail`.
pub(super) const USAGE: &str = "usage: mairc tail [--since <duration>] [--room <#name>] [--screen | --human [--digest <duration>] [--quiet HH:MM-HH:MM]]";

/// `tailConnect` bounds each step of reaching the daemon for `mairc tail` (the connection, TLS to a hub,
/// the answer's headers); the body then lasts as long as the user watches.
const TAIL_CONNECT: Duration = Duration::from_secs(5);

/// `core.AllRoom`.
const ALL_ROOM: &str = "all";

/// `tailLine`'s JSON: one line of GET /v1/tail.
#[derive(Debug, Default, Deserialize)]
struct TailMessage {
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

/// `tailLine` renders one line of GET /v1/tail, "15:04 bob: text" in local time, with "@<machine>"
/// after the sender when it is not here and "#<room> " before it for a room other than #all and the
/// one tailed (`room`, a key); `None` for a line that does not decode.
pub(super) fn tail_line(raw: &[u8], here: &str, room: &str) -> Option<String> {
    let m: TailMessage = serde_json::from_slice(raw).ok()?;
    let mut sender = m.sender;
    if !m.machine.is_empty() && m.machine != here {
        sender.push('@');
        sender.push_str(&m.machine);
    }
    if !m.room.is_empty() && m.room != ALL_ROOM && m.room != room {
        sender = format!("#{} {}", m.room, sender);
    }
    // The daemon stores only cleaned text (no control characters), so a line cannot drive the terminal.
    Some(format!(
        "{} {}: {}",
        crate::core::local_hhmm(m.at_ms),
        sender,
        m.body
    ))
}

/// `Lines` is `bufio.Scanner` over a byte stream: `next_line` yields one line without its `\n`,
/// `None` at the end or when a line exceeds the 64 KiB scan limit (the daemon "stopped").
pub(crate) struct Lines<S: Stream> {
    stream: Pin<Box<S>>,
    buf: Vec<u8>,
    done: bool,
}

impl<S> Lines<S>
where
    S: Stream,
    S::Item: AsRef<[u8]>,
{
    /// `NewScanner`-equivalent: start reading lines from `stream`.
    pub(crate) fn new(stream: S) -> Self {
        Self {
            stream: Box::pin(stream),
            buf: Vec::new(),
            done: false,
        }
    }

    /// The next line without `\r\n` or `\n`; `None` once the stream ends or a line is too long.
    pub(crate) async fn next_line(&mut self) -> Option<Vec<u8>> {
        const MAX: usize = 64 * 1024;
        // bufio.ScanLines drops one trailing '\r' from every returned line, final partial included.
        fn drop_cr(mut line: Vec<u8>) -> Vec<u8> {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            line
        }
        loop {
            if let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
                if i >= MAX {
                    self.done = true;
                    return None;
                }
                let mut line = self.buf.drain(..=i).collect::<Vec<u8>>();
                line.pop();
                return Some(drop_cr(line));
            }
            if self.done {
                if self.buf.is_empty() {
                    return None;
                }
                return Some(drop_cr(std::mem::take(&mut self.buf)));
            }
            if self.buf.len() >= MAX {
                self.done = true;
                return None;
            }
            match self.stream.next().await {
                Some(chunk) => self.buf.extend_from_slice(chunk.as_ref()),
                None => {
                    self.done = true;
                    if self.buf.is_empty() {
                        return None;
                    }
                    return Some(drop_cr(std::mem::take(&mut self.buf)));
                }
            }
        }
    }
}

/// `target` is the daemon `mairc tail` asks: its base URL, the token, the hub's name for the screen's
/// header, this machine's name, and the key of the one room tailed ("" for every room).
#[derive(Clone)]
pub(super) struct Target {
    pub base: String,
    pub token: String,
    pub hub: String,
    pub here: String,
    pub room: String,
}

/// `tailTarget` reads the settings and the token. The hub is the host of the hub setting, else this
/// machine.
pub(super) fn tail_target(getenv: &dyn Fn(&str) -> String) -> Result<Target, String> {
    let p = config::resolve_paths_env(getenv)?;
    let settings = config::load(&p.config)?;
    let token = config::read_token(&p.token)?;
    let mut t = Target {
        base: config::base_url(&settings),
        token,
        hub: String::new(),
        here: identity::host(),
        room: String::new(),
    };
    t.hub = t.here.clone();
    if let Ok(u) = url::Url::parse(&settings.hub)
        && let Some(host) = u.host_str()
    {
        // Go's url.URL.Hostname strips the brackets of an IPv6 literal; url's host_str keeps them.
        t.hub = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host)
            .to_owned();
    }
    Ok(t)
}

/// `tailClient`: like `controlClient` but with the 5 s connect bound and keep-alives off; the body of
/// the answer is then unbounded.
fn tail_client() -> Option<reqwest::Client> {
    crate::http_client()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(TAIL_CONNECT)
        .build()
        .ok()
}

/// `openTail` asks GET /v1/tail with the token and returns the response; the caller streams the body.
/// `since_ms` is omitted unless `since_ns` is positive, then clamped to at least 1 ms.
async fn open_tail(t: &Target, since_ns: i64) -> Result<reqwest::Response, String> {
    let mut q: Vec<String> = Vec::new();
    if !t.room.is_empty() {
        // The room key is [a-z0-9_-], so it needs no escaping; Go's url.Values sorts "room" before "since_ms".
        q.push(format!("room={}", t.room));
    }
    if since_ns > 0 {
        q.push(format!("since_ms={}", (since_ns / 1_000_000).max(1)));
    }
    let url = if q.is_empty() {
        format!("{}/v1/tail", t.base)
    } else {
        format!("{}/v1/tail?{}", t.base, q.join("&"))
    };
    let client = tail_client().ok_or("no client")?;
    let req = client
        .get(&url)
        .header(reqwest::header::AUTHORIZATION, bearer(&t.token))
        .build()
        .map_err(|e| e.to_string())?;
    // Go bounds the connect and the answer's headers at tailConnect; the body is then unbounded. send()
    // resolves once the headers arrive, so the timeout wraps exactly that phase.
    match tokio::time::timeout(TAIL_CONNECT, client.execute(req)).await {
        Ok(Ok(resp)) => Ok(resp),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("timeout".into()),
    }
}

/// The parsed `mairc tail` flags, in nanoseconds for the durations like `time.Duration`.
#[derive(Default)]
struct TailArgs {
    since_ns: i64,
    room: String,
    screen: bool,
    human: bool,
    digest_ns: i64,
    quiet: String,
    /// A positional argument was seen: usage error, like `fs.NArg() > 0`.
    extra: bool,
}

/// `flag.NewFlagSet` semantics for the six tail flags: `-x`/`--x`, `=value` or the next argument for
/// the value flags, `=true|false` or bare for the bools, `--` ends the flags.
fn parse_args(args: &[String]) -> Result<TailArgs, ()> {
    let mut o = TailArgs::default();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            i += 1;
            break;
        }
        let Some(body) = a.strip_prefix('-') else {
            o.extra = true;
            break;
        };
        if body.is_empty() {
            o.extra = true;
            break;
        }
        let body = body.strip_prefix('-').unwrap_or(body);
        let (name, inline) = match body.split_once('=') {
            Some((n, v)) => (n, Some(v.to_owned())),
            None => (body, None),
        };
        let value = |i: &mut usize| -> Result<String, ()> {
            if let Some(v) = inline.clone() {
                return Ok(v);
            }
            *i += 1;
            args.get(*i).cloned().ok_or(())
        };
        match name {
            "since" => o.since_ns = parse_duration(&value(&mut i)?)?,
            "room" => o.room = value(&mut i)?,
            "digest" => o.digest_ns = parse_duration(&value(&mut i)?)?,
            "quiet" => o.quiet = value(&mut i)?,
            "screen" => o.screen = bool_flag(inline)?,
            "human" => o.human = bool_flag(inline)?,
            _ => return Err(()),
        }
        i += 1;
    }
    if i < args.len() {
        o.extra = true;
    }
    Ok(o)
}

/// `strconv.ParseBool` for the bool flags: 1/t/T/TRUE/true/True and 0/f/F/FALSE/false/False.
fn bool_flag(v: Option<String>) -> Result<bool, ()> {
    match v.as_deref() {
        None => Ok(true),
        Some("1") | Some("t") | Some("T") | Some("TRUE") | Some("true") | Some("True") => Ok(true),
        Some("0") | Some("f") | Some("F") | Some("FALSE") | Some("false") | Some("False") => {
            Ok(false)
        }
        _ => Err(()),
    }
}

/// `time.ParseDuration`: an optionally signed decimal number with a unit suffix, or exactly "0".
/// Returns nanoseconds; errors like Go's are all usage errors here.
fn parse_duration(s: &str) -> Result<i64, ()> {
    let (neg, s) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => match s.strip_prefix('+') {
            Some(rest) => (false, rest),
            None => (false, s),
        },
    };
    // Special case: if all that is left is "0", this is zero.
    if s == "0" {
        return Ok(0);
    }
    if s.is_empty() {
        return Err(());
    }
    const NANOS: [(&str, u128); 8] = [
        ("ns", 1),
        ("us", 1_000),
        ("µs", 1_000),
        ("μs", 1_000),
        ("ms", 1_000_000),
        ("s", 1_000_000_000),
        ("m", 60 * 1_000_000_000),
        ("h", 3_600 * 1_000_000_000),
    ];
    let b = s.as_bytes();
    let mut pos = 0usize;
    let mut total: u128 = 0;
    while pos < b.len() {
        // Consume [0-9]* before an optional fraction.
        let int_start = pos;
        let mut v: u128 = 0;
        while pos < b.len() && b[pos].is_ascii_digit() {
            v = v
                .checked_mul(10)
                .and_then(|v| v.checked_add(u128::from(b[pos] - b'0')))
                .ok_or(())?;
            pos += 1;
        }
        let had_int = pos > int_start;
        // Consume (\.[0-9]*)? — a '.' commits to a fraction that must have digits.
        let mut frac: u128 = 0;
        let mut frac_scale: f64 = 1.0;
        let mut had_frac = false;
        if pos < b.len() && b[pos] == b'.' {
            pos += 1;
            let fs = pos;
            while pos < b.len() && b[pos].is_ascii_digit() {
                // Go's leadingFraction keeps at most uint64 digits of precision; the rest are consumed.
                if frac <= (u64::MAX as u128 - 9) / 10 {
                    frac = frac * 10 + u128::from(b[pos] - b'0');
                }
                frac_scale *= 10.0;
                pos += 1;
            }
            had_frac = pos > fs;
        }
        if !had_int && !had_frac {
            return Err(());
        }
        // Consume the unit: a run of bytes that are not '.' or digits.
        let unit_start = pos;
        while pos < b.len() && b[pos] != b'.' && !b[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos == unit_start {
            return Err(());
        }
        let unit = &s[unit_start..pos];
        let Some((_, nanos)) = NANOS.iter().find(|(u, _)| *u == unit) else {
            return Err(());
        };
        let nanos = *nanos;
        if v > (i64::MAX as u128) / nanos {
            return Err(());
        }
        // Go adds float64(v)*unit + float64(frac)*unit/scale per component.
        let comp = (v as f64) * (nanos as f64) + (frac as f64) * (nanos as f64) / frac_scale;
        total = total.checked_add(comp as u128).ok_or(())?;
        if total > i64::MAX as u128 {
            return Err(());
        }
    }
    let n = total as i64;
    Ok(if neg { -n } else { n })
}

/// `runTail` prints the rooms as they happen until `cancel` fires (Ctrl+C, exit 0): GET /v1/tail
/// with the token, one line per room message, "15:04 bob: text" in local time, "15:04 #team bob: text"
/// for a room other than #all, "15:04 owl@spoke1: text" for a line from another machine. `--since`
/// first prints the kept lines of that long ago; `--room` shows one room only. `--screen` shows a
/// full-screen view; `--human` an attention digest. Returns the process exit code.
pub(super) async fn run_tail(
    cancel: &CancellationToken,
    args: &[String],
    getenv: &dyn Fn(&str) -> String,
    out: &mut dyn Write,
    err_out: &mut dyn Write,
    tty: bool,
) -> i32 {
    let o = match parse_args(args) {
        Ok(o) => o,
        Err(()) => {
            let _ = writeln!(err_out, "{USAGE}");
            return 2;
        }
    };
    let (quiet, quiet_ok) = human::parse_quiet_hours(&o.quiet);
    if o.extra
        || o.since_ns < 0
        || (!o.room.is_empty() && !core::valid_room(&o.room))
        || (o.screen && o.human)
        || !quiet_ok
        || o.digest_ns < 0
        || (!o.human && (o.digest_ns != 0 || !o.quiet.is_empty()))
    {
        let _ = writeln!(err_out, "{USAGE}");
        return 2;
    }
    let mut room = core::room_key(&o.room);
    let mut since_ns = o.since_ns;
    if o.human && since_ns == 0 {
        since_ns = screen::SCREEN_SINCE_NS;
    }
    if o.screen && room.is_empty() {
        room = ALL_ROOM.to_owned();
    }
    let mut terminal = false;
    if o.screen {
        // A terminal is what answers a size query: /dev/null is a character device too.
        if !tty || term::term_size().is_none() {
            let _ = writeln!(err_out, "not a terminal");
            return 2;
        }
        term::enable_vt();
        terminal = true;
        if since_ns == 0 {
            since_ns = screen::SCREEN_SINCE_NS;
        }
    }
    let mut t = match tail_target(getenv) {
        Ok(t) => t,
        Err(_) => {
            if cancel.is_cancelled() {
                return 0;
            }
            let _ = writeln!(err_out, "mairc daemon unavailable");
            return 1;
        }
    };
    t.room = room;
    let resp = match open_tail(&t, since_ns).await {
        Ok(r) => r,
        Err(_) => {
            if cancel.is_cancelled() {
                return 0;
            }
            let _ = writeln!(err_out, "mairc daemon unavailable");
            return 1;
        }
    };
    match resp.status().as_u16() {
        200 => {}
        403 => {
            let _ = writeln!(err_out, "hub only");
            return 1;
        }
        n => {
            let _ = writeln!(err_out, "daemon answered {n}");
            return 1;
        }
    }
    // A body read error ends the stream, like bufio.Scanner stopping; unfold turns it into the end.
    let bytes = Box::pin(resp.bytes_stream());
    let body = stream::unfold(bytes, |mut s| async move {
        let item = s.next().await;
        match item {
            Some(Ok(chunk)) => Some((chunk, s)),
            Some(Err(_)) | None => None,
        }
    });
    if o.human {
        human::run_human(cancel, out, tty, body, &t, o.digest_ns, quiet).await;
        if cancel.is_cancelled() {
            return 0;
        }
        let _ = writeln!(err_out, "mairc daemon stopped");
        return 1;
    }
    if terminal {
        let stopped = screen::run_screen(cancel, getenv, &t, body, out).await;
        if !stopped {
            return 0;
        }
        let _ = writeln!(err_out, "mairc daemon stopped");
        return 1;
    }
    let mut lines = Lines::new(body);
    loop {
        let raw = tokio::select! {
            r = lines.next_line() => r,
            _ = cancel.cancelled() => return 0,
        };
        let Some(raw) = raw else { break };
        if let Some(line) = tail_line(&raw, &t.here, &t.room) {
            let _ = writeln!(out, "{line}");
        }
    }
    if cancel.is_cancelled() {
        return 0;
    }
    let _ = writeln!(err_out, "mairc daemon stopped");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_line_formats() {
        // The body cases of Go's TestTail: local HH:MM, "sender@machine" for another machine,
        // "#room " for a room other than #all and other than the one tailed.
        let at = 1_735_689_600_000i64;
        let hhmm = core::local_hhmm(at);
        let msg = |extra: &str| {
            format!(r#"{{"at_ms":{at},{extra}"sender":"S","machine":"M","body":"B"}}"#)
        };
        // No room field: no prefix.
        let raw = msg("");
        let got = tail_line(raw.as_bytes(), "here", "").unwrap();
        assert_eq!(got, format!("{hhmm} S@M: B"));
        // "all" gets no prefix either, whatever room is tailed.
        let raw = msg(r#""room":"all","#);
        assert_eq!(
            tail_line(raw.as_bytes(), "here", "").unwrap(),
            format!("{hhmm} S@M: B")
        );
        assert_eq!(
            tail_line(raw.as_bytes(), "here", "team").unwrap(),
            format!("{hhmm} S@M: B")
        );
        // Another room is named, unless it is the room being tailed.
        let raw = msg(r#""room":"team","#);
        assert_eq!(
            tail_line(raw.as_bytes(), "here", "").unwrap(),
            format!("{hhmm} #team S@M: B")
        );
        assert_eq!(
            tail_line(raw.as_bytes(), "here", "team").unwrap(),
            format!("{hhmm} S@M: B")
        );
        // A machine equal to this one, or none, gets no "@machine".
        let raw = msg(r#""room":"all","#).replace("\"machine\":\"M\"", "\"machine\":\"here\"");
        assert_eq!(
            tail_line(raw.as_bytes(), "here", "").unwrap(),
            format!("{hhmm} S: B")
        );
        let raw = msg(r#""room":"all","#).replace(r#","machine":"M""#, "");
        assert_eq!(
            tail_line(raw.as_bytes(), "here", "").unwrap(),
            format!("{hhmm} S: B")
        );
        // A line that does not decode is skipped.
        assert!(tail_line(b"not json", "here", "all").is_none());
    }

    #[tokio::test]
    async fn lines_scan() {
        use futures_util::stream;
        // Chunks may split a line; \r\n loses its \r; a final line without \n is returned.
        let chunks: Vec<Vec<u8>> = vec![b"one\r\n tw".to_vec(), b"o\nthree".to_vec()];
        let mut lines = Lines::new(stream::iter(chunks));
        assert_eq!(lines.next_line().await.as_deref(), Some(&b"one"[..]));
        assert_eq!(lines.next_line().await.as_deref(), Some(&b" two"[..]));
        assert_eq!(lines.next_line().await.as_deref(), Some(&b"three"[..]));
        assert!(lines.next_line().await.is_none());
        // A line over 64 KiB ends the stream like bufio.Scanner's ErrTooLong.
        let big = vec![b'x'; 64 * 1024 + 1];
        let mut lines = Lines::new(stream::iter(vec![big]));
        assert!(lines.next_line().await.is_none());
        // Empty input ends at once.
        let mut lines = Lines::new(stream::iter(Vec::<Vec<u8>>::new()));
        assert!(lines.next_line().await.is_none());
    }

    #[test]
    fn parse_duration_cases() {
        assert_eq!(parse_duration("30s"), Ok(30_000_000_000));
        assert_eq!(parse_duration("1.5h"), Ok(5_400_000_000_000));
        assert_eq!(parse_duration("2m"), Ok(120_000_000_000));
        assert_eq!(parse_duration("500ms"), Ok(500_000_000));
        assert_eq!(parse_duration("1h30m"), Ok(5_400_000_000_000));
        assert!(parse_duration("").is_err());
        assert!(parse_duration("x").is_err());
        // Go's ParseDuration accepts a sign; run_tail's validation refuses it.
        assert_eq!(parse_duration("-1s"), Ok(-1_000_000_000));
        // Go-verified edges: a leading or empty fraction is fine, a bare "." is not, and there is
        // no exponent notation; the unit must be one of ns/us/µs/μs/ms/s/m/h, case-sensitive.
        assert_eq!(parse_duration(".5s"), Ok(500_000_000));
        assert_eq!(parse_duration("5.s"), Ok(5_000_000_000));
        assert_eq!(parse_duration("1.s"), Ok(1_000_000_000));
        assert_eq!(parse_duration("1.h"), Ok(3_600_000_000_000));
        assert_eq!(parse_duration("+1h"), Ok(3_600_000_000_000));
        assert_eq!(parse_duration("."), Err(()));
        assert_eq!(parse_duration(".e"), Err(()));
        assert_eq!(parse_duration("1e3s"), Err(()));
        assert_eq!(parse_duration("1H"), Err(()));
        assert_eq!(parse_duration("0.5"), Err(()));
        assert_eq!(parse_duration("00"), Err(()));
        assert_eq!(parse_duration("1 s"), Err(()));
        assert_eq!(parse_duration(" 1s"), Err(()));
        assert_eq!(parse_duration("1s "), Err(()));
        assert_eq!(parse_duration("999999999999h"), Err(()));
        // i64::MAX nanoseconds is the largest duration Go accepts.
        assert_eq!(parse_duration("2562047h47m16.854775807s"), Ok(i64::MAX));
        assert_eq!(parse_duration("2562047h47m16.854775808s"), Err(()));
    }

    #[test]
    fn parse_args_cases() {
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let o = parse_args(&args(&["--since", "5m", "--room", "#docs"])).unwrap();
        assert_eq!(o.since_ns, 300_000_000_000);
        assert_eq!(o.room, "#docs");
        assert!(parse_args(&args(&["--since"])).is_err());
        assert!(parse_args(&args(&["--bogus"])).is_err());
        assert!(parse_args(&args(&["--human", "--digest"])).is_err());
        // Flag conflicts and value rules are run_tail's validation, not the parser's.
        let o = parse_args(&args(&["--screen", "--human"])).unwrap();
        assert!(o.screen && o.human);
        let o = parse_args(&args(&["--digest", "1m"])).unwrap();
        assert_eq!(o.digest_ns, 60_000_000_000);
        let o = parse_args(&args(&["--human", "--quiet", "22:00-07:00"])).unwrap();
        assert_eq!(o.quiet, "22:00-07:00");
        let o = parse_args(&args(&["--screen=false", "--human=true"])).unwrap();
        assert!(!o.screen && o.human);
        assert!(parse_args(&args(&["pos"])).unwrap().extra);
        // flag pkg forms: "--x=v", "-x v" and "-x=v" all work; "--" ends the flags.
        let o = parse_args(&args(&["--since=5m"])).unwrap();
        assert_eq!(o.since_ns, 300_000_000_000);
        let o = parse_args(&args(&["-since", "5m"])).unwrap();
        assert_eq!(o.since_ns, 300_000_000_000);
        let o = parse_args(&args(&["-human=FALSE"])).unwrap();
        assert!(!o.human);
        assert!(parse_args(&args(&["--human=foo"])).is_err());
        assert!(parse_args(&args(&["--", "--bogus"])).unwrap().extra);
        assert!(parse_args(&args(&["-"])).unwrap().extra);
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use std::fs;
    use std::io;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_util::sync::CancellationToken;

    fn no_env(_: &str) -> String {
        String::new()
    }

    /// Go's TestTailScreenNotATerminal: --screen on a non-terminal stdout is refused with 2
    /// before the daemon is ever asked.
    #[tokio::test]
    async fn tail_screen_not_a_terminal() {
        let cancel = CancellationToken::new();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = run_tail(
            &cancel,
            &["--screen".to_string()],
            &no_env,
            &mut out,
            &mut err,
            false,
        )
        .await;
        assert_eq!(code, 2);
        assert!(out.is_empty());
        assert_eq!(String::from_utf8(err).unwrap(), "not a terminal\n");
    }

    /// A writer that reports its first write, like Go's lineSignal, so the test can cancel once
    /// the first tail line was printed while the daemon still holds the stream open.
    struct LineSignal {
        buf: Vec<u8>,
        tx: Option<tokio::sync::oneshot::Sender<()>>,
    }
    impl io::Write for LineSignal {
        fn write(&mut self, p: &[u8]) -> io::Result<usize> {
            if self.buf.is_empty()
                && let Some(tx) = self.tx.take()
            {
                let _ = tx.send(());
            }
            std::io::Write::write(&mut self.buf, p)
        }
        fn flush(&mut self) -> io::Result<()> {
            std::io::Write::flush(&mut self.buf)
        }
    }

    /// Reads one HTTP request head and answers with `respond`, then holds the socket open.
    /// Returns the request head once it was read.
    async fn fake_tail_once(
        body_line: Vec<u8>,
    ) -> (String, tokio::sync::oneshot::Receiver<String>) {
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
            let head_out = b"HTTP/1.1 200 OK\r\ncontent-type: application/x-ndjson\r\n\r\n";
            sock.write_all(head_out).await.unwrap();
            sock.write_all(&body_line).await.unwrap();
            sock.flush().await.unwrap();
            // Hold the stream open like the Go fakeDaemon's hold flag.
            std::future::pending::<()>().await;
        });
        (format!("127.0.0.1:{port}"), rx)
    }

    /// Go's TestTailInterrupted: Ctrl+C ends `mairc tail` with exit 0 and nothing on stderr,
    /// while the daemon still holds the stream open.
    #[tokio::test]
    async fn tail_interrupted() {
        let at = 1_735_689_600_000i64;
        let line = format!("{{\"id\":1,\"at_ms\":{at},\"sender\":\"bob\",\"body\":\"hi\"}}\n");
        let (addr, req_rx) = fake_tail_once(line.into_bytes()).await;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        fs::write(
            home.join("config.json"),
            format!("{{\"listen\":\"{addr}\"}}\n"),
        )
        .unwrap();
        fs::write(home.join("token"), "test-token\n").unwrap();
        let getenv = move |k: &str| {
            if k == "MAIRC_HOME" {
                home.display().to_string()
            } else {
                String::new()
            }
        };
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut out = LineSignal {
            buf: Vec::new(),
            tx: Some(tx),
        };
        let mut err = Vec::new();
        let cancel = CancellationToken::new();
        // run_tail's writers are not Send, so driver and tail share this task via join!.
        let run = run_tail(&cancel, &[], &getenv, &mut out, &mut err, false);
        let driver = async {
            // Wait for the first printed line, then cancel like Ctrl+C.
            tokio::time::timeout(std::time::Duration::from_secs(10), rx)
                .await
                .expect("first tail line was never printed")
                .unwrap();
            cancel.cancel();
        };
        let (code, ()) = tokio::join!(run, driver);
        assert_eq!(code, 0);
        assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
        assert!(
            String::from_utf8_lossy(&out.buf).ends_with(" bob: hi\n"),
            "{:?}",
            out.buf
        );
        let head = req_rx.await.unwrap();
        assert!(head.starts_with("GET /v1/tail"), "{head}");
    }
}
