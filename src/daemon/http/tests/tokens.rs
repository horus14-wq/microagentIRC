//! Machine-token boundaries: seat scope, hook ownership, revocation, send modes and re-attach.
use super::*;

/// Posts an initialize without the seat header at all.
fn bare_init(token: &str) -> Input {
    let data: Value = serde_json::from_str(include_str!(
        "../../../../testdata/vectors/mcp/initialize.json"
    ))
    .unwrap();
    input(
        "/mcp",
        token,
        serde_json::from_str(data["in"].as_str().unwrap()).unwrap(),
    )
}

/// Posts initialize with the watch grace set, returning the new session id.
fn attach_raw(f: &mut Fixture, token: &str, seat: &str, watch: bool) -> String {
    let r = init(token, seat);
    let r = if watch {
        r.with("x-mairc-watch", "1")
    } else {
        r
    };
    let out = f.send(r, 200);
    header(out.headers(), "mcp-session-id").into()
}

/// Calls a tool in a session, asserting the transport status.
fn tool_call(
    f: &mut Fixture,
    token: &str,
    id: &str,
    tool: &str,
    args: Value,
    code: u16,
) -> Response {
    let r = input(
        "/mcp",
        token,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":tool,"arguments":args}}),
    )
    .with("mcp-session-id", id);
    f.send(r, code)
}

/// Rewrites machines.json with one mode for pc2; the next reload picks it up.
fn write_pc2_mode(f: &Fixture, mode: &str) {
    let entry = if mode.is_empty() {
        json!({"pc2":{"sha256":digest("machine-secret"),"created":"x"}})
    } else {
        json!({"pc2":{"sha256":digest("machine-secret"),"created":"x","mode":mode}})
    };
    fs::write(
        config::machines_path(&f.server.paths.token),
        entry.to_string(),
    )
    .unwrap();
}

fn reload(f: &mut Fixture, token: &str, code: u16) {
    f.send(input("/v1/reload", token, json!({})), code);
}

fn room_lines(f: &Fixture) -> usize {
    f.server.hub.db_room_tail("all", 100, 0).unwrap().len()
}

/// A machine token opens sessions only for seats on its own machine, and nobody else's token can use them.
#[tokio::test]
async fn machine_token_acts_only_for_its_own_machine() {
    let mut f = fixture();
    for (r, want) in [
        (init(PC, "@pc2/tmux:%1"), 200),
        (init(PC, "@pc1/tmux:%1"), 403),
        (init(PC, "tmux:%1"), 403),
        (init(PC, ""), 403),
        (bare_init(PC), 403),
        (init(HUB, "@pc1/tmux:%1"), 200),
        (bare_init(HUB), 200),
    ] {
        f.send(r, want);
    }
    let unknown = format!("Bearer {}", "cd".repeat(32));
    f.send(init(&unknown, "@pc2/tmux:%1"), 401);
    f.send(bare_init(""), 401);

    let spoke = f.attach(PC, "@pc2/tmux:%1");
    let hub = f.attach(HUB, "@pc1/tmux:%1");
    assert_eq!(
        f.tool(PC, &spoke, "irc_name", json!({"name":"owl"})).await,
        "you are owl"
    );
    assert_eq!(
        f.tool(HUB, &hub, "irc_name", json!({"name":"fox"})).await,
        "you are fox"
    );
    // A session answers only to the token that opened it.
    tool_call(&mut f, PC, &hub, "irc_who", json!({}), 404);
    tool_call(&mut f, HUB, &spoke, "irc_who", json!({}), 404);
    f.send(
        input("/v1/watch", PC, Value::Null).with("mcp-session-id", &hub),
        404,
    );
    // The machine can see the daemon's status; settings and tokens are the hub's to reload.
    f.send(input("/v1/status", PC, Value::Null), 200);
    f.send(input("/v1/reload", PC, json!({})), 403);
    // A name on another machine cannot be taken from here: the name is bound to its seat.
    assert_eq!(
        f.tool(PC, &spoke, "irc_name", json!({"name":"fox"})).await,
        "name taken"
    );
}

/// A machine's hook is given only that machine's agents' messages, however it asks.
#[tokio::test]
async fn machine_tokens_hook_reads_only_its_own_agents() {
    let mut f = fixture();
    let owl = f.attach(PC, "@pc2/tmux:%1");
    let fox = f.attach(HUB, "@pc1/tmux:%1");
    f.tool(PC, &owl, "irc_name", json!({"name":"owl"})).await;
    f.tool(HUB, &fox, "irc_name", json!({"name":"fox"})).await;
    // fox's hook, on the hub, teaches the daemon fox's CLI session.
    f.send(
        input(
            "/v1/hook",
            HUB,
            json!({"seat":"@pc1/tmux:%1","session":"cli-fox"}),
        ),
        204,
    );
    assert_eq!(
        f.tool(PC, &owl, "irc_send", json!({"text":"for fox","to":"fox"}))
            .await,
        "sent"
    );
    assert_eq!(
        f.tool(HUB, &fox, "irc_send", json!({"text":"for owl","to":"owl"}))
            .await,
        "sent"
    );
    for (name, body, want) in [
        (
            "another machine's seat",
            json!({"seat":"@pc1/tmux:%1"}),
            403,
        ),
        ("no seat", json!({}), 403),
        (
            "naming an agent outright",
            json!({"seat":"@pc2/tmux:%1","name":"fox"}),
            403,
        ),
        (
            "even its own agent by name",
            json!({"seat":"@pc2/tmux:%1","name":"owl"}),
            403,
        ),
        // Its own seat, but the CLI session of an agent on the hub: resolved, then found to be another machine's.
        (
            "another machine's CLI session",
            json!({"seat":"@pc2/cwd:/x","session":"cli-fox"}),
            204,
        ),
    ] {
        let out = f.send(input("/v1/hook", PC, body), want);
        assert!(
            !text(out).await.contains("for fox"),
            "{name}: a machine hook saw another machine's mail"
        );
    }
    // fox's message is still there for fox, and owl's hook gets owl's, each naming the other's machine.
    let out = f.send(input("/v1/hook", HUB, json!({"session":"cli-fox"})), 200);
    assert_eq!(text(out).await, "pm owl@pc2: for fox");
    let out = f.send(
        input(
            "/v1/hook",
            PC,
            json!({"seat":"@pc2/tmux:%1","session":"cli-owl"}),
        ),
        200,
    );
    assert_eq!(text(out).await, "pm fox@pc1: for owl");
}

/// Revoking a machine's token puts it out at once; a reload also rotates the hub token, and unreadable
/// token files keep the tokens in force.
#[tokio::test]
async fn tokens_are_reloaded_and_a_revoked_machine_is_out() {
    let mut f = fixture();
    let spoke = f.attach(PC, "@pc2/tmux:%1");
    let hub = f.attach(HUB, "@pc1/tmux:%1");
    f.tool(HUB, &hub, "irc_name", json!({"name":"fox"})).await;
    let machines = config::machines_path(&f.server.paths.token);

    // Revoke pc2: after the reload its token is unknown and its session does not exist, the hub's is untouched.
    fs::write(&machines, "{}").unwrap();
    reload(&mut f, HUB, 204);
    tool_call(&mut f, PC, &spoke, "irc_who", json!({}), 401);
    assert!(!f.server.seats.connections.contains_key(&spoke));
    assert!(f.server.seats.connections.contains_key(&hub));

    // Rotate the hub token: the reload is asked with the old one, which then stops working.
    let rotated = format!("Bearer {}", "ef".repeat(32));
    fs::write(&f.server.paths.token, "ef".repeat(32)).unwrap();
    reload(&mut f, HUB, 204);
    f.send(input("/v1/status", HUB, Value::Null), 401);
    f.send(input("/v1/status", &rotated, Value::Null), 200);
    // The session opened under the old token still answers the new one: both are the hub's.
    assert!(
        f.tool(&rotated, &hub, "irc_who", json!({}))
            .await
            .contains("fox"),
        "the rotated hub token lost the session's agent"
    );

    // Token files that cannot be read keep the tokens in force.
    fs::write(&machines, "{broken").unwrap();
    let out = f.send(input("/v1/reload", &rotated, json!({})), 400);
    assert!(!text(out).await.is_empty());
    f.send(input("/v1/status", &rotated, Value::Null), 200);
}

/// A machine token's mode limits what its agents send, and only that; a changed mode counts from the
/// next request, in the same session, after a reload.
#[tokio::test]
async fn machine_mode_limits_its_sends() {
    let mut f = fixture();
    write_pc2_mode(&f, "read");
    reload(&mut f, HUB, 204);
    let spoke = f.attach(PC, "@pc2/tmux:%1");
    let hub = f.attach(HUB, "@pc1/tmux:%1");
    let other = f.attach(HUB, "@pc1/tmux:%2");
    f.tool(PC, &spoke, "irc_name", json!({"name":"owl"})).await;
    f.tool(HUB, &hub, "irc_name", json!({"name":"fox"})).await;
    f.tool(HUB, &other, "irc_name", json!({"name":"bee"})).await;
    assert_eq!(
        f.tool(HUB, &hub, "irc_send", json!({"text":"main is broken"}))
            .await,
        "sent"
    );
    assert_eq!(room_lines(&f), 1);

    for (name, args, want) in [
        ("read: the room", json!({"text":"hi"}), "read only"),
        (
            "read: private",
            json!({"text":"hi","to":"fox"}),
            "read only",
        ),
        (
            "read: the topic",
            json!({"text":"hi","topic":true}),
            "read only",
        ),
    ] {
        assert_eq!(f.tool(PC, &spoke, "irc_send", args).await, want, "{name}");
    }
    assert_eq!(
        room_lines(&f),
        1,
        "a read-only machine's sends stored room lines"
    );
    assert!(
        !f.tool(HUB, &hub, "irc_read", json!({}))
            .await
            .contains("owl"),
        "a read-only machine's private message reached fox"
    );
    assert!(
        f.tool(PC, &spoke, "irc_read", json!({}))
            .await
            .contains("main is broken"),
        "a read-only machine does not read the room"
    );
    assert!(
        f.tool(PC, &spoke, "irc_who", json!({}))
            .await
            .contains("fox"),
        "a read-only machine's irc_who"
    );

    write_pc2_mode(&f, "pm:fox");
    reload(&mut f, HUB, 204);
    for (name, args, want) in [
        (
            "send-to: the room",
            json!({"text":"hi"}),
            "room not allowed",
        ),
        (
            "send-to: the topic",
            json!({"text":"hi","topic":true}),
            "room not allowed",
        ),
        (
            "send-to: others",
            json!({"text":"hi","to":"bee,fox,cat"}),
            "not allowed: bee,cat",
        ),
        (
            "send-to: a listed name, any case",
            json!({"text":"hi","to":"FOX"}),
            "sent",
        ),
    ] {
        assert_eq!(f.tool(PC, &spoke, "irc_send", args).await, want, "{name}");
    }
    assert!(
        !f.tool(HUB, &other, "irc_read", json!({}))
            .await
            .contains("owl"),
        "bee got a message from a machine that may not send to it"
    );
    assert_eq!(
        f.tool(HUB, &hub, "irc_send", json!({"text":"for owl","to":"owl"}))
            .await,
        "sent",
        "the hub's agent to a limited machine's agent"
    );

    write_pc2_mode(&f, "");
    reload(&mut f, HUB, 204);
    assert_eq!(
        f.tool(PC, &spoke, "irc_send", json!({"text":"back"})).await,
        "sent",
        "after the mode went back to full"
    );
    assert_eq!(room_lines(&f), 2);
}

/// A mode the daemon cannot read refuses the reload rather than dropping the limit, and the
/// credentials already in force keep working.
#[tokio::test]
async fn unreadable_machine_mode_keeps_the_last_tokens() {
    let mut f = fixture();
    write_pc2_mode(&f, "everything");
    let out = f.send(input("/v1/reload", HUB, json!({})), 400);
    let body = text(out).await;
    assert!(
        body.contains("machine pc2") && body.contains("mode:"),
        "{body}"
    );
    f.send(input("/v1/status", HUB, Value::Null), 200);
    f.send(input("/v1/status", PC, Value::Null), 200);
}

/// A shim whose session is retired by re-initializing keeps its seat and its name; a session id
/// presented from another seat retires nothing and gives no name.
#[tokio::test]
async fn shim_reinitialize_keeps_its_name() {
    let mut f = fixture();
    let seat = "@pc/tmux:%1";
    let first = attach_raw(&mut f, HUB, seat, true);
    assert_eq!(
        f.tool(HUB, &first, "irc_name", json!({"name":"fox"})).await,
        "you are fox"
    );

    let out = f.send(
        init(HUB, seat)
            .with("x-mairc-watch", "1")
            .with("mcp-session-id", &first),
        200,
    );
    assert_eq!(header(out.headers(), "x-mairc-seat"), seat);
    let second: String = header(out.headers(), "mcp-session-id").into();
    assert_eq!(second.len(), 32);
    assert_eq!(
        f.server.seats.connections[&second].session.name, "fox",
        "re-initializing kept the name"
    );
    assert!(
        !f.server.seats.connections.contains_key(&first),
        "the old session is still there"
    );

    // Another agent that somehow presents that id from another seat retires nothing and gets no name.
    let out = f.send(
        init(HUB, "@pc/tmux:%2")
            .with("x-mairc-watch", "1")
            .with("mcp-session-id", &second),
        200,
    );
    let other: String = header(out.headers(), "mcp-session-id").into();
    assert!(
        f.server.seats.connections[&other].session.name.is_empty(),
        "a session id from another seat gave the name"
    );
    assert_eq!(f.server.seats.connections[&second].session.name, "fox");
}

#[tokio::test]
async fn revocation_between_headers_and_body_rejects_the_upload() {
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, TcpStream},
    };

    let f = fixture();
    let machines = config::machines_path(&f.server.paths.token);
    let (dispatch, owner) = Dispatch::start(f.server, || 1_800_000_000_000);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = dispatch.clone();
    let connection = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        daemon::socket::serve(stream, service).await;
    });

    time::timeout(Duration::from_secs(10), async {
        let mut client = BufReader::new(TcpStream::connect(addr).await.unwrap());
        let request = format!(
            "POST /v1/hook HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {PC}\r\n\
             Expect: 100-continue\r\nContent-Length: 2\r\nConnection: close\r\n\r\n"
        );
        client
            .get_mut()
            .write_all(request.as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        client.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("HTTP/1.1 100 "), "{line}");
        loop {
            line.clear();
            assert!(client.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
        }
        // The server has admitted the headers but cannot dispatch an incomplete body.
        fs::write(machines, "{}").unwrap();
        dispatch.call(Server::refresh).await.unwrap().unwrap();
        client.get_mut().write_all(b"{}").await.unwrap();
        line.clear();
        client.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("HTTP/1.1 401 "), "{line}");
    })
    .await
    .unwrap();
    connection.await.unwrap();
    drop(dispatch);
    owner.await.unwrap();
}
