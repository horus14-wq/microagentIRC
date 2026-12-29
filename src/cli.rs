//! Dispatch administrative commands and choose the display mode for live room traffic.
//! The process receives the exit status returned by run. Invalid command syntax returns two.

mod federation;
mod human;
mod join;
mod screen;
mod tail;
mod term;
mod token;

use crate::config::{self, Paths};
use serde::Deserialize;
use std::io::{IsTerminal, Write};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// The usage line printed for an unknown command or a missing one.
const USAGE_LINE: &str = "usage: mairc <command>\n  mairc daemon        run the chat daemon\n  mairc status        show whether the daemon is running\n  mairc release <name>  let an agent name go\n  mairc config [get|set|unset <key> [<value>]]\n  mairc token <rotate|add|mode|list|revoke> [args]\n  mairc tail [--since <duration>] [--room <#name>] [--screen | --human [--digest <duration>] [--quiet HH:MM-HH:MM]]\n  mairc hook <event>   read the hook payload on stdin\n  mairc notify <room> <text>  post to a room\n  mairc inbox [--wait]  print new messages\n  mairc review <id> <approve|reject> [note]\n  mairc version        print the version\n  mairc install [--bin <path>] [--yes] [--no-docs] [--no-notify] [--no-hook] [--force] [--uninstall] [--purge-home]";

/// `run` executes one command line whose first element is the command name and returns the process
/// exit code. It is the entry point the root dispatcher calls for `config`, `token`, `status`,
/// `release` and `tail`; other commands get the usage line and 2.
pub async fn run(args: &[String]) -> i32 {
    let getenv = |k: &str| std::env::var(k).unwrap_or_default();
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();
    let mut out = stdout.lock();
    let mut err_out = stderr.lock();
    let tty = std::io::stdout().is_terminal();
    dispatch(args, &getenv, &mut out, &mut err_out, tty, None).await
}

/// `dispatch` routes one parsed command line. `cancel` is the shutdown token for `tail --screen`;
/// tests pass a fresh token that never fires.
pub(crate) async fn dispatch(
    args: &[String],
    getenv: &dyn Fn(&str) -> String,
    out: &mut dyn Write,
    err_out: &mut dyn Write,
    tty: bool,
    cancel: Option<&CancellationToken>,
) -> i32 {
    let Some(cmd) = args.first() else {
        let _ = writeln!(err_out, "{USAGE_LINE}");
        return 2;
    };
    match cmd.as_str() {
        "join" => join::run(&args[1..]),
        "spoke-service" => join::service(&args[1..]),
        "federation" => federation::run(&args[1..]),
        "config" => cmd_config(&args[1..], getenv, out, err_out).await,
        "token" => token::cmd_token(&args[1..], getenv, out, err_out).await,
        "status" => {
            if !no_args("status", &args[1..], err_out) {
                2
            } else {
                cmd_status(getenv, out).await
            }
        }
        "release" => cmd_release(&args[1..], getenv, out, err_out).await,
        "tail" => {
            let owned;
            let cancel = match cancel {
                Some(c) => c,
                None => {
                    owned = CancellationToken::new();
                    spawn_shutdown(&owned);
                    &owned
                }
            };
            tail::run_tail(cancel, &args[1..], getenv, out, err_out, tty).await
        }
        _ => {
            let _ = writeln!(err_out, "{USAGE_LINE}");
            2
        }
    }
}

/// `noArgs`: Go's flag package accepts only `--` or nothing for a command without flags.
fn no_args(name: &str, args: &[String], err_out: &mut dyn Write) -> bool {
    let ok = args.is_empty() || (args.len() == 1 && args[0] == "--");
    if !ok {
        let _ = writeln!(err_out, "usage: mairc {name}");
    }
    ok
}

/// `daemonStatus` is the `/v1/status` JSON the daemon answers.
#[derive(Debug, Default, Deserialize)]
struct DaemonStatus {
    #[serde(default)]
    version: String,
    #[serde(default)]
    uptime_s: i64,
    #[serde(default)]
    agents: i64,
    #[serde(default)]
    sessions: i64,
}

/// `fetchStatus` GETs `/v1/status` with the hub token; any failure means "not running".
async fn fetch_status(getenv: &dyn Fn(&str) -> String) -> Option<DaemonStatus> {
    let p = config::resolve_paths_env(getenv).ok()?;
    let settings = config::load(&p.config).ok()?;
    let token = config::read_token(&p.token).ok()?;
    let client = control_client()?;
    let resp = client
        .get(format!("{}{}", config::base_url(&settings), "/v1/status"))
        .header(reqwest::header::AUTHORIZATION, bearer(&token))
        .timeout(Duration::from_secs(1))
        .send()
        .await
        .ok()?;
    if resp.status() != reqwest::StatusCode::OK {
        return None;
    }
    resp.json::<DaemonStatus>().await.ok()
}

/// `runStatus` prints "not running" (exit 1) or the one-line summary.
async fn cmd_status(getenv: &dyn Fn(&str) -> String, out: &mut dyn Write) -> i32 {
    if let Ok(p) = config::resolve_paths_env(getenv)
        && crate::spoke::configured(&p.home)
    {
        return crate::spoke::status(&p.home, out).await;
    }
    match fetch_status(getenv).await {
        None => {
            let _ = writeln!(out, "not running");
            1
        }
        Some(st) => {
            let _ = writeln!(
                out,
                "running {}, {} agents, {} sessions, up {}",
                st.version,
                st.agents,
                st.sessions,
                go_duration_secs(st.uptime_s)
            );
            0
        }
    }
}

/// `runRelease` posts `/v1/release` with the agent name and maps the status to the exit code and text.
async fn cmd_release(
    args: &[String],
    getenv: &dyn Fn(&str) -> String,
    out: &mut dyn Write,
    err_out: &mut dyn Write,
) -> i32 {
    if args.len() != 1 || args[0].trim().is_empty() || args[0].starts_with('-') {
        let _ = writeln!(err_out, "usage: mairc release <name>");
        return 2;
    }
    let name = args[0].trim();
    let code = match post_release(getenv, name).await {
        Err(_) => {
            let _ = writeln!(err_out, "mairc daemon unavailable");
            return 1;
        }
        Ok(code) => code,
    };
    match code {
        204 => {
            let _ = writeln!(out, "released {name}");
            0
        }
        404 => {
            let _ = writeln!(err_out, "unknown: {name}");
            1
        }
        409 => {
            let _ = writeln!(err_out, "name in use");
            1
        }
        403 => {
            let _ = writeln!(err_out, "hub only");
            1
        }
        n => {
            let _ = writeln!(err_out, "daemon answered {n}");
            1
        }
    }
}

/// `postRelease` POSTs `{"name": name}` to `/v1/release` and returns the status code.
async fn post_release(getenv: &dyn Fn(&str) -> String, name: &str) -> Result<u16, String> {
    let p = config::resolve_paths_env(getenv)?;
    let settings = config::load(&p.config)?;
    let token = config::read_token(&p.token)?;
    let client = control_client().ok_or("no client")?;
    let body = serde_json::json!({ "name": name }).to_string();
    let resp = client
        .post(format!("{}{}", config::base_url(&settings), "/v1/release"))
        .header(reqwest::header::AUTHORIZATION, bearer(&token))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .timeout(Duration::from_secs(1))
        .body(body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    Ok(resp.status().as_u16())
}

/// `controlClient`: no proxy, no keep-alive — the daemon answers on loopback or through the hub.
fn control_client() -> Option<reqwest::Client> {
    crate::http_client()
        .no_proxy()
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()
}

/// The `Authorization: Bearer <token>` header value; an invalid token degrades to an empty one rather
/// than panicking, and the daemon then answers 401 like it would for a wrong token.
fn bearer(token: &str) -> reqwest::header::HeaderValue {
    reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
        .unwrap_or_else(|_| reqwest::header::HeaderValue::from_static("Bearer "))
}

/// `reload` tells the running daemon to re-read its files; used after `config set` and `token` verbs.
/// `errNotRunning` is the one error `token`'s `applied` treats as success.
pub(crate) const ERR_NOT_RUNNING: &str = "daemon not running";

/// `reload` reloads the daemon's configuration through `/v1/reload`.
pub(crate) async fn reload(p: &Paths) -> Result<(), String> {
    let token = config::read_token(&p.token).map_err(|_| ERR_NOT_RUNNING)?;
    reload_with(p, &token).await
}

/// `reloadWith` POSTs `/v1/reload` with `token`: a spoke hub answers 204, a hub answers 200. A refused
/// or unreachable daemon is `ERR_NOT_RUNNING`.
pub(crate) async fn reload_with(p: &Paths, token: &str) -> Result<(), String> {
    let settings = config::load(&p.config)?;
    let client = control_client().ok_or(ERR_NOT_RUNNING)?;
    let resp = client
        .post(format!("{}{}", config::base_url(&settings), "/v1/reload"))
        .header(reqwest::header::AUTHORIZATION, bearer(token))
        .timeout(Duration::from_secs(1))
        .send()
        .await
        .map_err(|_| ERR_NOT_RUNNING)?;
    let status = resp.status().as_u16();
    if status == 204 || status == 200 {
        return Ok(());
    }
    let body = resp.bytes().await.unwrap_or_default();
    let text = String::from_utf8_lossy(&body[..body.len().min(512)])
        .trim()
        .to_owned();
    if !text.is_empty() {
        return Err(text);
    }
    Err(format!("daemon answered {status}"))
}

/// `spawnShutdown` wires SIGINT/SIGTERM (and CTRL_C_EVENT on Windows through tokio) to `cancel`,
/// like `shutdownSignals` plus `signal.NotifyContext` in Go.
fn spawn_shutdown(cancel: &CancellationToken) {
    let cancel = cancel.clone();
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut term = signal(SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = async { if let Some(t) = term.as_mut() { t.recv().await; } else { std::future::pending::<()>().await } } => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        cancel.cancel();
    });
}

/// `goDuration` renders whole seconds the way `time.Duration.String` does for `status` and `--human`
/// ages: "1h2m3s", "2m0s", "5s".
pub(crate) fn go_duration_secs(secs: i64) -> String {
    if secs < 0 {
        return format!("-{}", go_duration_secs(secs.unsigned_abs() as i64));
    }
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}h{m}m{s}s")
    } else if m > 0 {
        format!("{m}m{s}s")
    } else {
        format!("{s}s")
    }
}

/// `cmdConfig` runs `mairc config`; the daemon reload is the same one `token` uses.
async fn cmd_config(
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
    // Like Go's runConfig closure: a hub setting means this machine's daemon is not the one to reload.
    let mut maybe_reload = || {
        let p = p.clone();
        async move {
            if let Ok(s) = config::load(&p.config)
                && !s.hub.is_empty()
            {
                return Ok(());
            }
            reload(&p).await
        }
    };
    config::run(args, &p, out, err_out, Some(&mut maybe_reload)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_util::sync::CancellationToken;

    fn no_env(_: &str) -> String {
        String::new()
    }

    fn home_env(k: &str) -> String {
        if k == "MAIRC_HOME" {
            "/tmp/mairc-cli-test".to_owned()
        } else {
            String::new()
        }
    }

    async fn run(args: &[&str], getenv: &dyn Fn(&str) -> String) -> (i32, String, String) {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let cancel = CancellationToken::new();
        let code = dispatch(&args, getenv, &mut out, &mut err, false, Some(&cancel)).await;
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    /// The rows of Go's TestUsageAndExitCodes that belong to this slice.
    #[tokio::test]
    async fn usage_and_exit_codes() {
        let (code, out, err) = run(&["status", "-v"], &no_env).await;
        assert_eq!(
            (code, out.as_str(), err.as_str()),
            (2, "", "usage: mairc status\n")
        );
        // "--" alone is accepted; with no daemon reachable the answer is "not running".
        let (code, out, _) = run(&["status", "--"], &no_env).await;
        assert_eq!((code, out.as_str()), (1, "not running\n"));
        for args in [
            &["release"][..],
            &["release", "-x"][..],
            &["release", "a", "b"][..],
        ] {
            let (code, _, err) = run(args, &no_env).await;
            assert_eq!(
                (code, err.as_str()),
                (2, "usage: mairc release <name>\n"),
                "{args:?}"
            );
        }
        for args in [
            &["tail", "--room", "team"][..],
            &["tail", "--since", "soon"][..],
            &["tail", "--since", "-1m"][..],
            &["tail", "room"][..],
            &["tail", "--bogus"][..],
            &["tail", "--screen", "--human"][..],
            // The --human flag combinations Go's TestHumanTail rejects.
            &["tail", "--human", "--quiet", "22:00-24:00"][..],
            &["tail", "--human", "--quiet", "02:00-02:00"][..],
            &["tail", "--human", "--digest", "-1s"][..],
            &["tail", "--digest", "1m"][..],
        ] {
            let (code, out, err) = run(args, &no_env).await;
            assert_eq!(code, 2, "{args:?}");
            assert!(out.is_empty(), "{args:?}");
            assert_eq!(err, format!("{}\n", tail::USAGE), "{args:?}");
        }
        // token resolves its paths before checking the subcommand, so it needs a home dir.
        for args in [&["token"][..], &["token", "bogus"][..]] {
            let (code, _, err) = run(args, &home_env).await;
            assert_eq!(code, 2, "{args:?}");
            assert!(err.starts_with("usage: mairc token "), "{args:?}: {err}");
        }
        let (code, _, err) = run(&["config", "bogus"], &home_env).await;
        assert_eq!(code, 2);
        assert!(err.starts_with("usage: mairc config"), "{err}");
    }
}
