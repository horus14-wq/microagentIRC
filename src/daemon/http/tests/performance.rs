//! Opt-in offline timing probes using the production handler, chat state and SQLite store.
use super::*;
use std::time::Instant;

fn measure(label: &str, runs: u32, mut f: impl FnMut()) {
    let start = Instant::now();
    for _ in 0..runs {
        f();
    }
    println!(
        "{label}: {} ns/op ({runs} runs)",
        start.elapsed().as_nanos() / u128::from(runs)
    );
}

#[tokio::test]
#[ignore = "offline timing probe, use an optimized test build"]
async fn measure_empty_hook_paths() {
    let mut f = fixture();
    let out = f.send(init(HUB, "seat-b").with("x-mairc-pid", "4242"), 200);
    let id = header(out.headers(), "mcp-session-id");
    assert_eq!(
        f.tool(HUB, id, "irc_name", json!({"name":"bob"})).await,
        "you are bob"
    );
    f.server.hub.hook_event("bob", false).unwrap();
    measure("chat, warm", 10_000, || {
        assert!(f.server.hub.hook_event("bob", false).unwrap().is_empty());
    });
    for (label, request) in [
        (
            "handler, PID",
            json!({"pids":[4242],"seat":"seat-b","event":"PostToolUse"}),
        ),
        (
            "handler, seat",
            json!({"seat":"seat-b","event":"PostToolUse"}),
        ),
    ] {
        measure(label, 10_000, || {
            f.send(input("/v1/hook", HUB, request.clone()), 204);
        });
    }
}

#[tokio::test]
#[ignore = "offline timing probe, use an optimized test build"]
async fn measure_room_send_handler() {
    let mut f = fixture();
    let id = f.attach(HUB, "sender");
    assert_eq!(
        f.tool(HUB, &id, "irc_name", json!({"name":"fox"})).await,
        "you are fox"
    );
    // Match the public messages and integer percentile ranks in scripts/measure.py.
    // Time synchronous dispatch including storage and encoding, excluding the socket
    // and the test client's request construction and reply parsing.
    let mut samples = Vec::with_capacity(2_000);
    for i in 0..2_000 {
        let request = input(
            "/mcp",
            HUB,
            json!({
                "jsonrpc":"2.0", "id":i + 3, "method":"tools/call",
                "params":{"name":"irc_send", "arguments":{
                    "text":format!("a typical line of chat, about fifty characters long {i}")
                }}
            }),
        )
        .with("mcp-session-id", &id);
        let start = Instant::now();
        let response = f.send(request, 200);
        samples.push(start.elapsed().as_nanos());
        let reply: Value = serde_json::from_str(&text(response).await).unwrap();
        assert_eq!(reply["result"]["content"][0]["text"], "sent");
    }
    samples.sort_unstable();
    for p in [50, 95, 99] {
        println!(
            "room send handler p{p}: {} ns",
            samples[samples.len() * p / 100]
        );
    }
}

#[test]
#[ignore = "offline timing probe, use an optimized test build"]
fn measure_file_backed_store() {
    let mut f = fixture();
    let hub = &mut f.server.hub;
    let now = hub.now;
    for name in ["fox", "dog"] {
        hub.db_upsert_agent(name, "", now).unwrap();
    }
    const LINE: &str = "a typical line of chat, about fifty characters long";
    measure("insert room", 1_000, || {
        hub.db_insert_room("all", "fox", LINE, now).unwrap();
    });
    measure("insert and prune", 1_000, || {
        hub.db_insert_room("all", "fox", LINE, now).unwrap();
        hub.prune_at(now, 24, 1_000).unwrap();
    });
    let to = ["dog".to_owned()];
    for _ in 0..500 {
        hub.db_insert_pm("fox", &to, "hello", now).unwrap();
    }
    measure("unread private lookup", 10_000, || {
        assert!(!hub.db_has_unread_pm("fox").unwrap());
    });
}
