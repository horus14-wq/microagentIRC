//! Verify negotiation, ownership and live permission checks across the review task HTTP boundary.
use super::*;

const TASKS: &str = "io.modelcontextprotocol/tasks";
const RETENTION_MS: i64 = 86_400_000;

struct Client<'a> {
    token: &'a str,
    session: &'a str,
    key: &'a str,
    tasks: bool,
}

fn client<'a>(session: &'a str, key: &'a str) -> Client<'a> {
    Client {
        token: HUB,
        session,
        key,
        tasks: true,
    }
}

fn invite() -> Value {
    json!({"name":"irc_review","arguments":{"to":"peer","text":"review change","op":"ask-1"}})
}

impl Client<'_> {
    fn request(&self, method: &str, mut params: Value) -> Input {
        let caps = if self.tasks {
            json!({"extensions":{TASKS:{}}})
        } else {
            json!({})
        };
        params["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28",
           "io.modelcontextprotocol/clientCapabilities":caps});
        let mut r = input(
            "/mcp",
            self.token,
            json!({"jsonrpc":"2.0","id":8,"method":method,"params":params}),
        )
        .with("mcp-protocol-version", "2026-07-28")
        .with("mcp-method", method);
        if method == "tools/call" {
            r = r.with("mcp-name", params["name"].as_str().unwrap());
        }
        if !self.key.is_empty() {
            r = r.with("x-mairc-review", self.key);
        }
        if !self.session.is_empty() {
            r = r.with("mcp-session-id", self.session);
        }
        r
    }

    async fn send(&self, f: &mut Fixture, r: Input, code: i64) -> Value {
        let response = f.send(r, 200);
        if !self.key.is_empty() {
            assert_eq!(header(response.headers(), "cache-control"), "no-store");
        }
        let bytes = text(response).await;
        if !self.key.is_empty() {
            assert!(!bytes.contains(self.key));
        }
        let reply: Value = serde_json::from_str(&bytes).unwrap();
        assert_eq!(reply["id"], 8);
        assert_eq!(
            reply["error"]["code"].as_i64().unwrap_or(0),
            code,
            "{reply}"
        );
        assert_eq!(reply["result"].is_null(), code != 0, "{reply}");
        reply["result"].clone()
    }

    async fn rpc(&self, f: &mut Fixture, method: &str, params: Value, code: i64) -> Value {
        self.send(f, self.request(method, params), code).await
    }
}

#[tokio::test]
async fn task_discovery_and_validation_require_bound_credentials_and_client_support() {
    let mut f = fixture();
    let (author, peer, ka, kp) = review_pair(&mut f).await;
    let stranger = key('3');
    for (c, bound, count) in [
        (client("", ""), false, 4),
        (client("", &stranger), false, 4),
        (
            Client {
                tasks: false,
                ..client(&author, &ka)
            },
            true,
            4,
        ),
        (client(&author, &ka), true, 5),
    ] {
        let found = c.rpc(&mut f, "server/discover", json!({}), 0).await;
        let list = c.rpc(&mut f, "tools/list", json!({}), 0).await;
        assert_eq!(
            found["capabilities"]["extensions"].get(TASKS).is_some(),
            bound
        );
        assert_eq!(list["tools"].as_array().unwrap().len(), count);
        if !c.key.is_empty() {
            assert_eq!(found["ttlMs"], 0);
            assert_eq!(list["ttlMs"], 0);
        }
    }
    let c = client(&author, &ka);
    client("", "")
        .rpc(&mut f, "tools/call", invite(), -32024)
        .await;
    Client { tasks: false, ..c }
        .rpc(&mut f, "tools/call", invite(), -32021)
        .await;
    let mut req = c.request("tools/call", invite());
    let raw = std::str::from_utf8(&req.body)
        .unwrap()
        .replace(r#"tasks":{}"#, r#"tasks":null"#);
    assert!(raw.contains(r#"tasks":null"#));
    req.body = raw.into();
    c.send(&mut f, req, -32021).await;
    for (name, value) in [
        ("ttl", Value::Null),
        ("ttl", json!(0)),
        ("ttl", json!(86401)),
        ("To", json!("other")),
        ("owner", json!("other")),
        ("text", json!(" ")),
        ("text", json!("one\ntwo")),
        ("text", json!("界".repeat(257))),
    ] {
        let mut p = invite();
        p["arguments"][name] = value;
        c.rpc(&mut f, "tools/call", p, -32602).await;
    }
    let mut req = c.request("tools/call", invite());
    req.body = std::str::from_utf8(&req.body)
        .unwrap()
        .replace(r#""op":"ask-1""#, r#""op":"ask-1","op":"dup""#)
        .into();
    c.send(&mut f, req, -32602).await;
    let inbox = input("/v1/reviews", HUB, json!({"action":"inbox"}))
        .with("mcp-session-id", &peer)
        .with("x-mairc-review", &kp);
    assert!(review_page(f.send(inbox, 200)).await.is_empty());
    let chat = c
        .rpc(
            &mut f,
            "tools/call",
            json!({"name":"irc_send","arguments":{"text":"ordinary message","to":"peer"}}),
            0,
        )
        .await;
    assert_eq!(chat["resultType"], "complete");
    assert!(chat.get("taskId").is_none() && chat["isError"] != true);
}

#[tokio::test]
async fn task_retry_scope_cancellation_and_terminal_retention() {
    let mut f = fixture();
    let (author, peer, ka, kp) = review_pair(&mut f).await;
    let c = client(&author, &ka);
    let first = c.rpc(&mut f, "tools/call", invite(), 0).await;
    assert_eq!(first["resultType"], "task");
    assert_eq!(first["status"], "working");
    assert_eq!(first["createdAt"], "2027-01-15T08:00:00.000Z");
    assert_eq!(
        first["_meta"]["mairc/review"]["deadline"],
        "2027-01-15T09:00:00.000Z"
    );
    assert_eq!(first["ttlMs"], RETENTION_MS);
    assert_eq!(first["pollIntervalMs"], 2000);
    let id = &first["taskId"];
    assert!(id.as_str().is_some_and(|v| !v.is_empty()));
    assert_eq!(
        &c.rpc(&mut f, "tools/call", invite(), 0).await["taskId"],
        id
    );
    let mut changed = invite();
    changed["arguments"]["text"] = json!("other");
    let conflict = c.rpc(&mut f, "tools/call", changed, 0).await;
    assert_eq!(conflict["resultType"], "complete");
    assert_eq!(conflict["isError"], true);
    let inbox = input("/v1/reviews", HUB, json!({"action":"inbox"}))
        .with("mcp-session-id", &peer)
        .with("x-mairc-review", &kp);
    let items = review_page(f.send(inbox, 200)).await;
    assert_eq!(items.len(), 1);
    assert_eq!(&items[0]["id"], id);
    let c = client("", &ka);
    let p = json!({"taskId":id});
    for method in ["tasks/get", "tasks/cancel", "tasks/update"] {
        let mut params = p.clone();
        if method == "tasks/update" {
            params["inputResponses"] = json!({"other":{"value":"done"}});
        }
        Client { tasks: false, ..c }
            .rpc(&mut f, method, params.clone(), -32021)
            .await;
        client("", "")
            .rpc(&mut f, method, params.clone(), -32024)
            .await;
        client(&peer, &kp)
            .rpc(&mut f, method, params.clone(), -32023)
            .await;
        client("", &key('3'))
            .rpc(&mut f, method, params, -32023)
            .await;
    }
    let mut req = c.request("tasks/cancel", p.clone());
    req.body = std::str::from_utf8(&req.body)
        .unwrap()
        .replace(r#""taskId":"#, &format!(r#""taskId":{id},"taskId":"#))
        .into();
    c.send(&mut f, req, -32602).await;
    c.rpc(
        &mut f,
        "tasks/update",
        json!({"taskId":id,"inputResponses":[]}),
        -32602,
    )
    .await;
    c.rpc(
        &mut f,
        "tasks/update",
        json!({"taskId":id,"inputResponses":{"approval":true}}),
        0,
    )
    .await;
    let working = c.rpc(&mut f, "tasks/get", p.clone(), 0).await;
    assert_eq!(working["status"], "working");
    assert_eq!(working["_meta"]["mairc/review"]["revision"], 1);
    f.server.hub.now += 4000;
    for _ in 0..2 {
        let ack = c.rpc(&mut f, "tasks/cancel", p.clone(), 0).await;
        assert_eq!(ack["resultType"], "complete");
        assert!(ack.get("taskId").is_none());
    }
    let done = c.rpc(&mut f, "tasks/get", p.clone(), 0).await;
    assert_eq!(done["status"], "cancelled");
    assert!(done.get("result").is_none());
    assert_eq!(done["_meta"]["mairc/review"]["revision"], 2);
    assert_eq!(done["ttlMs"], RETENTION_MS + 4000);
    f.server.hub.now += RETENTION_MS;
    c.rpc(&mut f, "tasks/get", p, -32023).await;
}

#[tokio::test]
async fn task_progress_and_terminal_outcomes_survive_a_late_cancel() {
    for outcome in ["declined", "failed", "expired"] {
        let mut f = fixture();
        let (author, peer, ka, kp) = review_pair(&mut f).await;
        let c = client(&author, &ka);
        let created = c.rpc(&mut f, "tools/call", invite(), 0).await;
        let id = &created["taskId"];
        let p = json!({"taskId":id});
        let respond = |revision: i64, state: &str, reply: &str| {
            input("/v1/reviews",HUB,json!({"action":"respond","id":id,"revision":revision,"state":state,"text":reply,"op":state}))
               .with("mcp-session-id",&peer).with("x-mairc-review",&kp)
        };
        match outcome {
            "declined" => {
                f.send(respond(1, outcome, "busy"), 200);
            }
            "failed" => {
                f.send(respond(1, "accepted", ""), 200);
                f.send(respond(2, "progress", "checking"), 200);
                let working = c.rpc(&mut f, "tasks/get", p.clone(), 0).await;
                assert_eq!(working["status"], "working");
                assert_eq!(working["_meta"]["mairc/review"]["reply"], "checking");
                assert_eq!(working["_meta"]["mairc/review"]["revision"], 3);
                assert!(working.get("result").is_none());
                f.send(respond(3, outcome, "missing files"), 200);
            }
            _ => {
                f.server.hub.now += 3_600_000;
            }
        }
        c.rpc(&mut f, "tasks/cancel", p.clone(), 0).await;
        let done = c.rpc(&mut f, "tasks/get", p, 0).await;
        assert_eq!(done["status"], "completed");
        assert_eq!(done["result"]["resultType"], "complete");
        assert_eq!(done["result"]["structuredContent"]["state"], outcome);
        assert_eq!(&done["result"]["structuredContent"]["id"], id);
        let updated = if outcome == "expired" {
            "2027-01-15T09:00:00.000Z"
        } else {
            "2027-01-15T08:00:00.000Z"
        };
        assert_eq!(done["lastUpdatedAt"], updated);
    }
}

#[tokio::test]
async fn task_policy_changes_apply_to_advertising_limits_and_cancellation() {
    let mut f = fixture();
    write_policy(&mut f, WORKER_BUDGET);
    let (author, ka) = machine_author(&mut f).await;
    peer_reviewer(&mut f).await;
    let c = Client {
        token: PC,
        ..client(&author, &ka)
    };
    let mut other = invite();
    other["arguments"]["to"] = json!("other");
    c.rpc(&mut f, "tools/call", other, -32024).await;
    let max = f.server.hub.settings.max_private_len;
    f.server.hub.settings.max_private_len = 4;
    c.rpc(&mut f, "tools/call", invite(), -32602).await;
    f.server.hub.settings.max_private_len = max;
    let first = c.rpc(&mut f, "tools/call", invite(), 0).await;
    let id = &first["taskId"];
    assert!(id.as_str().is_some_and(|v| !v.is_empty()));
    assert_eq!(
        &c.rpc(&mut f, "tools/call", invite(), 0).await["taskId"],
        id
    );
    let mut next = invite();
    next["arguments"]["op"] = json!("ask-2");
    assert_eq!(c.rpc(&mut f, "tools/call", next, 0).await["isError"], true);
    write_policy(&mut f, WORKER_DENIED);
    let list = c.rpc(&mut f, "tools/list", json!({}), 0).await;
    assert_eq!(list["tools"].as_array().unwrap().len(), 4);
    assert_eq!(list["ttlMs"], 0);
    let p = json!({"taskId":id});
    for method in ["tasks/get", "tasks/cancel"] {
        c.rpc(&mut f, method, p.clone(), -32024).await;
    }
    write_policy(&mut f, WORKER_BUDGET);
    assert_eq!(
        c.rpc(&mut f, "tasks/get", p.clone(), 0).await["status"],
        "working"
    );
    f.send(input("/v1/release", HUB, json!({"name":"peer"})), 204);
    c.rpc(&mut f, "tasks/get", p, -32023).await;
}
