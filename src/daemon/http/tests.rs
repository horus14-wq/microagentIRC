//! End-to-end HTTP dispatch with real SQLite, a fixed clock and isolated credentials.
mod concurrency;
mod contract;
mod conversation;
mod modern;
mod performance;
mod private;
mod receipts;
mod seats;
mod tokens;
use super::*;
use crate::{
    core::{Hub, Settings},
    daemon::{self, digest},
};
use axum::http::HeaderName;
use std::fs;
use tempfile::TempDir;
use tokio::sync::mpsc;

const HUB: &str = "Bearer local-secret";
const PC: &str = "Bearer machine-secret";
const RULES: &str = r##"{"version":1,"roles":{"view":{"rooms":["#all"],"send":"none"}},"machines":{"pc2":"view"}}"##;

struct Fixture {
    server: Server,
    dispatch: Dispatch,
    dir: TempDir,
}

fn input(path: &str, credentials: &str, body: Value) -> Input {
    let mut headers = HeaderMap::new();
    if !credentials.is_empty() {
        headers.insert("authorization", credentials.parse().unwrap());
    }
    Input {
        uri: path.parse().unwrap(),
        method: if body.is_null() {
            Method::GET
        } else {
            Method::POST
        },
        headers,
        body: body.to_string().into(),
        read_error: None,
    }
}

impl Input {
    fn with(mut self, name: &'static str, value: &str) -> Self {
        self.headers
            .append(HeaderName::from_static(name), value.parse().unwrap());
        self
    }
}

async fn text(out: Response) -> String {
    let body = to_bytes(out.into_body(), 1024 * 1024).await.unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let paths = config::Paths {
        home: home.to_path_buf(),
        config: home.join("config.json"),
        token: home.join("token"),
        db: home.join("mairc.db"),
        log: home.join("daemon.log"),
        pid: home.join("daemon.pid"),
    };
    fs::write(&paths.token, "local-secret").unwrap();
    fs::write(
        config::machines_path(&paths.token),
        json!({"pc2":{"sha256":digest("machine-secret"),"created":"x"}}).to_string(),
    )
    .unwrap();
    let settings = Settings {
        private_cooldown_s: 0,
        public_cooldown_s: 0,
        ..Settings::default()
    };
    let mut hub = Hub::open(&paths.db, settings).unwrap();
    hub.now = 1_800_000_000_000;
    let log = fs::File::create(&paths.log).unwrap();
    let server = Server::open(paths, log, hub).unwrap();
    let dispatch = Dispatch {
        federation_changed: Default::default(),
        tx: mpsc::channel(8).0,
        waiters: std::sync::Arc::new(tokio::sync::Semaphore::new(128)),
        stop: Default::default(),
    };
    Fixture {
        dir,
        server,
        dispatch,
    }
}

fn init(token: &str, seat: &str) -> Input {
    let data: Value = serde_json::from_str(include_str!(
        "../../../testdata/vectors/mcp/initialize.json"
    ))
    .unwrap();
    input(
        "/mcp",
        token,
        serde_json::from_str(data["in"].as_str().unwrap()).unwrap(),
    )
    .with("x-mairc-seat", seat)
}

impl Fixture {
    fn send(&mut self, r: Input, code: u16) -> Response {
        let out = self.server.respond(r, self.dispatch.clone());
        assert_eq!(out.status(), code);
        out
    }

    fn attach(&mut self, token: &str, seat: &str) -> String {
        let out = self.send(init(token, seat), 200);
        let id = header(out.headers(), "mcp-session-id");
        assert_eq!(id.len(), 32);
        id.into()
    }

    async fn tool(&mut self, token: &str, id: &str, tool: &str, args: Value) -> String {
        let r=input("/mcp",token,json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":tool,"arguments":args}})).with("mcp-session-id",id);
        let raw = text(self.send(r, 200)).await;
        let reply: Value = serde_json::from_str(&raw).unwrap();
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("unexpected reply {raw}"))
            .to_owned()
    }
}

#[tokio::test]
async fn auth_origin_method_and_notification() {
    let mut f = fixture();
    assert_eq!(
        text(f.send(input("/healthz", "", Value::Null), 200)).await,
        "ok"
    );
    f.send(input("/v1/status", "", Value::Null), 401);
    f.send(input("/mcp", "Bearer bogus", json!({})), 401);
    f.send(init(HUB, "a").with("origin", "https://example.com"), 403);
    f.send(
        input("/v1/notices", HUB, json!({"action":"check"})).with("origin", ""),
        403,
    );
    let out = f.send(input("/mcp", HUB, Value::Null), 405);
    assert_eq!(out.headers()["allow"], "POST");
    let mut too_big = init(HUB, "a");
    too_big.read_error = Some(413);
    f.send(too_big, 413);
    let id = f.attach(HUB, "a");
    let initialized = input(
        "/mcp",
        HUB,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
    .with("mcp-session-id", &id);
    assert_eq!(text(f.send(initialized, 202)).await, "");
    let status = text(f.send(input("/v1/status", HUB, Value::Null), 200)).await;
    assert_eq!(
        status,
        format!(
            r#"{{"version":"{}","uptime_s":0,"agents":0,"sessions":1,"who_calls":0}}"#,
            crate::VERSION
        )
    );
}

#[tokio::test]
async fn seat_is_exclusive_until_grace_expires() {
    let mut f = fixture();
    let first = f.send(
        init(HUB, "@pc/seat")
            .with("x-mairc-watch", "1")
            .with("x-mairc-pid", "123"),
        200,
    );
    let id = header(first.headers(), "mcp-session-id");
    assert_eq!(
        f.tool(HUB, id, "irc_name", json!({"name":"alice"})).await,
        "you are alice"
    );
    let second = f.send(init(HUB, "@pc/seat"), 200);
    assert!(header(second.headers(), "x-mairc-seat").starts_with("@pc/seat#"));
    f.send(input("/v1/release", HUB, json!({"name":"Alice"})), 409);
    let acting = f.send(init(HUB, "@pc/other").with("x-mairc-pids", "6,123"), 200);
    let acting_id = header(acting.headers(), "mcp-session-id");
    let s = &f.server.seats.connections[acting_id].session;
    assert!(s.acting);
    assert_eq!(s.name, "alice");
    let retry = f.send(
        init(HUB, "@pc/seat")
            .with("mcp-session-id", id)
            .with("x-mairc-watch", "1"),
        200,
    );
    let new_id = header(retry.headers(), "mcp-session-id");
    assert_eq!(f.server.seats.connections[new_id].session.name, "alice");
    assert!(!f.server.seats.connections.contains_key(id));
    f.server.hub.now += 10_001;
    f.send(input("/v1/release", HUB, json!({"name":"alice"})), 204);
    assert!(f.server.seats.connections[new_id].session.name.is_empty());
    assert!(f.server.hub.name_for_seat("@pc/seat").unwrap().is_empty());
}

#[tokio::test]
async fn private_delivery_and_hook_binding_survive_restart() {
    let mut f = fixture();
    let a = f.attach(HUB, "left");
    let b = f.attach(HUB, "right");
    assert_eq!(
        f.tool(HUB, &a, "irc_name", json!({"name":"alice"})).await,
        "you are alice"
    );
    assert_eq!(
        f.tool(HUB, &b, "irc_name", json!({"name":"bob"})).await,
        "you are bob"
    );
    let name = json!({"seat":"right","session":"client-6789","claimed":"bob"});
    f.send(input("/v1/hook", HUB, name), 204);
    assert_eq!(
        f.tool(HUB, &a, "irc_send", json!({"text":"hey","to":"bob"}))
            .await,
        "sent"
    );
    let Fixture {
        dir,
        server,
        dispatch,
    } = f;
    let paths = server.paths;
    let now = server.hub.now;
    drop(server.hub);
    let mut hub = Hub::open(&paths.db, Settings::default()).unwrap();
    hub.now = now + 30;
    let server = Server::open(paths, server.file, hub).unwrap();
    f = Fixture {
        dir,
        server,
        dispatch,
    };
    let hook = json!({"session":"client-6789"});
    let line = text(f.send(input("/v1/hook", HUB, hook.clone()), 200)).await;
    assert_eq!(line, "pm alice: hey");
    f.send(input("/v1/hook", HUB, hook), 204);
}

#[tokio::test]
async fn reload_logs_applied_settings_and_keeps_last_valid_limits() {
    let mut f = fixture();
    let id = f.attach(HUB, "desk");
    assert_eq!(
        f.tool(HUB, &id, "irc_name", json!({"name":"dave"})).await,
        "you are dave"
    );
    for (settings, status, body) in [
        (json!({"max_public_len":5,"public_cooldown_s":0}), 204, ""),
        (
            json!({"max_public_len":0}),
            400,
            "max_public_len: must be between 1 and 999",
        ),
        (
            json!({"max_public_lenx":9}),
            400,
            "unknown setting: max_public_lenx",
        ),
    ] {
        fs::write(&f.server.paths.config, settings.to_string()).unwrap();
        let response = f.send(input("/v1/reload", HUB, json!({})), status);
        assert_eq!(text(response).await, body);
        let expected = if status == 204 {
            "reload".to_owned()
        } else {
            format!("reload failed: {body}")
        };
        let log = fs::read_to_string(&f.server.paths.log).unwrap();
        assert_eq!(
            log.lines().last().unwrap().split_once(' ').unwrap().1,
            expected
        );
        assert_eq!(
            f.tool(HUB, &id, "irc_send", json!({"text":"sixsix"})).await,
            "too long 6/5"
        );
        assert_eq!(
            f.tool(HUB, &id, "irc_send", json!({"text":"five5"})).await,
            "sent"
        );
    }
}

#[tokio::test]
async fn invalid_role_reload_never_widens_access_or_blocks_revocation() {
    let mut f = fixture();
    f.send(init(PC, "@other/work"), 403);
    let id = f.attach(PC, "@pc2/work");
    assert_eq!(
        f.tool(PC, &id, "irc_name", json!({"name":"reader"})).await,
        "you are reader"
    );
    f.send(input("/v1/status?who=1", PC, Value::Null), 403);
    f.send(
        input("/v1/hook", PC, json!({"name":"reader","seat":"@pc2/work"})),
        403,
    );
    f.send(
        input("/v1/watch", HUB, Value::Null).with("mcp-session-id", &id),
        404,
    );
    f.send(input("/v1/tail", PC, Value::Null), 403);
    f.send(input("/v1/reload", PC, json!({})), 403);
    let policy = config::policy::policy_path(&f.server.paths.token);
    for (rules, status) in [
        (Some(RULES), 204),
        (Some(r#"{"version":1,"roles":{}}"#), 400),
        (None, 400),
    ] {
        match rules {
            Some(rules) => fs::write(&policy, rules).unwrap(),
            None => fs::remove_file(&policy).unwrap(),
        };
        f.send(input("/v1/reload", HUB, json!({})), status);
        assert_eq!(
            f.tool(PC, &id, "irc_send", json!({"text":"forbidden"}))
                .await,
            "room not allowed"
        );
    }
    fs::write(config::machines_path(&f.server.paths.token), "{}").unwrap();
    f.send(input("/v1/reload", HUB, json!({})), 400);
    f.send(input("/v1/status", PC, Value::Null), 401);
    assert!(!f.server.seats.connections.contains_key(&id));
    f.server.flush_audit(true);
    let logs = fs::read_to_string(&f.server.paths.log).unwrap();
    for sensitive in ["forbidden", "machine-secret", "local-secret", &id] {
        assert!(!logs.contains(sensitive));
    }
}

#[tokio::test]
async fn notices_require_separate_grant_inbox_and_live_session() {
    let mut f = fixture();
    let id = f.attach(HUB, "work");
    let proof = "a".repeat(64);
    let grant = "b".repeat(64);
    let register = || {
        input(
            "/v1/notices",
            HUB,
            json!({"action":"register","grant":grant,"job":"job1","ttl":60}),
        )
        .with("mcp-session-id", &id)
        .with("x-mairc-inbox", &proof)
    };
    f.send(register(), 403);
    assert_eq!(
        f.tool(HUB, &id, "irc_name", json!({"name":"reader"})).await,
        "you are reader"
    );
    f.send(register(), 200);
    let update = json!({"action":"report","update":"one","state":"completed","summary":"done"});
    f.send(
        input("/v1/notices", HUB, update.clone()).with("x-mairc-inbox", &proof),
        403,
    );
    f.send(
        input("/v1/notices", &format!("Notice {grant}"), update),
        200,
    );
    let get = |proof: &str| {
        input("/v1/notices", HUB, json!({"action":"poll","cursor":0})).with("x-mairc-inbox", proof)
    };
    let out = f.send(get(&proof), 200);
    assert_eq!(out.headers()["cache-control"], "no-store");
    let result: Value = serde_json::from_str(&text(out).await).unwrap();
    assert_eq!(result["items"][0]["summary"], "done");
    let r = f.server.respond(get(&grant), f.dispatch.clone());
    assert!(!text(r).await.contains("done"));
    let cmd = json!({"action":"bind"});
    f.send(
        input("/v1/reviews", HUB, cmd.clone()).with("mcp-session-id", &id),
        403,
    );
    let review = || {
        input("/v1/reviews", HUB, cmd.clone())
            .with("mcp-session-id", &id)
            .with("x-mairc-review", &proof)
    };
    f.send(review().with("x-mairc-review", &proof), 403);
    f.send(review(), 200);
    f.send(
        input("/v1/reviews", HUB, json!({"action":"bind","extra":1}))
            .with("x-mairc-review", &proof),
        400,
    );
}

#[tokio::test]
async fn tail_excludes_private_messages_and_preserves_escaping() {
    let mut f = fixture();
    let a = f.attach(HUB, "left");
    let b = f.attach(HUB, "right");
    f.tool(HUB, &a, "irc_name", json!({"name":"alice"})).await;
    f.tool(HUB, &b, "irc_name", json!({"name":"bob"})).await;
    f.tool(
        HUB,
        &a,
        "irc_send",
        json!({"to":"bob","text":"private message"}),
    )
    .await;
    assert_eq!(
        f.tool(HUB, &a, "irc_send", json!({"text":"<hello>&"}))
            .await,
        "sent"
    );
    let out = f.send(
        input("/v1/tail?room=all&since_ms=2000", HUB, Value::Null),
        200,
    );
    assert_eq!(out.headers()["content-type"], "application/x-ndjson");
    f.dispatch.stop.cancel();
    let got = text(out).await;
    assert!(got.contains(r#"\u003chello\u003e\u0026"#), "{got}");
    assert!(!got.contains("private message"));
    assert_eq!(got.lines().count(), 1);
    f.send(input("/v1/tail?since_ms=0", HUB, Value::Null), 400);
    f.send(input("/v1/tail?room=bad+room", HUB, Value::Null), 400);
}

#[test]
fn pid_cleanup_distinguishes_live_and_stale_files() {
    let f = fixture();
    let path = &f.server.paths.pid;
    for value in ["invalid", "0", "-1"] {
        fs::write(path, value).unwrap();
        daemon::remove_stale_pid(path, &f.server.file);
        assert!(!path.exists());
    }
    fs::write(path, format!("{}\n", std::process::id())).unwrap();
    daemon::remove_stale_pid(path, &f.server.file);
    assert!(path.exists());
    drop(daemon::PidFile(path.clone()));
    assert!(!path.exists());
}
