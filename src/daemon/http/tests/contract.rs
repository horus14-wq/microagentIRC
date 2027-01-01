//! Keep the documented HTTP interface and public roster behavior in step with the dispatcher.
use super::*;

#[test]
fn protocol_doc_lists_endpoints_headers_and_wire_examples() {
    let doc = include_str!("../../../../docs/protocol.md");
    let sections: Vec<_> = doc.lines().filter(|s| s.starts_with("### `")).collect();
    assert_eq!(
        sections,
        [
            "### `GET /healthz`",
            "### `POST /mcp`",
            "### `POST /v1/conversation`",
            "### `POST /v1/cards`",
            "### `POST /v1/hook`",
            "### `POST /v1/reload`",
            "### `POST /v1/release`",
            "### `GET /v1/status`",
            "### `GET /v1/watch`",
            "### `GET /v1/tail`",
        ]
    );
    for required in [
        "Authorization: Bearer",
        "Mcp-Session-Id",
        "X-Mairc-Seat",
        "X-Mairc-Pid",
        "X-Mairc-Session",
        "hook_session",
        "`200`",
        "`202`",
        "`204`",
        "`400`",
        "`401`",
        "`404`",
        "`405`",
        "`413`",
        "`irc: call irc_name to join`",
        r#"{"version":"...","uptime_s":N,"agents":N,"sessions":N,"who_calls":N}"#,
        r#"{"pids":[int,...],"seat":"...","name":"...","event":"...","session":"...","claimed":"..."}"#,
        r#"{"id":N,"at_ms":N,"room":"team","sender":"bob","machine":"spoke1","body":"yes, moved"}"#,
        "application/x-ndjson",
        "`since_ms`",
        "Query `room`",
    ] {
        assert!(doc.contains(required), "missing {required}");
    }
}

async fn status(f: &mut Fixture, token: &str, suffix: &str) -> Value {
    let r = input(&format!("/v1/status{suffix}"), token, Value::Null);
    serde_json::from_str(&text(f.send(r, 200)).await).unwrap()
}

#[tokio::test]
async fn only_the_hub_can_request_a_room_roster_and_topic() {
    let mut f = fixture();
    let owl = f.attach(PC, "@pc2/tmux:%1");
    assert!(
        f.tool(
            PC,
            &owl,
            "irc_name",
            json!({"name":"owl","doing":"store migration"})
        )
        .await
        .starts_with("you are owl")
    );
    assert_eq!(
        f.tool(
            PC,
            &owl,
            "irc_send",
            json!({"text":"goal: ship rc5","topic":true})
        )
        .await,
        "topic set"
    );
    f.server.hub.now += 180_000;
    for token in [HUB, PC] {
        let page = status(&mut f, token, "").await;
        assert!(page.get("who").is_none() && page.get("topic").is_none());
    }
    f.send(input("/v1/status?who=1", PC, Value::Null), 403);
    let page = status(&mut f, HUB, "?who=1").await;
    assert_eq!(page["agents"], 1);
    assert_eq!(
        page["who"],
        json!([{"name":"owl","doing":"store migration","age_s":180}])
    );
    assert_eq!(
        page["topic"],
        json!({"setter":"owl","machine":"pc2","text":"goal: ship rc5"})
    );

    assert_eq!(
        f.tool(
            PC,
            &owl,
            "irc_send",
            json!({"text":"parser","to":"#team","topic":true})
        )
        .await,
        "topic set"
    );
    let fox = f.attach(PC, "@pc2/tmux:%2");
    assert_eq!(
        f.tool(PC, &fox, "irc_name", json!({"name":"fox"})).await,
        "you are fox"
    );
    for (room, want, topic) in [
        ("team", vec!["owl"], "parser"),
        ("all", vec!["fox", "owl"], "goal: ship rc5"),
    ] {
        let page = status(&mut f, HUB, &format!("?who=1&room={room}")).await;
        let mut names = page["who"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(names, want);
        assert_eq!(
            page["topic"],
            json!({"setter":"owl","machine":"pc2","text":topic})
        );
    }
    f.send(input("/v1/status?who=1&room=%23", HUB, Value::Null), 400);
}
