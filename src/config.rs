//! Resolve the mairc home, load settings and validate changes before persisting them.
//! Paths follow the host OS. Machine credentials and role policies live beside the hub token.

pub(crate) mod federation;
pub(crate) mod policy;
pub(crate) mod tokens;

pub(crate) use policy::load_policy;
pub(crate) use tokens::{
    MODE_FULL, MODE_PM, MODE_READ, Use, add_machine, keep_previous, load_machines, load_used,
    machines_path, new_token, parse_mode, revoke_machine, save_used, set_mode, used_path,
    valid_machine, write_token,
};

use crate::core::Settings;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

/// The files of one mairc installation.
#[derive(Clone, Debug, Default)]
pub(crate) struct Paths {
    pub home: PathBuf,
    pub config: PathBuf,
    pub db: PathBuf,
    pub token: PathBuf,
    pub log: PathBuf,
    pub pid: PathBuf,
}

/// The GOOS name the per-OS directory rules key on; every non-macOS, non-Windows host takes the Linux rules.
const GOOS: &str = if cfg!(target_os = "macos") {
    "darwin"
} else if cfg!(target_os = "windows") {
    "windows"
} else {
    "linux"
};

/// Returns the paths under `$MAIRC_HOME`, else the per-OS data directory of `data_home`.
pub(crate) fn resolve_paths() -> Result<Paths, String> {
    resolve_paths_env(&|k| env::var(k).unwrap_or_default())
}

/// `resolve_paths` with the environment injectable, for the commands and tests.
pub(crate) fn resolve_paths_env(getenv: &dyn Fn(&str) -> String) -> Result<Paths, String> {
    resolve(GOOS, getenv, &user_config_dir, &user_home_dir)
}

/// `resolve_paths` with the OS name and the two directory lookups injected, so every rule is testable on any
/// host. `MAIRC_HOME` wins on every OS.
fn resolve(
    goos: &str,
    getenv: &dyn Fn(&str) -> String,
    user_config_dir: &dyn Fn() -> Result<String, String>,
    user_home_dir: &dyn Fn() -> Result<String, String>,
) -> Result<Paths, String> {
    let home = match getenv("MAIRC_HOME") {
        h if !h.is_empty() => PathBuf::from(h),
        _ => data_home(goos, getenv, user_config_dir, user_home_dir)?,
    };
    Ok(Paths {
        config: clean(&home.join("config.json")),
        db: clean(&home.join("mairc.db")),
        token: clean(&home.join("token")),
        log: clean(&home.join("daemon.log")),
        pid: clean(&home.join("daemon.pid")),
        home,
    })
}

/// The mairc directory on `goos`: `~/Library/Application Support/mairc` on macOS, `%LOCALAPPDATA%\mairc` on
/// Windows, and `$XDG_DATA_HOME/mairc` else `$HOME/.local/share/mairc` everywhere else.
fn data_home(
    goos: &str,
    getenv: &dyn Fn(&str) -> String,
    user_config_dir: &dyn Fn() -> Result<String, String>,
    user_home_dir: &dyn Fn() -> Result<String, String>,
) -> Result<PathBuf, String> {
    match goos {
        "darwin" => {
            if let Ok(dir) = user_config_dir()
                && !dir.is_empty()
            {
                return Ok(clean(&Path::new(&dir).join("mairc")));
            }
            if let Ok(home) = user_home_dir()
                && !home.is_empty()
            {
                return Ok(clean(
                    &Path::new(&home)
                        .join("Library")
                        .join("Application Support")
                        .join("mairc"),
                ));
            }
            Err("no home: set MAIRC_HOME or HOME".into())
        }
        "windows" => {
            let local = getenv("LOCALAPPDATA");
            if !local.is_empty() {
                return Ok(clean(&Path::new(&local).join("mairc")));
            }
            if let Ok(dir) = user_config_dir()
                && !dir.is_empty()
            {
                return Ok(clean(&Path::new(&dir).join("mairc")));
            }
            Err("no home: set MAIRC_HOME or LOCALAPPDATA".into())
        }
        _ => {
            if !getenv("XDG_DATA_HOME").is_empty() {
                return Ok(clean(&Path::new(&getenv("XDG_DATA_HOME")).join("mairc")));
            }
            if !getenv("HOME").is_empty() {
                return Ok(clean(
                    &Path::new(&getenv("HOME"))
                        .join(".local")
                        .join("share")
                        .join("mairc"),
                ));
            }
            Err("no home: set MAIRC_HOME, XDG_DATA_HOME or HOME".into())
        }
    }
}

/// `os.UserConfigDir`: the per-user configuration directory.
#[cfg(target_os = "macos")]
fn user_config_dir() -> Result<String, String> {
    user_home_dir().map(|h| {
        Path::new(&h)
            .join("Library")
            .join("Application Support")
            .to_string_lossy()
            .into_owned()
    })
}
#[cfg(target_os = "windows")]
fn user_config_dir() -> Result<String, String> {
    env::var("APPDATA").map_err(|_| "user: %AppData% is not defined".to_owned())
}
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn user_config_dir() -> Result<String, String> {
    match env::var("XDG_CONFIG_HOME") {
        Ok(dir) if !dir.is_empty() => Ok(dir),
        _ => user_home_dir().map(|h| Path::new(&h).join(".config").to_string_lossy().into_owned()),
    }
}

/// `os.UserHomeDir`: `$HOME` on Unix, `%USERPROFILE%` or `%HOMEDRIVE%%HOMEPATH%` on Windows.
#[cfg(not(target_os = "windows"))]
fn user_home_dir() -> Result<String, String> {
    env::var("HOME").map_err(|_| "user: $HOME is not defined".to_owned())
}
#[cfg(target_os = "windows")]
fn user_home_dir() -> Result<String, String> {
    if let Ok(home) = env::var("USERPROFILE")
        && !home.is_empty()
    {
        return Ok(home);
    }
    match (env::var("HOMEDRIVE"), env::var("HOMEPATH")) {
        (Ok(drive), Ok(path)) if !drive.is_empty() && !path.is_empty() => {
            Ok(format!("{drive}{path}"))
        }
        _ => Err("user: %USERPROFILE% is not defined".to_owned()),
    }
}

/// `filepath.Join` followed by `filepath.Clean`: joins the name and normalizes `.` and `..` lexically.
pub(crate) fn clean(path: &Path) -> PathBuf {
    let rooted = path.has_root();
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !rooted {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The sibling file `name` beside `path`, for the files that live next to the token.
pub(crate) fn sibling(path: &Path, name: &str) -> PathBuf {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    clean(&dir.join(name))
}

/// `io` error text in the style of Go's `*PathError` cause, for the messages users see.
pub(crate) fn path_err(op: &str, path: &Path, e: &io::Error) -> String {
    let text = match e.kind() {
        io::ErrorKind::NotFound => "no such file or directory".to_owned(),
        io::ErrorKind::PermissionDenied => "permission denied".to_owned(),
        io::ErrorKind::AlreadyExists => "file exists".to_owned(),
        io::ErrorKind::IsADirectory => "is a directory".to_owned(),
        io::ErrorKind::NotADirectory => "not a directory".to_owned(),
        _ => e.to_string(),
    };
    format!("{op} {}: {text}", path.display())
}

/// `os.IsNotExist` for the file readers: a missing file is an empty answer, not an error.
pub(crate) fn is_not_found(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound
}

/// `JSON null` means "no fields" to Go's `json.Unmarshal` into a map; serde refuses it, so it is checked first.
pub(crate) fn json_is_null(raw: &[u8]) -> bool {
    let start = raw.iter().position(|b| !b.is_ascii_whitespace());
    let Some(start) = start else {
        return false;
    };
    let end = raw.iter().rposition(|b| !b.is_ascii_whitespace()).unwrap() + 1;
    &raw[start..end] == b"null"
}

/// Creates Home with mode 0700 if missing.
pub(crate) fn ensure_home(p: &Paths) -> Result<(), String> {
    crate::create_dirs(&p.home, 0o700).map_err(|e| path_err("mkdir", &p.home, &e))
}

fn read_settings(path: &Path) -> io::Result<Vec<u8>> {
    #[cfg(windows)]
    if let Some(dir) = path.parent().filter(|p| crate::spoke::configured(p)) {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(io::ErrorKind::InvalidInput)?;
        return crate::windows_store::read_optional(&std::path::absolute(dir)?, name, 64 * 1024)?
            .ok_or_else(|| io::ErrorKind::NotFound.into());
    }
    fs::read(path)
}

/// Reads the settings file. A missing file returns the defaults and no error. Keys absent from the file keep
/// their defaults. An unknown key or an invalid value is an error naming the key.
pub(crate) fn load(path: &Path) -> Result<Settings, String> {
    let mut s = Settings::default();
    let raw = match read_settings(path) {
        Ok(raw) => raw,
        Err(e) if is_not_found(&e) => return Ok(s),
        Err(e) => return Err(path_err("read", path, &e)),
    };
    let fields: Map<String, Value> = if json_is_null(&raw) {
        Map::new()
    } else {
        serde_json::from_slice(&raw).map_err(|e| format!("config: {e}"))?
    };
    for (key, value) in &fields {
        if kind_of(key).is_none() {
            return Err(format!("unknown setting: {key}"));
        }
        set_json(&mut s, key, value)?;
    }
    validate(&s)?;
    Ok(s)
}

/// Writes the named keys of the settings as indented JSON in `keys()` order, atomically (temp file in the same
/// directory, fsync, rename), mode 0600. Only those keys are written: a key left out takes its default whenever
/// the file is loaded. Every value of `s` is validated first, written or not; a key that is not a setting is
/// "unknown setting: <key>".
pub(crate) fn save(path: &Path, s: &Settings, keys: &[&str]) -> Result<(), String> {
    validate(s)?;
    let body = encode(s, keys)?;
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    #[cfg(windows)]
    if crate::spoke::configured(dir) {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("unsafe or inaccessible private storage")?;
        let dir = std::path::absolute(dir).map_err(|_| "unsafe or inaccessible private storage")?;
        return crate::windows_store::replace(&dir, name, format!("{body}\n").as_bytes())
            .map_err(str::to_owned);
    }
    let mut attempt = 0u32;
    let (tmp, mut file) = loop {
        attempt += 1;
        let name = format!("config-{:016x}.tmp", rand::random::<u64>());
        let candidate = dir.join(name);
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&candidate) {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 100 => continue,
            Err(e) => return Err(path_err("open", dir, &e)),
        }
    };
    if let Err(e) = file.write_all(format!("{body}\n").as_bytes()) {
        let _ = fs::remove_file(&tmp);
        return Err(path_err("write", &tmp, &e));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600)) {
            let _ = fs::remove_file(&tmp);
            return Err(path_err("chmod", &tmp, &e));
        }
    }
    if let Err(e) = file.sync_all() {
        let _ = fs::remove_file(&tmp);
        return Err(path_err("sync", &tmp, &e));
    }
    drop(file);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(path_err("rename", &tmp, &e));
    }
    Ok(())
}

/// Renders the named keys of `s` as an indented JSON object in `keys()` order, without a final newline.
fn encode(s: &Settings, keys: &[&str]) -> Result<String, String> {
    let mut want = HashSet::with_capacity(keys.len());
    for key in keys {
        if kind_of(key).is_none() {
            return Err(format!("unknown setting: {key}"));
        }
        want.insert(*key);
    }
    let all = serde_json::to_value(s).map_err(|e| e.to_string())?;
    let values = all.as_object().ok_or("config: not an object")?;
    let mut body = String::from("{");
    for &key in KEYS {
        if !want.contains(key) {
            continue;
        }
        if body.len() > 1 {
            body.push(',');
        }
        body.push_str("\n  \"");
        body.push_str(key);
        body.push_str("\": ");
        body.push_str(&values[key].to_string());
    }
    if body.len() > 1 {
        body.push('\n');
    }
    body.push('}');
    Ok(body)
}

/// Returns the keys the settings file sets, in `keys()` order; none when it does not exist.
fn file_keys(path: &Path) -> Result<Vec<String>, String> {
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(e) if is_not_found(&e) => return Ok(Vec::new()),
        Err(e) => return Err(path_err("read", path, &e)),
    };
    let fields: Map<String, Value> = if json_is_null(&raw) {
        Map::new()
    } else {
        serde_json::from_slice(&raw).map_err(|e| format!("config: {e}"))?
    };
    Ok(KEYS
        .iter()
        .filter(|key| fields.contains_key(**key))
        .map(|key| (*key).to_owned())
        .collect())
}

/// The kind of one settings field: numeric bounds, boolean, or a text value checked by a function.
#[derive(Clone, Copy)]
enum Kind {
    Int { min: i64, max: i64 },
    Bool,
    Text,
}

/// The settings table of plan.md §4, keyed by name. A function, not a static: nothing mutable at module scope.
fn kind_of(key: &str) -> Option<Kind> {
    Some(match key {
        "max_private_len" => Kind::Int { min: 1, max: 999 },
        "max_public_len" => Kind::Int { min: 1, max: 999 },
        "max_room_lines" => Kind::Int { min: 1, max: 100 },
        "private_enabled" | "public_enabled" => Kind::Bool,
        "private_cooldown_s" | "public_cooldown_s" => Kind::Int { min: 0, max: 86400 },
        "keep_messages" => Kind::Int {
            min: 1,
            max: 1_000_000,
        },
        "keep_hours" => Kind::Int { min: 1, max: 8760 },
        "check_private_every" | "check_room_every" => Kind::Int { min: 1, max: 1000 },
        "max_rooms" => Kind::Int { min: 1, max: 1000 },
        "max_rooms_per_agent" => Kind::Int { min: 1, max: 32 },
        "listen" | "hub" => Kind::Text,
        "hook_timeout_ms" => Kind::Int { min: 50, max: 5000 },
        "federation_ttl_s" => Kind::Int { min: 1, max: 300 },
        "federation_retry_initial_ms" => Kind::Int {
            min: 250,
            max: 24000,
        },
        "federation_retry_max_ms" => Kind::Int {
            min: 250,
            max: 24000,
        },
        "federation_queue_agent" => Kind::Int { min: 1, max: 8 },
        "federation_queue_peer" => Kind::Int { min: 1, max: 128 },
        "federation_queue_hub" => Kind::Int { min: 1, max: 512 },
        "federation_peer_per_minute" => Kind::Int { min: 1, max: 30 },
        "federation_peer_burst" => Kind::Int { min: 1, max: 10 },
        "federation_hub_per_minute" => Kind::Int { min: 1, max: 60000 },
        "federation_hub_burst" => Kind::Int { min: 1, max: 1000 },
        "federation_hook_lines" => Kind::Int { min: 1, max: 5 },
        "spoke_buffer_ms" => Kind::Int {
            min: 1000,
            max: 30000,
        },
        _ => return None,
    })
}

const KEYS: &[&str] = &[
    "max_private_len",
    "max_public_len",
    "max_room_lines",
    "private_enabled",
    "public_enabled",
    "private_cooldown_s",
    "public_cooldown_s",
    "keep_messages",
    "keep_hours",
    "check_private_every",
    "check_room_every",
    "max_rooms",
    "max_rooms_per_agent",
    "listen",
    "hook_timeout_ms",
    "hub",
    "federation_ttl_s",
    "federation_retry_initial_ms",
    "federation_retry_max_ms",
    "federation_queue_agent",
    "federation_queue_peer",
    "federation_queue_hub",
    "federation_peer_per_minute",
    "federation_peer_burst",
    "federation_hub_per_minute",
    "federation_hub_burst",
    "federation_hook_lines",
    "spoke_buffer_ms",
];

/// Lists the setting keys in the order of the plan.md §4 table.
#[cfg(test)]
fn keys() -> &'static [&'static str] {
    KEYS
}

/// `set_json` decodes one JSON value strictly into its field; the error names the key.
fn set_json(s: &mut Settings, key: &str, v: &Value) -> Result<(), String> {
    match kind_of(key) {
        Some(Kind::Text) => {
            let text = match v {
                Value::String(t) => t.clone(),
                Value::Null => String::new(),
                _ => return Err(format!("{key}: invalid value")),
            };
            let stored = text_value(key, &text)?;
            set_text(s, key, stored);
        }
        Some(Kind::Bool) => {
            let b = match v {
                Value::Bool(b) => *b,
                Value::Null => false,
                _ => return Err(format!("{key}: must be true or false")),
            };
            set_int(s, key, i64::from(b));
        }
        Some(Kind::Int { min, max }) => {
            let n = match v {
                Value::Number(n) => n.as_i64().ok_or_else(|| format!("{key}: invalid value"))?,
                Value::Null => 0,
                _ => return Err(format!("{key}: invalid value")),
            };
            if n < min || n > max {
                return Err(format!("{key}: must be between {min} and {max}"));
            }
            set_int(s, key, n);
        }
        None => return Err(format!("unknown setting: {key}")),
    }
    Ok(())
}

/// Checks every field against its range, including the canonical form of the text settings.
pub(crate) fn validate(s: &Settings) -> Result<(), String> {
    for key in KEYS {
        match kind_of(key) {
            Some(Kind::Text) => {
                let v = get(s, key)?;
                if v.is_empty() && *key != "listen" {
                    continue;
                }
                let stored = text_value(key, &v)?;
                if stored != v {
                    return Err(format!("{key}: invalid value"));
                }
            }
            Some(Kind::Int { min, max }) => {
                let v: i64 = get(s, key)?.parse().unwrap_or(0);
                if v < min || v > max {
                    return Err(format!("{key}: must be between {min} and {max}"));
                }
            }
            _ => {}
        }
    }
    federation::validate(s)
}

/// `listenValue` checks a listen address: it must be loopback.
fn listen_value(value: &str) -> Result<String, String> {
    if !loopback(value) {
        return Err("listen: must be a loopback host:port".into());
    }
    Ok(value.to_owned())
}

/// The one refusal of a hub value.
const ERR_HUB: &str = "hub: must be https://host[:port] or empty";

/// `hubValue` checks a hub address and returns it as stored: "" (this machine's own daemon), or
/// `https://host[:port]` with nothing after it. Only HTTPS: a hub is reached across machines, and the daemon's
/// plain HTTP stays on loopback (plan.md §1).
fn hub_value(value: &str) -> Result<String, String> {
    if value.is_empty() {
        return Ok(String::new());
    }
    match https_authority(value) {
        Some(authority) => Ok(format!("https://{authority}")),
        None => Err(ERR_HUB.into()),
    }
}

/// The `https://` check of `url.Parse` plus the rules of `hubValue`, returning the authority as stored.
fn https_authority(s: &str) -> Option<String> {
    let b = s.as_bytes();
    if b.len() < 8 || !b[..5].eq_ignore_ascii_case(b"https") || &b[5..8] != b"://" {
        return None;
    }
    let rest = &s[8..];
    // An empty fragment ("…#") parses to "" and is allowed; any other fragment is refused.
    let (no_frag, frag_ok) = match rest.find('#') {
        Some(i) => (&rest[..i], rest[i + 1..].is_empty()),
        None => (rest, true),
    };
    if !frag_ok || no_frag.contains('?') {
        return None;
    }
    let (authority, path) = match no_frag.find('/') {
        Some(i) => (&no_frag[..i], &no_frag[i..]),
        None => (no_frag, ""),
    };
    if !(path.is_empty() || path == "/") {
        return None;
    }
    valid_authority(authority)?;
    Some(authority.to_owned())
}

/// `url.URL` host checks for the hub authority: no userinfo or escapes, a hostname, an optional
/// `:port` of digits in 1–65535, and `[v6]` brackets where needed.
fn valid_authority(a: &str) -> Option<()> {
    if a.is_empty() || a.contains('@') || a.contains('%') {
        return None;
    }
    if a.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b'"') {
        return None;
    }
    if let Some(rest) = a.strip_prefix('[') {
        let close = rest.find(']')?;
        if rest[..close].is_empty() {
            return None;
        }
        let tail = &rest[close + 1..];
        if tail.is_empty() {
            return Some(());
        }
        let port = tail.strip_prefix(':')?;
        return check_port(port);
    }
    match a.bytes().filter(|&b| b == b':').count() {
        0 => Some(()),
        1 => {
            let i = a.rfind(':')?;
            if a[..i].is_empty() {
                return None;
            }
            check_port(&a[i + 1..])
        }
        _ => None,
    }
}

/// A `:port` suffix must be all digits (Go's `validOptionalPort`) and in 1–65535 (`strconv.Atoi` plus the check).
fn check_port(port: &str) -> Option<()> {
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: i64 = port.parse().ok()?;
    (1..=65535).contains(&n).then_some(())
}

/// `BaseURL` is where this machine's clients find the daemon: the hub when one is set, else this machine's own
/// daemon at `http://<listen>`.
pub(crate) fn base_url(s: &Settings) -> String {
    if s.hub.is_empty() {
        format!("http://{}", s.listen)
    } else {
        s.hub.clone()
    }
}

/// `loopback` reports whether `value` is `host:port` with a loopback host and a port in 1–65535.
fn loopback(value: &str) -> bool {
    let Some((host, port)) = split_host_port(value) else {
        return false;
    };
    if !matches!(host, "127.0.0.1" | "::1" | "localhost") {
        return false;
    }
    port.parse::<i64>().is_ok_and(|n| (1..=65535).contains(&n))
}

/// `net.SplitHostPort`: one colon splits host and port; brackets allow colons inside the host.
fn split_host_port(addr: &str) -> Option<(&str, &str)> {
    if let Some(rest) = addr.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = &rest[..close];
        let port = rest[close + 1..].strip_prefix(':')?;
        if port.contains(':') {
            return None;
        }
        return Some((host, port));
    }
    if addr.bytes().filter(|&b| b == b':').count() != 1 {
        return None;
    }
    let i = addr.rfind(':')?;
    Some((&addr[..i], &addr[i + 1..]))
}

/// The text form of one setting: "256", "true", "127.0.0.1:4747".
pub(crate) fn get(s: &Settings, key: &str) -> Result<String, String> {
    Ok(match key {
        "max_private_len" => s.max_private_len.to_string(),
        "max_public_len" => s.max_public_len.to_string(),
        "max_room_lines" => s.max_room_lines.to_string(),
        "private_enabled" => s.private_enabled.to_string(),
        "public_enabled" => s.public_enabled.to_string(),
        "private_cooldown_s" => s.private_cooldown_s.to_string(),
        "public_cooldown_s" => s.public_cooldown_s.to_string(),
        "keep_messages" => s.keep_messages.to_string(),
        "keep_hours" => s.keep_hours.to_string(),
        "check_private_every" => s.check_private_every.to_string(),
        "check_room_every" => s.check_room_every.to_string(),
        "max_rooms" => s.max_rooms.to_string(),
        "max_rooms_per_agent" => s.max_rooms_per_agent.to_string(),
        "listen" => s.listen.clone(),
        "hook_timeout_ms" => s.hook_timeout_ms.to_string(),
        "hub" => s.hub.clone(),
        "federation_ttl_s" => s.federation_ttl_s.to_string(),
        "federation_retry_initial_ms" => s.federation_retry_initial_ms.to_string(),
        "federation_retry_max_ms" => s.federation_retry_max_ms.to_string(),
        "federation_queue_agent" => s.federation_queue_agent.to_string(),
        "federation_queue_peer" => s.federation_queue_peer.to_string(),
        "federation_queue_hub" => s.federation_queue_hub.to_string(),
        "federation_peer_per_minute" => s.federation_peer_per_minute.to_string(),
        "federation_peer_burst" => s.federation_peer_burst.to_string(),
        "federation_hub_per_minute" => s.federation_hub_per_minute.to_string(),
        "federation_hub_burst" => s.federation_hub_burst.to_string(),
        "federation_hook_lines" => s.federation_hook_lines.to_string(),
        "spoke_buffer_ms" => s.spoke_buffer_ms.to_string(),
        _ => return Err(format!("unknown setting: {key}")),
    })
}

/// `Set` parses `value` for `key`, stores it in `s` and validates the result. Booleans accept
/// true/false/on/off/1/0 (case-insensitive).
pub(crate) fn set(s: &mut Settings, key: &str, value: &str) -> Result<(), String> {
    let Some(kind) = kind_of(key) else {
        return Err(format!("unknown setting: {key}"));
    };
    let mut candidate = s.clone();
    apply(&mut candidate, key, value, kind)?;
    *s = candidate;
    Ok(())
}

fn apply(s: &mut Settings, key: &str, value: &str, kind: Kind) -> Result<(), String> {
    match kind {
        Kind::Text => {
            let stored = text_value(key, value)?;
            set_text(s, key, stored);
        }
        Kind::Bool => {
            let b = match value.to_lowercase().as_str() {
                "true" | "on" | "1" => true,
                "false" | "off" | "0" => false,
                _ => return Err(format!("{key}: must be true or false")),
            };
            set_int(s, key, i64::from(b));
        }
        Kind::Int { min, max } => {
            let range = || format!("{key}: must be between {min} and {max}");
            let n: i64 = value.parse().map_err(|_| range())?;
            if n < min || n > max {
                return Err(range());
            }
            set_int(s, key, n);
        }
    }
    validate(s)
}

/// The checked form of a text setting: `listen` must be loopback, `hub` an https address or empty.
fn text_value(key: &str, value: &str) -> Result<String, String> {
    match key {
        "listen" => listen_value(value),
        "hub" => hub_value(value),
        _ => unreachable!("text_value on non-text key {key}"),
    }
}

fn set_int(s: &mut Settings, key: &str, v: i64) {
    match key {
        "max_private_len" => s.max_private_len = v,
        "max_public_len" => s.max_public_len = v,
        "max_room_lines" => s.max_room_lines = v,
        "private_enabled" => s.private_enabled = v != 0,
        "public_enabled" => s.public_enabled = v != 0,
        "private_cooldown_s" => s.private_cooldown_s = v,
        "public_cooldown_s" => s.public_cooldown_s = v,
        "keep_messages" => s.keep_messages = v,
        "keep_hours" => s.keep_hours = v,
        "check_private_every" => s.check_private_every = v,
        "check_room_every" => s.check_room_every = v,
        "max_rooms" => s.max_rooms = v,
        "max_rooms_per_agent" => s.max_rooms_per_agent = v,
        "hook_timeout_ms" => s.hook_timeout_ms = v,
        "federation_ttl_s" => s.federation_ttl_s = v,
        "federation_retry_initial_ms" => s.federation_retry_initial_ms = v,
        "federation_retry_max_ms" => s.federation_retry_max_ms = v,
        "federation_queue_agent" => s.federation_queue_agent = v,
        "federation_queue_peer" => s.federation_queue_peer = v,
        "federation_queue_hub" => s.federation_queue_hub = v,
        "federation_peer_per_minute" => s.federation_peer_per_minute = v,
        "federation_peer_burst" => s.federation_peer_burst = v,
        "federation_hub_per_minute" => s.federation_hub_per_minute = v,
        "federation_hub_burst" => s.federation_hub_burst = v,
        "federation_hook_lines" => s.federation_hook_lines = v,
        "spoke_buffer_ms" => s.spoke_buffer_ms = v,
        _ => {}
    }
}

fn set_text(s: &mut Settings, key: &str, v: String) {
    match key {
        "listen" => s.listen = v,
        "hub" => s.hub = v,
        _ => {}
    }
}

/// `ReadToken` returns the trimmed content of the token file.
pub(crate) fn read_token(path: &Path) -> Result<String, String> {
    let raw = fs::read(path).map_err(|e| path_err("open", path, &e))?;
    Ok(String::from_utf8_lossy(&raw).trim().to_owned())
}

/// The usage line of `mairc config`.
pub(crate) const CONFIG_USAGE: &str =
    "usage: mairc config [get <key> | set <key> <value> | unset <key>]";

/// `Run` implements `mairc config`: with no arguments it prints every "key = value" line in `keys()`
/// order; `get <key>` prints the value; `set <key> <value>` sets one key and prints "key = value";
/// `unset <key>` drops the key from the file, so it takes its default, and prints "key = <default>".
/// It writes to `out` and `err_out` and returns the process exit code (0 ok, 1 error, 2 usage). After a
/// successful set or unset it calls `reload`, which the caller wires to the daemon; a reload error is
/// printed to `err_out` as "saved; daemon not reloaded: <err>" and still returns 0. `reload` is `None`
/// for the paths that never ask for one.
pub(crate) async fn run<F, Fut>(
    args: &[String],
    p: &Paths,
    out: &mut dyn Write,
    err_out: &mut dyn Write,
    reload: Option<&mut F>,
) -> i32
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let s = match load(&p.config) {
        Ok(s) => s,
        Err(e) => {
            let _ = writeln!(err_out, "{e}");
            return 1;
        }
    };
    if args.is_empty() {
        for key in KEYS {
            let v = get(&s, key).unwrap_or_default();
            let _ = writeln!(out, "{key} = {v}");
        }
        return 0;
    }
    if args[0] == "get" && args.len() == 2 {
        return match get(&s, &args[1]) {
            Ok(v) => {
                let _ = writeln!(out, "{v}");
                0
            }
            Err(e) => {
                let _ = writeln!(err_out, "{e}");
                1
            }
        };
    }
    if (args[0] == "set" && args.len() == 3) || (args[0] == "unset" && args.len() == 2) {
        return change(args, s, p, out, err_out, reload).await;
    }
    let _ = writeln!(err_out, "{CONFIG_USAGE}");
    2
}

/// `change` runs `set <key> <value>` or `unset <key>` for `run`: the file keeps the keys it set before,
/// plus the key set or minus the key unset, which then takes its default.
async fn change<F, Fut>(
    args: &[String],
    mut s: Settings,
    p: &Paths,
    out: &mut dyn Write,
    err_out: &mut dyn Write,
    reload: Option<&mut F>,
) -> i32
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let key = args[1].as_str();
    if kind_of(key).is_some()
        && let Err(error) = federation::role(p, &s, key)
    {
        let _ = writeln!(err_out, "{error}");
        return 1;
    }
    let (mut keys_in_file, mut err) = match file_keys(&p.config) {
        Ok(k) => (k, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    if err.is_none() {
        if args[0] == "set" {
            err = set(&mut s, key, &args[2]).err();
            if !keys_in_file.iter().any(|k| k == key) {
                keys_in_file.push(key.to_owned());
            }
        } else {
            match get(&Settings::default(), key) {
                Ok(def) => {
                    err = set(&mut s, key, &def).err();
                    keys_in_file.retain(|k| k != key);
                }
                Err(e) => err = Some(e),
            }
        }
    }
    if err.is_none() {
        let key_refs: Vec<&str> = keys_in_file.iter().map(String::as_str).collect();
        err = save(&p.config, &s, &key_refs).err();
    }
    if let Some(e) = err {
        let _ = writeln!(err_out, "{e}");
        return 1;
    }
    let v = get(&s, key).unwrap_or_default();
    let _ = writeln!(out, "{key} = {v}");
    if key != "spoke_buffer_ms"
        && let Some(reload) = reload
        && let Err(e) = reload().await
    {
        let _ = writeln!(err_out, "saved; daemon not reloaded: {e}");
    }
    0
}

/// `OsString` path with a suffix appended, for the `path + ".new"` temp files.
pub(crate) fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut s: OsString = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An environment map for `resolve`/`data_home` tests: missing keys read as "".
    fn env_of<'a>(m: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> String + 'a {
        move |k: &str| {
            m.iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| v.to_string())
                .unwrap_or_default()
        }
    }

    fn table() -> Vec<(&'static str, i64, i64, &'static str, bool)> {
        vec![
            ("max_private_len", 1, 999, "512", false),
            ("max_public_len", 1, 999, "256", false),
            ("max_room_lines", 1, 100, "10", false),
            ("private_enabled", 0, 0, "true", true),
            ("public_enabled", 0, 0, "true", true),
            ("private_cooldown_s", 0, 86400, "10", false),
            ("public_cooldown_s", 0, 86400, "60", false),
            ("keep_messages", 1, 1000000, "1000", false),
            ("keep_hours", 1, 8760, "24", false),
            ("check_private_every", 1, 1000, "1", false),
            ("check_room_every", 1, 1000, "10", false),
            ("max_rooms", 1, 1000, "64", false),
            ("max_rooms_per_agent", 1, 32, "8", false),
            ("listen", 0, 0, "127.0.0.1:4747", false),
            ("hook_timeout_ms", 50, 5000, "1000", false),
            ("hub", 0, 0, "", false),
            ("federation_ttl_s", 1, 300, "300", false),
            ("federation_retry_initial_ms", 250, 24000, "1000", false),
            ("federation_retry_max_ms", 250, 24000, "24000", false),
            ("federation_queue_agent", 1, 8, "8", false),
            ("federation_queue_peer", 1, 128, "128", false),
            ("federation_queue_hub", 1, 512, "512", false),
            ("federation_peer_per_minute", 1, 30, "30", false),
            ("federation_peer_burst", 1, 10, "10", false),
            ("federation_hub_per_minute", 1, 60000, "60000", false),
            ("federation_hub_burst", 1, 1000, "1000", false),
            ("federation_hook_lines", 1, 5, "5", false),
            ("spoke_buffer_ms", 1000, 30000, "30000", false),
        ]
    }

    #[test]
    fn defaults_match_the_table() {
        let s = Settings::default();
        assert_eq!(keys().len(), table().len());
        for (i, (key, _, _, def, _)) in table().iter().enumerate() {
            assert_eq!(keys()[i], *key);
            assert_eq!(get(&s, key).unwrap(), *def, "default {key}");
        }
        validate(&s).unwrap();
    }

    #[test]
    fn validate_ranges() {
        for (key, min, max, _, boolean) in table() {
            if boolean || key == "listen" || key == "hub" {
                continue;
            }
            for v in [min, max] {
                let mut s = Settings::default();
                match key {
                    "federation_queue_peer" => s.federation_queue_agent = 1,
                    "federation_queue_hub" => {
                        s.federation_queue_peer = 1;
                        s.federation_queue_agent = 1;
                    }
                    "federation_hub_per_minute" => s.federation_peer_per_minute = 1,
                    "federation_hub_burst" => s.federation_peer_burst = 1,
                    "federation_retry_max_ms" | "federation_ttl_s" => {
                        s.federation_retry_initial_ms = 250
                    }
                    _ => {}
                }
                set(&mut s, key, &v.to_string()).unwrap_or_else(|e| panic!("Set({key},{v}): {e}"));
            }
            for v in [min - 1, max + 1] {
                let mut s = Settings::default();
                let err = set(&mut s, key, &v.to_string()).unwrap_err();
                assert_eq!(
                    err,
                    format!("{key}: must be between {min} and {max}"),
                    "Set({key},{v})"
                );
            }
        }
    }

    #[test]
    fn validate_rejects_non_loopback_listen() {
        for bad in [
            "0.0.0.0:4747",
            "example.com:4747",
            "10.0.0.1:80",
            "127.0.0.1",
            "127.0.0.1:0",
            "127.0.0.1:65536",
            "localhost:99999",
        ] {
            let mut s = Settings::default();
            assert_eq!(
                set(&mut s, "listen", bad),
                Err("listen: must be a loopback host:port".into()),
                "{bad}"
            );
        }
        for good in [
            "127.0.0.1:4747",
            "localhost:1",
            "[::1]:8080",
            "127.0.0.1:65535",
        ] {
            let mut s = Settings::default();
            set(&mut s, "listen", good).unwrap_or_else(|e| panic!("listen {good}: {e}"));
        }
    }

    #[test]
    fn hub() {
        const REFUSED: &str = "hub: must be https://host[:port] or empty";
        let cases: &[(&str, &str, &str)] = &[
            ("", "", ""),
            ("https://hub.tail1.ts.net", "https://hub.tail1.ts.net", ""),
            ("https://hub:8443", "https://hub:8443", ""),
            ("https://hub/", "https://hub", ""),
            ("https://[fd7a::1]:443", "https://[fd7a::1]:443", ""),
            ("http://hub", "", REFUSED),
            ("hub:443", "", REFUSED),
            ("https://", "", REFUSED),
            ("https://u@hub", "", REFUSED),
            ("https://hub/x", "", REFUSED),
            ("https://hub?q", "", REFUSED),
            ("https://hub?", "", REFUSED),
            ("https://hub#f", "", REFUSED),
            ("https://hub:", "", REFUSED),
            ("https://hub:0", "", REFUSED),
            ("https://hub:70000", "", REFUSED),
            ("HTTPS://hub", "https://hub", ""),
        ];
        for (input, stored, err) in cases {
            let mut s = Settings::default();
            let got = set(&mut s, "hub", input);
            if !err.is_empty() {
                assert_eq!(got.unwrap_err(), *err, "Set hub {input:?}");
                assert_eq!(s.hub, "", "hub kept after refusal");
                continue;
            }
            got.unwrap_or_else(|e| panic!("Set hub {input:?}: {e}"));
            assert_eq!(s.hub, *stored, "hub after {input:?}");
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        fs::write(&path, br#"{"hub":"http://hub"}"#).unwrap();
        assert_eq!(load(&path).unwrap_err(), REFUSED);
        let mut s = Settings {
            hub: "https://hub:8443".into(),
            ..Default::default()
        };
        save(&path, &s, &["hub"]).unwrap();
        assert_eq!(load(&path).unwrap().hub, "https://hub:8443");
        s.hub = "https://hub/x".into();
        assert_eq!(validate(&s).unwrap_err(), REFUSED);
    }

    #[test]
    fn base_url_values() {
        let mut s = Settings::default();
        assert_eq!(base_url(&s), "http://127.0.0.1:4747");
        s.hub = "https://hub.tail1.ts.net".into();
        assert_eq!(base_url(&s), "https://hub.tail1.ts.net");
    }

    #[test]
    fn set_booleans() {
        for (text, want) in [
            ("true", true),
            ("on", true),
            ("1", true),
            ("false", false),
            ("off", false),
            ("0", false),
        ] {
            let mut s = Settings::default();
            set(&mut s, "private_enabled", text).unwrap();
            assert_eq!(s.private_enabled, want, "{text}");
        }
        let mut s = Settings::default();
        assert_eq!(
            set(&mut s, "public_enabled", "maybe"),
            Err("public_enabled: must be true or false".into())
        );
    }

    #[test]
    fn get_every_key() {
        let mut s = Settings {
            max_room_lines: 7,
            private_enabled: false,
            listen: "localhost:9".into(),
            ..Default::default()
        };
        for (key, want) in [
            ("max_private_len", "512"),
            ("max_room_lines", "7"),
            ("private_enabled", "false"),
            ("public_enabled", "true"),
            ("listen", "localhost:9"),
        ] {
            assert_eq!(get(&s, key).unwrap(), want, "Get({key})");
        }
        assert_eq!(get(&s, "bogus"), Err("unknown setting: bogus".into()));
        assert_eq!(
            set(&mut s, "bogus", "1"),
            Err("unknown setting: bogus".into())
        );
    }

    #[test]
    fn load_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let s = load(&path).unwrap();
        assert_eq!(s, Settings::default(), "missing file is the defaults");
        fs::write(&path, br#"{"keep_hours": 48, "private_enabled": false}"#).unwrap();
        let s = load(&path).unwrap();
        assert_eq!(
            (s.keep_hours, s.private_enabled, s.max_private_len),
            (48, false, 512)
        );
        for (body, want) in [
            (br#"{"nope": 1}"#.as_slice(), "unknown setting: nope"),
            (br#"{"keep_hours": "soon"}"#, "keep_hours: invalid value"),
            (
                br#"{"keep_hours": 0}"#,
                "keep_hours: must be between 1 and 8760",
            ),
            (
                br#"{"private_enabled": 3}"#,
                "private_enabled: must be true or false",
            ),
            (
                br#"{"listen": "0.0.0.0:80"}"#,
                "listen: must be a loopback host:port",
            ),
            (br#"{"listen": 5}"#, "listen: invalid value"),
            (
                br#"{"max_room_lines": true}"#,
                "max_room_lines: invalid value",
            ),
        ] {
            fs::write(&path, body).unwrap();
            assert_eq!(
                load(&path).unwrap_err(),
                want,
                "Load({})",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn golden_default() {
        // testdata/vectors/config.default.json is the byte-exact default config.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        save(&path, &Settings::default(), keys()).unwrap();
        let got = fs::read(&path).unwrap();
        let want = fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/testdata/vectors/config.default.json"
        ))
        .unwrap();
        assert_eq!(got, want, "golden mismatch");
    }

    #[test]
    fn save_round_trips_and_is_atomic() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let s = Settings {
            keep_hours: 99,
            public_enabled: false,
            ..Default::default()
        };
        save(&path, &s, keys()).unwrap();
        assert_eq!(load(&path).unwrap(), s);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let bad = Settings {
            keep_hours: 0,
            ..Default::default()
        };
        let old = fs::read(&path).unwrap();
        assert_eq!(
            save(&path, &bad, &[]).unwrap_err(),
            "keep_hours: must be between 1 and 8760"
        );
        assert_eq!(
            save(&path, &s, &["bogus"]).unwrap_err(),
            "unknown setting: bogus"
        );
        assert_eq!(
            fs::read(&path).unwrap(),
            old,
            "failed save rewrote the file"
        );
    }

    #[test]
    fn read_token_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        assert!(read_token(&path).is_err(), "missing token errors");
        fs::write(&path, b"  abc123 \n").unwrap();
        assert_eq!(read_token(&path).unwrap(), "abc123");
    }

    #[test]
    fn resolve_paths_cases() {
        let m = "/m";
        let p = resolve_paths_env(&env_of(&[("MAIRC_HOME", m)])).unwrap();
        assert_eq!(p.config, Path::new(m).join("config.json"));
        assert_eq!(p.db, Path::new(m).join("mairc.db"));
        assert_eq!(p.token, Path::new(m).join("token"));
        assert_eq!(p.log, Path::new(m).join("daemon.log"));
        assert_eq!(p.pid, Path::new(m).join("daemon.pid"));
        assert_eq!(p.home, Path::new(m));
        let p = resolve_paths_env(&env_of(&[
            ("MAIRC_HOME", m),
            ("XDG_DATA_HOME", "/x"),
            ("HOME", "/h"),
            ("LOCALAPPDATA", "/l"),
        ]))
        .unwrap();
        assert_eq!(p.home, Path::new(m), "MAIRC_HOME wins");
        let none = || Err("no dir".to_owned());
        let p = resolve("linux", &env_of(&[("XDG_DATA_HOME", "/x")]), &none, &none).unwrap();
        assert_eq!(p.home, Path::new("/x").join("mairc"));
        assert_eq!(p.config, Path::new("/x").join("mairc").join("config.json"));
        let p = resolve("linux", &env_of(&[("HOME", "/h")]), &none, &none).unwrap();
        assert_eq!(
            p.home,
            Path::new("/h").join(".local").join("share").join("mairc")
        );
        assert!(resolve("linux", &env_of(&[]), &none, &none).is_err());
    }

    #[test]
    fn data_home_per_os() {
        let none = || -> Result<String, String> { Err("no dir".to_owned()) };
        let at = |v: &str| {
            let v = v.to_owned();
            move || -> Result<String, String> { Ok(v.clone()) }
        };
        let cfg_none = &none;
        let home_none = &none;
        // (name, goos, env, config_dir, home_dir, want)
        let got = data_home(
            "linux",
            &env_of(&[("XDG_DATA_HOME", "/x"), ("HOME", "/h")]),
            cfg_none,
            home_none,
        );
        assert_eq!(got.unwrap(), PathBuf::from("/x/mairc"), "linux xdg wins");
        let got = data_home("linux", &env_of(&[("HOME", "/h")]), cfg_none, home_none);
        assert_eq!(
            got.unwrap(),
            PathBuf::from("/h/.local/share/mairc"),
            "linux home fallback"
        );
        let got = data_home("linux", &env_of(&[]), cfg_none, home_none);
        assert!(
            got.unwrap_err()
                .contains("set MAIRC_HOME, XDG_DATA_HOME or HOME"),
            "linux without either"
        );
        let got = data_home(
            "darwin",
            &env_of(&[("HOME", "/h")]),
            &at("/Users/a/Library/Application Support"),
            home_none,
        );
        assert_eq!(
            got.unwrap(),
            PathBuf::from("/Users/a/Library/Application Support/mairc"),
            "darwin config dir"
        );
        let got = data_home(
            "darwin",
            &env_of(&[("HOME", "/Users/a")]),
            cfg_none,
            &at("/Users/a"),
        );
        assert_eq!(
            got.unwrap(),
            PathBuf::from("/Users/a/Library/Application Support/mairc"),
            "darwin home fallback"
        );
        let got = data_home("darwin", &env_of(&[]), cfg_none, home_none);
        assert!(
            got.unwrap_err().contains("set MAIRC_HOME or HOME"),
            "darwin without either"
        );
        let got = data_home(
            "windows",
            &env_of(&[
                ("LOCALAPPDATA", "/Users/a/AppData/Local"),
                ("XDG_DATA_HOME", "/x"),
            ]),
            cfg_none,
            home_none,
        );
        assert_eq!(
            got.unwrap(),
            PathBuf::from("/Users/a/AppData/Local/mairc"),
            "windows local appdata"
        );
        let got = data_home(
            "windows",
            &env_of(&[]),
            &at("C:/Users/a/AppData/Roaming"),
            home_none,
        );
        assert_eq!(
            got.unwrap(),
            PathBuf::from("C:/Users/a/AppData/Roaming/mairc"),
            "windows roaming fallback"
        );
        let got = data_home("windows", &env_of(&[]), cfg_none, home_none);
        assert!(
            got.unwrap_err().contains("set MAIRC_HOME or LOCALAPPDATA"),
            "windows without either"
        );
        // MAIRC_HOME wins on every OS.
        for goos in ["linux", "darwin", "windows"] {
            let p = resolve(
                goos,
                &env_of(&[
                    ("MAIRC_HOME", "/m"),
                    ("HOME", "/h"),
                    ("XDG_DATA_HOME", "/x"),
                    ("LOCALAPPDATA", "/l"),
                ]),
                &at("/cfg"),
                &at("/h"),
            )
            .unwrap();
            assert_eq!(p.home, PathBuf::from("/m"), "{goos} MAIRC_HOME");
            assert_eq!(p.config, PathBuf::from("/m/config.json"));
            assert_eq!(p.token, PathBuf::from("/m/token"));
            assert_eq!(p.pid, PathBuf::from("/m/daemon.pid"));
        }
    }

    #[tokio::test]
    async fn run_lists_and_get() {
        let new_run = || {
            let dir = tempfile::tempdir().unwrap();
            let p = Paths {
                home: dir.path().to_path_buf(),
                config: dir.path().join("config.json"),
                ..Default::default()
            };
            save(&p.config, &Settings::default(), &[]).unwrap();
            (dir, p)
        };
        let (_d, p) = new_run();
        let mut out = Vec::new();
        let mut err_out = Vec::new();
        assert_eq!(
            run(
                &[],
                &p,
                &mut out,
                &mut err_out,
                None::<&mut fn() -> std::future::Ready<Result<(), String>>>
            )
            .await,
            0
        );
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), table().len());
        for (i, (key, _, _, def, _)) in table().iter().enumerate() {
            assert_eq!(
                lines[i].trim_end(),
                format!("{key} = {def}").trim_end(),
                "line {i}"
            );
        }
        let mut out = Vec::new();
        let mut err_out = Vec::new();
        assert_eq!(
            run(
                &["get".into(), "keep_hours".into()],
                &p,
                &mut out,
                &mut err_out,
                None::<&mut fn() -> std::future::Ready<Result<(), String>>>
            )
            .await,
            0
        );
        assert_eq!(String::from_utf8(out).unwrap(), "24\n");
        let mut out = Vec::new();
        let mut err_out = Vec::new();
        assert_eq!(
            run(
                &["get".into(), "bogus".into()],
                &p,
                &mut out,
                &mut err_out,
                None::<&mut fn() -> std::future::Ready<Result<(), String>>>
            )
            .await,
            1
        );
        assert!(
            String::from_utf8(err_out)
                .unwrap()
                .contains("unknown setting: bogus")
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_spoke_settings_remain_private_across_replacement() {
        use crate::windows_store::{create_or_read, ensure_directory, read};

        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("spoke-home");
        ensure_directory(&home).unwrap();
        create_or_read(&home, "spoke", b"", 0).unwrap();
        let path = home.join("config.json");
        for milliseconds in [1_000, 10_000] {
            let settings = Settings {
                spoke_buffer_ms: milliseconds,
                ..Settings::default()
            };
            save(&path, &settings, &["spoke_buffer_ms"]).unwrap();
            let bytes = read(&home, "config.json", 64 * 1024).unwrap();
            let fields: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(fields["spoke_buffer_ms"], milliseconds);
        }
    }

    #[tokio::test]
    async fn run_set_unset_usage() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths {
            home: dir.path().to_path_buf(),
            config: dir.path().join("config.json"),
            ..Default::default()
        };
        save(&p.config, &Settings::default(), &[]).unwrap();
        fs::write(&p.config, b"{}\n").unwrap();
        let reloads = std::cell::Cell::new(0usize);
        let mut reload = || {
            reloads.set(reloads.get() + 1);
            std::future::ready(Ok::<(), String>(()))
        };
        let mut out = Vec::new();
        let mut err_out = Vec::new();
        let args = vec![
            "set".to_string(),
            "keep_hours".to_string(),
            "48".to_string(),
        ];
        assert_eq!(
            run(&args, &p, &mut out, &mut err_out, Some(&mut reload)).await,
            0
        );
        assert_eq!(String::from_utf8(out).unwrap(), "keep_hours = 48\n");
        assert_eq!(reloads.get(), 1);
        assert_eq!(
            fs::read_to_string(&p.config).unwrap(),
            "{\n  \"keep_hours\": 48\n}\n"
        );
        assert_eq!(
            load(&p.config).unwrap().max_private_len,
            Settings::default().max_private_len
        );
        fs::write(
            &p.config,
            br#"{"listen":"127.0.0.1:4848","max_private_len":256}"#,
        )
        .unwrap();
        let mut out = Vec::new();
        let mut err_out = Vec::new();
        assert_eq!(
            run(
                &args,
                &p,
                &mut out,
                &mut err_out,
                None::<&mut fn() -> std::future::Ready<Result<(), String>>>
            )
            .await,
            0
        );
        assert_eq!(
            fs::read_to_string(&p.config).unwrap(),
            "{\n  \"max_private_len\": 256,\n  \"keep_hours\": 48,\n  \"listen\": \"127.0.0.1:4848\"\n}\n"
        );
        fs::write(&p.config, br#"{"max_private_len":256,"keep_hours":48}"#).unwrap();
        let mut out = Vec::new();
        let mut err_out = Vec::new();
        let args = vec!["unset".to_string(), "max_private_len".to_string()];
        assert_eq!(
            run(&args, &p, &mut out, &mut err_out, Some(&mut reload)).await,
            0
        );
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!(
                "max_private_len = {}\n",
                Settings::default().max_private_len
            )
        );
        assert_eq!(
            fs::read_to_string(&p.config).unwrap(),
            "{\n  \"keep_hours\": 48\n}\n"
        );
        let mut out = Vec::new();
        let mut err_out = Vec::new();
        let args = vec!["unset".to_string(), "hub".to_string()];
        assert_eq!(
            run(
                &args,
                &p,
                &mut out,
                &mut err_out,
                None::<&mut fn() -> std::future::Ready<Result<(), String>>>
            )
            .await,
            0
        );
        assert_eq!(String::from_utf8(out).unwrap(), "hub = \n");
        let mut out = Vec::new();
        let mut err_out = Vec::new();
        let args = vec!["unset".to_string(), "bogus".to_string()];
        assert_eq!(
            run(
                &args,
                &p,
                &mut out,
                &mut err_out,
                None::<&mut fn() -> std::future::Ready<Result<(), String>>>
            )
            .await,
            1
        );
        assert_eq!(
            String::from_utf8(err_out).unwrap(),
            "unknown setting: bogus\n"
        );
        let mut out = Vec::new();
        let mut err_out = Vec::new();
        let args = vec!["set".to_string(), "keep_hours".to_string(), "0".to_string()];
        assert_eq!(
            run(
                &args,
                &p,
                &mut out,
                &mut err_out,
                None::<&mut fn() -> std::future::Ready<Result<(), String>>>
            )
            .await,
            1
        );
        assert!(
            String::from_utf8(err_out)
                .unwrap()
                .contains("keep_hours: must be between 1 and 8760")
        );
        // A reload error is reported on err_out but the exit code stays 0.
        let mut failing = || std::future::ready(Err::<(), String>("connection refused".into()));
        let mut out = Vec::new();
        let mut err_out = Vec::new();
        let args = vec![
            "set".to_string(),
            "keep_hours".to_string(),
            "48".to_string(),
        ];
        assert_eq!(
            run(&args, &p, &mut out, &mut err_out, Some(&mut failing)).await,
            0
        );
        assert!(
            String::from_utf8(err_out)
                .unwrap()
                .contains("saved; daemon not reloaded: connection refused")
        );
        for args in [
            vec!["bogus".to_string()],
            vec!["get".to_string()],
            vec!["set".to_string(), "k".to_string()],
            vec![
                "set".to_string(),
                "k".to_string(),
                "v".to_string(),
                "x".to_string(),
            ],
            vec!["get".to_string(), "k".to_string(), "x".to_string()],
            vec!["unset".to_string()],
            vec!["unset".to_string(), "k".to_string(), "x".to_string()],
        ] {
            let mut out = Vec::new();
            let mut err_out = Vec::new();
            assert_eq!(
                run(
                    &args,
                    &p,
                    &mut out,
                    &mut err_out,
                    None::<&mut fn() -> std::future::Ready<Result<(), String>>>
                )
                .await,
                2,
                "{args:?}"
            );
            assert_eq!(
                String::from_utf8(err_out).unwrap(),
                format!("{CONFIG_USAGE}\n"),
                "{args:?}"
            );
        }
        assert_eq!(
            CONFIG_USAGE,
            "usage: mairc config [get <key> | set <key> <value> | unset <key>]"
        );
    }

    #[test]
    fn ensure_home_cases() {
        let dir = tempfile::tempdir().unwrap();
        let p = Paths {
            home: dir.path().join("deep").join("home"),
            ..Default::default()
        };
        ensure_home(&p).unwrap();
        assert!(p.home.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [p.home.as_path(), p.home.parent().unwrap()] {
                assert_eq!(
                    fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    0o700
                );
            }
        }
        ensure_home(&p).unwrap();
    }
}
