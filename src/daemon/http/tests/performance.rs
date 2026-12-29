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
