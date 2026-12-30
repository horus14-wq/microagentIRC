//! Check contention and wake-up behavior using the daemon's real job queue.
use super::*;
use futures_util::StreamExt;
use tokio::time::{Duration, timeout};

const WAIT: Duration = Duration::from_secs(5);
const VERSION: &str = "2026-07-28";

fn event(method: &str, name: &str, token: &str, id: &str, cursor: Value) -> Input {
    let args = if name == "mairc.pm" {
        json!({})
    } else {
        json!({"room":"#all"})
    };
    let data = json!({"jsonrpc":"2.0","id":"e1","method":method,"params":{
        "name":name,"arguments":args,"cursor":cursor,"_meta":{
            "io.modelcontextprotocol/protocolVersion":VERSION,
            "io.modelcontextprotocol/clientCapabilities":{}
        }
    }});
    input("/mcp", token, data)
        .with("mcp-session-id", id)
        .with("mcp-protocol-version", VERSION)
        .with("mcp-method", method)
        .with("mcp-name", name)
}

impl Dispatch {
    async fn request(&self, input: Input) -> Response {
        let d = self.clone();
        self.call(move |s| s.respond(input, d)).await.unwrap()
    }

    async fn invoke(&self, token: &str, id: &str, name: &str, args: Value) -> String {
        let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":name,"arguments":args}});
        let out = self
            .request(input("/mcp", token, call).with("mcp-session-id", id))
            .await;
        assert_eq!(out.status(), 200);
        let reply: Value = serde_json::from_str(&text(out).await).unwrap();
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned()
    }
}

#[tokio::test]
async fn one_live_claim_wins_for_two_sessions_in_the_same_seat() {
    let f = fixture();
    let (d, owner) = Dispatch::start(f.server, || 1_800_000_000_000);
    let attach = || d.request(init(HUB, "@host/shared").with("x-mairc-watch", "1"));
    let (first, second) = tokio::join!(attach(), attach());
    let left = header(first.headers(), "mcp-session-id");
    let right = header(second.headers(), "mcp-session-id");
    assert_ne!(left, right);
    assert_ne!(
        header(first.headers(), "x-mairc-seat"),
        header(second.headers(), "x-mairc-seat")
    );
    let (a, b) = tokio::join!(
        d.invoke(HUB, left, "irc_name", json!({"name":"alice"})),
        d.invoke(HUB, right, "irc_name", json!({"name":"alice"})),
    );
    let mut results = [a, b];
    results.sort();
    assert_eq!(results, ["name taken", "you are alice"]);
    drop(d);
    timeout(WAIT, owner).await.unwrap().unwrap();
}

#[tokio::test]
async fn concurrent_requests_share_a_machine_budget_and_failed_sends_are_free() {
    let mut f = fixture();
    let policy = config::policy::policy_path(&f.server.paths.token);
    fs::write(
        policy,
        RULES.replace(r#""send":"none""#, r#""send":"both","sends_per_minute":3"#),
    )
    .unwrap();
    f.server.refresh().unwrap();
    let peer = f.attach(HUB, "neighbor");
    f.tool(HUB, &peer, "irc_name", json!({"name":"reader"}))
        .await;
    let mut ids = vec![];
    for i in 0..4 {
        let id = f.attach(PC, &format!("@pc2/desk-{i}"));
        f.tool(PC, &id, "irc_name", json!({"name":format!("writer{i}")}))
            .await;
        ids.push(id);
    }
    let (d, owner) = Dispatch::start(f.server, || 1_800_000_000_000);
    let failed = d
        .invoke(
            PC,
            &ids[0],
            "irc_send",
            json!({"text":"to nobody","to":"absent"}),
        )
        .await;
    assert_ne!(failed, "sent");
    let jobs = (0..16).map(|i| {
        d.invoke(
            PC,
            &ids[i % 4],
            "irc_send",
            json!({"text":format!("item {i}"),"to":"reader"}),
        )
    });
    let replies = futures_util::future::join_all(jobs).await;
    assert_eq!(
        replies.iter().filter(|s| *s == "sent").count(),
        3,
        "{replies:?}"
    );
    assert_eq!(
        replies
            .iter()
            .filter(|s| *s == "send budget exhausted")
            .count(),
        13
    );
    let inbox = d.invoke(HUB, &peer, "irc_read", json!({})).await;
    assert_eq!(inbox.lines().count(), 3, "{inbox}");
    drop(d);
    timeout(WAIT, owner).await.unwrap().unwrap();
}

#[tokio::test]
async fn concurrent_private_reads_consume_the_message_once() {
    let mut f = fixture();
    let a = f.attach(HUB, "left");
    let b = f.attach(HUB, "right");
    f.tool(HUB, &a, "irc_name", json!({"name":"alice"})).await;
    f.tool(HUB, &b, "irc_name", json!({"name":"bob"})).await;
    let poll = event("events/poll", "mairc.pm", HUB, &b, Value::Null);
    let result: Value = serde_json::from_str(&text(f.send(poll, 200)).await).unwrap();
    let cursor = result["result"]["cursor"].clone();
    assert!(cursor.is_string(), "{result}");
    f.tool(HUB, &a, "irc_send", json!({"to":"bob","text":"once"}))
        .await;
    let poll = event("events/poll", "mairc.pm", HUB, &b, cursor);
    let result: Value = serde_json::from_str(&text(f.send(poll, 200)).await).unwrap();
    assert_eq!(
        result["result"]["events"][0]["data"]["line"],
        "pm alice: once"
    );
    let (d, owner) = Dispatch::start(f.server, || 1_800_000_000_000);
    let request = || {
        input("/mcp",HUB,json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"irc_read","arguments":{}}})).with("mcp-session-id",&b)
    };
    let (one, two) = tokio::join!(d.request(request()), d.request(request()));
    let mut got = vec![];
    for response in [one, two] {
        assert_eq!(response.status(), 200);
        let raw = text(response).await;
        let body: Value = serde_json::from_str(&raw).unwrap();
        got.push(
            body["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    got.sort();
    assert_eq!(got, ["nothing new", "pm alice: once"]);
    drop(d);
    timeout(WAIT, owner).await.unwrap().unwrap();
}

#[tokio::test]
async fn stream_stops_when_role_changes() {
    let mut f = fixture();
    let policy = config::policy::policy_path(&f.server.paths.token);
    fs::write(&policy, RULES).unwrap();
    f.server.refresh().unwrap();
    let id = f.attach(PC, "@pc2/work");
    f.tool(PC, &id, "irc_name", json!({"name":"reader"})).await;
    let (d, owner) = Dispatch::start(f.server, || 1_800_000_000_000);
    let out = d
        .request(event("events/stream", "mairc.room", PC, &id, Value::Null))
        .await;
    assert_eq!(out.status(), 200);
    assert_eq!(out.headers()["content-type"], "text/event-stream");
    let mut events = out.into_body().into_data_stream();
    let first = timeout(WAIT, events.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let frame = std::str::from_utf8(&first).unwrap();
    assert!(frame.starts_with("data: ") && frame.ends_with("\n\n"));
    assert!(frame.contains("notifications/events/active"));
    fs::write(policy, RULES.replace("\"#all\"", "\"#other\"")).unwrap();
    assert_eq!(
        d.request(input("/v1/reload", HUB, json!({})))
            .await
            .status(),
        204
    );
    assert!(timeout(WAIT, events.next()).await.unwrap().is_none());
    drop(d);
    timeout(WAIT, owner).await.unwrap().unwrap();
}

#[tokio::test]
async fn watcher_disconnect_frees_seat_and_shutdown_ends_open_watch() {
    let mut f = fixture();
    let id = f.attach(HUB, "seat");
    let (d, owner) = Dispatch::start(f.server, || 1_800_000_000_000);
    let request = || input("/v1/watch", HUB, Value::Null).with("mcp-session-id", &id);
    let mut wake = d.call(|s| s.changes.subscribe()).await.unwrap();
    let first = d.request(request()).await;
    let second = d.request(request()).await;
    assert_eq!(first.status(), 200);
    assert_eq!(second.status(), 200);
    drop(first);
    drop(second);
    timeout(WAIT, wake.changed()).await.unwrap().unwrap();
    assert_eq!(d.request(request()).await.status(), 404);
    let init = d.request(init(HUB, "seat")).await;
    let name = header(init.headers(), "mcp-session-id");
    let response = d
        .request(input("/v1/watch", HUB, Value::Null).with("mcp-session-id", name))
        .await;
    d.stop.cancel();
    assert_eq!(timeout(WAIT, text(response)).await.unwrap(), "");
    drop(d);
    timeout(WAIT, owner).await.unwrap().unwrap();
}

#[tokio::test]
async fn notice_wait_observes_shutdown_without_holding_the_database() {
    let mut f = fixture();
    let id = f.attach(HUB, "seat");
    f.tool(HUB, &id, "irc_name", json!({"name":"bob"})).await;
    let key = "a".repeat(64);
    let register = input(
        "/v1/notices",
        HUB,
        json!({"action":"register","grant":"b".repeat(64),"job":"test","ttl":60}),
    )
    .with("mcp-session-id", &id)
    .with("x-mairc-inbox", &key);
    f.send(register, 200);
    let (d, owner) = Dispatch::start(f.server, || 1_800_000_000_000);
    let request = input("/v1/notices", HUB, json!({"action":"poll","wait_ms":3000}))
        .with("x-mairc-inbox", &key);
    let mut out = d.request(request).await;
    let pending = out
        .extensions_mut()
        .remove::<std::sync::Arc<Poll>>()
        .unwrap();
    assert_eq!(d.waiters.available_permits(), 127);
    assert_eq!(
        d.request(input("/v1/status", HUB, Value::Null))
            .await
            .status(),
        200
    );
    d.stop.cancel();
    let reply = std::sync::Arc::into_inner(pending)
        .unwrap()
        .wait_for_update(&d, out)
        .await;
    assert_eq!(reply.status(), 200);
    assert_eq!(d.waiters.available_permits(), 128);
    drop(d);
    timeout(WAIT, owner).await.unwrap().unwrap();
}

#[tokio::test]
async fn stalled_stream_rechecks_permissions_before_queueing_the_backlog() {
    let mut f = fixture();
    let policy = config::policy::policy_path(&f.server.paths.token);
    fs::write(&policy, RULES).unwrap();
    f.server.refresh().unwrap();
    let id = f.attach(PC, "@pc2/tmux:%1");
    let sender = f.attach(HUB, "desk");
    f.tool(PC, &id, "irc_name", json!({"name":"reader"})).await;
    f.tool(HUB, &sender, "irc_name", json!({"name":"writer"}))
        .await;
    assert_eq!(
        f.tool(HUB, &sender, "irc_send", json!({"text":"backlog"}))
            .await,
        "sent"
    );
    let (d, owner) = Dispatch::start(f.server, || 1_800_000_000_000);
    let out = d
        .request(event("events/stream", "mairc.room", PC, &id, json!("0")))
        .await;
    assert_eq!(out.status(), 200);
    assert_eq!(out.headers()["x-accel-buffering"], "no");
    assert_eq!(out.headers()["cache-control"], "no-cache");
    let mut events = out.into_body().into_data_stream();
    // With the body unread, the single channel slot can hold only the active frame.
    // The dispatcher must still accept a reload and prevent any further delivery.
    fs::write(&policy, RULES.replace("\"#all\"", "\"#other\"")).unwrap();
    let reloaded = timeout(WAIT, d.request(input("/v1/reload", HUB, json!({}))))
        .await
        .unwrap();
    assert_eq!(reloaded.status(), 204);
    let rest = timeout(WAIT, async {
        let mut frames = Vec::new();
        while let Some(chunk) = events.next().await {
            frames.push(String::from_utf8(chunk.unwrap().to_vec()).unwrap());
        }
        frames
    })
    .await
    .unwrap();
    assert!(rest.len() <= 1);
    assert!(
        rest.iter()
            .all(|s| s.contains("notifications/events/active") && !s.contains("backlog"))
    );
    drop(d);
    timeout(WAIT, owner).await.unwrap().unwrap();
}

#[tokio::test]
async fn filtered_stream_observes_revocation_and_shutdown_while_idle() {
    for revoke in [true, false] {
        let mut f = fixture();
        let token = f.server.paths.token.clone();
        let id = f.attach(HUB, "@hub/desk");
        f.tool(HUB, &id, "irc_name", json!({"name":"reader"})).await;
        let (d, owner) = Dispatch::start(f.server, || 1_800_000_000_000);
        let mut req = event("events/stream", "mairc.pm", HUB, &id, Value::Null);
        let mut payload: Value = serde_json::from_slice(&req.body).unwrap();
        payload["params"]["arguments"] = json!({"sender":"owl"});
        req.body = payload.to_string().into();
        let out = d.request(req).await;
        assert_eq!(out.status(), 200);
        let mut events = out.into_body().into_data_stream();
        let active = timeout(WAIT, events.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            std::str::from_utf8(&active)
                .unwrap()
                .contains("notifications/events/active")
        );
        if revoke {
            fs::write(token, "replacement").unwrap();
            assert_eq!(
                d.request(input("/v1/reload", HUB, json!({})))
                    .await
                    .status(),
                204
            );
        } else {
            d.stop.cancel();
        }
        assert!(timeout(WAIT, events.next()).await.unwrap().is_none());
        drop(d);
        timeout(WAIT, owner).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn authenticated_http_clients_cannot_inject_private_network_events() {
    let mut f = fixture();
    let bob = f.attach(HUB, "seat-bob");
    assert_eq!(
        f.tool(HUB, &bob, "irc_name", json!({"name":"Bob"})).await,
        "you are Bob"
    );
    let mut events = crate::federation::dispatch::fixture_ingress(
        &mut f.server.hub,
        &mut f.server.federation,
        1,
    );
    let event = events.pop().unwrap();
    for (token, status) in [
        ("", 401),
        ("Bearer operator-fixture", 401),
        (PC, 404),
        (HUB, 404),
    ] {
        f.send(input("/v1/federation", token, event.clone()), status);
    }
    let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"incoming","arguments":event}});
    let reply = f.send(input("/mcp", HUB, call).with("mcp-session-id", &bob), 200);
    assert!(text(reply).await.contains("unknown tool: incoming"));
    assert_eq!(
        f.tool(HUB, &bob, "irc_read", json!({})).await,
        "nothing new"
    );
    // Exactly the same event is valid on the authenticated child path.
    f.server
        .federation
        .poll(&mut f.server.hub, Some(event))
        .unwrap();
    assert!(f.server.federation.committed());
    assert_eq!(
        f.tool(HUB, &bob, "irc_read", json!({})).await,
        "pm Alice [hub DemoHub-1]: remote 1"
    );
}

#[tokio::test]
async fn federated_read_and_hook_contend_for_each_delivery_once_in_both_orders() {
    for hook_first in [true, false] {
        let mut f = fixture();
        let bob = f.attach(HUB, "seat-bob");
        let alice = f.attach(HUB, "seat-alice");
        for (id, name) in [(&bob, "Bob"), (&alice, "Alice")] {
            assert_eq!(
                f.tool(HUB, id, "irc_name", json!({"name":name})).await,
                format!("you are {name}")
            );
        }
        let events = crate::federation::dispatch::fixture_ingress(
            &mut f.server.hub,
            &mut f.server.federation,
            8,
        );
        for event in events {
            f.server
                .federation
                .poll(&mut f.server.hub, Some(event))
                .unwrap();
            assert!(f.server.federation.committed());
        }
        let (d, owner) = Dispatch::start(f.server, || 1_800_000_000_000);
        let read = d.invoke(HUB, &bob, "irc_read", json!({}));
        let hook = d.request(input("/v1/hook", HUB, json!({"name":"Bob"})));
        // Both requests target the same SQLite owner. Bias the first poll
        // to cover each queue order without scheduling sleeps.
        let (history, hook) = if hook_first {
            let (hook, history) = tokio::join!(biased; hook, read);
            (history, hook)
        } else {
            tokio::join!(biased; read, hook)
        };
        assert_eq!(hook.status().as_u16(), if hook_first { 200 } else { 204 });
        let hooked = text(hook).await;
        let expected = (1..=8)
            .map(|i| format!("pm Alice [hub DemoHub-1]: remote {i}"))
            .collect::<Vec<_>>();
        if hook_first {
            // The local pagination notice is separate from the five remote
            // lines. It must advertise precisely the unread remainder.
            assert_eq!(
                hooked,
                format!("{}\npm: 3 more, irc_read", expected[..5].join("\n"))
            );
            assert_eq!(history, expected[5..].join("\n"));
        } else {
            assert!(hooked.is_empty());
            assert_eq!(history, expected.join("\n"));
        }
        for id in [&alice, &bob] {
            assert_eq!(
                d.invoke(HUB, id, "irc_read", json!({})).await,
                "nothing new"
            );
        }
        assert_eq!(
            d.request(input("/v1/hook", HUB, json!({"name":"Bob"})))
                .await
                .status(),
            204
        );
        drop(d);
        timeout(WAIT, owner).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn readers_and_hooks_collect_every_private_message_exactly_once_under_load() {
    const WORKERS: usize = 8;
    const ROUNDS: usize = 50;
    let mut f = fixture();
    let mut ids = Vec::new();
    for i in 0..WORKERS {
        let name = format!("agent{i}");
        let id = f.attach(HUB, &format!("seat{i}"));
        assert_eq!(
            f.tool(HUB, &id, "irc_name", json!({"name":name})).await,
            format!("you are {name}")
        );
        ids.push(id);
    }
    let (d, owner) = Dispatch::start(f.server, || 1_800_000_000_000);
    let mut jobs = tokio::task::JoinSet::new();
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(WORKERS));
    for (i, id) in ids.iter().cloned().enumerate() {
        let d = d.clone();
        let ready = barrier.clone();
        jobs.spawn(async move {
            let name = format!("agent{i}");
            let peer = format!("agent{}", (i + 1) % WORKERS);
            ready.wait().await;
            let mut delivered = Vec::new();
            for round in 0..ROUNDS {
                assert_eq!(
                    d.invoke(
                        HUB,
                        &id,
                        "irc_send",
                        json!({"text":format!("room {round}")})
                    )
                    .await,
                    "sent"
                );
                assert_eq!(
                    d.invoke(
                        HUB,
                        &id,
                        "irc_send",
                        json!({"to":peer,"text":format!("private {round}")})
                    )
                    .await,
                    "sent"
                );
                let history = d.invoke(HUB, &id, "irc_read", json!({"n":3})).await;
                let hook = d
                    .request(input("/v1/hook", HUB, json!({"name":name})))
                    .await;
                assert!(matches!(hook.status().as_u16(), 200 | 204));
                for batch in [history, text(hook).await] {
                    delivered.extend(
                        batch
                            .lines()
                            .filter(|line| line.starts_with("pm "))
                            .map(str::to_owned),
                    );
                }
            }
            ready.wait().await;
            (i, delivered)
        });
    }
    while let Some(job) = jobs.join_next().await {
        let (i, mut received) = job.unwrap();
        let previous = (i + WORKERS - 1) % WORKERS;
        // The second barrier leaves no outstanding sends before this final drain.
        let expected: Vec<_> = (0..ROUNDS)
            .map(|n| format!("pm agent{previous}: private {n}"))
            .collect();
        assert!(expected.starts_with(&received));
        if received.len() < ROUNDS {
            let tail = d.invoke(HUB, &ids[i], "irc_read", json!({"n":1})).await;
            received.extend(
                tail.lines()
                    .filter(|l| l.starts_with("pm "))
                    .map(str::to_owned),
            );
        }
        assert_eq!(received, expected);
    }
    drop(d);
    timeout(WAIT, owner).await.unwrap().unwrap();
}
