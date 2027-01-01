//! Process seat, host and ancestry facts used to recognize one agent across clients.
//!
//! The pure parsing helpers live here so every platform uses the same rules;
//! the small operating-system probes are isolated in platform submodules.

use sha2::{Digest, Sha256};

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) mod process;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::{controlling_tty, env_of, parent_of};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::{controlling_tty, env_of, parent_of};

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub(crate) use windows::{controlling_tty, env_of, parent_of, pid_alive};

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
mod other;
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub(crate) use other::{controlling_tty, env_of, parent_of};

/// The byte limit for a seat before it is shortened with a stable hash suffix.
const MAX_SEAT: usize = 200;
const HOST_MARK: char = '@';
const HOST_SEP: char = '/';
const MAX_HOST: usize = 63;
const UNKNOWN_HOST: &str = "unknown";
const MAX_SESSION: usize = 200;
const OWN_MARK: char = '#';
const OWN_TAG: usize = 8;
const PRIME_AGENT_ENV: &str = "PRIME_AGENT_INTERNAL_DAEMON_WORKER_ACTIVE_SESSION_ID";
const PRIME_AGENT_OWNER_ENV: &str = "PRIME_AGENT_KERNEL_OWNER_PID";

/// Returns this machine's normalized host name, or `unknown` when it cannot be read.
///
/// The form is lowercased and limited to ASCII letters, digits, dots and hyphens;
/// every other character becomes a hyphen and the result is cut to 63 bytes.
pub(crate) fn host() -> String {
    host_name_with(|| hostname::get().map(|name| name.to_string_lossy().into_owned()))
}

fn host_name_with<F, E>(hostname: F) -> String
where
    F: FnOnce() -> Result<String, E>,
{
    let Ok(raw) = hostname() else {
        return UNKNOWN_HOST.into();
    };
    let mut out = String::new();
    for ch in raw.trim().to_lowercase().chars() {
        if out.len() >= MAX_HOST {
            break;
        }
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '.' || ch == '-' {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    if out.is_empty() {
        UNKNOWN_HOST.into()
    } else {
        out
    }
}

/// Returns the machine part of `@host/seat`, or an empty slice for a legacy seat.
///
/// The result borrows `seat`; no allocation or normalization is performed.
pub(crate) fn host_of(seat: &str) -> &str {
    // Do not render the internal conversation namespace as a machine label.
    if crate::conversation::agent_id(seat).is_some() {
        return seat.rsplit_once('/').map_or("", |(_, machine)| machine);
    }
    let Some(rest) = seat.strip_prefix(HOST_MARK) else {
        return "";
    };
    let Some((host, _)) = rest.split_once(HOST_SEP) else {
        return "";
    };
    host
}

/// Returns the pre-host form of a host-qualified seat.
///
/// A legacy seat is returned unchanged. The result borrows `seat`.
pub(crate) fn legacy(seat: &str) -> &str {
    let Some(rest) = seat.strip_prefix(HOST_MARK) else {
        return seat;
    };
    let Some((_, legacy)) = rest.split_once(HOST_SEP) else {
        return seat;
    };
    legacy
}

/// Returns `seat` qualified with this machine name in the form `@host/seat`.
pub(crate) fn host_seat(seat: &str) -> String {
    format!("{}{}{}{}", HOST_MARK, host(), HOST_SEP, seat)
}

/// Returns whether `s` is a CLI session identifier mairc may forward.
///
/// Valid identifiers are one to 200 printable ASCII characters and contain no spaces.
pub(crate) fn valid_session(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_SESSION && s.bytes().all(|byte| byte > b' ' && byte <= b'~')
}

/// Returns the first valid CLI session identifier present in this process environment.
///
/// Claude Code, Gemini and Grok variables are tried in that order; invalid values are skipped.
pub(crate) fn session_from_env() -> String {
    session_from_env_with(env_var)
}

fn session_from_env_with(getenv: impl Fn(&str) -> String) -> String {
    for name in [
        "CLAUDE_CODE_SESSION_ID",
        "GEMINI_SESSION_ID",
        "GROK_SESSION_ID",
    ] {
        let value = getenv(name);
        if valid_session(&value) {
            return value;
        }
    }
    String::new()
}

fn env_var(name: &str) -> String {
    std::env::var_os(name)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Returns the session's own seat with the first eight tag characters appended.
///
/// `tag` must be at least eight lowercase hexadecimal characters; callers pass a session id.
pub(crate) fn own_seat(seat: &str, tag: &str) -> String {
    let end = tag.len().min(OWN_TAG);
    format!("{seat}{}{}", OWN_MARK, &tag[..end])
}

/// Returns the shared seat after removing every own-seat suffix added by `own_seat`.
///
/// Only exactly eight lowercase hexadecimal characters after `#` are treated as a suffix.
/// The result borrows `seat`.
pub(crate) fn shared_seat(seat: &str) -> &str {
    let mut out = seat;
    loop {
        let Some(index) = out.rfind(OWN_MARK) else {
            return out;
        };
        let suffix = &out[index + 1..];
        if suffix.len() != OWN_TAG
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return out;
        }
        out = &out[..index];
    }
}

/// Returns where this agent sits, using environment, terminal and working directory in order.
///
/// The precedence is `MAIRC_SEAT`, `TMUX_PANE`, controlling terminal, then current directory.
/// Values longer than 200 bytes are shortened and receive a tilde plus eight hash characters.
pub(crate) fn seat() -> String {
    seat_with(env_var, controlling_tty, || {
        std::env::current_dir().map(|path| path.to_string_lossy().into_owned())
    })
}

fn seat_with<Getenv, Tty, Cwd, E>(getenv: Getenv, tty: Tty, cwd: Cwd) -> String
where
    Getenv: Fn(&str) -> String,
    Tty: FnOnce() -> Option<String>,
    Cwd: FnOnce() -> Result<String, E>,
{
    let explicit = getenv("MAIRC_SEAT");
    let tmux = getenv("TMUX_PANE");
    let mut seat = if !explicit.is_empty() {
        format!("env:{explicit}")
    } else if !tmux.is_empty() {
        format!("tmux:{tmux}")
    } else if let Some(path) = tty() {
        format!("tty:{path}")
    } else {
        format!("cwd:{}", cwd().unwrap_or_default())
    };
    if seat.len() <= MAX_SEAT {
        return seat;
    }
    let digest = Sha256::digest(seat.as_bytes());
    let suffix = format!("~{}", hex::encode(&digest[..4]));
    let keep = MAX_SEAT - suffix.len();
    let mut end = keep;
    while !seat.is_char_boundary(end) {
        end -= 1;
    }
    seat.truncate(end);
    seat.push_str(&suffix);
    seat
}

/// Returns ancestor process ids nearest first, at most `limit`, excluding pid 1.
///
/// The walk ends when the parent cannot be read, is itself, or is pid 1 or below.
pub(crate) fn ancestors(
    self_pid: i64,
    limit: i64,
    parent: impl Fn(i64) -> Option<i64>,
) -> Vec<i64> {
    if limit <= 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut pid = self_pid;
    while out.len() < limit as usize {
        let Some(ppid) = parent(pid) else {
            break;
        };
        if ppid <= 1 || ppid == pid {
            break;
        }
        out.push(ppid);
        pid = ppid;
    }
    out
}

/// Reports whether `pid` exists on Unix. EPERM still means the process exists.
#[cfg(all(unix, not(target_os = "windows")))]
pub(crate) fn pid_alive(pid: i64) -> bool {
    pid_alive_posix_with(pid, libc::EPERM, |pid| {
        // SAFETY: kill with signal zero passes no pointer and writes no memory; it only
        // asks the kernel whether the numeric process id exists. The pid range was checked above.
        if unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(-1))
        }
    })
}

#[cfg(any(unix, test))]
fn pid_alive_posix_with(pid: i64, eperm: i32, probe: impl FnOnce(i32) -> Result<(), i32>) -> bool {
    if pid <= 0 || pid > i64::from(i32::MAX) {
        return false;
    }
    match probe(pid as i32) {
        Ok(()) => true,
        Err(error) => error == eperm,
    }
}

#[cfg(any(target_os = "windows", test))]
fn pid_alive_windows_with(pid: i64, probe: impl FnOnce(u32) -> bool) -> bool {
    if pid <= 0 || pid > i64::from(u32::MAX) {
        return false;
    }
    probe(pid as u32)
}

#[cfg(any(target_os = "windows", test))]
fn console_tty(hwnd: usize) -> Option<String> {
    (hwnd != 0).then(|| format!("con:{hwnd:x}"))
}

/// Reports false where no process-existence probe exists for this platform.
#[cfg(not(any(unix, target_os = "windows")))]
pub(crate) fn pid_alive(_pid: i64) -> bool {
    false
}

/// Returns the Prime Agent session when this process is directly under its REPL kernel.
///
/// The kernel's owner pid must equal its own parent so CLIs merely inheriting Prime's
/// environment do not receive the Prime agent's deliveries.
pub(crate) fn prime_agent_session(
    self_pid: i64,
    parent: impl Fn(i64) -> Option<i64>,
    environ: impl Fn(i64, &str) -> Option<String>,
) -> String {
    let Some(kernel) = parent(self_pid) else {
        return String::new();
    };
    let Some(worker) = parent(kernel) else {
        return String::new();
    };
    if environ(kernel, PRIME_AGENT_OWNER_ENV) != Some(worker.to_string()) {
        return String::new();
    }
    let Some(id) = environ(kernel, PRIME_AGENT_ENV) else {
        return String::new();
    };
    let session = format!("prime-agent:{id}");
    if !id.is_empty() && valid_session(&session) {
        session
    } else {
        String::new()
    }
}

#[cfg(any(target_os = "linux", test))]
fn env_value(block: &[u8], name: &str) -> Option<String> {
    let prefix = format!("{name}=").into_bytes();
    for entry in block.split(|byte| *byte == 0) {
        if let Some(value) = entry.strip_prefix(prefix.as_slice()) {
            return Some(String::from_utf8_lossy(value).into_owned());
        }
    }
    None
}

#[cfg(any(target_os = "linux", test))]
fn parse_stat_ppid(stat: &str) -> Option<i64> {
    let index = stat.rfind(')')?;
    let fields = stat[index + 1..].split_whitespace().collect::<Vec<_>>();
    if fields.len() < 2 {
        return None;
    }
    let ppid = fields[1].parse::<i64>().ok()?;
    (ppid >= 0).then_some(ppid)
}

#[cfg(any(target_os = "linux", test))]
fn controlling_tty_with_links(mut read_link: impl FnMut(&str) -> Option<String>) -> Option<String> {
    for fd in ["0", "1", "2"] {
        let Some(target) = read_link(fd) else {
            continue;
        };
        if target.starts_with("/dev/tty") || target.starts_with("/dev/pts/") {
            return Some(target);
        }
    }
    None
}

#[cfg(any(target_os = "linux", test))]
fn parent_of_with_read(pid: i64, read: impl FnOnce(i64) -> Option<String>) -> Option<i64> {
    if pid <= 0 {
        return None;
    }
    parse_stat_ppid(&read(pid)?)
}

#[cfg(any(target_os = "linux", test))]
fn env_of_with_read(
    pid: i64,
    name: &str,
    read: impl FnOnce(i64) -> Option<Vec<u8>>,
) -> Option<String> {
    if pid <= 0 || name.is_empty() {
        return None;
    }
    env_value(&read(pid)?, name)
}

#[cfg(any(target_os = "macos", test))]
fn parse_ppid(out: &str) -> Option<i64> {
    let field = out.trim();
    if field.is_empty() || field.bytes().any(|b| matches!(b, b' ' | b'\t' | b'\n')) {
        return None;
    }
    let ppid = field.parse::<i64>().ok()?;
    (ppid > 0).then_some(ppid)
}

#[cfg(any(target_os = "macos", test))]
fn parse_tty(out: &str) -> Option<String> {
    let field = out.trim();
    if field.is_empty() || field == "??" || field == "?" || field == "-" {
        return None;
    }
    if field == "console" {
        return Some("/dev/console".into());
    }
    if field
        .bytes()
        .any(|b| matches!(b, b' ' | b'\t' | b'\n' | b'/'))
    {
        return None;
    }
    Some(format!("/dev/{field}"))
}

#[cfg(any(target_os = "macos", test))]
fn parent_of_with_ps(mut run: impl FnMut(&[&str]) -> Option<String>, pid: i64) -> Option<i64> {
    if pid <= 0 {
        return None;
    }
    parse_ppid(&run(&["-o", "ppid=", "-p", &pid.to_string()])?)
}

#[cfg(any(target_os = "macos", test))]
fn controlling_tty_with_ps(
    mut run: impl FnMut(&[&str]) -> Option<String>,
    pid: i64,
) -> Option<String> {
    if pid <= 0 {
        return None;
    }
    parse_tty(&run(&["-o", "tty=", "-p", &pid.to_string()])?)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg(any(target_os = "windows", test))]
struct ProcRecord {
    pid: u32,
    ppid: u32,
    started: u64,
}

#[cfg(any(target_os = "windows", test))]
const WINDOWS_SYSTEM_PID: u32 = 4;

#[cfg(any(target_os = "windows", test))]
fn parent_in(table: &[ProcRecord], pid: i64) -> Option<i64> {
    if pid <= 0 || pid > i64::from(u32::MAX) {
        return None;
    }
    let child = table.iter().find(|row| row.pid == pid as u32)?;
    if child.ppid == 0 || child.ppid == WINDOWS_SYSTEM_PID || child.ppid == child.pid {
        return None;
    }
    let parent = table.iter().find(|row| row.pid == child.ppid)?;
    if parent.started != 0 && child.started != 0 && parent.started > child.started {
        return None;
    }
    Some(i64::from(child.ppid))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_tty() -> Option<String> {
        None
    }

    fn ok_cwd() -> Result<String, std::io::Error> {
        Ok("/home/agent/work".into())
    }

    #[test]
    fn seat_sources_and_precedence() {
        let yes_tty = || Some("/dev/pts/7".to_string());
        assert_eq!(
            seat_with(
                |key| match key {
                    "MAIRC_SEAT" => "bench3".into(),
                    "TMUX_PANE" => "%12".into(),
                    _ => String::new(),
                },
                yes_tty,
                ok_cwd,
            ),
            "env:bench3"
        );
        assert_eq!(
            seat_with(
                |key| if key == "TMUX_PANE" {
                    "%12".into()
                } else {
                    String::new()
                },
                yes_tty,
                ok_cwd,
            ),
            "tmux:%12"
        );
        assert_eq!(
            seat_with(|_| String::new(), yes_tty, ok_cwd),
            "tty:/dev/pts/7"
        );
        assert_eq!(
            seat_with(|_| String::new(), no_tty, ok_cwd),
            "cwd:/home/agent/work"
        );
    }

    #[test]
    fn long_seat_is_cut_with_hash() {
        let long = format!("/home/agent/{}", "deep".repeat(125));
        let other = format!("/home/agent/{}", "peep".repeat(125));
        let a = seat_with(|_| String::new(), no_tty, || Ok::<_, std::io::Error>(long));
        let b = seat_with(|_| String::new(), no_tty, || Ok::<_, std::io::Error>(other));
        assert!(a.len() <= MAX_SEAT);
        assert!(a.starts_with("cwd:") && a.contains('~'));
        assert_ne!(a, b);
    }

    #[test]
    fn ancestors_match_go_walk() {
        let chain = |pid: i64| (pid > 1).then_some(pid - 1);
        let got = ancestors(13, 8, chain);
        assert_eq!(got, vec![12, 11, 10, 9, 8, 7, 6, 5]);
        assert_eq!(ancestors(4, 8, chain), vec![3, 2]);
        let broken = |pid: i64| {
            if pid == 10 {
                None
            } else {
                (pid > 1).then_some(pid - 1)
            }
        };
        assert_eq!(ancestors(12, 8, broken), vec![11, 10]);
        assert_eq!(ancestors(9, 8, Some), Vec::<i64>::new());
        assert_eq!(ancestors(9, 0, chain), Vec::<i64>::new());
    }

    #[test]
    fn host_names_and_seat_round_trip() {
        assert_eq!(
            host_name_with(|| Ok::<_, ()>("  BuildBox.Example.NET \n".into())),
            "buildbox.example.net"
        );
        assert_eq!(
            host_name_with(|| Ok::<_, ()>("my host_1/é".into())),
            "my-host-1--"
        );
        assert_eq!(host_name_with(|| Ok::<_, ()>("".into())), "unknown");
        assert_eq!(host_name_with(|| Err::<String, _>("no name")), "unknown");
        for (seat, host, legacy) in [
            ("@buildbox/tmux:%12", "buildbox", "tmux:%12"),
            ("@buildbox/cwd:/work/a@b/c", "buildbox", "cwd:/work/a@b/c"),
            ("tmux:%12", "", "tmux:%12"),
            ("@nothing", "", "@nothing"),
        ] {
            assert_eq!(host_of(seat), host);
            assert_eq!(super::legacy(seat), legacy);
        }
    }

    #[test]
    fn session_id_rules() {
        assert!(valid_session("0a1b2c3d-4e5f-6789-abcd-ef0123456789"));
        assert!(valid_session(&"s".repeat(200)));
        for bad in ["", "has space", "tab\there", "non-ascii-é", "ctrl\x01"] {
            assert!(!valid_session(bad), "{bad}");
        }
        assert!(!valid_session(&"s".repeat(201)));
        assert_eq!(
            session_from_env_with(|key| match key {
                "GEMINI_SESSION_ID" => "g-1".into(),
                "GROK_SESSION_ID" => "k-1".into(),
                _ => String::new(),
            }),
            "g-1"
        );
    }

    #[test]
    fn own_seat_suffixes_are_removed_repeatedly() {
        let own = own_seat("@pc/cwd:/w", "3fa91c0e77aa");
        assert_eq!(own, "@pc/cwd:/w#3fa91c0e");
        assert_eq!(shared_seat(&own), "@pc/cwd:/w");
        let twice = own_seat(&own, "00112233");
        assert_eq!(shared_seat(&twice), "@pc/cwd:/w");
        assert_eq!(shared_seat("@pc/cwd:/w/issue#12"), "@pc/cwd:/w/issue#12");
        assert_eq!(shared_seat("@pc/cwd:/w#3FA91C0E"), "@pc/cwd:/w#3FA91C0E");
        assert_eq!(host_of(&own), "pc");
        assert_eq!(legacy(&own), "cwd:/w#3fa91c0e");
    }

    #[test]
    fn prime_agent_session_comes_only_from_kernel() {
        let parent = |pid: i64| match pid {
            100 => Some(90),
            90 => Some(80),
            200 => Some(190),
            190 => Some(180),
            180 => Some(90),
            _ => None,
        };
        let env = |pid: i64, name: &str| {
            if pid == 90 && name == PRIME_AGENT_ENV {
                Some("d9bcc8147c3a".into())
            } else if pid == 90 && name == PRIME_AGENT_OWNER_ENV {
                Some("80".into())
            } else {
                None
            }
        };
        assert_eq!(
            prime_agent_session(100, parent, env),
            "prime-agent:d9bcc8147c3a"
        );
        assert_eq!(prime_agent_session(200, parent, env), "");
        assert_eq!(prime_agent_session(300, parent, env), "");
        assert_eq!(
            env_value(
                b"A=1\0PRIME_AGENT_KERNEL_OWNER_PID=80\0B=2\0",
                PRIME_AGENT_OWNER_ENV
            ),
            Some("80".into())
        );
    }

    #[test]
    fn ps_parsers_match_go_tables() {
        assert_eq!(parse_ppid("77\n"), Some(77));
        assert_eq!(parse_ppid("   4242\n"), Some(4242));
        for bad in [
            "",
            "  \n",
            "PPID\n",
            "77 1234\n",
            "0\n",
            "-3\n",
            "launchd\n",
        ] {
            assert_eq!(parse_ppid(bad), None, "{bad}");
        }
        assert_eq!(parse_tty("ttys001\n"), Some("/dev/ttys001".into()));
        assert_eq!(parse_tty("console\n"), Some("/dev/console".into()));
        assert_eq!(parse_tty("TTY\n"), Some("/dev/TTY".into()));
        for bad in ["??\n", "?\n", "-\n", "", "/dev/ttys003\n"] {
            assert_eq!(parse_tty(bad), None, "{bad}");
        }
        fn ps(args: &[&str]) -> Option<String> {
            match args[1] {
                "ppid=" => Some("  42\n".into()),
                "tty=" => Some("ttys003\n".into()),
                _ => None,
            }
        }
        assert_eq!(parent_of_with_ps(ps, 100), Some(42));
        assert_eq!(
            controlling_tty_with_ps(ps, 100),
            Some("/dev/ttys003".into())
        );
        assert_eq!(parent_of_with_ps(|_| None, 100), None);
        assert_eq!(controlling_tty_with_ps(|_| None, 100), None);
        assert_eq!(parent_of_with_ps(|_| Some("bad".into()), 100), None);
    }

    #[test]
    fn stat_parser_accepts_parentheses_in_command() {
        assert_eq!(parse_stat_ppid("1234 (bash) S 77 1234 0 0"), Some(77));
        assert_eq!(
            parse_stat_ppid("1234 (my (odd) name) R 77 1234 0 0"),
            Some(77)
        );
        for bad in [
            "",
            "1234 bash S 77",
            "1234 (bash)",
            "1234 (bash) S",
            "x (y) S zzz",
        ] {
            assert_eq!(parse_stat_ppid(bad), None, "{bad}");
        }
    }

    #[test]
    fn windows_parent_table_checks_reuse_and_missing_parents() {
        let table = [
            ProcRecord {
                pid: 100,
                ppid: 50,
                started: 2000,
            },
            ProcRecord {
                pid: 50,
                ppid: 10,
                started: 1000,
            },
            ProcRecord {
                pid: 10,
                ppid: 4,
                started: 500,
            },
            ProcRecord {
                pid: 200,
                ppid: 77,
                started: 3000,
            },
            ProcRecord {
                pid: 300,
                ppid: 60,
                started: 1500,
            },
            ProcRecord {
                pid: 60,
                ppid: 10,
                started: 2500,
            },
            ProcRecord {
                pid: 400,
                ppid: 0,
                started: 100,
            },
            ProcRecord {
                pid: 500,
                ppid: 500,
                started: 100,
            },
            ProcRecord {
                pid: 600,
                ppid: 50,
                started: 0,
            },
            ProcRecord {
                pid: 700,
                ppid: 10,
                started: 900,
            },
        ];
        assert_eq!(parent_in(&table, 100), Some(50));
        assert_eq!(parent_in(&table, 10), None);
        assert_eq!(parent_in(&table, 200), None);
        assert_eq!(parent_in(&table, 300), None);
        assert_eq!(parent_in(&table, 400), None);
        assert_eq!(parent_in(&table, 500), None);
        assert_eq!(parent_in(&table, 600), Some(50));
        assert_eq!(parent_in(&table, 700), Some(10));
        assert_eq!(parent_in(&table, 999), None);
        assert_eq!(parent_in(&table, 0), None);
        assert_eq!(parent_in(&table, -3), None);
        assert_eq!(parent_in(&table, i64::from(u32::MAX) + 1), None);
    }

    #[test]
    fn windows_ancestors_stop_where_the_snapshot_stops_vouching() {
        let table = [
            ProcRecord {
                pid: 900,
                ppid: 100,
                started: 3000,
            },
            ProcRecord {
                pid: 100,
                ppid: 50,
                started: 2000,
            },
            ProcRecord {
                pid: 50,
                ppid: 10,
                started: 1000,
            },
            ProcRecord {
                pid: 10,
                ppid: 4,
                started: 500,
            },
        ];
        assert_eq!(
            ancestors(900, 8, |pid| parent_in(&table, pid)),
            vec![100, 50, 10]
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn live_identity_probes_agree_with_a_fresh_parent_and_a_reaped_child() {
        const PARENT: &str = "MAIRC_TEST_EXPECT_PARENT";
        let pid = i64::from(std::process::id());
        assert!(pid_alive(pid));
        for invalid in [0, -1, i64::from(i32::MAX)] {
            assert!(!pid_alive(invalid));
        }
        #[cfg(target_os = "linux")]
        if let Some(tty) = controlling_tty() {
            assert!(tty.starts_with("/dev/tty") || tty.starts_with("/dev/pts/"));
        }
        if let Ok(parent) = std::env::var(PARENT) {
            assert_eq!(parent_of(pid), Some(parent.parse().unwrap()));
            return;
        }
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "identity::tests::live_identity_probes_agree_with_a_fresh_parent_and_a_reaped_child"])
            .env(PARENT, pid.to_string())
            .spawn().unwrap();
        let child_pid = i64::from(child.id());
        assert!(child.wait().unwrap().success());
        // Keep the handle open on Windows to exercise an exited process with a retained PID.
        assert!(!pid_alive(child_pid));
        drop(child);
    }

    #[test]
    fn pid_liveness_uses_fake_platform_probes_only() {
        use std::cell::Cell;
        let seen = Cell::new(0);
        assert!(pid_alive_posix_with(42, 1, |pid| {
            seen.set(pid);
            Ok(())
        }));
        assert_eq!(seen.get(), 42);
        assert!(pid_alive_posix_with(42, 1, |_| Err(1)));
        assert!(!pid_alive_posix_with(42, 1, |_| Err(3)));
        for pid in [0, -1, i64::from(i32::MAX) + 1] {
            assert!(!pid_alive_posix_with(pid, 1, |_| unreachable!(
                "invalid pid reached the probe"
            )));
        }

        let seen = Cell::new(0);
        assert!(pid_alive_windows_with(77, |pid| {
            seen.set(pid);
            true
        }));
        assert_eq!(seen.get(), 77);
        assert!(!pid_alive_windows_with(77, |_| false));
        for pid in [0, -1, i64::from(u32::MAX) + 1] {
            assert!(!pid_alive_windows_with(pid, |_| unreachable!(
                "invalid pid reached OpenProcess"
            )));
        }
    }

    #[test]
    fn windows_console_seat_is_hex_or_absent() {
        assert_eq!(console_tty(0), None);
        assert_eq!(console_tty(0xabc123), Some("con:abc123".into()));
    }

    #[test]
    fn linux_probes_use_injected_reads_and_validate_ttys() {
        let tty = controlling_tty_with_links(|fd| match fd {
            "0" => Some("pipe:[123]".into()),
            "1" => Some("/dev/pts/8".into()),
            _ => panic!("a valid stdout tty must stop the scan"),
        });
        assert_eq!(tty, Some("/dev/pts/8".into()));
        assert_eq!(
            controlling_tty_with_links(|fd| match fd {
                "0" => Some("/dev/tty1".into()),
                _ => panic!("a valid stdin tty must stop the scan"),
            }),
            Some("/dev/tty1".into())
        );
        assert_eq!(controlling_tty_with_links(|_| None), None);
        assert_eq!(
            controlling_tty_with_links(|_| Some("/tmp/not-a-tty".into())),
            None
        );

        let seen = std::cell::Cell::new(0);
        assert_eq!(
            parent_of_with_read(99, |pid| {
                seen.set(pid);
                Some("99 (agent (x)) R 42 1 0".into())
            }),
            Some(42)
        );
        assert_eq!(seen.get(), 99);
        assert_eq!(parent_of_with_read(99, |_| None), None);
        assert_eq!(
            parent_of_with_read(0, |_| unreachable!("invalid pid read /proc")),
            None
        );

        let block = b"A=1\0MAIRC_TEST=value\0B=2\0".to_vec();
        assert_eq!(
            env_of_with_read(99, "MAIRC_TEST", move |_| Some(block)),
            Some("value".into())
        );
        assert_eq!(env_of_with_read(99, "MAIRC_TEST", |_| None), None);
        assert_eq!(
            env_of_with_read(99, "", |_| unreachable!("empty name read /proc")),
            None
        );
    }

    #[test]
    fn macos_ps_glue_asks_the_exact_questions() {
        let mut asked = Vec::new();
        {
            let mut run = |args: &[&str]| {
                asked.push(
                    args.iter()
                        .map(|arg| (*arg).to_string())
                        .collect::<Vec<_>>(),
                );
                Some("4242\n".into())
            };
            assert_eq!(parent_of_with_ps(&mut run, 99), Some(4242));
        }
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].join(" "), "-o ppid= -p 99");
        assert_eq!(
            parent_of_with_ps(|_| Some("4242\n".into()), 0),
            None,
            "pid zero must not invoke ps"
        );

        let mut asked = Vec::new();
        {
            let mut run = |args: &[&str]| {
                asked.push(
                    args.iter()
                        .map(|arg| (*arg).to_string())
                        .collect::<Vec<_>>(),
                );
                Some("ttys012\n".into())
            };
            assert_eq!(
                controlling_tty_with_ps(&mut run, 99),
                Some("/dev/ttys012".into())
            );
        }
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].join(" "), "-o tty= -p 99");
        assert_eq!(
            controlling_tty_with_ps(|_| Some("ttys012\n".into()), -1),
            None,
            "negative pids must not invoke ps"
        );
    }

    #[test]
    fn inherited_claude_variables_never_become_the_seat() {
        for use_tmux in [true, false] {
            let base = |key: &str| {
                if use_tmux && key == "TMUX_PANE" {
                    "%9".into()
                } else {
                    String::new()
                }
            };
            let inherited = |key: &str| match key {
                "CLAUDE_CODE_SESSION_ID" => "claude-parent".into(),
                "CLAUDE_PID" => "4242".into(),
                "DEVIN_PROJECT_DIR" => "/w".into(),
                "TMUX_PANE" if use_tmux => "%9".into(),
                _ => String::new(),
            };
            let cwd = || Ok::<_, std::io::Error>("/w".into());
            assert_eq!(
                seat_with(inherited, no_tty, cwd),
                seat_with(base, no_tty, cwd)
            );
        }
    }
}
