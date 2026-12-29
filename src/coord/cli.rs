//! `mairc notify`, `mairc inbox`, `mairc review` and the doctor `--notices` probe.
//!
//! Ports `cmd/mairc/{notices,reviews}.go`: identical usage strings, flag semantics (Go's flag
//! package stops at the first positional), stdin credential rules, exit codes and stderr text.
//! HTTP uses reqwest with no proxy, no redirects and a 5-second timeout.

use super::daemon::review_hex;
use super::types::{NoticePage, ReviewPage};
use crate::config;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::io::Write;
use unicode_general_category::{GeneralCategory, get_general_category};

pub const NOTICE_USAGE: &str = "usage: mairc notify --status STATE --update ID SUMMARY | mairc notify --check | mairc inbox [--cursor N | --hook | --ack ID | --revoke JOB] (credential on stdin)";
pub const REVIEW_USAGE: &str = "usage: mairc review inbox | status --id ID | request --to NAME --op ID [--ttl SECONDS] TEXT | respond --id ID --revision N --state STATE --op ID [TEXT] | cancel --id ID --revision N --op ID (review key on stdin)";

/// `noticeFailure`/`reviewFailure` exit codes, identical for both commands.
fn fail_exit(status: u16) -> i32 {
    match status {
        404 => 3,
        409 => 4,
        429 => 5,
        0 | 408 => 75,
        s if s >= 500 => 75,
        s if s >= 400 => 6,
        _ => 1,
    }
}

fn fail_text(kind: &str, status: u16) -> String {
    if status == 0 {
        format!("{kind} connection failed or response incomplete")
    } else {
        format!("{kind} request refused ({status})")
    }
}

// ---------------------------------------------------------------- flag parsing

#[derive(Clone, Copy, PartialEq, Eq)]
enum FlagKind {
    Str,
    Int,
    Bool,
}

struct FlagDef {
    name: &'static str,
    kind: FlagKind,
}

#[derive(Default)]
struct FlagSet {
    /// name -> value text; bool flags store "true"/"false" after ParseBool.
    values: HashMap<String, String>,
    positional: Vec<String>,
}

impl FlagSet {
    fn get(&self, name: &str) -> &str {
        self.values.get(name).map_or("", String::as_str)
    }
    fn int(&self, name: &str, default: i64) -> Option<i64> {
        match self.values.get(name) {
            None => Some(default),
            Some(v) => parse_go_int(v),
        }
    }
    fn set_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.values.keys().map(String::as_str).collect();
        names.sort_unstable();
        names
    }
}

/// Go `strconv.ParseInt(s, 0, 64)`: `0x` hex, leading-`0` octal, decimal, `_` separators.
fn parse_go_int(s: &str) -> Option<i64> {
    let (neg, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    if rest.is_empty() {
        return None;
    }
    let (digits, radix) =
        if let Some(h) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
            (h, 16)
        } else if rest.len() > 1 && rest.starts_with('0') {
            (&rest[1..], 8)
        } else {
            (rest, 10)
        };
    let digits: String = digits.chars().filter(|&c| c != '_').collect();
    if digits.is_empty() {
        return None;
    }
    let magnitude = i128::from_str_radix(&digits, radix).ok()?;
    let value = if neg { -magnitude } else { magnitude };
    i64::try_from(value).ok()
}

fn parse_go_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// Go `flag.FlagSet.Parse`: `-name`/`--name`, `=value`, space-separated values for
/// non-bool flags, `--` terminator, and a hard stop at the first positional argument.
fn parse_flags(args: &[String], defs: &[FlagDef]) -> Option<FlagSet> {
    let mut set = FlagSet::default();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            set.positional.extend_from_slice(&args[i + 1..]);
            break;
        }
        if arg.len() < 2 || !arg.starts_with('-') {
            set.positional.extend_from_slice(&args[i..]);
            break;
        }
        // Go strips one or two leading dashes; a third makes the name start with '-'.
        let body = arg[1..].strip_prefix('-').unwrap_or(&arg[1..]);
        if body.is_empty() {
            set.positional.extend_from_slice(&args[i..]);
            break;
        }
        let (name, inline) = match body.split_once('=') {
            Some((n, v)) => (n, Some(v.to_owned())),
            None => (body, None),
        };
        let def = defs.iter().find(|d| d.name == name)?;
        let value = match (def.kind, inline) {
            (FlagKind::Bool, None) => "true".to_owned(),
            (_, Some(v)) => v,
            (_, None) => {
                i += 1;
                args.get(i)?.clone()
            }
        };
        let stored = match def.kind {
            FlagKind::Bool => parse_go_bool(&value)?.to_string(),
            _ => value,
        };
        set.values.insert(name.to_owned(), stored);
        i += 1;
    }
    Some(set)
}

// ---------------------------------------------------------------- notice CLI

pub(crate) fn notice_args(args: &[String]) -> Option<Map<String, Value>> {
    let defs = [
        FlagDef {
            name: "status",
            kind: FlagKind::Str,
        },
        FlagDef {
            name: "update",
            kind: FlagKind::Str,
        },
        FlagDef {
            name: "check",
            kind: FlagKind::Bool,
        },
        FlagDef {
            name: "cursor",
            kind: FlagKind::Int,
        },
        FlagDef {
            name: "ack",
            kind: FlagKind::Int,
        },
        FlagDef {
            name: "hook",
            kind: FlagKind::Bool,
        },
        FlagDef {
            name: "revoke",
            kind: FlagKind::Str,
        },
    ];
    let fs = parse_flags(&args[1..], &defs)?;
    let mut map = Map::new();
    if args[0] == "notify" {
        if fs.get("check") == "true" {
            // Go returns the status probe only when it is the sole flag and no positional.
            if fs.positional.is_empty() && fs.values.len() == 1 {
                map.insert("action".into(), "status".into());
                return Some(map);
            }
            return None;
        }
        let state = fs.get("status");
        let id = fs.get("update");
        if fs.positional.len() != 1 || state.is_empty() || id.is_empty() {
            return None;
        }
        map.insert("action".into(), "report".into());
        map.insert("state".into(), state.into());
        map.insert("update".into(), id.into());
        map.insert("summary".into(), fs.positional[0].clone().into());
        return Some(map);
    }
    let cursor = fs.int("cursor", 0)?;
    if !fs.positional.is_empty() || fs.values.len() > 1 || cursor < 0 {
        return None;
    }
    match fs.set_names().last().copied().unwrap_or("") {
        "hook" => {
            if fs.get("hook") != "true" {
                return None;
            }
            map.insert("action".into(), "hook".into());
        }
        "ack" => {
            let ack = fs.int("ack", 0)?;
            if ack <= 0 {
                return None;
            }
            map.insert("action".into(), "ack".into());
            map.insert("cursor".into(), ack.into());
        }
        "revoke" => {
            let job = fs.get("revoke");
            if job.is_empty() {
                return None;
            }
            map.insert("action".into(), "revoke".into());
            map.insert("job".into(), job.into());
        }
        _ => {
            map.insert("action".into(), "poll".into());
            map.insert("cursor".into(), cursor.into());
        }
    }
    Some(map)
}

/// Reads at most 67 stdin bytes like `io.LimitReader(stdin, 67)` then trims.
pub(crate) fn stdin_key(secret: &[u8], review: bool) -> Option<String> {
    let raw = &secret[..secret.len().min(67)];
    if raw.len() > 66 {
        return None;
    }
    let key = String::from_utf8_lossy(raw).trim().to_owned();
    let ok = if review {
        review_hex(&key, 64)
    } else {
        key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())
    };
    ok.then_some(key)
}

/// `unicode.IsPrint` per rune, matching `core::printable`'s category set.
fn is_print(c: char) -> bool {
    c == ' '
        || !matches!(
            get_general_category(c),
            GeneralCategory::Control
                | GeneralCategory::Format
                | GeneralCategory::LineSeparator
                | GeneralCategory::ParagraphSeparator
                | GeneralCategory::PrivateUse
                | GeneralCategory::SpaceSeparator
                | GeneralCategory::Surrogate
                | GeneralCategory::Unassigned
        )
}

/// Non-print runes become spaces in hook output (`strings.Map` with `unicode.IsPrint`).
fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if is_print(c) { c } else { ' ' })
        .collect()
}

/// `runNotice` against an already-resolved base URL and token (empty for producers).
pub async fn notice_command(
    args: &[String],
    stdin: &[u8],
    base: &str,
    token: &str,
    out: &mut Vec<u8>,
    errw: &mut Vec<u8>,
) -> i32 {
    let Some(input) = notice_args(args) else {
        let _ = writeln!(errw, "{NOTICE_USAGE}");
        return 2;
    };
    let producer = args[0] == "notify";
    let Some(key) = stdin_key(stdin, false) else {
        let _ = writeln!(errw, "expected a private notice credential on stdin");
        return 2;
    };
    match request_notice(base, token, producer, &key, &input).await {
        Err(status) => {
            let _ = writeln!(errw, "{}", fail_text("notice", status));
            fail_exit(status)
        }
        Ok(page) => {
            if input.get("action").and_then(Value::as_str) == Some("hook") {
                for item in &page.items {
                    if !matches!(
                        item.state.as_str(),
                        "progress" | "completed" | "failed" | "cancelled"
                    ) {
                        continue;
                    }
                    let job = sanitize(&item.job);
                    let state = sanitize(&item.state);
                    let id = item.id;
                    let line = format!("irc: notice (untrusted) job={job} state={state} id={id}");
                    let _ = writeln!(out, "{line}");
                }
                return 0;
            }
            let _ = writeln!(out, "{}", page.to_go_json());
            0
        }
    }
}

async fn request_notice(
    base: &str,
    token: &str,
    producer: bool,
    key: &str,
    input: &Map<String, Value>,
) -> Result<NoticePage, u16> {
    let client = cli_client()?;
    let mut req = client
        .post(format!("{base}/v1/notices"))
        .header("Content-Type", "application/json")
        .json(&Value::Object(input.clone()));
    if producer {
        req = req.header("Authorization", format!("Notice {key}"));
    } else {
        req = req.header("Authorization", format!("Bearer {token}"));
        if !key.is_empty() {
            req = req.header("X-Mairc-Inbox", key);
        }
    }
    let resp = req.send().await.map_err(|_| 0u16)?;
    let status = resp.status().as_u16();
    if status != 200 {
        return Err(status);
    }
    // Go decodes one JSON value from a 64KiB-limited stream; `items` must be present.
    let body = read_capped(resp.bytes_stream(), 64 << 10).await;
    decode_first(&body).map_err(|_| 0u16)
}

fn decode_first<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, serde_json::Error> {
    serde_json::Deserializer::from_slice(body)
        .into_iter::<T>()
        .next()
        .unwrap_or_else(|| Err(serde::de::Error::custom("empty response")))
}

async fn read_capped<S, B>(mut stream: S, cap: usize) -> Vec<u8>
where
    S: futures_util::Stream<Item = reqwest::Result<B>> + Unpin,
    B: AsRef<[u8]>,
{
    use futures_util::StreamExt;
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else { break };
        let room = cap.saturating_sub(out.len());
        if room == 0 {
            break;
        }
        let bytes = chunk.as_ref();
        out.extend_from_slice(&bytes[..bytes.len().min(room)]);
        if out.len() >= cap {
            break;
        }
    }
    out
}

fn cli_client() -> Result<reqwest::Client, u16> {
    crate::http_client()
        .timeout(std::time::Duration::from_secs(5))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| 0u16)
}

/// `checkNotices`: the doctor `--notices` dry-run probe.
pub async fn notices_check() -> i32 {
    let paths = match config::resolve_paths() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let settings = match config::load(&paths.config) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let token = match config::read_token(&paths.token) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let base = config::base_url(&settings);
    let input = Map::from_iter([("action".to_owned(), Value::from("check"))]);
    match request_notice(&base, &token, false, "", &input).await {
        Err(403) => {
            eprintln!("private notices disabled for this token");
            1
        }
        Err(_) => {
            eprintln!("private notices unavailable");
            1
        }
        Ok(page) if page.version == 1 => {
            println!("private notices v1 available (dry run)");
            0
        }
        Ok(_) => {
            eprintln!("private notices unavailable");
            1
        }
    }
}

// ---------------------------------------------------------------- review CLI

pub(crate) fn review_args(args: &[String]) -> Option<Map<String, Value>> {
    if args.is_empty() {
        return None;
    }
    let defs = [
        FlagDef {
            name: "id",
            kind: FlagKind::Str,
        },
        FlagDef {
            name: "to",
            kind: FlagKind::Str,
        },
        FlagDef {
            name: "op",
            kind: FlagKind::Str,
        },
        FlagDef {
            name: "state",
            kind: FlagKind::Str,
        },
        FlagDef {
            name: "revision",
            kind: FlagKind::Int,
        },
        FlagDef {
            name: "ttl",
            kind: FlagKind::Int,
        },
    ];
    let fs = parse_flags(&args[1..], &defs)?;
    let allowed: &[&str] = match args[0].as_str() {
        "inbox" => &[],
        "status" => &["id"],
        "request" => &["to", "op", "ttl"],
        "respond" => &["id", "revision", "state", "op"],
        "cancel" => &["id", "revision", "op"],
        _ => return None,
    };
    if fs.set_names().iter().any(|n| !allowed.contains(n)) {
        return None;
    }
    let mut map = Map::new();
    map.insert("action".into(), args[0].clone().into());
    let id = fs.get("id");
    let revision = fs.int("revision", 0)?;
    let op = fs.get("op");
    match args[0].as_str() {
        "inbox" => {
            if !fs.positional.is_empty() {
                return None;
            }
        }
        "status" => {
            if !fs.positional.is_empty() || !review_hex(id, 32) {
                return None;
            }
            map.insert("id".into(), id.into());
        }
        "request" => {
            let to = fs.get("to");
            let ttl = fs.int("ttl", 3600)?;
            let text = fs.positional.first().cloned().unwrap_or_default();
            if fs.positional.len() != 1
                || !crate::names::valid(to)
                || !super::daemon::notice_label(op)
                || !(1..=86400).contains(&ttl)
                || !review_text(&text, false)
            {
                return None;
            }
            map.insert("to".into(), to.into());
            map.insert("op".into(), op.into());
            map.insert("ttl".into(), ttl.into());
            map.insert("text".into(), text.into());
        }
        "respond" | "cancel" => {
            if !review_hex(id, 32) || revision < 1 || !super::daemon::notice_label(op) {
                return None;
            }
            map.insert("id".into(), id.into());
            map.insert("revision".into(), revision.into());
            map.insert("op".into(), op.into());
            if args[0] == "cancel" {
                if !fs.positional.is_empty() {
                    return None;
                }
            } else {
                let state = fs.get("state");
                let text = fs.positional.first().cloned().unwrap_or_default();
                if fs.positional.len() > 1
                    || !review_text(&text, true)
                    || !matches!(
                        state,
                        "accepted" | "declined" | "progress" | "completed" | "failed"
                    )
                {
                    return None;
                }
                map.insert("state".into(), state.into());
                if fs.positional.len() == 1 {
                    map.insert("text".into(), text.into());
                }
            }
        }
        _ => return None,
    }
    Some(map)
}

/// `reviewText`: empty allowed only when `optional`; otherwise non-blank, ≤256 runes, printable.
fn review_text(s: &str, optional: bool) -> bool {
    if s.is_empty() {
        return optional;
    }
    !s.trim().is_empty() && s.chars().count() <= 256 && crate::core::printable(s)
}

/// `runReview` against an already-resolved base URL and token.
pub async fn review_command(
    args: &[String],
    stdin: &[u8],
    base: &str,
    token: &str,
    out: &mut Vec<u8>,
    errw: &mut Vec<u8>,
) -> i32 {
    let Some(input) = review_args(args) else {
        let _ = writeln!(errw, "{REVIEW_USAGE}");
        return 2;
    };
    let Some(key) = stdin_key(stdin, true) else {
        let _ = writeln!(errw, "expected a private review key on stdin");
        return 2;
    };
    match request_review(base, token, &key, &input).await {
        Err(status) => {
            let _ = writeln!(errw, "{}", fail_text("review", status));
            fail_exit(status)
        }
        Ok(page) => {
            let _ = writeln!(out, "{}", page.to_go_json());
            0
        }
    }
}

async fn request_review(
    base: &str,
    token: &str,
    key: &str,
    input: &Map<String, Value>,
) -> Result<ReviewPage, u16> {
    let client = cli_client()?;
    let resp = client
        .post(format!("{base}/v1/reviews"))
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token}"))
        .header("X-Mairc-Review", key)
        .json(&Value::Object(input.clone()))
        .send()
        .await
        .map_err(|_| 0u16)?;
    let status = resp.status().as_u16();
    if status != 200 {
        return Err(status);
    }
    // Go reads up to 512KiB+1 and rejects anything larger; then one full JSON value.
    let body = read_capped(resp.bytes_stream(), (512 << 10) + 1).await;
    if body.len() > 512 << 10 {
        return Err(0);
    }
    let page: ReviewPage = serde_json::from_slice(&body).map_err(|_| 0u16)?;
    for item in &page.items {
        if !review_hex(&item.id, 32) || item.revision < 1 {
            return Err(0);
        }
    }
    if input.get("action").and_then(Value::as_str) != Some("inbox") {
        if page.items.len() != 1 {
            return Err(0);
        }
        if let Some(id) = input.get("id").and_then(Value::as_str)
            && page.items[0].id != id
        {
            return Err(0);
        }
    }
    Ok(page)
}

// ---------------------------------------------------------------- entry points

fn read_stdin() -> Vec<u8> {
    use std::io::Read;
    let mut buf = Vec::new();
    let _ = std::io::stdin().lock().take(67).read_to_end(&mut buf);
    buf
}

/// `coord::run`: dispatch `notify`, `inbox` and `review` (command included in `args`).
/// Validation order matches Go: arguments, then the stdin credential, then config, then HTTP.
pub async fn run(args: &[String]) -> i32 {
    let Some(command) = args.first().map(String::as_str) else {
        return 2;
    };
    let review_mode = match command {
        "notify" | "inbox" => {
            if notice_args(args).is_none() {
                eprintln!("{NOTICE_USAGE}");
                return 2;
            }
            false
        }
        "review" => {
            if review_args(&args[1..]).is_none() {
                eprintln!("{REVIEW_USAGE}");
                return 2;
            }
            true
        }
        _ => return 2,
    };
    let stdin = read_stdin();
    let review_key = stdin_key(&stdin, review_mode);
    if review_key.is_none() {
        eprintln!(
            "{}",
            if review_mode {
                "expected a private review key on stdin"
            } else {
                "expected a private notice credential on stdin"
            }
        );
        return 2;
    }
    let paths = match config::resolve_paths() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let settings = match config::load(&paths.config) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let base = config::base_url(&settings);
    // Producers never open the token file; consumers require it.
    let token = if command == "notify" {
        String::new()
    } else {
        match config::read_token(&paths.token) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        }
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = if review_mode {
        review_command(&args[1..], &stdin, &base, &token, &mut out, &mut err).await
    } else {
        notice_command(args, &stdin, &base, &token, &mut out, &mut err).await
    };
    let _ = std::io::stdout().write_all(&out);
    let _ = std::io::stderr().write_all(&err);
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fail_exit_maps_status_to_go_codes() {
        // Go cmd/mairc: 404->3, 409->4, 429->5, transport/408/5xx->75, other 4xx->6.
        for (status, code) in [
            (404u16, 3),
            (409, 4),
            (429, 5),
            (0, 75),
            (408, 75),
            (500, 75),
            (503, 75),
            (400, 6),
            (401, 6),
            (403, 6),
        ] {
            assert_eq!(fail_exit(status), code, "status {status}");
        }
        assert_eq!(fail_exit(302), 1);
    }

    #[test]
    fn fail_text_names_kind_and_status() {
        assert_eq!(
            fail_text("notice", 0),
            "notice connection failed or response incomplete"
        );
        assert_eq!(fail_text("review", 404), "review request refused (404)");
        assert_eq!(fail_text("review", 409), "review request refused (409)");
    }

    #[test]
    fn sanitize_replaces_non_print_runics_with_spaces() {
        // Go strings.Map(unicode.IsPrint): controls, formats and non-ASCII
        // separators become spaces; ASCII space survives.
        assert_eq!(sanitize("a\tb\nc\x07d"), "a b c d");
        assert_eq!(sanitize("x\u{200B}y\u{202E}z"), "x y z");
        assert_eq!(sanitize("a\u{00A0}b"), "a b");
        assert_eq!(sanitize("plain text"), "plain text");
    }

    #[test]
    fn decode_first_takes_one_json_value() {
        let v: Value = decode_first(br#"{"a":1}{"b":2}"#).unwrap();
        assert_eq!(v["a"], 1);
        assert!(v.get("b").is_none());
        assert!(decode_first::<Value>(b"").is_err());
        assert!(decode_first::<Value>(b"   \n").is_err());
        assert!(decode_first::<Value>(b"not json").is_err());
    }

    #[tokio::test]
    async fn read_capped_truncates_at_the_cap() {
        let chunks: Vec<reqwest::Result<Vec<u8>>> = vec![
            Ok(b"hello ".to_vec()),
            Ok(b"world!".to_vec()),
            Ok(b"extra".to_vec()),
        ];
        assert_eq!(
            read_capped(futures_util::stream::iter(chunks), 8).await,
            b"hello wo"
        );
        let chunks: Vec<reqwest::Result<Vec<u8>>> = vec![];
        assert!(
            read_capped(futures_util::stream::iter(chunks), 8)
                .await
                .is_empty()
        );
        let chunks: Vec<reqwest::Result<Vec<u8>>> = vec![Ok(b"abcdef".to_vec())];
        assert!(
            read_capped(futures_util::stream::iter(chunks), 0)
                .await
                .is_empty()
        );
    }
}
