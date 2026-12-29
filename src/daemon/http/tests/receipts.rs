//! Check message receipt scope, duplicate fields, audit redaction and shared budgets.
use super::*;

const ENVELOPE: &str = r#"{"v":1,"kind":"ask","id":"m1","corr":"check"}"#;

fn request(token: &str, id: &str, to: &str, body: &str, metadata: &str) -> Input {
    let mut r = input("/mcp", token, json!({}))
        .with("mcp-session-id", id)
        .with("mcp-protocol-version", "2026-07-28")
        .with("mcp-method", "tools/call")
        .with("mcp-name", "irc_send");
    // Construct the wire input without removing deliberately repeated fields.
    let raw = r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"irc_send","arguments":{"to":"TO","text":"TEXT"},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"mairc/message":METADATA}}}"#;
    r.body = raw
        .replace("TO", to)
        .replace("TEXT", body)
        .replace("METADATA", metadata)
        .into_bytes();
    r
}

#[tokio::test]
async fn unique_receipts_are_scoped_by_destinations() {
    let mut f = fixture();
    let sender = f.attach(HUB, "desk");
    let a = f.attach(HUB, "next");
    let b = f.attach(HUB, "last");
    for (id, name) in [(&sender, "sender"), (&a, "first"), (&b, "second")] {
        assert_eq!(
            f.tool(HUB, id, "irc_name", json!({"name":name})).await,
            format!("you are {name}")
        );
    }
    for bad in [
        r#"{"v":1,"kind":"ask","id":"m1","id":"m2","corr":"check"}"#,
        r#"{"v":1,"kind":"ask","id":"m1","\u0069d":"m2","corr":"check"}"#,
        r#"{"v":1,"kind":"ask","ID":"m1","corr":"check"}"#,
        r#"{"v":1,"kind":"ask","id":"m1","corr":"check","ref":null}"#,
        r#"{"v":1,"kind":"ask","id":"m1","corr":"check","ttl":null}"#,
    ] {
        let out = text(f.send(request(HUB, &sender, "first", "ambiguous", bad), 200)).await;
        assert!(out.contains(r#""code":-32602"#), "{out}");
    }
    for dst in [r#"first","to":"second"#, r#"first","TO":"second"#] {
        let out = text(f.send(request(HUB, &sender, dst, "ambiguous", ENVELOPE), 200)).await;
        assert!(out.contains(r#""code":-32602"#), "{out}");
    }
    let send = |to: &str, text: &str| request(HUB, &sender, to, text, ENVELOPE);
    let accepted = text(f.send(send("first,second", "ready?"), 200)).await;
    assert!(
        accepted.contains("\"messageId\"") && accepted.contains("\"acceptedAt\""),
        "{accepted}"
    );
    let retry = text(f.send(send("SECOND,first,First", "ready?"), 200)).await;
    assert_eq!(retry, accepted);
    let conflict = text(f.send(send("first,second", "changed"), 200)).await;
    assert!(conflict.contains("conflicting update"), "{conflict}");
    for who in [&a, &b] {
        assert_eq!(
            f.tool(HUB, who, "irc_read", json!({})).await,
            "pm sender: v=1 kind=ask id=m1 corr=check | ready?"
        );
    }
    let limit = 256 - "v=1 kind=ask id=m1 corr=check | ".len();
    let too_long = text(f.send(send("#work", &"界".repeat(limit + 1)), 200)).await;
    assert!(too_long.contains("too long"));
    let room = text(f.send(send("#work", &"界".repeat(limit)), 200)).await;
    assert!(room.contains("\"messageId\"") && room != accepted, "{room}");
}

#[tokio::test]
async fn replay_is_free_but_obeys_the_live_role() {
    let mut f = fixture();
    let path = config::policy::policy_path(&f.server.paths.token);
    let rules = RULES.replace(
        "\"send\":\"none\"",
        "\"send\":\"both\",\"sends_per_minute\":1",
    );
    fs::write(&path, &rules).unwrap();
    f.server.refresh().unwrap();
    let one = f.attach(PC, "@pc2/one");
    let two = f.attach(PC, "@pc2/two");
    let peer = f.attach(HUB, "here");
    for (id, token, name) in [
        (&one, PC, "writer"),
        (&two, PC, "second"),
        (&peer, HUB, "reader"),
    ] {
        f.tool(token, id, "irc_name", json!({"name":name})).await;
    }
    let send = || request(PC, &one, "reader", "ready?", ENVELOPE);
    let accepted = text(f.send(send(), 200)).await;
    assert!(accepted.contains("\"messageId\""), "{accepted}");
    assert_eq!(text(f.send(send(), 200)).await, accepted);
    f.server.refresh().unwrap();
    let hidden = json!({"text":"hidden report","to":"reader"});
    assert_eq!(
        f.tool(PC, &two, "irc_send", hidden.clone()).await,
        "send budget exhausted"
    );
    fs::write(path, rules.replace("both", "rooms")).unwrap();
    f.server.refresh().unwrap();
    assert!(text(f.send(send(), 200)).await.contains("pm off"));
    let logs = fs::read_to_string(&f.server.paths.log).unwrap();
    assert!(logs.contains("audit refused /mcp 429 token=machine:pc2"));
    assert!(logs.contains("audit refused /mcp 403 token=machine:pc2"));
    assert!(!logs.contains("hidden report"));
}

#[test]
fn audit_log_has_a_per_hour_limit_and_never_echoes_unknown_paths() {
    let mut f = fixture();
    for _ in 0..62 {
        f.send(
            input("/private-data", "Bearer private-secret", Value::Null),
            401,
        );
    }
    f.server.hub.now += 3_600_000;
    f.server.flush_audit(false);
    let logs = fs::read_to_string(&f.server.paths.log).unwrap();
    assert_eq!(
        logs.matches("audit refused other 401 token=unknown")
            .count(),
        60
    );
    assert_eq!(logs.matches("audit refused 2 more requests").count(), 1);
    assert!(!logs.contains("private-"));
}

#[test]
fn last_use_is_hourly_except_on_token_rotation_and_never_contains_the_token() {
    let mut f = fixture();
    let path = config::used_path(&f.server.paths.token);
    let start = f.server.hub.now;
    f.send(input("/v1/status", HUB, Value::Null), 200);
    assert!(!path.exists());
    for (after, recorded) in [(0, 0), (30, 0), (60, 60)] {
        f.server.hub.now = start + after * 60_000;
        f.send(input("/v1/status", PC, Value::Null), 200);
        let used = config::load_used(&path).unwrap();
        assert_eq!(used["pc2"].sha256, digest("machine-secret"));
        assert_eq!(
            used["pc2"].at,
            crate::core::rfc3339(start + recorded * 60_000)
        );
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("machine-secret")
        );
    }
    let machines = config::machines_path(&f.server.paths.token);
    fs::write(
        &machines,
        json!({"pc2":{"sha256":digest("next-secret"),"created":"today"}}).to_string(),
    )
    .unwrap();
    f.server.refresh().unwrap();
    f.server.hub.now += 60_000;
    f.send(input("/v1/status", PC, Value::Null), 401);
    f.send(input("/v1/status", "Bearer next-secret", Value::Null), 200);
    let used = config::load_used(&path).unwrap();
    assert_eq!(used["pc2"].sha256, digest("next-secret"));
    assert_eq!(used["pc2"].at, crate::core::rfc3339(f.server.hub.now));
    f.server.audit = daemon::auth::Audit::new(f.server.hub.now, used.clone());
    f.server.hub.now += 60_000;
    f.send(input("/v1/status", "Bearer next-secret", Value::Null), 200);
    assert_eq!(config::load_used(&path).unwrap(), used);
}
