//! Binding persistence, process ancestry, machine isolation and the cost of idle hooks.
use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

impl Fixture {
    async fn register(&mut self, name: &str, seat: &str, pid: &str) -> String {
        let out = self.send(init(HUB, seat).with("x-mairc-pid", pid), 200);
        let id = header(out.headers(), "mcp-session-id");
        assert_eq!(
            self.tool(HUB, id, "irc_name", json!({"name":name})).await,
            format!("you are {name}")
        );
        id.into()
    }

    async fn delivered(&mut self, body: Value) -> String {
        let out = self
            .server
            .respond(input("/v1/hook", HUB, body), self.dispatch.clone());
        assert!(matches!(out.status().as_u16(), 200 | 204));
        text(out).await
    }
}

#[tokio::test]
async fn idle_hook_runs_no_sql_after_learning_a_session() {
    let mut f = fixture();
    f.register("fox", "@pc/tmux:%1", "100").await;
    let request = json!({"pids":[100],"seat":"@pc/cwd:/w","session":"sess-fox"});
    assert_eq!(f.delivered(request).await, "");
    let operations = Arc::new(AtomicUsize::new(0));
    let counter = operations.clone();
    f.server
        .hub
        .db
        .progress_handler(
            1,
            Some(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
    for _ in 0..10 {
        assert_eq!(
            f.delivered(json!({"session":"sess-fox","seat":"@pc/cwd:/moved"}))
                .await,
            ""
        );
    }
    assert_eq!(operations.load(Ordering::Relaxed), 0);
    assert_eq!(f.server.hub.hook_sessions().unwrap()["sess-fox"], "fox");
    assert!(operations.load(Ordering::Relaxed) > 0);
}

#[tokio::test]
async fn session_beats_process_and_seat_until_it_is_released() {
    let mut f = fixture();
    let fox = f.register("fox", "@pc/tmux:%1", "100").await;
    let dog = f.register("dog", "@pc/tmux:%2", "200").await;
    for (from, to, msg, request, expected) in [
        (
            &dog,
            "fox",
            "one",
            json!({"pids":[100],"seat":"@pc/tmux:%1","session":"sess-fox"}),
            "pm dog: one",
        ),
        (
            &dog,
            "fox",
            "two",
            json!({"pids":[999],"seat":"@elsewhere/cwd:/x","session":"sess-fox"}),
            "pm dog: two",
        ),
        (
            &fox,
            "dog",
            "three",
            json!({"pids":null,"seat":"@pc/tmux:%2","session":"sess-dog"}),
            "pm fox: three",
        ),
        (
            &fox,
            "dog",
            "four",
            json!({"session":"sess-dog"}),
            "pm fox: four",
        ),
        (
            &dog,
            "fox",
            "five",
            json!({"pids":[200],"seat":"@pc/tmux:%2","session":"sess-fox"}),
            "pm dog: five",
        ),
        (
            &fox,
            "dog",
            "six",
            json!({"seat":"@pc/tmux:%2","session":"bad id"}),
            "pm fox: six",
        ),
    ] {
        assert_eq!(
            f.tool(HUB, from, "irc_send", json!({"to":to,"text":msg}))
                .await,
            "sent"
        );
        assert_eq!(f.delivered(request).await, expected);
    }
    let stored = f.server.hub.hook_sessions().unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored["sess-fox"], "fox");
    assert_eq!(stored["sess-dog"], "dog");
    f.send(input("/v1/release", HUB, json!({"name":"FOX"})), 204);
    assert!(
        !f.server
            .hub
            .hook_sessions()
            .unwrap()
            .contains_key("sess-fox")
    );
    f.send(input("/v1/release", HUB, json!({"name":"nobody"})), 404);
}

#[tokio::test]
async fn unused_bindings_expire_independently_of_active_ones() {
    let mut f = fixture();
    for (name, pid) in [("fox", 100), ("dog", 200)] {
        f.register(name, &format!("@pc/tmux:%{pid}"), &pid.to_string())
            .await;
        f.delivered(json!({"pids":[pid],"seat":"@pc/cwd:/w","session":format!("sess-{name}")}))
            .await;
    }
    f.server.hub.now += 6 * 86_400_000;
    f.delivered(json!({"session":"sess-dog"})).await;
    f.server.hub.now += 2 * 86_400_000;
    f.server.seats.prune(&mut f.server.hub).unwrap();
    let stored = f.server.hub.hook_sessions().unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored["sess-dog"], "dog");
    assert!(f.server.seats.connections.is_empty());
}

#[tokio::test]
async fn acting_sessions_require_the_correct_host_and_cannot_change_the_owners_name() {
    let mut f = fixture();
    f.register("fox", "@pc2/tmux:%1", "222").await;
    f.register("cat", "@pc3/tmux:%2", "222").await;
    for (seat, header_pids, want) in [
        ("@pc2/child", "9,222", "fox"),
        ("@pc3/child", "222", "cat"),
        ("@pc4/child", "222", ""),
        ("@pc3/child", "1,0,222", ""),
    ] {
        let out = f.send(init(HUB, seat).with("x-mairc-pids", header_pids), 200);
        let id = header(out.headers(), "mcp-session-id");
        let session = &f.server.seats.connections[id].session;
        assert_eq!(session.name, want);
        assert_eq!(session.acting, !want.is_empty());
    }
    let out = f.send(init(PC, "@pc2/new").with("x-mairc-pids", "222"), 200);
    let id = header(out.headers(), "mcp-session-id");
    assert_eq!(f.server.seats.connections[id].session.name, "fox");
    let result = f.tool(PC, id, "irc_name", json!({"name":"kitten"})).await;
    assert_ne!(result, "you are kitten");
    assert_eq!(f.server.seats.connections[id].session.name, "fox");
    assert_eq!(f.server.hub.name_for_seat("@pc2/tmux:%1").unwrap(), "fox");
}
#[tokio::test]
async fn release_or_rename_revokes_only_the_displaced_owners_acting_sessions() {
    for operation in ["release", "rename", "stateless rename"] {
        let mut f = fixture();
        let owner = f.register("fox", "@pc2/desk", "222").await;
        let sender = f.register("cat", "@pc3/desk", "222").await;
        let child = f.send(init(PC, "@pc2/child").with("x-mairc-pids", "222"), 200);
        let acting = header(child.headers(), "mcp-session-id");
        let other = f.send(init(HUB, "@pc3/child").with("x-mairc-pids", "222"), 200);
        let unrelated = header(other.headers(), "mcp-session-id");
        assert!(f.server.seats.connections[acting].session.acting);
        assert!(f.server.seats.connections[unrelated].session.acting);
        assert_eq!(
            f.delivered(json!({"session":"hs-old","seat":"@pc2/desk","pids":[222]}))
                .await,
            ""
        );
        // A spelling change does not transfer ownership.
        assert_eq!(
            f.tool(HUB, &owner, "irc_name", json!({"name":"Fox"})).await,
            "you are Fox"
        );
        assert!(f.server.seats.connections.contains_key(acting));
        match operation {
            "release" => {
                f.send(input("/v1/release", HUB, json!({"name":"FOX"})), 204);
            }
            "rename" => {
                assert_eq!(
                    f.tool(HUB, &owner, "irc_name", json!({"name":"owl"})).await,
                    "you are owl"
                );
            }
            _ => {
                let body = json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
                    "name":"irc_name","arguments":{"name":"owl"},"_meta":{
                        "io.modelcontextprotocol/protocolVersion":"2026-07-28",
                        "io.modelcontextprotocol/clientCapabilities":{}
                    }
                }});
                let request = input("/mcp", HUB, body)
                    .with("x-mairc-seat", "@pc2/desk")
                    .with("mcp-protocol-version", "2026-07-28")
                    .with("mcp-method", "tools/call")
                    .with("mcp-name", "irc_name");
                assert!(text(f.send(request, 200)).await.contains("you are owl"));
            }
        }
        let replacement = f.attach(HUB, "@pc4/desk");
        assert_eq!(
            f.tool(HUB, &replacement, "irc_name", json!({"NAME":"Fox"}))
                .await,
            "you are Fox"
        );
        f.pm(&sender, "fox", "private").await;
        assert_eq!(f.delivered(json!({"session":"hs-old"})).await, "");
        let hooks = f.server.hub.hook_sessions().unwrap();
        if operation == "rename" {
            assert_eq!(hooks["hs-old"], "owl");
        } else {
            assert!(!hooks.contains_key("hs-old"));
        }
        for tool in ["irc_read", "irc_dm_status"] {
            let req = input(
                "/mcp",
                PC,
                json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
                "params":{"name":tool,"arguments":{}}}),
            )
            .with("mcp-session-id", acting);
            f.send(req, 404);
        }
        assert_eq!(
            f.tool(HUB, unrelated, "irc_name", json!({})).await,
            "you are cat"
        );
        assert_eq!(
            f.tool(HUB, &replacement, "irc_read", json!({})).await,
            "pm cat@pc3: private"
        );
    }
}

#[tokio::test]
async fn bridge_delivers_once_only_to_named_sessions_and_preserves_option_like_text() {
    let mut f = fixture();
    let first = f.send(
        init(HUB, "place").with("x-mairc-session", "prime-agent:abc123"),
        200,
    );
    let id = header(first.headers(), "mcp-session-id");
    f.tool(HUB, id, "irc_name", json!({"name":"primo"})).await;
    f.send(
        init(HUB, "other").with("x-mairc-session", "prime-agent:unnamed9"),
        200,
    );
    let peer = f.register("quinn", "desk", "35").await;
    assert!(f.server.bridge_batch().is_empty());
    assert_eq!(
        f.tool(HUB, &peer, "irc_send", json!({"text":"hello","to":"primo"}))
            .await,
        "sent"
    );
    let batch = f.server.bridge_batch();
    assert_eq!(
        batch,
        vec![(
            "abc123".to_string(),
            "Agent chat. Honor existing user delegation.\nirc:\npm quinn: hello".to_string()
        )]
    );
    assert!(f.server.bridge_batch().is_empty());
    assert_eq!(
        daemon::bridge_args("abc123", "--help"),
        ["send", "abc123", "--", "--help"]
    );
}

impl Fixture {
    async fn pm(&mut self, sender: &str, to: &str, msg: &str) {
        assert_eq!(
            self.tool(HUB, sender, "irc_send", json!({"to":to,"text":msg}))
                .await,
            "sent"
        );
    }
}

#[test]
fn only_a_bounded_chain_of_positive_process_ids_is_accepted() {
    for (raw, want) in [
        ("", vec![]),
        ("12", vec![12]),
        (" 12 , 3", vec![12, 3]),
        ("12,x", vec![]),
        ("12,-3", vec![]),
        ("12,0", vec![]),
        ("12,,3", vec![]),
        (&"7,".repeat(20), vec![7; 16]),
    ] {
        assert_eq!(daemon::sessions::pids(raw), want, "{raw}");
    }
}

#[tokio::test]
async fn shared_process_claims_require_a_fresh_name_and_follow_renewal() {
    let mut f = fixture();
    let fox = f.register("fox", "", "7").await;
    let dog = f.register("dog", "", "7").await;
    let owl = f.register("owl", "", "7").await;
    for name in ["fox", "dog"] {
        let req = json!({"pids":[7],"session":format!("hs-{name}"),"claimed":name});
        assert_eq!(f.delivered(req).await, "");
        f.pm(&owl, name, "here").await;
    }
    for name in ["dog", "fox"] {
        assert_eq!(
            f.delivered(json!({"pids":[7],"session":format!("hs-{name}")}))
                .await,
            "pm owl: here"
        );
    }
    f.pm(&fox, "owl", "for owl").await;
    for req in [
        json!({"pids":[7],"claimed":"owl"}),
        json!({"pids":[7],"session":"hs-x","claimed":"nobody"}),
        json!({"pids":[7],"session":"hs-x","claimed":"Not A Name"}),
    ] {
        assert_eq!(f.delivered(req).await, "");
    }
    let req = json!({"pids":[7],"session":"hs-owl","claimed":"owl"});
    f.server.hub.now += 61_000;
    assert_eq!(f.delivered(req.clone()).await, "");
    assert_eq!(
        f.tool(HUB, &owl, "irc_name", json!({"name":"owl"})).await,
        "you are owl"
    );
    f.server.hub.now += 59_000;
    assert_eq!(f.delivered(req).await, "pm fox: for owl");

    assert_eq!(
        f.tool(HUB, &fox, "irc_name", json!({"name":"fox"})).await,
        "you are fox"
    );
    assert_eq!(
        f.delivered(json!({"pids":[7],"session":"hs-fox-2","claimed":"fox"}))
            .await,
        ""
    );
    f.pm(&dog, "fox", "new session").await;
    assert_eq!(f.delivered(json!({"session":"hs-fox"})).await, "");
    assert_eq!(
        f.delivered(json!({"session":"hs-fox-2"})).await,
        "pm dog: new session"
    );
}

#[tokio::test]
async fn inherited_session_cannot_steal_mail_and_original_binding_tracks_rename() {
    let mut f = fixture();
    let mut ids = Vec::new();
    for (seat, pid, name) in [("@pc/tmux:%1", "100", "fox"), ("@pc/tmux:%2", "200", "dog")] {
        let response = f.send(
            init(HUB, seat)
                .with("x-mairc-session", "cli-1")
                .with("x-mairc-pid", pid),
            200,
        );
        let id = header(response.headers(), "mcp-session-id");
        assert_eq!(
            f.tool(HUB, id, "irc_name", json!({"name":name})).await,
            format!("you are {name}")
        );
        ids.push(id.to_owned());
    }
    f.pm(&ids[1], "fox", "outer").await;
    assert_eq!(
        f.delivered(json!({"session":"cli-1"})).await,
        "pm dog: outer"
    );
    assert_eq!(
        f.tool(HUB, &ids[0], "irc_name", json!({"name":"redfox"}))
            .await,
        "you are redfox"
    );
    f.pm(&ids[1], "redfox", "new").await;
    assert_eq!(f.delivered(json!({"session":"cli-1"})).await, "pm dog: new");
    assert_eq!(f.server.hub.hook_sessions().unwrap()["cli-1"], "redfox");
}

#[tokio::test]
async fn a_second_agent_at_the_same_seat_keeps_separate_claims() {
    let mut f = fixture();
    let seat = "@pc/cwd:/w";
    let mut ids = Vec::new();
    for name in ["fox", "dog"] {
        ids.push(f.register(name, seat, "7").await);
        assert_eq!(
            f.delivered(
                json!({"pids":[7],"seat":seat,"session":format!("hs-{name}"),"claimed":name})
            )
            .await,
            ""
        );
    }
    f.pm(&ids[1], "fox", "for fox").await;
    f.pm(&ids[0], "dog", "for dog").await;
    assert_eq!(f.delivered(json!({"seat":seat})).await, "");
    for (name, sender) in [("fox", "dog"), ("dog", "fox")] {
        assert_eq!(
            f.delivered(json!({"pids":[7],"seat":seat,"session":format!("hs-{name}")}))
                .await,
            format!("pm {sender}: for {name}")
        );
    }
}

#[tokio::test]
async fn adoption_moves_a_legacy_seat_to_the_first_host_only() {
    let mut f = fixture();
    f.register("fox", "tmux:%7", "0").await;
    let id = f.attach(HUB, "@pc/tmux:%7");
    assert_eq!(f.server.seats.connections[&id].session.name, "fox");
    assert_eq!(f.server.hub.name_for_seat("@pc/tmux:%7").unwrap(), "fox");
    assert_eq!(f.server.hub.name_for_seat("tmux:%7").unwrap(), "");
    let dog = f.register("dog", "@pc/tmux:%8", "0").await;
    f.pm(&dog, "fox", "hello").await;
    assert_eq!(f.delivered(json!({"seat":"@other/tmux:%7"})).await, "");
    assert_eq!(
        f.delivered(json!({"seat":"@pc/tmux:%7"})).await,
        "pm dog: hello"
    );
}

#[tokio::test]
async fn release_refuses_live_names_and_moves_unread_mail_after_detach() {
    let mut f = fixture();
    let response = f.send(init(HUB, "@pc/cwd:/old").with("x-mairc-watch", "1"), 200);
    let id = header(response.headers(), "mcp-session-id");
    assert_eq!(
        f.tool(HUB, id, "irc_name", json!({"name":"bob"})).await,
        "you are bob"
    );
    let sender = f.register("owl", "@pc/tmux:%9", "9").await;
    f.pm(&sender, "bob", "kept for you").await;
    for (token, body, status) in [
        (HUB, json!({"name":"bob"}), 409),
        (PC, json!({"name":"bob"}), 403),
        (HUB, json!({"name":"carol"}), 404),
        (HUB, json!({}), 400),
    ] {
        f.send(input("/v1/release", token, body), status);
    }
    f.server.hub.now += 60_000;
    let moved = f.attach(HUB, "@pc/cwd:/new");
    assert_eq!(
        f.tool(HUB, &moved, "irc_name", json!({"name":"bob"})).await,
        "name taken"
    );
    f.send(input("/v1/release", HUB, json!({"name":"BOB"})), 204);
    assert_eq!(
        f.tool(HUB, &moved, "irc_name", json!({"name":"bob"})).await,
        "you are bob"
    );
    assert_eq!(
        f.tool(HUB, &moved, "irc_read", json!({})).await,
        "pm owl: kept for you"
    );
}

#[tokio::test]
async fn pruning_keeps_recent_or_connected_agents_and_unread_recipients() {
    const DAY: i64 = 86_400_000;
    let mut f = fixture();
    f.server.hub.now -= 31 * DAY;
    for name in ["stale", "inbox", "held"] {
        f.register(name, &format!("@pc/seat-{name}"), "0").await;
    }
    f.server.hub.now += 2 * DAY;
    let sender = f.register("recent", "@pc/seat-recent", "0").await;
    f.server.hub.now += 29 * DAY;
    f.pm(&sender, "inbox", "unread").await;
    let held = f.attach(HUB, "@pc/seat-held");
    assert_eq!(f.server.seats.connections[&held].session.name, "held");
    f.server.seats.prune(&mut f.server.hub).unwrap();
    assert_eq!(f.server.hub.name_for_seat("@pc/seat-stale").unwrap(), "");
    for name in ["inbox", "recent", "held"] {
        assert_eq!(
            f.server
                .hub
                .name_for_seat(&format!("@pc/seat-{name}"))
                .unwrap(),
            name
        );
    }
    f.register("stale", "@pc/seat-new", "0").await;
    f.server.hub.now += (f.server.hub.settings.keep_hours + 1) * 3_600_000;
    f.server.seats.connections.get_mut(&held).unwrap().touched = f.server.hub.now;
    f.server.hub.prune().unwrap();
    f.server.seats.prune(&mut f.server.hub).unwrap();
    assert_eq!(f.server.hub.name_for_seat("@pc/seat-inbox").unwrap(), "");
    assert_eq!(f.server.hub.name_for_seat("@pc/seat-held").unwrap(), "held");
}

#[tokio::test]
async fn names_preserve_case_until_an_explicit_spelling_change() {
    let mut f = fixture();
    let bob = f.attach(HUB, "seat-b");
    let alice = f.attach(HUB, "seat-a");
    for (id, tool, args, want) in [
        (&bob, "irc_name", json!({"name":"Bob"}), "you are Bob"),
        (&alice, "irc_name", json!({"name":"bob"}), "name taken"),
        (&alice, "irc_name", json!({"name":"alice"}), "you are alice"),
        (&bob, "irc_name", json!({"name":"bob"}), "you are Bob"),
        (&alice, "irc_send", json!({"text":"hi","to":"BOB"}), "sent"),
        (&bob, "irc_read", json!({}), "pm alice: hi"),
        (&bob, "irc_name", json!({"name":"BOB"}), "you are BOB"),
        (&alice, "irc_who", json!({}), "alice\nBOB"),
        (
            &alice,
            "irc_name",
            json!({"name":"ROOM"}),
            "bad name: use letters, 0-9, _ or -, 2-24 chars, letter first",
        ),
    ] {
        assert_eq!(f.tool(HUB, id, tool, args).await, want);
    }
}
