//! Private coordination HTTP coverage: review ownership and notice resume/rename,
//! ported from `internal/daemon/{reviews,notices}_test.go` priority cases.
mod tasks;
use super::*;

fn key(ch: char) -> String {
    ch.to_string().repeat(64)
}

async fn review_page(out: Response) -> Vec<Value> {
    let raw = text(out).await;
    let page: Value = serde_json::from_str(&raw).unwrap_or_else(|e| panic!("bad page {raw}: {e}"));
    page["items"].as_array().unwrap().clone()
}

async fn named(f: &mut Fixture, seat: &str, name: &str) -> String {
    let id = f.attach(HUB, seat);
    assert_eq!(
        f.tool(HUB, &id, "irc_name", json!({"name": name})).await,
        format!("you are {name}")
    );
    id
}

#[tokio::test]
async fn review_ownership_release_and_replay() {
    let mut f = fixture();
    let owner_key = key('1');
    let peer_key = key('2');
    let stranger_key = key('3');

    // Binding requires a live named session; every bound session gets its own key.
    let no_session =
        input("/v1/reviews", HUB, json!({"action":"bind"})).with("x-mairc-review", &owner_key);
    f.send(no_session, 403);

    let author = named(&mut f, "desk", "author").await;
    let peer = named(&mut f, "terminal", "peer").await;
    let other = named(&mut f, "guest", "other").await;

    let bind_for = |session: &str, review_key: &str| {
        input("/v1/reviews", HUB, json!({"action":"bind"}))
            .with("mcp-session-id", session)
            .with("x-mairc-review", review_key)
    };
    f.send(bind_for(&author, &owner_key), 200);
    f.send(bind_for(&peer, &peer_key), 200);
    f.send(bind_for(&other, &stranger_key), 200);
    // A session already bound cannot rebind under a different key.
    f.send(bind_for(&peer, &key('4')), 409);
    // Exact field sets: unknown keys are refused before dispatch.
    f.send(
        input("/v1/reviews", HUB, json!({"action":"bind","extra":1}))
            .with("mcp-session-id", &author)
            .with("x-mairc-review", &owner_key),
        400,
    );

    // Ordinary chat is unaffected by review credentials.
    assert_eq!(
        f.tool(
            HUB,
            &author,
            "irc_send",
            json!({"to":"peer","text":"ordinary PM"})
        )
        .await,
        "sent"
    );

    let invite =
        json!({"action":"request","to":"peer","text":"review change","ttl":300,"op":"ask-1"});
    let out = f.send(
        input("/v1/reviews", HUB, invite.clone())
            .with("mcp-session-id", &author)
            .with("x-mairc-review", &owner_key),
        200,
    );
    let invitation = review_page(out).await.remove(0);
    let id = invitation["id"].as_str().unwrap().to_owned();
    assert_eq!(id.len(), 32);

    let status = || input("/v1/reviews", HUB, json!({"action":"status","id": id}));
    let accept = || {
        input(
            "/v1/reviews",
            HUB,
            json!({"action":"respond","id": id,"revision":1,"state":"accepted","op":"take"}),
        )
    };
    // Foreign sessions and foreign keys cannot see or answer the review.
    f.send(
        status()
            .with("mcp-session-id", &other)
            .with("x-mairc-review", &stranger_key),
        404,
    );
    f.send(
        accept()
            .with("mcp-session-id", &other)
            .with("x-mairc-review", &stranger_key),
        404,
    );
    // The requester cannot respond to their own invitation.
    f.send(
        accept()
            .with("mcp-session-id", &author)
            .with("x-mairc-review", &owner_key),
        403,
    );
    f.send(status().with("x-mairc-review", &key('5')), 404);

    // Inbox reads are idempotent: two polls return the same single item.
    for _ in 0..2 {
        let out = f.send(
            input("/v1/reviews", HUB, json!({"action":"inbox"}))
                .with("mcp-session-id", &peer)
                .with("x-mairc-review", &peer_key),
            200,
        );
        let items = review_page(out).await;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], id);
    }
    // Chat does not mutate the review.
    assert_eq!(
        f.tool(HUB, &peer, "irc_read", json!({})).await,
        "pm author: ordinary PM"
    );
    assert_eq!(
        f.tool(
            HUB,
            &peer,
            "irc_send",
            json!({"to":"author","text":"review complete"})
        )
        .await,
        "sent"
    );
    let out = f.send(
        status()
            .with("mcp-session-id", &author)
            .with("x-mairc-review", &owner_key),
        200,
    );
    assert_eq!(review_page(out).await[0]["state"], "pending");

    // Without a session header the reviewer may still answer.
    let out = f.send(accept().with("x-mairc-review", &peer_key), 200);
    let item = review_page(out).await.remove(0);
    assert_eq!(item["state"], "accepted");
    assert_eq!(item["revision"], 2);

    // Releasing the reviewer name revokes every review right.
    f.send(input("/v1/release", HUB, json!({"name":"peer"})), 204);
    f.send(
        status()
            .with("mcp-session-id", &peer)
            .with("x-mairc-review", &peer_key),
        404,
    );
    f.send(
        input("/v1/reviews", HUB, invite)
            .with("mcp-session-id", &author)
            .with("x-mairc-review", &owner_key),
        404,
    );
}

#[tokio::test]
async fn notice_replay_hook_ack_revoke_and_authority() {
    let mut f = fixture();
    let session = named(&mut f, "work", "builder").await;
    let proof = key('1');
    let grant = key('2');
    let owner = || {
        input(
            "/v1/notices",
            HUB,
            json!({"action":"register","job":"check-1","ttl":60,"grant": grant}),
        )
        .with("mcp-session-id", &session)
        .with("x-mairc-inbox", &proof)
    };
    let producer = || {
        let auth = format!("Notice {grant}");
        input("/v1/notices", &auth, json!({"action":"status"}))
    };

    // Registering without a bound session is refused; with one it succeeds twice.
    f.send(
        input(
            "/v1/notices",
            HUB,
            json!({"action":"register","job":"check-1","ttl":60,"grant": grant}),
        )
        .with("x-mairc-inbox", &proof),
        403,
    );
    let out = f.send(owner(), 200);
    let deadline: i64 = serde_json::from_str::<Value>(&text(out).await).unwrap()["deadline_ms"]
        .as_i64()
        .unwrap();
    assert_eq!(deadline, f.server.hub.now + 60_000);
    f.send(owner(), 200);
    // A conflicting re-register is a 409, not an overwrite.
    f.send(
        input(
            "/v1/notices",
            HUB,
            json!({"action":"register","job":"check-1","ttl":61,"grant": grant}),
        )
        .with("mcp-session-id", &session)
        .with("x-mairc-inbox", &proof),
        409,
    );

    // Producer and consumer roles are disjoint.
    f.send(
        input(
            "/v1/notices",
            &format!("Notice {grant}"),
            json!({"action":"poll"}),
        ),
        403,
    );
    f.send(
        input(
            "/v1/notices",
            HUB,
            json!({"action":"report","state":"completed","update":"done","summary":"x"}),
        )
        .with("mcp-session-id", &session)
        .with("x-mairc-inbox", &proof),
        403,
    );
    // A report grant has no chat access.
    f.send(input("/mcp", &format!("Notice {grant}"), json!({})), 401);

    let report = |update: &str, state: &str, summary: &str| {
        let auth = format!("Notice {grant}");
        input(
            "/v1/notices",
            &auth,
            json!({"action":"report","state": state,"update": update,"summary": summary}),
        )
    };
    f.send(report("p1", "progress", "working"), 200);
    let out = f.send(report("done", "completed", "all clear"), 200);
    let accepted: Value = serde_json::from_str(&text(out).await).unwrap();
    assert_eq!(accepted["items"][0]["job"], "check-1");
    let cursor = accepted["cursor"].as_i64().unwrap();
    // Terminal replay returns the same cursor; a different payload conflicts.
    let out = f.send(report("done", "completed", "all clear"), 200);
    let again: Value = serde_json::from_str(&text(out).await).unwrap();
    assert_eq!(again["cursor"], cursor);
    f.send(report("done", "completed", "other"), 409);
    f.send(report("other", "completed", "all clear"), 409);
    // Unknown fields are refused.
    f.send(
        input(
            "/v1/notices",
            &format!("Notice {grant}"),
            json!({"action":"report","state":"completed","update":"x","summary":"s","job":"unrelated"}),
        ),
        400,
    );
    // A foreign inbox sees nothing.
    let out = f.send(
        input("/v1/notices", HUB, json!({"action":"poll"})).with("x-mairc-inbox", &key('3')),
        200,
    );
    assert_eq!(
        serde_json::from_str::<Value>(&text(out).await).unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // Hook marks the completion offered exactly once.
    let hook = || {
        input("/v1/notices", HUB, json!({"action":"hook"}))
            .with("mcp-session-id", &session)
            .with("x-mairc-inbox", &proof)
    };
    let out = f.send(hook(), 200);
    let page: Value = serde_json::from_str(&text(out).await).unwrap();
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["cursor"], cursor);
    let out = f.send(hook(), 200);
    assert_eq!(
        serde_json::from_str::<Value>(&text(out).await).unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // Ack then producer status shows offered+acknowledged.
    f.send(
        input("/v1/notices", HUB, json!({"action":"ack","cursor": cursor}))
            .with("mcp-session-id", &session)
            .with("x-mairc-inbox", &proof),
        200,
    );
    let out = f.send(producer(), 200);
    let status: Value = serde_json::from_str(&text(out).await).unwrap();
    assert_eq!(status["offered"], true);
    assert_eq!(status["acknowledged"], true);

    // Revoke kills the route: reports 404 and the next poll reports a gap.
    f.send(
        input(
            "/v1/notices",
            HUB,
            json!({"action":"revoke","job":"check-1"}),
        )
        .with("mcp-session-id", &session)
        .with("x-mairc-inbox", &proof),
        200,
    );
    f.send(report("done", "completed", "all clear"), 404);
    let out = f.send(
        input(
            "/v1/notices",
            HUB,
            json!({"action":"poll","cursor": cursor}),
        )
        .with("mcp-session-id", &session)
        .with("x-mairc-inbox", &proof),
        200,
    );
    assert_eq!(
        serde_json::from_str::<Value>(&text(out).await).unwrap()["gap"],
        true
    );
}

#[tokio::test]
async fn notice_resume_and_rename_follow_the_live_session() {
    let mut f = fixture();
    let proof = key('1');
    let grant = key('2');
    let other_grant = key('3');
    let session = named(&mut f, "work", "builder").await;

    let register = |job: &str, grant: &str| {
        input(
            "/v1/notices",
            HUB,
            json!({"action":"register","job": job,"ttl":60,"grant": grant}),
        )
        .with("mcp-session-id", &session)
        .with("x-mairc-inbox", &proof)
    };
    f.send(register("check-1", &grant), 200);

    // Resume needs a live bound session whose name matches the route: a named
    // stranger gets 404, an unnamed session is refused earlier with 403.
    let resume_for = |session_id: &str| {
        input("/v1/notices", HUB, json!({"action":"resume"}))
            .with("mcp-session-id", session_id)
            .with("x-mairc-inbox", &proof)
    };
    let stranger = named(&mut f, "elsewhere", "other").await;
    f.send(resume_for(&stranger), 404);
    let unnamed = f.attach(HUB, "third");
    f.send(resume_for(&unnamed), 403);
    f.send(resume_for(&session), 200);
    f.send(resume_for(&session), 200);

    // Renaming the session moves the route; releasing the new name kills it.
    assert_eq!(
        f.tool(HUB, &session, "irc_name", json!({"name":"renamed"}))
            .await,
        "you are renamed"
    );
    let report = |g: &str| {
        input(
            "/v1/notices",
            &format!("Notice {g}"),
            json!({"action":"report","state":"completed","update":"done","summary":"s"}),
        )
    };
    f.send(report(&grant), 200);
    f.send(input("/v1/release", HUB, json!({"name":"renamed"})), 204);
    f.send(report(&grant), 404);

    // A second route registered under the new name dies with it too.
    let session2 = named(&mut f, "other", "second").await;
    let proof2 = key('4');
    f.send(
        input(
            "/v1/notices",
            HUB,
            json!({"action":"register","job":"another","ttl":60,"grant": other_grant}),
        )
        .with("mcp-session-id", &session2)
        .with("x-mairc-inbox", &proof2),
        200,
    );
    f.send(input("/v1/release", HUB, json!({"name":"second"})), 204);
    f.send(report(&other_grant), 404);
}

#[tokio::test]
async fn notice_terminal_race_and_reassignment() {
    let mut f = fixture();
    let session = named(&mut f, "work", "builder").await;
    let proof = key('1');
    let grant = key('2');
    f.send(
        input(
            "/v1/notices",
            HUB,
            json!({"action":"register","job":"check-1","ttl":60,"grant": grant}),
        )
        .with("mcp-session-id", &session)
        .with("x-mairc-inbox", &proof),
        200,
    );
    let report = |update: &str, state: &str| {
        input(
            "/v1/notices",
            &format!("Notice {grant}"),
            json!({"action":"report","state": state,"update": update,"summary":"s"}),
        )
    };
    f.send(report("p1", "progress"), 200);
    f.send(report("done", "completed"), 200);
    // A competing terminal state conflicts (sequential form of the Go race).
    f.send(report("lost", "failed"), 409);

    // Releasing the name drops the route; a new owner inherits nothing.
    f.send(input("/v1/release", HUB, json!({"name":"builder"})), 204);
    f.send(report("done", "completed"), 404);
    let session2 = named(&mut f, "elsewhere", "builder").await;
    let out = f.send(
        input("/v1/notices", HUB, json!({"action":"poll","cursor":0}))
            .with("mcp-session-id", &session2)
            .with("x-mairc-inbox", &key('3')),
        200,
    );
    assert_eq!(
        serde_json::from_str::<Value>(&text(out).await).unwrap()["items"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}

#[tokio::test]
async fn notice_machine_mode_revocation() {
    let mut f = fixture();
    let id = f.attach(PC, "@pc2/work");
    assert_eq!(
        f.tool(PC, &id, "irc_name", json!({"name":"builder"})).await,
        "you are builder"
    );
    let proof = key('1');
    let grant = key('2');
    let register = || {
        input(
            "/v1/notices",
            PC,
            json!({"action":"register","job":"check","ttl":60,"grant": grant}),
        )
        .with("mcp-session-id", &id)
        .with("x-mairc-inbox", &proof)
    };
    f.send(register(), 200);
    f.send(
        input(
            "/v1/notices",
            &format!("Notice {grant}"),
            json!({"action":"report","state":"completed","update":"done","summary":"s"}),
        ),
        200,
    );

    // Read-only machine mode denies every notice right, live after reload.
    let machines = config::machines_path(&f.server.paths.token);
    fs::write(
        &machines,
        json!({"pc2":{"sha256":digest("machine-secret"),"created":"x","mode":"read"}}).to_string(),
    )
    .unwrap();
    f.send(input("/v1/reload", HUB, json!({})), 204);
    f.send(register(), 403);
    f.send(
        input("/v1/notices", PC, json!({"action":"hook"}))
            .with("mcp-session-id", &id)
            .with("x-mairc-inbox", &proof),
        403,
    );
    f.send(
        input(
            "/v1/notices",
            &format!("Notice {grant}"),
            json!({"action":"status"}),
        ),
        404,
    );

    // A pm:-scoped machine mode is just as restricted for notices.
    fs::write(
        &machines,
        json!({"pc2":{"sha256":digest("machine-secret"),"created":"x","mode":"pm:peer"}})
            .to_string(),
    )
    .unwrap();
    f.send(input("/v1/reload", HUB, json!({})), 204);
    f.send(register(), 403);
    f.send(
        input(
            "/v1/notices",
            &format!("Notice {grant}"),
            json!({"action":"status"}),
        ),
        404,
    );

    // Restoring the mode restores access; wiping the machine revokes the token.
    fs::write(
        &machines,
        json!({"pc2":{"sha256":digest("machine-secret"),"created":"x"}}).to_string(),
    )
    .unwrap();
    f.send(input("/v1/reload", HUB, json!({})), 204);
    f.send(register(), 200);
    fs::write(&machines, "{}").unwrap();
    f.send(input("/v1/reload", HUB, json!({})), 204);
    f.send(input("/v1/notices", PC, json!({"action":"check"})), 401);
}

#[tokio::test]
async fn notice_reverse_seat_reconnect_keeps_inboxes_separate() {
    let mut f = fixture();
    let seat = "@pc/cwd:/work";
    let names = ["xray", "yank"];
    let grants = [key('a'), key('b')];
    let inboxes = [key('1'), key('2')];
    let connect = |f: &mut Fixture, pid: &str| -> String {
        let out = f.send(init(HUB, seat).with("x-mairc-pid", pid), 200);
        header(out.headers(), "mcp-session-id").into()
    };
    for i in 0..2 {
        let id = connect(&mut f, &format!("10{}", i + 1));
        assert_eq!(
            f.tool(HUB, &id, "irc_name", json!({"name": names[i]}))
                .await,
            format!("you are {}", names[i])
        );
        f.send(
            input(
                "/v1/notices",
                HUB,
                json!({"action":"register","job":"same","ttl":120,"grant": grants[i]}),
            )
            .with("mcp-session-id", &id)
            .with("x-mairc-inbox", &inboxes[i]),
            200,
        );
    }

    // Both clients restart after the watch grace, claiming names in reverse order.
    f.server.hub.now += 10_001;
    let mut reconnected = Vec::new();
    for i in [1usize, 0] {
        let id = connect(&mut f, &format!("10{}", i + 1));
        assert_eq!(
            f.tool(HUB, &id, "irc_name", json!({"name": names[i]}))
                .await,
            format!("you are {}", names[i])
        );
        reconnected.push(id);
    }
    for i in 0..2 {
        f.send(
            input(
                "/v1/notices",
                &format!("Notice {}", grants[i]),
                json!({"action":"report","state":"completed","update":"done","summary": names[i]}),
            ),
            200,
        );
        // A stranger inbox bound to a live session still sees nothing.
        let out = f.send(
            input("/v1/notices", HUB, json!({"action":"poll","cursor":0}))
                .with("mcp-session-id", &reconnected[i])
                .with("x-mairc-inbox", &key('3')),
            200,
        );
        assert_eq!(
            serde_json::from_str::<Value>(&text(out).await).unwrap()["items"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }
    for i in 0..2 {
        let out = f.send(
            input("/v1/notices", HUB, json!({"action":"poll","cursor":0}))
                .with("x-mairc-inbox", &inboxes[i]),
            200,
        );
        let items = serde_json::from_str::<Value>(&text(out).await).unwrap();
        let items = items["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["summary"], names[i]);
    }
}

#[tokio::test]
async fn notice_update_cap_and_detached_owner() {
    let mut f = fixture();
    let session = named(&mut f, "work", "builder").await;
    let proof = key('1');
    let grant = key('2');
    f.send(
        input(
            "/v1/notices",
            HUB,
            json!({"action":"register","job":"check-1","ttl":60,"grant": grant}),
        )
        .with("mcp-session-id", &session)
        .with("x-mairc-inbox", &proof),
        200,
    );
    let report = |update: &str, state: &str| {
        input(
            "/v1/notices",
            &format!("Notice {grant}"),
            json!({"action":"report","state": state,"update": update,"summary":"s"}),
        )
    };
    for i in 0..20 {
        f.send(report(&format!("p{i}"), "progress"), 200);
    }
    f.send(report("p20", "progress"), 429);
    f.send(report("done", "completed"), 200);

    // The owner session going stale does not detach the route: the inbox
    // still serves the terminal update to the bare proof.
    f.server.hub.now += 10_001;
    let out = f.send(
        input("/v1/notices", HUB, json!({"action":"poll","cursor":0}))
            .with("x-mairc-inbox", &proof),
        200,
    );
    let page: Value = serde_json::from_str(&text(out).await).unwrap();
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["state"], "completed");
}

async fn review_pair(f: &mut Fixture) -> (String, String, String, String) {
    let author = named(f, "desk", "author").await;
    let peer = named(f, "desk2", "peer").await;
    let key1 = key('1');
    let key2 = key('2');
    for (session, review_key) in [(&author, &key1), (&peer, &key2)] {
        f.send(
            input("/v1/reviews", HUB, json!({"action":"bind"}))
                .with("mcp-session-id", session)
                .with("x-mairc-review", review_key),
            200,
        );
    }
    (author, peer, key1, key2)
}

fn review_invite(op: &str) -> Value {
    json!({"action":"request","to":"peer","text":"review change","ttl":300,"op": op})
}

#[tokio::test]
async fn review_active_quota() {
    let mut f = fixture();
    let (author, _peer, key1, _key2) = review_pair(&mut f).await;
    for n in 0..100 {
        f.send(
            input("/v1/reviews", HUB, review_invite(&format!("q{n}")))
                .with("mcp-session-id", &author)
                .with("x-mairc-review", &key1),
            200,
        );
    }
    f.send(
        input("/v1/reviews", HUB, review_invite("q100"))
            .with("mcp-session-id", &author)
            .with("x-mairc-review", &key1),
        429,
    );
}

const WORKER: &str = r##"{"version":1,"roles":{"worker":{"rooms":["#all"],"send":"private","reviews":true,"notices":true,"recipients":["peer"],"sends_per_minute":0}},"machines":{"pc2":"worker"}}"##;
const WORKER_DENIED: &str = r##"{"version":1,"roles":{"worker":{"rooms":["#all"],"send":"private","reviews":false,"notices":true,"recipients":["peer"],"sends_per_minute":0}},"machines":{"pc2":"worker"}}"##;
const WORKER_BUDGET: &str = r##"{"version":1,"roles":{"worker":{"rooms":["#all"],"send":"private","reviews":true,"notices":true,"recipients":["peer"],"sends_per_minute":1}},"machines":{"pc2":"worker"}}"##;

async fn machine_author(f: &mut Fixture) -> (String, String) {
    let id = f.attach(PC, "@pc2/work");
    assert_eq!(
        f.tool(PC, &id, "irc_name", json!({"name":"author"})).await,
        "you are author"
    );
    let review_key = key('1');
    f.send(
        input("/v1/reviews", PC, json!({"action":"bind"}))
            .with("mcp-session-id", &id)
            .with("x-mairc-review", &review_key),
        200,
    );
    (id, review_key)
}

async fn peer_reviewer(f: &mut Fixture) -> (String, String) {
    let peer = named(f, "desk2", "peer").await;
    let key2 = key('2');
    f.send(
        input("/v1/reviews", HUB, json!({"action":"bind"}))
            .with("mcp-session-id", &peer)
            .with("x-mairc-review", &key2),
        200,
    );
    (peer, key2)
}

fn write_policy(f: &mut Fixture, policy: &str) {
    fs::write(config::policy::policy_path(&f.server.paths.token), policy).unwrap();
    f.send(input("/v1/reload", HUB, json!({})), 204);
}

#[tokio::test]
async fn review_authority_change() {
    let mut f = fixture();
    write_policy(&mut f, WORKER);
    let (author, key1) = machine_author(&mut f).await;
    let (peer, key2) = peer_reviewer(&mut f).await;

    let invite = input("/v1/reviews", PC, review_invite("a1"))
        .with("mcp-session-id", &author)
        .with("x-mairc-review", &key1);
    let out = f.send(invite, 200);
    let id = review_page(out).await[0]["id"].as_str().unwrap().to_owned();
    let status = || {
        input("/v1/reviews", PC, json!({"action":"status","id": id}))
            .with("mcp-session-id", &author)
            .with("x-mairc-review", &key1)
    };
    f.send(status(), 200);

    // Revoking reviews in the live policy denies status, invite and respond.
    write_policy(&mut f, WORKER_DENIED);
    f.send(status(), 403);
    f.send(
        input("/v1/reviews", PC, review_invite("a2"))
            .with("mcp-session-id", &author)
            .with("x-mairc-review", &key1),
        403,
    );
    f.send(
        input(
            "/v1/reviews",
            HUB,
            json!({"action":"respond","id": id,"revision":1,"state":"accepted","op":"r1"}),
        )
        .with("mcp-session-id", &peer)
        .with("x-mairc-review", &key2),
        403,
    );

    // private_enabled=false denies every review right as well.
    write_policy(&mut f, WORKER);
    f.server.hub.settings.private_enabled = false;
    f.send(status(), 403);
    f.server.hub.settings.private_enabled = true;
    f.send(status(), 200);

    // A rotated machine token cannot see reviews bound to the old issuer.
    fs::write(
        config::machines_path(&f.server.paths.token),
        json!({"pc2":{"sha256":digest("machine-secret-2"),"created":"x"}}).to_string(),
    )
    .unwrap();
    f.send(input("/v1/reload", HUB, json!({})), 204);
    f.send(
        input(
            "/v1/reviews",
            "Bearer machine-secret-2",
            json!({"action":"status","id": id}),
        )
        .with("mcp-session-id", &author)
        .with("x-mairc-review", &key1),
        404,
    );
}

#[tokio::test]
async fn review_send_budget() {
    let mut f = fixture();
    write_policy(&mut f, WORKER_BUDGET);
    let (author, key1) = machine_author(&mut f).await;
    let (_peer, _key2) = peer_reviewer(&mut f).await;

    // sends_per_minute=1: the first invite spends the budget, the second is refused.
    f.send(
        input("/v1/reviews", PC, review_invite("b1"))
            .with("mcp-session-id", &author)
            .with("x-mairc-review", &key1),
        200,
    );
    f.send(
        input("/v1/reviews", PC, review_invite("b2"))
            .with("mcp-session-id", &author)
            .with("x-mairc-review", &key1),
        429,
    );
    // The budget window is the daemon minute: advancing the clock refills it.
    f.server.hub.now += 60_000;
    f.send(
        input("/v1/reviews", PC, review_invite("b3"))
            .with("mcp-session-id", &author)
            .with("x-mairc-review", &key1),
        200,
    );
}

#[tokio::test]
async fn live_role_removal_hides_the_topic_and_revokes_notice_access() {
    let mut f = fixture();
    write_policy(&mut f, WORKER);
    let id = f.attach(PC, "@pc2/tmux:%1");
    assert_eq!(
        f.tool(PC, &id, "irc_name", json!({"name":"reader"})).await,
        "you are reader"
    );
    let grant = key('3');
    let proof = key('4');
    let access = |body| {
        input("/v1/notices", PC, body)
            .with("mcp-session-id", &id)
            .with("x-mairc-inbox", &proof)
    };
    let producer = |body| input("/v1/notices", &format!("Notice {grant}"), body);
    let probe = || input("/v1/notices", PC, json!({"action":"check"}));
    f.send(probe(), 200);
    f.send(
        access(json!({"action":"register","job":"test","grant":grant,"ttl":60})),
        200,
    );
    f.send(
        producer(json!({"action":"report","state":"completed","update":"done","summary":"ok"})),
        200,
    );
    let writer = named(&mut f, "desk", "writer").await;
    assert_eq!(
        f.tool(
            HUB,
            &writer,
            "irc_send",
            json!({"topic":true,"text":"private-topic"})
        )
        .await,
        "topic set"
    );
    let denied = WORKER
        .replace("\"#all\"", "\"#docs\"")
        .replace("\"notices\":true", "\"notices\":false");
    write_policy(&mut f, &denied);
    f.send(probe(), 403);
    f.send(producer(json!({"action":"status"})), 404);
    f.send(access(json!({"action":"poll"})), 403);
    for seat in ["@pc2/tmux:%1", "@pc2/tmux:%3"] {
        let out = f.server.respond(
            input("/v1/hook", PC, json!({"seat":seat,"event":"SessionStart"})),
            f.dispatch.clone(),
        );
        assert!(matches!(out.status().as_u16(), 200 | 204));
        assert!(!text(out).await.contains("private-topic"));
    }
    for path in ["/v1/tail", "/v1/status?who=1"] {
        f.send(input(path, PC, Value::Null), 403);
    }
}
