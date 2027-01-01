//! Check daemon access, detect configured clients and suggest a specific fix for each problem.
//! The optional live check can launch an installed CLI and use its paid credentials.
//! Injectable probes keep offline tests independent of real installations.

#[cfg(test)]
mod smoke;

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use super::install::status::Status;

/// Test whether the configured daemon answers its health endpoint.
pub(crate) type HealthProbe = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;
/// StatusProbe asks /v1/status with the token; returns (sessions, agents).
pub(crate) type StatusProbe = Arc<dyn Fn() -> Result<(i32, i32), String> + Send + Sync>;
/// HookProbe runs a recorded hook command, returning what it printed.
pub(crate) type HookProbe = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;
/// LiveProbe runs one headless prompt through a CLI; Ok(true) means the
/// daemon saw the session the run opened.
pub(crate) type LiveProbe = Arc<dyn Fn(&str) -> Result<bool, String> + Send + Sync>;

/// Probes are the daemon and CLI checks `mairc doctor` runs; each is
/// injectable so tests never touch a real daemon or CLI.
#[derive(Default)]
pub(crate) struct Probes {
    /// Health asks the daemon for /healthz; Ok means it answers.
    pub health: Option<HealthProbe>,
    /// Status asks the daemon for /v1/status with the token; Err means the
    /// token was refused or the daemon did not answer (Health has already told
    /// those apart). Returns (sessions, agents).
    pub status: Option<StatusProbe>,
    /// Hook runs a recorded hook command with an empty stdin from the way
    /// mairc's hook would be invoked, returning what it printed. Err covers a
    /// command that cannot start or exits non-zero.
    pub hook: Option<HookProbe>,
    /// Live runs one headless prompt through a CLI. Ok(true) reports whether
    /// the daemon saw the session the run opened; Err covers a CLI that could
    /// not run at all.
    pub live: Option<LiveProbe>,
}

/// Options is one doctor run (Go's doctor.Options minus the writer).
pub(crate) struct Options<'a> {
    /// Daemon is the base URL the doctor probed, for the line that names it.
    pub daemon: &'a str,
    pub clis: &'a [Status],
    pub probes: &'a Probes,
    /// Live turns on the headless run for the CLIs whose static checks passed.
    /// Spend is asked once per CLI before its run and must return true to
    /// proceed; None means no live run happens.
    pub live: bool,
    pub spend: Option<&'a dyn Fn(&str) -> bool>,
    /// LivePrompt is the one short prompt sent by a live run; empty means
    /// defaultPrompt.
    pub live_prompt: &'a str,
    /// AfterInstall is set by `mairc install` on a machine that runs its own
    /// daemon: a daemon that is not running yet is then reported as such and
    /// is not a problem.
    pub after_install: bool,
}

/// Prompt is the one short prompt a live run sends.
pub(crate) fn prompt() -> &'static str {
    DEFAULT_PROMPT
}

/// defaultPrompt asks for the cheapest possible proof that the MCP server is
/// reachable and answering: one tool call, whose arrival the daemon itself
/// records as an MCP session.
pub(crate) const DEFAULT_PROMPT: &str =
    "Call the mairc tool irc_who once, then stop. Do not read or edit any file.";

/// runChecks prints one line per check and returns the process exit code: 0
/// only when everything checked is healthy (Go's doctor.Run; the cmd entry
/// point is `run`).
pub(crate) fn run_checks(o: &Options, out: &mut dyn Write) -> i32 {
    let mut problems = 0i32;
    let mut configured = 0i32;
    let mut found = 0i32;
    for c in o.clis {
        if c.detected {
            found += 1;
        }
        if c.mcp_present || c.hook_present || c.fallback_present {
            configured += 1;
        }
    }
    let _ = writeln!(out, "mairc doctor: {}", plural(found, "CLI"));
    if !daemon(out, o.probes, o.daemon, o.after_install) {
        problems += 1;
    }
    let mut live = Vec::new();
    for c in o.clis {
        let (ok, line) = cli_line(c, o.probes);
        let _ = writeln!(out, "{line}");
        if !ok {
            problems += 1;
        } else if c.mcp_present {
            live.push(c);
        }
    }
    if configured == 0 && found > 0 {
        let _ = writeln!(out, "nothing is set up yet — run `mairc install`");
    }
    if o.live {
        problems += live_runs(out, o, &live);
    } else if !live.is_empty() {
        let _ = writeln!(
            out,
            "not checked: whether a tool call reaches the daemon — `mairc doctor --live` runs each CLI once (spends your tokens)"
        );
    }
    match problems {
        0 => {
            let _ = writeln!(out, "everything checked is healthy");
        }
        1 => {
            let _ = writeln!(out, "1 problem: the fix is on its line above");
        }
        _ => {
            let _ = writeln!(out, "{problems} problems: the fix is on each line above");
        }
    }
    exit_code(problems)
}

/// exitCode is 0 only when everything checked is healthy.
fn exit_code(problems: i32) -> i32 {
    if problems > 0 { 1 } else { 0 }
}

/// daemon prints the daemon's line and reports whether it is healthy:
/// reachable, and accepting the token. With after_install, a daemon that does
/// not answer yet is healthy.
fn daemon(out: &mut dyn Write, p: &Probes, at: &str, after_install: bool) -> bool {
    let Some(health) = &p.health else {
        let _ = writeln!(out, "daemon: not checked by this build");
        return true;
    };
    if let Err(_e) = health() {
        if after_install {
            let _ = writeln!(
                out,
                "daemon: not running yet — the first CLI that uses mairc starts it"
            );
            return true;
        }
        let _ = writeln!(
            out,
            "daemon: not reachable at {} — start it with `mairc daemon`, or just run any mairc command",
            daemon_at(at)
        );
        return false;
    }
    let res = match &p.status {
        Some(s) => s(),
        None => Ok((0, 0)),
    };
    match res {
        Err(_e) => {
            let _ = writeln!(
                out,
                "daemon: the token was rejected — check $MAIRC_HOME/token; if it is wrong, restart the daemon so it writes a new one"
            );
            false
        }
        Ok((sessions, agents)) => {
            let _ = writeln!(
                out,
                "daemon: ok ({}, {})",
                plural(sessions, "session"),
                plural(agents, "agent")
            );
            true
        }
    }
}

/// daemonAt is the URL shown in the daemon line: the one that was probed, else
/// the default.
fn daemon_at(at: &str) -> &str {
    if at.is_empty() { "127.0.0.1:4747" } else { at }
}

/// cliLine prints one CLI's line and reports whether it is healthy. A CLI that
/// is not on this machine and not configured gets one line and counts as
/// neither healthy nor a problem.
fn cli_line(c: &Status, p: &Probes) -> (bool, String) {
    if !c.problem.is_empty() {
        return (
            false,
            format!(
                "{}: cannot read {} — fix or move that file, then run `mairc install --only {}`",
                c.name, c.problem, c.name
            ),
        );
    }
    if !c.detected && !c.mcp_present && !c.hook_present && !c.fallback_present {
        return (true, format!("{}: not found", c.name));
    }
    if !c.mcp_present {
        return (
            false,
            format!(
                "{}: no mairc MCP entry in {} — run `mairc install --only {}`",
                c.name, c.mcp_path, c.name
            ),
        );
    }
    if !Path::new(&c.mcp_command).is_absolute() {
        return (
            false,
            format!(
                "{}: the MCP entry runs {}, which is not an absolute path — run `mairc install --only {}`",
                c.name,
                go_quote(&c.mcp_command),
                c.name
            ),
        );
    }
    if !executable(&c.mcp_command) {
        return (
            false,
            format!(
                "{}: the MCP entry runs {}, which does not exist — run `mairc install --only {}`",
                c.name, c.mcp_command, c.name
            ),
        );
    }
    if c.hook_path.is_empty() && !c.bridge.is_empty() {
        return (
            true,
            format!(
                "{}: MCP ok — no hook; chat arrives through {} while the daemon runs",
                c.name, c.bridge
            ),
        );
    }
    if c.hook_path.is_empty() {
        let note = if c.fallback_present {
            format!(" (read-it-yourself note in {})", c.fallback_path)
        } else {
            String::new()
        };
        return (
            true,
            format!(
                "{}: MCP ok{} — no hook, so mail arrives when the agent calls irc_read",
                c.name, note
            ),
        );
    }
    if !c.hook_present {
        return (
            false,
            format!(
                "{}: no mairc hook in {} — message delivery is off; run `mairc install --only {}`",
                c.name, c.hook_path, c.name
            ),
        );
    }
    if c.hook_command.is_empty() {
        // A plugin runs `mairc hook` inside the CLI (OpenCode): there is no
        // recorded command to run from here.
        return (
            true,
            format!(
                "{}: ok — MCP in {}, chat plugin in {}",
                c.name, c.mcp_path, c.hook_path
            ),
        );
    }
    let Some(hook) = &p.hook else {
        return (
            true,
            format!("{}: MCP and hook ok (hook not run by this build)", c.name),
        );
    };
    match hook(&c.hook_command) {
        Err(e) => (
            false,
            format!(
                "{}: the hook does not run ({e}) — check `{}` by hand, then run `mairc install --only {}`",
                c.name, c.hook_command, c.name
            ),
        ),
        Ok(output) => {
            if output.trim().is_empty() {
                if !c.hook_notice.is_empty() {
                    // The CLI runs the hook only after a step mairc cannot see
                    // (approving it, trusting the folder): say so instead of a
                    // plain ok, and name the step.
                    let step = c
                        .hook_notice
                        .strip_prefix(format!("{}: ", c.name).as_str())
                        .unwrap_or(&c.hook_notice);
                    (
                        true,
                        format!(
                            "{}: MCP and hook in place — not checkable from outside: {}",
                            c.name, step
                        ),
                    )
                } else {
                    (
                        true,
                        format!("{}: ok — MCP and hook in {}", c.name, c.mcp_path),
                    )
                }
            } else {
                (
                    false,
                    format!(
                        "{}: the hook printed something with nothing new ({}) — check `{}`, then run `mairc install --only {}`",
                        c.name,
                        go_quote(&first_line(&output)),
                        c.hook_command,
                        c.name
                    ),
                )
            }
        }
    }
}

/// liveRuns runs the CLIs whose static checks passed, one at a time, asking
/// before each. It returns how many of them failed (Go's liveRuns).
fn live_runs(out: &mut dyn Write, o: &Options, cs: &[&Status]) -> i32 {
    let (Some(spend), Some(live_probe)) = (o.spend, o.probes.live.as_ref()) else {
        let _ = writeln!(
            out,
            "not checked: whether a tool call reaches the daemon — this build cannot run a CLI"
        );
        return 0;
    };
    let prompt = if o.live_prompt.is_empty() {
        DEFAULT_PROMPT
    } else {
        o.live_prompt
    };
    let mut problems = 0;
    for c in cs {
        // A CLI the doctor has no headless command for is not a problem: it is
        // not checked, and says so.
        if live_command(&c.name, prompt).is_none() {
            let _ = writeln!(
                out,
                "live {}: not checked — mairc doctor has no headless command recorded for it",
                c.name
            );
            continue;
        }
        if !spend(&c.name) {
            let _ = writeln!(out, "live {}: skipped (not run)", c.name);
            continue;
        }
        let _ = writeln!(
            out,
            "live {}: asking it to call irc_who once ({})",
            c.name, prompt
        );
        match live_probe(&c.name) {
            Err(e) => {
                problems += 1;
                let _ = writeln!(
                    out,
                    "live {}: the CLI did not run ({e}) — check `{}` runs, then try again",
                    c.name,
                    first_word(&c.mcp_command)
                );
            }
            Ok(false) => {
                problems += 1;
                let _ = writeln!(
                    out,
                    "live {}: it ran but its tool call did not reach the daemon — check the MCP entry in {}, then run `mairc install --only {}`",
                    c.name, c.mcp_path, c.name
                );
            }
            Ok(true) => {
                let _ = writeln!(out, "live {}: the tool call reached the daemon", c.name);
            }
        }
    }
    problems
}

/// executable reports whether path names an existing file (or on Windows any
/// existing path).
fn executable(path: &str) -> bool {
    match std::fs::metadata(path) {
        Ok(info) => !info.is_dir(),
        Err(_) => false,
    }
}

/// plural renders a count with its noun, singular or not.
fn plural(n: i32, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

/// firstLine is the first line of a hook's output, for the message that
/// quotes it.
fn first_line(s: &str) -> String {
    let s = match s.find('\n') {
        Some(i) => &s[..i],
        None => s,
    };
    if s.len() > 120 {
        // Go slices bytes; keep the same byte cut, then make it valid UTF-8.
        format!("{}…", String::from_utf8_lossy(&s.as_bytes()[..120]))
    } else {
        s.to_string()
    }
}

/// firstWord is the command part of a recorded command line, for a message
/// that names the program to check.
fn first_word(command: &str) -> &str {
    match command.find(' ') {
        Some(i) => &command[..i],
        None => command,
    }
}

/// goQuote renders s the way Go's %q does: double quotes, with control and
/// non-printable characters escaped (strconv.Quote).
fn go_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{7}' => out.push_str("\\a"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\u{b}' => out.push_str("\\v"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c if go_is_print(c) => out.push(c),
            c if (c as u32) <= 0xffff => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push_str(&format!("\\U{:08x}", c as u32)),
        }
    }
    out.push('"');
    out
}

/// goIsPrint is Go's unicode.IsPrint: letters, marks, numbers, punctuation,
/// symbols and the ASCII space — core::printable on the one character.
fn go_is_print(c: char) -> bool {
    let mut buf = [0u8; 4];
    crate::core::printable(c.encode_utf8(&mut buf))
}

/// Run Antigravity with a private server and a session-only allowlist.
/// Headless mode cannot prompt for MCP access. The diagnostic only needs
/// the roster, while the opt-in delivery test needs three different tools.
fn agy_command(prompt: &str, tools: &[&str]) -> Vec<String> {
    let allow: Vec<_> = tools
        .iter()
        .map(|tool| format!("mcp(mairc/{tool})"))
        .collect();
    vec![
        "agy".into(),
        "--no-server".into(),
        "--settings".into(),
        serde_json::json!({"permissions": {"allow": allow}}).to_string(),
        "-p".into(),
        prompt.into(),
    ]
}

/// liveCommand returns the argument list that runs a CLI once, headless, with
/// the prompt in its place. None for a CLI with no recorded command.
pub(crate) fn live_command(cli: &str, prompt: &str) -> Option<Vec<String>> {
    let v: Vec<String> = match cli {
        "agy" => agy_command(prompt, &["irc_who"]),
        "claude" => vec![
            "claude".into(),
            "-p".into(),
            prompt.into(),
            "--model".into(),
            "haiku".into(),
            "--allowedTools".into(),
            "mcp__mairc".into(),
        ],
        "codex" => vec![
            "codex".into(),
            "exec".into(),
            "--skip-git-repo-check".into(),
            "--dangerously-bypass-approvals-and-sandbox".into(),
            prompt.into(),
        ],
        "grok" => vec![
            "grok".into(),
            "-p".into(),
            prompt.into(),
            "--always-approve".into(),
        ],
        "devin" => vec![
            "devin".into(),
            "--respect-workspace-trust".into(),
            "false".into(),
            "--permission-mode".into(),
            "dangerous".into(),
            "-p".into(),
            prompt.into(),
        ],
        "opencode" => vec!["opencode".into(), "run".into(), prompt.into()],
        "prime-agent" => vec!["prime-agent".into(), "-p".into(), prompt.into()],
        "pi" => vec!["pi".into(), "-p".into(), "--yolo".into(), prompt.into()],
        _ => return None,
    };
    Some(v)
}

// ---------------------------------------------------------------------------
// Doctor command and setup checks

/// setupCheck is what one doctor check covers: the install scope, the CLIs
/// (all when only is empty), whether to run each CLI live (asking first
/// unless yes), and whether it follows an install that just wrote the
/// entries.
pub(crate) struct SetupCheck {
    pub scope: String,
    pub only: Vec<String>,
    pub live: bool,
    pub yes: bool,
    pub after_install: bool,
}

/// Print the checks and return the doctor exit code.
/// A local daemon may still be stopped immediately after installation.
pub(crate) fn check_setup(c: SetupCheck) -> i32 {
    use std::io::Write;
    let p = match crate::config::resolve_paths() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let mut settings = match crate::config::load(&p.config) {
        Ok(s) => s,
        Err(e) => {
            let stdout = std::io::stdout();
            let mut out = stdout.lock();
            let _ = writeln!(out, "config: {e} — fix {}", p.config.display());
            return 1;
        }
    };
    settings.listen = listen_or(&settings.listen);
    let token = crate::config::read_token(&p.token).unwrap_or_default();
    let home = std::env::home_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let self_exe = std::env::current_exe()
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let statuses = crate::install::status::statuses(&crate::install::Options {
        binary: self_exe,
        scope: c.scope.clone(),
        home,
        project: cwd,
        goos: goos_name(),
        look_path: Some(std::sync::Arc::new(|name| {
            crate::install::which_in_path(name).ok_or_else(|| name.to_string())
        })),
        exec: Some(std::sync::Arc::new(|name, args| {
            crate::install::probe_exec(name, args)
        })),
        only: c.only.clone(),
        ..Default::default()
    });
    let base = crate::config::base_url(&settings);
    let base_owned = base.clone();
    let probes = Probes {
        health: Some(std::sync::Arc::new(move || daemon_health(&base_owned))),
        status: {
            let base2 = base.clone();
            let token2 = token.clone();
            Some(std::sync::Arc::new(move || daemon_counts(&base2, &token2)))
        },
        hook: Some(std::sync::Arc::new(run_hook_command)),
        live: None,
    };
    let mut probes = probes;
    if c.live {
        let base3 = base.clone();
        let token3 = token.clone();
        probes.live = Some(std::sync::Arc::new(move |cli| {
            live_run(&base3, &token3, cli)
        }));
    }
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let spend_fn = |cli: &str| ask_spend(cli, c.yes);
    let spend: Option<&dyn Fn(&str) -> bool> = if c.live { Some(&spend_fn) } else { None };
    run_checks(
        &Options {
            daemon: &base,
            clis: &statuses,
            probes: &probes,
            live: c.live,
            spend,
            live_prompt: "",
            after_install: c.after_install && settings.hub.is_empty(),
        },
        &mut out,
    )
}

/// listenOr falls back to the default listen address when the settings file
/// does not name one.
fn listen_or(listen: &str) -> String {
    if !listen.is_empty() {
        return listen.to_string();
    }
    if let Ok(addr) = std::env::var("MAIRC_LISTEN")
        && !addr.is_empty()
    {
        return addr;
    }
    "127.0.0.1:4747".to_string()
}

fn goos_name() -> String {
    match std::env::consts::OS {
        "macos" => "darwin".to_string(),
        other => other.to_string(),
    }
}

/// daemonStatus is the body of GET /v1/status.
#[derive(serde::Deserialize, Default)]
struct DaemonStatus {
    #[serde(default)]
    agents: i64,
    #[serde(default)]
    sessions: i64,
    #[serde(default)]
    who_calls: Option<i64>,
}

fn control_client() -> reqwest::blocking::Client {
    crate::prepare_tls();
    reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(1))
        .build()
        .unwrap_or_else(|_| reqwest::blocking::Client::new())
}

/// daemonHealth asks /healthz: the daemon writes "ok" there once it is
/// serving.
fn daemon_health(base: &str) -> Result<(), String> {
    let resp = control_client()
        .get(format!("{base}/healthz"))
        .send()
        .map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let body = resp.text().unwrap_or_default();
    if status != 200 || body != "ok" {
        return Err(format!(
            "{}/healthz answered {status}",
            base.trim_end_matches('/')
        ));
    }
    Ok(())
}

/// daemonCounts asks /v1/status with the token: a 401 or 403 means the token
/// the doctor read is not the daemon's.
fn daemon_counts(base: &str, token: &str) -> Result<(i32, i32), String> {
    let resp = control_client()
        .get(format!("{}/v1/status", base.trim_end_matches('/')))
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .map_err(|e| e.to_string())?;
    if resp.status().as_u16() != 200 {
        return Err(format!("status {}", resp.status().as_u16()));
    }
    let st: DaemonStatus = resp.json().map_err(|e| e.to_string())?;
    Ok((st.sessions as i32, st.agents as i32))
}

// The Windows installer quotes a native executable for several different
// CLIs. Run its known arguments directly, without depending on Git Bash,
// interpreting metacharacters, or searching PATH for a replacement binary.
#[cfg(any(windows, test))]
fn windows_hook(command: &str) -> Option<std::process::Command> {
    let (path, tail) = command.rsplit_once(" hook")?;
    let path = match path.strip_prefix('"') {
        Some(quoted) => quoted.strip_suffix('"')?,
        // Older exec-form entries are recorded as the path followed by args.
        None => path,
    };
    if !crate::install::windows_binary(path)
        || !crate::install::mairc_binary(path)
        || path.contains('"')
        || command.chars().any(char::is_control)
    {
        return None;
    }
    let mut hook = std::process::Command::new(path);
    hook.arg("hook");
    if !tail.is_empty() {
        let args: Vec<_> = tail.strip_prefix(' ')?.split(' ').collect();
        match args.as_slice() {
            ["--client", "claude" | "gemini" | "plain"] => {}
            ["--client", "agy", "--event", event]
                if crate::install::AGY_HOOK_EVENTS.contains(event) => {}
            _ => return None,
        }
        hook.args(args);
    }
    Some(hook)
}

/// Run the recorded hook with empty stdin and capture its output.
fn run_hook_command(command: &str) -> Result<String, String> {
    use std::io::Read;
    use std::process::Stdio;
    #[cfg(windows)]
    let mut hook = windows_hook(command)
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput).to_string())?;
    #[cfg(not(windows))]
    let mut hook = {
        let mut shell = std::process::Command::new("sh");
        shell.args(["-c", command]);
        shell
    };
    let mut child = hook
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    // Bounded so a hung hook cannot stall the doctor (hookCommandTimeout is
    // 15 s in Go).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Ok(s),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err("timed out".to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => break Err(e.to_string()),
        }
    };
    let mut out = Vec::new();
    if let Some(mut so) = child.stdout.take() {
        let _ = so.read_to_end(&mut out);
    }
    match status {
        Ok(s) if s.success() => Ok(String::from_utf8_lossy(&out).into_owned()),
        Ok(s) => Err(crate::install::exit_error(&s)),
        Err(e) => Err(e),
    }
}

/// whoCalls asks the daemon how many irc_who calls it has served.
fn who_calls(base: &str, token: &str) -> Result<i64, String> {
    let resp = control_client()
        .get(format!("{}/v1/status", base.trim_end_matches('/')))
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .map_err(|e| e.to_string())?;
    if resp.status().as_u16() != 200 {
        return Err(format!("status {}", resp.status().as_u16()));
    }
    let st: DaemonStatus = resp.json().map_err(|e| e.to_string())?;
    st.who_calls.ok_or_else(|| {
        "the running daemon is older than this mairc and cannot count tool calls: restart it"
            .to_string()
    })
}

/// liveRun runs a CLI once, headless, and reports whether the daemon saw the
/// MCP session that run opened.
fn live_run(base: &str, token: &str, cli: &str) -> Result<bool, String> {
    use std::process::{Command, Stdio};
    let args = live_command(cli, prompt())
        .ok_or_else(|| format!("mairc doctor has no headless command recorded for {cli}"))?;
    let before = who_calls(base, token)?;
    // An empty folder of its own: the run needs a CLI that approves a tool
    // call by itself, and such a CLI should have nothing of the user's in
    // front of it.
    let dir = std::env::temp_dir().join(format!(
        "mairc-doctor-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let result = (|| -> Result<bool, String> {
        let mut child = Command::new(&args[0])
            .args(&args[1..])
            .current_dir(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        // Drain both pipes on threads while the child runs: a verbose CLI
        // would otherwise fill a pipe and block on write while we wait for
        // exit (Go's exec.Cmd copies them concurrently).
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let out_thread = stdout.map(|mut p| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                use std::io::Read;
                let _ = p.read_to_end(&mut buf);
                buf
            })
        });
        let err_thread = stderr.map(|mut p| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                use std::io::Read;
                let _ = p.read_to_end(&mut buf);
                buf
            })
        });
        // doctorTimeout bounds the run (3 minutes in Go).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break Ok(s),
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        break Err("timed out".to_string());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => break Err(e.to_string()),
            }
        };
        let mut out = out_thread.and_then(|t| t.join().ok()).unwrap_or_default();
        if let Some(ebuf) = err_thread.and_then(|t| t.join().ok()) {
            out.extend(ebuf);
        }
        let text = String::from_utf8_lossy(&out).into_owned();
        match status {
            Ok(s) if s.success() => {}
            Ok(s) => {
                return Err(format!(
                    "{}: {}",
                    last_line_of(&text),
                    crate::install::exit_error(&s)
                ));
            }
            Err(e) => return Err(e),
        }
        let after = who_calls(base, token)?;
        Ok(after > before)
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// lastLineOf is the last non-empty line a CLI printed, which is where it
/// says why it stopped.
fn last_line_of(s: &str) -> String {
    let lines: Vec<&str> = s.trim().split('\n').collect();
    lines
        .last()
        .map(|l| l.trim().to_string())
        .unwrap_or_default()
}

/// askSpend returns the confirmation asked before each live run: the run
/// spends the user's tokens, so it is said out loud first, and --yes answers
/// for every CLI.
fn ask_spend(cli: &str, yes: bool) -> bool {
    use std::io::BufRead;
    if yes {
        return true;
    }
    print!(
        "run {cli} once to check delivery? It runs in an empty temporary folder with tool approval off, calls the mairc tool once and spends your tokens [y/N] "
    );
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let stdin = std::io::stdin();
    let mut line = String::new();
    let mut lock = stdin.lock();
    if lock.read_line(&mut line).is_err() && line.is_empty() {
        return false;
    }
    matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
}

/// Run parses `mairc doctor`'s flags and runs the checks — Go's runDoctor.
/// args excludes the command name. Synchronous: the probes use
/// reqwest::blocking, which must not run inside the async runtime.
pub fn run(args: &[String]) -> i32 {
    if args == ["--managed"] {
        return crate::keys::doctor();
    }
    const USAGE: &str =
        "usage: mairc doctor [--only cli,...] [--live] [--yes] [--scope user|project]";
    let specs = [
        ("live", true),
        ("yes", true),
        ("scope", false),
        ("only", false),
    ];
    let mut vals: Vec<Option<String>> = vec![None; specs.len()];
    let mut i = 0;
    let mut parse_failed = false;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            i += 1;
            break;
        }
        if a.len() < 2 || !a.starts_with('-') {
            break;
        }
        let body = a.trim_start_matches('-');
        let (name, inline) = match body.find('=') {
            Some(p) => (&body[..p], Some(body[p + 1..].to_string())),
            None => (body, None),
        };
        let Some(idx) = specs.iter().position(|(n, _)| *n == name) else {
            parse_failed = true;
            break;
        };
        if specs[idx].1 {
            match inline {
                Some(v) => match parse_bool(&v) {
                    Some(b) => vals[idx] = Some(if b { "true" } else { "false" }.to_string()),
                    None => {
                        parse_failed = true;
                        break;
                    }
                },
                None => vals[idx] = Some("true".to_string()),
            }
        } else {
            let v = match inline {
                Some(v) => v,
                None => {
                    i += 1;
                    if i >= args.len() {
                        parse_failed = true;
                        break;
                    }
                    args[i].clone()
                }
            };
            vals[idx] = Some(v);
        }
        i += 1;
    }
    let narg = args.len() - i;
    let get = |idx: usize| vals[idx].clone().unwrap_or_default();
    let flag = |idx: usize| vals[idx].as_deref() == Some("true");
    let (live, yes, scope, only) = (
        flag(0),
        flag(1),
        vals[2].clone().unwrap_or_else(|| "user".to_string()),
        get(3),
    );
    let mut only_list: Vec<String> = Vec::new();
    for name in only.split(',') {
        let name = name.trim();
        if !name.is_empty() {
            only_list.push(name.to_string());
        }
    }
    if parse_failed || narg > 0 {
        eprintln!("{USAGE}");
        return 2;
    }
    if scope != "user" && scope != "project" {
        eprintln!("usage: --scope must be user or project");
        return 2;
    }
    let msg = crate::install::check_names(&only_list);
    if !msg.is_empty() {
        eprintln!("{msg}");
        return 2;
    }
    check_setup(SetupCheck {
        scope,
        only: only_list,
        live,
        yes,
        after_install: false,
    })
}

fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::install::status::Status;
    use super::*;
    use std::sync::Arc;

    #[test]
    fn windows_hook_uses_the_recorded_program_and_literal_arguments() {
        for program in [
            r"C:\Apps & Tools\50% off (test)\mairc.exe",
            r"C:\Users\A B\hook files\mairc.exe",
            r"\\server\share\mairc.exe",
        ] {
            for args in [
                "hook --client claude",
                "hook --client gemini",
                "hook --client agy --event SessionStart",
                "hook --client agy --event PreInvocation",
                "hook --client plain",
                "hook",
            ] {
                for path in [format!("\"{program}\""), program.to_owned()] {
                    let hook = windows_hook(&format!("{path} {args}")).unwrap();
                    assert_eq!(hook.get_program(), program);
                    assert!(hook.get_args().eq(args.split(' ')));
                }
            }
        }
    }

    #[test]
    fn windows_hook_rejects_search_paths_and_extra_commands() {
        for command in [
            r"mairc.exe hook --client claude",
            r"C:mairc.exe hook --client gemini",
            r"C:\apps\other.exe hook",
            r#""C:\apps\mairc.exe hook --client claude"#,
            r#""C:\apps\mairc.exe" hook --client gemini & echo extra"#,
            r"C:\apps\mairc.exe hook --client agy --event unknown",
            r"C:\apps\mairc.exe hook--client claude",
            "C:\\apps\\mairc.exe hook\n--client claude",
        ] {
            assert!(windows_hook(command).is_none(), "{command}");
        }
    }

    fn cli_status(name: &str) -> Status {
        Status {
            name: name.to_string(),
            detected: true,
            mcp_path: "/home/u/.claude.json".to_string(),
            mcp_present: true,
            mcp_command: std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            ..Default::default()
        }
    }

    fn ok_probes() -> Probes {
        Probes {
            health: Some(Arc::new(|| Ok(()))),
            status: Some(Arc::new(|| Ok((2, 1)))),
            hook: Some(Arc::new(|_| Ok(String::new()))),
            live: None,
        }
    }

    fn run_with(clis: &[Status], probes: &Probes, live: bool) -> (i32, String) {
        let mut buf = Vec::new();
        let code = run_checks(
            &Options {
                daemon: "http://127.0.0.1:4747",
                clis,
                probes,
                live,
                spend: None,
                live_prompt: "",
                after_install: false,
            },
            &mut buf,
        );
        (code, String::from_utf8_lossy(&buf).into_owned())
    }

    #[test]
    fn healthy_cli_and_daemon_exit_zero() {
        let clis = vec![cli_status("claude")];
        let (code, out) = run_with(&clis, &ok_probes(), false);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("mairc doctor: 1 CLI"), "{out}");
        assert!(out.contains("daemon: ok (2 sessions, 1 agent)"), "{out}");
        assert!(out.contains("claude: MCP ok"), "{out}");
        assert!(out.contains("everything checked is healthy"), "{out}");
        assert!(out.contains("mairc doctor --live"), "{out}");
    }

    #[test]
    fn missing_mcp_entry_is_problem() {
        let mut c = cli_status("claude");
        c.mcp_present = false;
        let (code, out) = run_with(&[c], &ok_probes(), false);
        assert_eq!(code, 1);
        assert!(
            out.contains("claude: no mairc MCP entry in /home/u/.claude.json"),
            "{out}"
        );
        assert!(out.contains("1 problem"), "{out}");
    }

    #[test]
    fn relative_mcp_command_is_problem() {
        let mut c = cli_status("claude");
        c.mcp_command = "mairc".to_string();
        let (code, out) = run_with(&[c], &ok_probes(), false);
        assert_eq!(code, 1);
        assert!(out.contains("not an absolute path"), "{out}");
    }

    #[test]
    fn nonexistent_mcp_command_is_problem() {
        let mut c = cli_status("claude");
        let tmp = tempfile::tempdir().unwrap();
        c.mcp_command = tmp.path().join("absent").to_string_lossy().into_owned();
        let (code, out) = run_with(&[c], &ok_probes(), false);
        assert_eq!(code, 1);
        assert!(out.contains("does not exist"), "{out}");
    }

    #[test]
    fn daemon_down_is_problem_unless_after_install() {
        let mut probes = ok_probes();
        probes.health = Some(Arc::new(|| Err("refused".to_string())));
        let clis = vec![cli_status("claude")];
        let (code, out) = run_with(&clis, &probes, false);
        assert_eq!(code, 1);
        assert!(out.contains("daemon: not reachable"), "{out}");
        // after install it is healthy
        let mut buf = Vec::new();
        let code2 = run_checks(
            &Options {
                daemon: "http://x",
                clis: &clis,
                probes: &probes,
                live: false,
                spend: None,
                live_prompt: "",
                after_install: true,
            },
            &mut buf,
        );
        let out2 = String::from_utf8_lossy(&buf).into_owned();
        assert!(out2.contains("not running yet"), "{out2}");
        assert_eq!(code2, 0, "{out2}");
    }

    #[test]
    fn hook_output_problem_and_clean() {
        let mut c = cli_status("claude");
        c.hook_path = "/h.json".to_string();
        c.hook_present = true;
        c.hook_command = "/bin/mairc hook --client claude".to_string();
        // hook prints something -> problem
        let mut probes = ok_probes();
        probes.hook = Some(Arc::new(|_| Ok("noise\n".to_string())));
        let (code, out) = run_with(&[c.clone()], &probes, false);
        assert_eq!(code, 1);
        assert!(out.contains("printed something"), "{out}");
        // hook clean -> ok
        let probes2 = ok_probes();
        let (code2, out2) = run_with(&[c], &probes2, false);
        assert_eq!(code2, 0, "{out2}");
        assert!(out2.contains("ok — MCP and hook"), "{out2}");
    }

    #[test]
    fn undetected_unconfigured_is_one_line() {
        let c = Status {
            name: "codex".to_string(),
            ..Default::default()
        };
        let (code, out) = run_with(&[c], &ok_probes(), false);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("codex: not found"), "{out}");
    }

    #[test]
    fn bridge_cli_reports_no_hook() {
        let mut c = cli_status("prime-agent");
        c.bridge = "the daemon's bridge".to_string();
        c.hook_path = String::new();
        let (_code, out) = run_with(&[c], &ok_probes(), false);
        assert!(
            out.contains("chat arrives through the daemon's bridge"),
            "{out}"
        );
    }

    #[test]
    fn go_quote_shell_form() {
        assert_eq!(go_quote("/bin/mairc"), "\"/bin/mairc\"");
        assert_eq!(go_quote("/a b/mairc"), "\"/a b/mairc\"");
        assert_eq!(go_quote("/o'neil/mairc"), "\"/o'neil/mairc\"");
        assert_eq!(go_quote(""), "\"\"");
    }

    #[test]
    fn live_command_table() {
        let p = DEFAULT_PROMPT;
        let claude = live_command("claude", p).unwrap();
        assert_eq!(claude[0], "claude");
        assert!(claude.contains(&"-p".to_string()));
        assert!(live_command("agy", p).is_some());
        assert_eq!(live_command("gemini", p), None);
        assert!(live_command("codex", p).is_some());
        assert!(live_command("opencode", p).is_some());
        assert!(live_command("pi", p).is_some());
        assert!(live_command("prime-agent", p).is_some());
        assert!(live_command("grok", p).is_some());
        assert!(live_command("devin", p).is_some());
    }

    #[test]
    fn plural_and_first_line() {
        assert_eq!(plural(1, "session"), "1 session");
        assert_eq!(plural(3, "agent"), "3 agents");
        assert_eq!(first_line("abc\ndef"), "abc");
        assert_eq!(first_line(&"x".repeat(200)).len(), 123); // 120 bytes + 3-byte ellipsis
    }
}

#[cfg(test)]
mod live_vectors {
    //! Exercise live-mode output with injected probes so no installed client runs.
    use super::super::install::status::Status;
    use super::*;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn fake(dir: &Path, name: &str, mcp: bool, hook: bool, fallback: bool) -> Status {
        let bin = dir.join(format!("mairc-{name}"));
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        let mut s = Status {
            name: name.to_string(),
            detected: true,
            mcp_path: format!("/cfg/{name}.json"),
            mcp_command: bin.to_string_lossy().into_owned(),
            ..Default::default()
        };
        s.mcp_present = mcp;
        if hook {
            s.hook_path = format!("/cfg/{name}-hooks.json");
            s.hook_present = true;
            s.hook_command = format!("{} hook --client claude", bin.display());
        }
        if fallback {
            s.fallback_path = format!("/cfg/{name}-AGENTS.md");
            s.fallback_present = true;
        }
        s
    }

    fn healthy() -> Probes {
        Probes {
            health: Some(Arc::new(|| Ok(()))),
            status: Some(Arc::new(|| Ok((2, 3)))),
            hook: Some(Arc::new(|_| Ok(String::new()))),
            live: None,
        }
    }

    fn run_live(
        clis: &[Status],
        probes: &Probes,
        live: bool,
        spend: Option<&dyn Fn(&str) -> bool>,
    ) -> (i32, String) {
        let mut buf = Vec::new();
        let code = run_checks(
            &Options {
                daemon: "http://127.0.0.1:9",
                clis,
                probes,
                live,
                spend,
                live_prompt: "",
                after_install: false,
            },
            &mut buf,
        );
        (code, String::from_utf8_lossy(&buf).into_owned())
    }

    /// TestHealthyCLIReportsOkAndExitsZero.
    #[test]
    fn healthy_cli_reports_ok_and_exits_zero() {
        let tmp = tempfile::tempdir().unwrap();
        let clis = vec![fake(tmp.path(), "claude", true, true, false)];
        let (code, out) = run_live(&clis, &healthy(), false, None);
        assert_eq!(code, 0, "{out}");
        for want in [
            "daemon: ok (2 sessions, 3 agents)",
            "claude: ok — MCP and hook in /cfg/claude.json",
            "everything checked is healthy",
        ] {
            assert!(out.contains(want), "output lacks {want:?}:\n{out}");
        }
    }

    /// TestDaemonNotReachableSaysHowToStartIt.
    #[test]
    fn daemon_not_reachable_says_how_to_start_it() {
        let tmp = tempfile::tempdir().unwrap();
        let clis = vec![fake(tmp.path(), "claude", true, true, false)];
        let mut p = healthy();
        p.health = Some(Arc::new(|| Err("connection refused".to_string())));
        let (code, out) = run_live(&clis, &p, false, None);
        assert_eq!(code, 1, "{out}");
        let want = "daemon: not reachable at http://127.0.0.1:9 — start it with `mairc daemon`, or just run any mairc command";
        assert!(out.contains(want), "{out}");
        assert!(!out.contains("daemon: ok"), "{out}");
    }

    /// TestRejectedTokenIsItsOwnFix.
    #[test]
    fn rejected_token_is_its_own_fix() {
        let tmp = tempfile::tempdir().unwrap();
        let clis = vec![fake(tmp.path(), "claude", true, true, false)];
        let mut p = healthy();
        p.status = Some(Arc::new(|| Err("status 401".to_string())));
        let (code, out) = run_live(&clis, &p, false, None);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("daemon: the token was rejected"), "{out}");
        assert!(out.contains("$MAIRC_HOME/token"), "{out}");
    }

    /// TestAfterInstallADaemonNotRunningYetIsNoProblem, all three rows.
    #[test]
    fn after_install_daemon_states() {
        let tmp = tempfile::tempdir().unwrap();
        let clis = vec![fake(tmp.path(), "claude", true, true, false)];
        for (name, probes, want_code, want) in [
            (
                "not running yet",
                {
                    let mut p = healthy();
                    p.health = Some(Arc::new(|| Err("refused".to_string())));
                    p
                },
                0,
                "daemon: not running yet — the first CLI that uses mairc starts it\n",
            ),
            (
                "running",
                healthy(),
                0,
                "daemon: ok (2 sessions, 3 agents)\n",
            ),
            (
                "token rejected",
                {
                    let mut p = healthy();
                    p.status = Some(Arc::new(|| Err("status 401".to_string())));
                    p
                },
                1,
                "daemon: the token was rejected",
            ),
        ] {
            let mut buf = Vec::new();
            let code = run_checks(
                &Options {
                    daemon: "http://127.0.0.1:9",
                    clis: &clis,
                    probes: &probes,
                    live: false,
                    spend: None,
                    live_prompt: "",
                    after_install: true,
                },
                &mut buf,
            );
            let out = String::from_utf8_lossy(&buf).into_owned();
            assert_eq!(code, want_code, "{name}: {out}");
            assert!(out.contains(want), "{name}: lacks {want:?}:\n{out}");
            assert!(!out.contains("not reachable"), "{name}:\n{out}");
        }
    }

    /// TestMissingMCPEntryNamesTheInstallCommand.
    #[test]
    fn missing_mcp_entry_names_the_install_command() {
        let tmp = tempfile::tempdir().unwrap();
        let clis = vec![fake(tmp.path(), "claude", false, false, false)];
        let (code, out) = run_live(&clis, &healthy(), false, None);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains(
                "claude: no mairc MCP entry in /cfg/claude.json — run `mairc install --only claude`"
            ),
            "{out}"
        );
    }

    /// TestEntryPointingAtAMissingBinaryIsAFailure.
    #[test]
    fn entry_pointing_at_a_missing_binary_is_a_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let mut c = fake(tmp.path(), "claude", true, false, false);
        c.mcp_command = tmp.path().join("absent").to_string_lossy().into_owned();
        let (code, out) = run_live(&[c], &healthy(), false, None);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("does not exist"), "{out}");
    }

    /// TestRelativeEntryCommandIsAFailure.
    #[test]
    fn relative_entry_command_is_a_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let mut c = fake(tmp.path(), "claude", true, false, false);
        c.mcp_command = "mairc".to_string();
        let (code, out) = run_live(&[c], &healthy(), false, None);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("not an absolute path"), "{out}");
    }

    /// TestHookThatCannotRunNamesTheCommand.
    #[test]
    fn hook_that_cannot_run_names_the_command() {
        let tmp = tempfile::tempdir().unwrap();
        let clis = vec![fake(tmp.path(), "claude", true, true, false)];
        let mut p = healthy();
        p.hook = Some(Arc::new(|_| Err("exit status 2".to_string())));
        let (code, out) = run_live(&clis, &p, false, None);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("the hook does not run (exit status 2)"),
            "{out}"
        );
        assert!(out.contains("hook --client claude` by hand"), "{out}");
    }

    /// TestHookThatPrintsWithNothingNewIsAFailure.
    #[test]
    fn hook_that_prints_with_nothing_new_is_a_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let clis = vec![fake(tmp.path(), "claude", true, true, false)];
        let mut p = healthy();
        p.hook = Some(Arc::new(|_| Ok("noise\n".to_string())));
        let (code, out) = run_live(&clis, &p, false, None);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("printed something with nothing new"), "{out}");
    }

    /// TestMissingHookSaysDeliveryIsOff.
    #[test]
    fn missing_hook_says_delivery_is_off() {
        let tmp = tempfile::tempdir().unwrap();
        let mut c = fake(tmp.path(), "claude", true, false, false);
        c.hook_path = "/cfg/claude-hooks.json".to_string();
        let (code, out) = run_live(&[c], &healthy(), false, None);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains(
                "claude: no mairc hook in /cfg/claude-hooks.json — message delivery is off"
            ),
            "{out}"
        );
    }

    /// TestNoHookCLIIsHealthyAndSaysWhy.
    #[test]
    fn no_hook_cli_is_healthy_and_says_why() {
        let tmp = tempfile::tempdir().unwrap();
        let clis = vec![fake(tmp.path(), "claude", true, false, false)];
        let (code, out) = run_live(&clis, &healthy(), false, None);
        assert_eq!(code, 0, "{out}");
        assert!(
            out.contains("claude: MCP ok — no hook, so mail arrives when the agent calls irc_read"),
            "{out}"
        );
    }

    /// TestUnreadableConfigIsAFailure.
    #[test]
    fn unreadable_config_is_a_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let mut c = fake(tmp.path(), "claude", true, true, false);
        c.problem = "/cfg/claude.json: permission denied".to_string();
        let (code, out) = run_live(&[c], &healthy(), false, None);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("claude: cannot read /cfg/claude.json: permission denied — fix or move that file, then run `mairc install --only claude`"),
            "{out}"
        );
    }

    /// TestHookNeedingApprovalIsNotPlainOk.
    #[test]
    fn hook_needing_approval_is_not_plain_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let mut c = fake(tmp.path(), "codex", true, true, false);
        c.hook_notice =
            "codex: approve the mairc hook once: start codex and run /hooks".to_string();
        let (code, out) = run_live(&[c], &healthy(), false, None);
        assert_eq!(code, 0, "{out}");
        assert!(
            out.contains("codex: MCP and hook in place — not checkable from outside: approve the mairc hook once: start codex and run /hooks"),
            "{out}"
        );
    }

    /// TestLiveOffersTheCheckAndSaysItSpendsTokens.
    #[test]
    fn live_offers_the_check_and_says_it_spends_tokens() {
        let tmp = tempfile::tempdir().unwrap();
        let clis = vec![fake(tmp.path(), "claude", true, true, false)];
        let (code, out) = run_live(&clis, &healthy(), false, None);
        assert_eq!(code, 0, "{out}");
        assert!(
            out.contains("`mairc doctor --live` runs each CLI once (spends your tokens)"),
            "{out}"
        );
    }

    /// TestLiveRunReachingTheDaemonIsHealthy.
    #[test]
    fn live_run_reaching_the_daemon_is_healthy() {
        let tmp = tempfile::tempdir().unwrap();
        let clis = vec![fake(tmp.path(), "claude", true, true, false)];
        let asked = AtomicBool::new(false);
        let spend = |_: &str| {
            asked.store(true, Ordering::SeqCst);
            true
        };
        let mut p = healthy();
        p.live = Some(Arc::new(|cli| {
            assert_eq!(cli, "claude");
            Ok(true)
        }));
        let (code, out) = run_live(&clis, &p, true, Some(&spend));
        assert_eq!(code, 0, "{out}");
        assert!(asked.load(Ordering::SeqCst));
        assert!(
            out.contains("live claude: the tool call reached the daemon"),
            "{out}"
        );
    }

    /// TestLiveRunThatDoesNotReachIsAFailure.
    #[test]
    fn live_run_that_does_not_reach_is_a_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let clis = vec![fake(tmp.path(), "claude", true, true, false)];
        let spend = |_: &str| true;
        let mut p = healthy();
        p.live = Some(Arc::new(|_| Ok(false)));
        let (code, out) = run_live(&clis, &p, true, Some(&spend));
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("live claude: it ran but its tool call did not reach the daemon"),
            "{out}"
        );
    }

    /// TestLiveRunDeclinedIsSkippedNotAFailure.
    #[test]
    fn live_run_declined_is_skipped_not_a_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let clis = vec![fake(tmp.path(), "claude", true, true, false)];
        let ran = Arc::new(AtomicBool::new(false));
        let spend = |_: &str| false;
        let mut p = healthy();
        let ran2 = Arc::clone(&ran);
        p.live = Some(Arc::new(move |_| {
            ran2.store(true, Ordering::SeqCst);
            Ok(true)
        }));
        let (code, out) = run_live(&clis, &p, true, Some(&spend));
        assert_eq!(code, 0, "{out}");
        assert!(!ran.load(Ordering::SeqCst), "live ran after decline");
        assert!(out.contains("live claude: skipped (not run)"), "{out}");
    }

    /// TestLiveRunWithoutARecordedCommandIsNotCheckedAndNotAProblem.
    #[test]
    fn live_run_without_a_recorded_command_is_not_checked() {
        let tmp = tempfile::tempdir().unwrap();
        let clis = vec![
            fake(tmp.path(), "claude", true, true, false),
            fake(tmp.path(), "gemini", true, false, false),
        ];
        let mut p = healthy();
        p.live = Some(Arc::new(|cli| {
            assert_eq!(
                cli, "claude",
                "live ran {cli}, which has no recorded command"
            );
            Ok(true)
        }));
        let asked: Vec<String> = Vec::new();
        let asked = std::sync::Mutex::new(asked);
        let spend = |cli: &str| {
            asked.lock().unwrap().push(cli.to_string());
            true
        };
        let (code, out) = run_live(&clis, &p, true, Some(&spend));
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("everything checked is healthy"), "{out}");
        assert!(
            out.contains(
                "live gemini: not checked — mairc doctor has no headless command recorded for it"
            ),
            "{out}"
        );
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(asked[0], "claude");
    }

    /// TestLiveCommandPerCLI — the exact argv per CLI.
    #[test]
    fn live_command_per_cli() {
        let prompt = "Call the mairc tool irc_who once.";
        let want: &[(&str, &[&str])] = &[
            (
                "agy",
                &[
                    "agy",
                    "--no-server",
                    "--settings",
                    r#"{"permissions":{"allow":["mcp(mairc/irc_who)"]}}"#,
                    "-p",
                    prompt,
                ],
            ),
            (
                "claude",
                &[
                    "claude",
                    "-p",
                    prompt,
                    "--model",
                    "haiku",
                    "--allowedTools",
                    "mcp__mairc",
                ],
            ),
            (
                "codex",
                &[
                    "codex",
                    "exec",
                    "--skip-git-repo-check",
                    "--dangerously-bypass-approvals-and-sandbox",
                    prompt,
                ],
            ),
            ("grok", &["grok", "-p", prompt, "--always-approve"]),
            (
                "devin",
                &[
                    "devin",
                    "--respect-workspace-trust",
                    "false",
                    "--permission-mode",
                    "dangerous",
                    "-p",
                    prompt,
                ],
            ),
            ("opencode", &["opencode", "run", prompt]),
            ("prime-agent", &["prime-agent", "-p", prompt]),
            ("pi", &["pi", "-p", "--yolo", prompt]),
        ];
        for (cli, args) in want {
            let got =
                live_command(cli, prompt).unwrap_or_else(|| panic!("no live command for {cli}"));
            assert_eq!(
                got,
                args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
                "{cli}"
            );
        }
        for cli in ["gemini", "unknown"] {
            assert!(live_command(cli, prompt).is_none(), "{cli} guessed");
        }
    }
}
