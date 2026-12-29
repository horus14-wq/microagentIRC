//! `mairc token`: the hub's own token and the tokens of the other machines that join it.
//!
//! Mirrors Go `cmd/mairc/token.go`: `rotate`, `add`, `mode`, `list`, `revoke`. Every change is put in
//! force by asking the running daemon to reload (`super::reload` / `reload_with`); with no daemon
//! running it takes effect when one starts.

use crate::cli::{ERR_NOT_RUNNING, reload, reload_with};
use crate::config::{self, Paths};
use crate::core::now_ms;
use crate::identity;
use std::io::Write;

/// `subcommandUsage` is the usage line of `mairc token`.
const SUBCOMMAND_USAGE: &str = "usage: mairc token rotate [--now] | add <machine> [--read-only | --send-to <names>] | mode <machine> full|read|send-to <names> | list | revoke <machine>";

/// `previousTokenGrace` is how long a rotated hub token keeps working for the hub's own agents.
const PREVIOUS_TOKEN_GRACE_MS: i64 = 24 * 3600 * 1000;

/// `runToken` implements `mairc token` and returns the process exit code.
pub(super) async fn cmd_token(
    args: &[String],
    getenv: &dyn Fn(&str) -> String,
    out: &mut dyn Write,
    err_out: &mut dyn Write,
) -> i32 {
    let p = match config::resolve_paths_env(getenv) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(err_out, "{e}");
            return 1;
        }
    };
    let machines = config::machines_path(&p.token);
    macro_rules! fail {
        ($e:expr) => {{
            let _ = writeln!(err_out, "mairc token: {}", $e);
            return 1;
        }};
    }
    if (args.len() == 1 || (args.len() == 2 && args[1] == "--now")) && args[0] == "rotate" {
        let at_once = args.len() == 2;
        // "" when there was no token yet.
        let old = config::read_token(&p.token).unwrap_or_default();
        if let Err(e) = config::ensure_home(&p) {
            fail!(e);
        }
        let fresh = config::new_token();
        // Agents already running on this machine hold the old token in memory, and a shim started by an
        // older mairc cannot read the new one: unless told to cut it off now, the old token keeps working
        // for this machine's own agents (and for nothing else) for a day, so nobody is locked out mid-task.
        let here = identity::host();
        let now = now_ms();
        if at_once {
            if let Err(e) = config::revoke_machine(&machines, &here) {
                fail!(e);
            }
        } else if !old.is_empty()
            && let Err(e) =
                config::keep_previous(&machines, &here, &old, now, now + PREVIOUS_TOKEN_GRACE_MS)
        {
            fail!(e);
        }
        if let Err(e) = config::write_token(&p.token, &fresh) {
            fail!(e);
        }
        let _ = writeln!(out, "new hub token written to {}", p.token.display());
        if at_once {
            let _ = writeln!(
                out,
                "the old token is refused from now on: agents on this machine that were started by an older mairc cannot send until their CLI is restarted"
            );
        } else if !old.is_empty() {
            let _ = writeln!(
                out,
                "the old token keeps working until {}, for agents on this machine only ({}); `mairc token rotate --now` cuts it off at once",
                crate::core::rfc3339(now + PREVIOUS_TOKEN_GRACE_MS),
                here
            );
        }
        let _ = writeln!(
            out,
            "other machines that hold a copy of the old hub token must be given their own: mairc token add <machine>"
        );
        return applied(&p, &old, out, err_out).await;
    }
    if (2..=4).contains(&args.len()) && args[0] == "add" {
        let (mode, known) = add_mode(&args[2..]);
        if !known {
            // falls through to usage below
        } else {
            if let Err(e) = config::ensure_home(&p) {
                fail!(e);
            }
            let token = match config::add_machine(&machines, &args[1], &mode, now_ms()) {
                Ok(t) => t,
                Err(e) => fail!(e),
            };
            let _ = writeln!(
                out,
                "token for machine {} (shown once; the hub keeps only its hash):\n{}",
                args[1], token
            );
            let _ = writeln!(
                out,
                "put it in the file `token` in mairc's data directory on {}; it works only for agents on that machine",
                args[1]
            );
            if !mode.is_empty() {
                let _ = writeln!(out, "mode: {}", mode_text(&mode));
            }
            return applied(&p, "", out, err_out).await;
        }
    }
    if (args.len() == 3 || (args.len() == 4 && args[2] == "send-to")) && args[0] == "mode" {
        if args.len() == 3 && args[2] == "send-to" {
            // falls through to usage below
        } else {
            let mode = if args.len() == 4 {
                format!("{}{}", config::MODE_PM, args[3])
            } else {
                args[2].clone()
            };
            let had = match config::set_mode(&machines, &args[1], &mode) {
                Ok(h) => h,
                Err(e) => fail!(e),
            };
            if !had {
                fail!(format!("no token for machine {}", args[1]));
            }
            // SetMode has parsed it.
            let stored = config::parse_mode(&mode)
                .map(|(s, _)| s)
                .unwrap_or_default();
            let _ = writeln!(out, "machine {}, mode: {}", args[1], mode_text(&stored));
            return applied(&p, "", out, err_out).await;
        }
    }
    if args.len() == 1 && args[0] == "list" {
        let listed = match config::load_machines(&machines) {
            Ok(l) => l,
            Err(e) => fail!(e),
        };
        if listed.is_empty() {
            let _ = writeln!(out, "no machine tokens");
            return 0;
        }
        // Last use is the daemon's record; one it cannot read is shown as never rather than failing the list.
        let used = config::load_used(&config::used_path(&p.token)).unwrap_or_default();
        let now = now_ms();
        for (name, m) in &listed {
            let last = last_used(used.get(name), &m.sha256, now);
            if !m.until.is_empty() {
                let _ = writeln!(
                    out,
                    "{}  since {}  (the previous hub token, until {})  {}",
                    name, m.created, m.until, last
                );
                continue;
            }
            let _ = writeln!(
                out,
                "{}  since {}  mode: {}  {}",
                name,
                m.created,
                mode_text(&m.mode),
                last
            );
        }
        return 0;
    }
    if args.len() == 2 && args[0] == "revoke" {
        let had = match config::revoke_machine(&machines, &args[1]) {
            Ok(h) => h,
            Err(e) => fail!(e),
        };
        if !had {
            fail!(format!("no token for machine {}", args[1]));
        }
        let _ = writeln!(out, "revoked the token of machine {}", args[1]);
        return applied(&p, "", out, err_out).await;
    }
    let _ = writeln!(err_out, "{SUBCOMMAND_USAGE}");
    2
}

/// `addMode` turns the flags after `mairc token add <machine>` into a mode as `parse_mode` reads it.
/// `known` is false for anything but nothing, `--read-only` or `--send-to <names>`.
fn add_mode(flags: &[String]) -> (String, bool) {
    match flags {
        [] => (String::new(), true),
        [f] if f == "--read-only" => (config::MODE_READ.to_owned(), true),
        [f, names] if f == "--send-to" => (format!("{}{}", config::MODE_PM, names), true),
        _ => (String::new(), false),
    }
}

/// `lastUsed` shows when a machine token was last used, as the daemon recorded it: "never used", or
/// its age in whole minutes under an hour, whole hours under two days, else whole days. A use recorded
/// for another token of the same machine (one revoked and made again) is not this token's.
fn last_used(use_: Option<&config::Use>, hash: &str, now: i64) -> String {
    let Some(u) = use_ else {
        return "never used".into();
    };
    let Some(at) = crate::core::parse_rfc3339(&u.at) else {
        return "never used".into();
    };
    if u.sha256 != hash {
        return "never used".into();
    }
    let age = (now - at).max(0);
    if age < 3_600_000 {
        format!("last used {}m ago", age / 60_000)
    } else if age < 172_800_000 {
        format!("last used {}h ago", age / 3_600_000)
    } else {
        format!("last used {}d ago", age / 86_400_000)
    }
}

/// `modeText` shows a stored mode as `mairc token mode` takes it: full, read or send-to <names>.
fn mode_text(stored: &str) -> String {
    if let Some(names) = stored.strip_prefix(config::MODE_PM) {
        return format!("send-to {names}");
    }
    if stored.is_empty() {
        return config::MODE_FULL.to_owned();
    }
    stored.to_owned()
}

/// `applied` asks the running daemon to read the tokens again and says whether the change is in force.
/// `present` is the token to ask with: the old hub token after a rotation (the daemon does not know the
/// new one yet), or "" for the current one.
async fn applied(p: &Paths, present: &str, out: &mut dyn Write, err_out: &mut dyn Write) -> i32 {
    let err = if !present.is_empty() {
        reload_with(p, present).await
    } else {
        reload(p).await
    };
    match err {
        Ok(()) => {
            let _ = writeln!(out, "in force: the running daemon has reloaded its tokens");
            0
        }
        Err(e) if e == ERR_NOT_RUNNING => {
            let _ = writeln!(
                out,
                "no daemon is running: the change takes effect when one starts"
            );
            0
        }
        Err(e) => {
            let _ = writeln!(
                err_out,
                "mairc token: written, but the daemon did not reload: {e}"
            );
            1
        }
    }
}
