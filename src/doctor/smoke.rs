//! Opt-in paid smoke test of the user's installed clients against their running daemon.

use super::{agy_command, goos_name, live_command};
use crate::{config, install};
use reqwest::{Client, redirect};
use serde_json::{Value, json};
use std::{
    env,
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{process::Command, time::timeout};

const LIMIT: Duration = Duration::from_secs(240);

fn inherited(key: &str) -> bool {
    !key.starts_with("MAIRC_")
        && !key.starts_with("TMUX")
        && !key.ends_with("_SESSION_ID")
        && key != "CLAUDECODE"
        && !key.starts_with("CLAUDE_CODE_")
}

fn prompt(name: &str, peer: &str, message: &str) -> String {
    format!(
        "Use only the mairc MCP tools, each once, in this order: irc_name with name {name:?}; irc_send with to {peer:?} and text {message:?}; irc_read. Then stop. Do not read or edit any file."
    )
}

fn smoke_command(cli: &str, prompt: &str) -> Option<Vec<String>> {
    match cli {
        "agy" => Some(agy_command(prompt, &["irc_name", "irc_send", "irc_read"])),
        _ => live_command(cli, prompt),
    }
}

struct Peer {
    client: Client,
    url: String,
    token: String,
    id: String,
}

impl Peer {
    async fn join(nonce: u16, name: &str) -> Self {
        let paths = config::resolve_paths().expect("resolve paths");
        let settings = config::load(&paths.config).expect("read settings");
        let mut peer = Self {
            client: crate::http_client()
                .no_proxy()
                .redirect(redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap(),
            url: format!("{}/mcp", config::base_url(&settings).trim_end_matches('/')),
            token: config::read_token(&paths.token).expect("read token"),
            id: String::new(),
        };
        let response = peer.client.post(&peer.url).bearer_auth(&peer.token)
            .header("X-Mairc-Seat", format!("@{}/env:smoke-peer-seat-{nonce}", crate::identity::host()))
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18",
                "capabilities":{},"clientInfo":{"name":"smoke","version":"1"}}}))
            .send().await.expect("daemon must be running").error_for_status().unwrap();
        peer.id = response.headers()["mcp-session-id"]
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            peer.call("irc_name", json!({"name": name})).await,
            format!("you are {name}")
        );
        peer
    }

    async fn call(&self, name: &str, args: Value) -> String {
        let reply = self.client.post(&self.url).bearer_auth(&self.token).header("Mcp-Session-Id", &self.id)
            .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":args}}))
            .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
        assert_ne!(reply["result"]["isError"], true, "smoke peer tool failed");
        reply["result"]["content"][0]["text"]
            .as_str()
            .expect("text result")
            .to_owned()
    }
}

#[test]
fn smoke_settings_leave_the_coordinators_seat_and_session_behind() {
    for key in [
        "MAIRC_HOME",
        "MAIRC_SEAT",
        "TMUX_PANE",
        "CLAUDECODE",
        "GEMINI_SESSION_ID",
        "CLAUDE_CODE_LOG",
    ] {
        assert!(!inherited(key));
    }
    for key in ["HOME", "USERPROFILE", "PATH"] {
        assert!(inherited(key));
    }
    let check = prompt("smoke-devin-123", "smoke-peer-123", "smoke devin 123");
    assert!(check.contains("irc_send with to \"smoke-peer-123\""));
    assert!(check.ends_with("Do not read or edit any file."));
}

#[test]
fn antigravity_smoke_allows_only_the_three_delivery_tools() {
    let check = prompt("smoke-agy-123", "smoke-peer-123", "smoke agy 123");
    assert_eq!(
        smoke_command("agy", &check).unwrap(),
        [
            "agy",
            "--no-server",
            "--settings",
            r#"{"permissions":{"allow":["mcp(mairc/irc_name)","mcp(mairc/irc_send)","mcp(mairc/irc_read)"]}}"#,
            "-p",
            &check,
        ]
    );
    assert_eq!(smoke_command("pi", &check), live_command("pi", &check));
    assert_eq!(smoke_command("unknown", &check), None);
}

#[tokio::test]
#[ignore = "runs logged-in CLIs and spends tokens, requires MAIRC_SMOKE=1"]
async fn installed_clients() {
    assert_eq!(
        env::var("MAIRC_SMOKE").as_deref(),
        Ok("1"),
        "use the interactive smoke script"
    );
    let only = env::var("MAIRC_SMOKE_ONLY")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let invalid = install::check_names(&only);
    assert!(invalid.is_empty(), "{invalid}");
    let statuses = install::status::statuses(&install::Options {
        scope: "user".into(),
        only,
        goos: goos_name(),
        home: env::home_dir().unwrap().to_string_lossy().into_owned(),
        project: env::current_dir().unwrap().to_string_lossy().into_owned(),
        look_path: Some(Arc::new(|name| {
            install::which_in_path(name).ok_or_else(|| name.to_string())
        })),
        exec: Some(Arc::new(install::probe_exec)),
        ..Default::default()
    });
    let nonce = rand::random::<u16>() % 900 + 100;
    let peer_name = format!("smoke-peer-{nonce}");
    let peer = Peer::join(nonce, &peer_name).await;
    let mut failures = Vec::new();
    for status in statuses {
        let cli = status.name;
        if !status.detected || status.binary.is_empty() || !status.mcp_present {
            println!("SKIPPED {cli}: CLI or mairc entry missing");
            continue;
        }
        let name = format!("smoke-{cli}-{nonce}");
        let msg = format!("smoke {cli} {nonce}");
        let Some(args) = smoke_command(&cli, &prompt(&name, &peer_name, &msg)) else {
            println!("SKIPPED {cli}: no recorded headless command");
            continue;
        };
        let delivery = if status.hook_present {
            "hook"
        } else if !status.bridge.is_empty() {
            "bridge"
        } else if status.fallback_present {
            "fallback"
        } else {
            "MCP only"
        };
        let version = install::probe_exec(&status.binary, &["--version"]).unwrap_or_default();
        let dir = tempfile::tempdir().unwrap();
        let began = Instant::now();
        let mut command = Command::new(&args[0]);
        command
            .args(&args[1..])
            .env_clear()
            .envs(env::vars_os().filter(|(k, _)| inherited(&k.to_string_lossy())))
            .current_dir(dir.path())
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let ran = timeout(LIMIT, command.status()).await;
        let ok = peer.call("irc_read", json!({})).await.lines().any(|line| {
            let Some((from, text)) = line.strip_prefix("pm ").and_then(|s| s.split_once(": "))
            else {
                return false;
            };
            from.split('@').next() == Some(name.as_str()) && text == msg
        });
        println!(
            "RESULT | {cli} | {} | {delivery} | {} | {:.0} s |",
            version.lines().next().unwrap_or("?"),
            if ok { "pass" } else { "fail" },
            began.elapsed().as_secs_f64()
        );
        if !ok {
            eprintln!("{cli}: expected PM was absent, process status {ran:?}");
            failures.push(cli);
        }
    }
    assert!(failures.is_empty(), "delivery failures: {failures:?}");
}
