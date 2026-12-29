//! Check transport headers and the distinction between a remembered seat and a session.
use super::*;

const VERSION: &str = "2026-07-28";

fn request(method: &str, version: &str, mut params: Value) -> Input {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion":version,
        "io.modelcontextprotocol/clientCapabilities":{}
    });
    let mut data = json!({"jsonrpc":"2.0","method":method,"params":params});
    if !method.starts_with("notifications/") {
        data["id"] = 9.into();
    }
    input("/mcp", HUB, data)
        .with("mcp-protocol-version", version)
        .with("mcp-method", method)
}

fn call(tool: &str, args: Value) -> Input {
    request("tools/call", VERSION, json!({"name":tool,"arguments":args})).with("mcp-name", tool)
}

#[tokio::test]
async fn modern_headers_must_match_the_body() {
    let mut f = fixture();
    let who = || call("irc_who", json!({}));
    f.send(who(), 200);
    for (name, other) in [
        ("mcp-protocol-version", "2025-06-18"),
        ("mcp-method", "tools/list"),
        ("mcp-name", "irc_send"),
    ] {
        for value in [None, Some(other)] {
            let mut r = who();
            r.headers.remove(name);
            if let Some(value) = value {
                r = r.with(name, value);
            }
            assert_eq!(
                text(f.send(r, 400)).await,
                r#"{"jsonrpc":"2.0","id":9,"error":{"code":-32020,"message":"header mismatch"}}"#
            );
        }
    }
    let discovery = request("server/discover", VERSION, json!({}));
    let body = text(f.send(discovery, 200)).await;
    assert!(body.contains(r#""supportedVersions":["2026-07-28"]"#));
    let unsupported = request("tools/list", "2027-01-01", json!({}));
    assert!(
        text(f.send(unsupported, 400))
            .await
            .contains(r#""code":-32022"#)
    );
    let cancel = request("notifications/cancelled", VERSION, json!({"requestId":1}));
    assert_eq!(text(f.send(cancel, 202)).await, "");
}

async fn content(f: &mut Fixture, r: Input) -> String {
    let out = f.send(r, 200);
    assert!(!out.headers().contains_key("mcp-session-id"));
    let body = text(out).await;
    let data: Value = serde_json::from_str(&body).unwrap();
    data["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{body}"))
        .to_owned()
}

#[tokio::test]
async fn modern_request_without_a_session_is_its_seat() {
    let mut f = fixture();
    let owl = f.attach(HUB, "@pc/tmux:%2");
    let fox = f.attach(HUB, "@pc/tmux:%1");
    for (id, name) in [(&owl, "owl"), (&fox, "fox")] {
        assert_eq!(
            f.tool(HUB, id, "irc_name", json!({"name":name})).await,
            format!("you are {name}")
        );
    }
    let before = f.server.seats.connections.len();
    let send = |line: &str| call("irc_send", json!({"text":line,"to":"owl"}));
    let fresh = |r: Input| r.with("x-mairc-seat", "@pc/tmux:%3");
    assert_eq!(
        content(&mut f, send("from fox").with("x-mairc-seat", "@pc/tmux:%1")).await,
        "sent"
    );
    assert_eq!(
        f.tool(HUB, &owl, "irc_read", json!({})).await,
        "pm fox: from fox"
    );
    assert_eq!(
        content(&mut f, fresh(send("x"))).await,
        "no name: call irc_name"
    );
    assert_eq!(
        content(&mut f, fresh(call("irc_name", json!({"name":"elk"})))).await,
        "you are elk"
    );
    assert_eq!(content(&mut f, fresh(send("from elk"))).await, "sent");
    assert_eq!(
        f.tool(HUB, &owl, "irc_read", json!({})).await,
        "pm elk: from elk"
    );
    assert_eq!(f.server.seats.connections.len(), before);
    assert_eq!(
        content(&mut f, send("again").with("mcp-session-id", &fox)).await,
        "sent"
    );
    assert_eq!(
        f.tool(HUB, &owl, "irc_read", json!({})).await,
        "pm fox: again"
    );
    f.send(
        call("irc_who", json!({})).with("mcp-session-id", "nope"),
        404,
    );
}
