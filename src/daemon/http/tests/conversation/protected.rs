//! The hub enforces identity, policy, quotas and receipt scope without opening bodies.
use super::*;

const OTHER: &str = "bcbcbcbcbcbcbcbcbcbcbcbcbcbcbcbc";

async fn join(f: &mut Fixture, agent: &str, name: &str) -> (String, String) {
    let key = SigningKey::from_bytes(&[agent.as_bytes()[0]; 32]);
    let (sid, hub) = pending(f);
    let r = f.send(
        request(
            &sid,
            json!({
                "op":"attach","agent":agent,"public":hex::encode(key.verifying_key().to_bytes())
            }),
        ),
        200,
    );
    let offer: Challenge = serde_json::from_str(&text(r).await).unwrap();
    let sig = key.sign(&offer.bytes().unwrap());
    f.send(
        request(
            &sid,
            json!({"op":"prove","signature":hex::encode(sig.to_bytes())}),
        ),
        200,
    );
    assert_eq!(
        f.tool(HUB, &sid, "irc_name", json!({"name":name})).await,
        format!("you are {name}")
    );
    (sid, hub)
}

fn op(sid: &str, body: Value) -> Input {
    request(sid, json!({"op":"protected","request":body}))
}

async fn value(f: &mut Fixture, sid: &str, body: Value) -> Value {
    serde_json::from_str(&text(f.send(op(sid, body), 200)).await).unwrap()
}

fn send(hub: &str) -> Value {
    // Use an opaque, well-framed fixture. The authenticated bytes are tested
    // independently in keys::tests and in the staged two-client process test.
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../../testdata/vectors/private-v1.json"
    ))
    .unwrap();
    let mut envelope = fixture["envelope"].clone();
    let h = &mut envelope["header"];
    h["source"] = json!(AGENT);
    h["source_hub"] = json!(hub);
    h["destination_hub"] = json!(hub);
    h["recipient"] = json!(OTHER);
    json!({"action":"send","targets":[{"name":"Brook","envelope":envelope}]})
}

#[tokio::test]
async fn rename_retires_only_the_proven_owners_empty_review_binding() {
    let mut f = fixture();
    let (sid, _) = join(&mut f, AGENT, "Ember").await;
    let bind = json!({"action":"workflow","command":{"kind":"review","fields":{"action":"bind"}}});
    value(&mut f, &sid, bind.clone()).await;
    assert_eq!(
        f.tool(HUB, &sid, "irc_name", json!({"name":"Maple"})).await,
        "you are Maple"
    );
    let binding_count = |f: &Fixture| {
        f.server
            .hub
            .db
            .query_row("SELECT count(*) FROM review_binding", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };
    assert_eq!(binding_count(&f), 0);
    value(&mut f, &sid, bind).await;
    assert_eq!(binding_count(&f), 1);
    f.send(request(&sid, json!({"op":"release","name":"Maple"})), 200);
    assert_eq!(binding_count(&f), 0);
}

#[tokio::test]
async fn retry_preserves_bytes_and_lease_needs_the_correct_live_session() {
    let mut f = fixture();
    let (a, hub) = join(&mut f, AGENT, "Ember").await;
    let (b, _) = join(&mut f, OTHER, "Brook").await;
    let input = send(&hub);
    let first = value(&mut f, &a, input.clone()).await;
    assert_eq!(first["outcome"], "sent");
    f.server.hub.now += 1;
    assert_eq!(first, value(&mut f, &a, input.clone()).await);
    let mut conflict = input.clone();
    conflict["targets"][0]["envelope"]["header"]["source_key"] = json!(2);
    f.send(op(&a, conflict), 409);
    let offer = json!({"action":"offer"});
    let first = value(&mut f, &b, offer.clone()).await["offer"].clone();
    assert_eq!(first["envelope"], input["targets"][0]["envelope"]);
    assert!(value(&mut f, &b, offer.clone()).await["offer"].is_null());
    let stale = json!({"action":"ack","lease":first["lease"]});
    f.send(op(&a, stale.clone()), 409);
    f.server.hub.now += 15_000;
    f.send(op(&b, stale.clone()), 409);
    let next = value(&mut f, &b, offer.clone()).await["offer"].clone();
    assert_ne!(first["lease"], next["lease"]);
    assert_eq!(first["envelope"], next["envelope"]);
    f.send(op(&b, stale), 409);
    f.send(op(&b, json!({"action":"ack","lease":next["lease"]})), 200);
    f.send(op(&a, input.clone()), 200);
    assert!(value(&mut f, &b, offer).await["offer"].is_null());
    f.server.hub.now += 300_000;
    crate::protected::maintain(&f.server.hub).unwrap();
    let left: i64 = f
        .server
        .hub
        .db
        .query_row("SELECT count(*) FROM protected_mail_v1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn protected_receipt_cannot_follow_a_session_switch_or_settle_twice() {
    let mut f = fixture();
    let (sender, hub) = join(&mut f, AGENT, "Ember").await;
    let (first, _) = join(&mut f, OTHER, "Brook").await;
    let input = send(&hub);
    f.send(op(&sender, input.clone()), 200);
    let offer = json!({"action":"offer"});
    let original = value(&mut f, &first, offer.clone()).await;
    let stale = json!({"action":"ack","lease":original["offer"]["lease"]});

    f.send(request(&first, json!({"op":"detach"})), 200);
    f.send(op(&first, stale.clone()), 404);
    let (other, _) = join(&mut f, &"aa".repeat(16), "Clover").await;
    f.send(op(&other, stale.clone()), 409);
    assert!(value(&mut f, &other, offer.clone()).await["offer"].is_null());

    // Even the original agent has to wait for a new offer after reconnecting.
    let (resumed, _) = join(&mut f, OTHER, "Brook").await;
    f.send(op(&resumed, stale), 409);
    assert!(value(&mut f, &resumed, offer.clone()).await["offer"].is_null());
    f.server.hub.now += 15_000;
    assert!(value(&mut f, &other, offer.clone()).await["offer"].is_null());
    let next = value(&mut f, &resumed, offer.clone()).await;
    assert_eq!(next["offer"]["envelope"], input["targets"][0]["envelope"]);
    assert_ne!(original["offer"]["lease"], next["offer"]["lease"]);
    let ack = json!({"action":"ack","lease":next["offer"]["lease"]});
    f.send(op(&resumed, ack.clone()), 200);
    f.send(op(&resumed, ack), 409);
    assert!(value(&mut f, &resumed, offer).await["offer"].is_null());
}

#[tokio::test]
async fn remote_hints_do_not_consume_lease_or_disclose_private_contents() {
    let mut f = fixture();
    let (a, hub) = join(&mut f, AGENT, "Ember").await;
    let (b, _) = join(&mut f, OTHER, "Brook").await;
    let hint = || request(&b, json!({"op":"pending","protected":true}));
    let empty = json!({"pending":false,"start":false});
    let ready = json!({"pending":true,"start":true});
    let read = |s: String| serde_json::from_str::<Value>(&s).unwrap();
    assert_eq!(read(text(f.send(hint(), 200)).await), empty);
    f.send(op(&a, send(&hub)), 200);
    for _ in 0..2 {
        assert_eq!(read(text(f.send(hint(), 200)).await), ready);
    }
    let offer = value(&mut f, &b, json!({"action":"hook","start":false})).await;
    assert!(offer["offer"]["lease"].is_string());
    assert_eq!(read(text(f.send(hint(), 200)).await), empty);
    f.server.hub.now += 15_000;
    assert_eq!(read(text(f.send(hint(), 200)).await), ready);
}

#[tokio::test]
async fn a_bad_row_is_quarantined_without_blocking_later_mail() {
    let mut f = fixture();
    let (a, hub) = join(&mut f, AGENT, "Ember").await;
    let (b, _) = join(&mut f, OTHER, "Brook").await;
    let input = send(&hub);
    f.send(op(&a, input.clone()), 200);
    let mut later = input;
    later["targets"][0]["envelope"]["header"]["id"] = json!("71".repeat(16));
    f.send(op(&a, later.clone()), 200);
    f.server.hub.db.execute(
        "UPDATE protected_mail_v1 SET envelope=X'0001' WHERE seq=(SELECT min(seq) FROM protected_mail_v1)",
        [],
    ).unwrap();
    let bad = value(&mut f, &b, json!({"action":"offer"})).await;
    assert_eq!(bad["quarantined"], true);
    assert!(bad["offer"].is_null());
    let ok = value(&mut f, &b, json!({"action":"offer"})).await;
    assert_eq!(ok["offer"]["envelope"], later["targets"][0]["envelope"]);
    f.send(
        op(
            &b,
            json!({"action":"quarantine","lease":ok["offer"]["lease"]}),
        ),
        200,
    );
    let count:i64=f.server.hub.db.query_row(
        "SELECT count(*) FROM protected_mail_v1 WHERE state='quarantined' AND envelope IS NOT NULL",
        [], |r| r.get(0)).unwrap();
    assert_eq!(count, 2);
    f.server.hub.now += 300_000;
    crate::protected::maintain(&f.server.hub).unwrap();
    let count: i64 = f
        .server
        .hub
        .db
        .query_row("SELECT count(*) FROM protected_mail_v1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn private_cooldown_follows_both_modes_and_survives_envelope_expiry() {
    let mut f = fixture();
    f.server.hub.settings.private_cooldown_s = 30;
    let (a, hub) = join(&mut f, AGENT, "Ember").await;
    let (b, _) = join(&mut f, OTHER, "Brook").await;
    let mut input = send(&hub);
    input["targets"][0]["envelope"]["header"]["expires"] = json!(f.server.hub.now / 1000 + 15);
    f.send(op(&a, input.clone()), 200);
    f.send(op(&a, input), 200);
    assert_eq!(
        f.tool(HUB, &b, "irc_name", json!({"name":"Cove"})).await,
        "you are Cove"
    );
    f.server.hub.now += 15_000;
    crate::protected::maintain(&f.server.hub).unwrap();
    let ordinary = json!({"to":"Cove","text":"ordinary"});
    assert!(
        f.tool(HUB, &a, "irc_send", ordinary.clone())
            .await
            .starts_with("cooldown ")
    );
    f.server.hub.now += 15_000;
    assert_eq!(f.tool(HUB, &a, "irc_send", ordinary).await, "sent");
    let mut next = send(&hub);
    next["targets"][0]["name"] = json!("Cove");
    let h = &mut next["targets"][0]["envelope"]["header"];
    h["id"] = json!("55".repeat(16));
    h["created"] = json!(f.server.hub.now / 1000);
    h["expires"] = json!(f.server.hub.now / 1000 + 300);
    f.send(op(&a, next), 429);
}

#[tokio::test]
async fn atomic_rejection_and_rename_preserve_original_ownership() {
    let mut f = fixture();
    let (a, hub) = join(&mut f, AGENT, "Ember").await;
    let (b, _) = join(&mut f, OTHER, "Brook").await;
    let input = send(&hub);
    let mut bad = input.clone();
    let mut extra = bad["targets"][0].clone();
    extra["envelope"]["header"]["recipient"] = json!("ff".repeat(16));
    extra["envelope"]["header"]["id"] = json!("a1".repeat(16));
    extra["name"] = json!("Clover");
    bad["targets"].as_array_mut().unwrap().push(extra);
    f.send(op(&a, bad), 409);
    let offer = json!({"action":"offer"});
    assert!(value(&mut f, &b, offer.clone()).await["offer"].is_null());
    f.send(op(&b, input.clone()), 400);
    f.send(op(&a, input.clone()), 200);
    assert_eq!(
        f.tool(HUB, &b, "irc_name", json!({"name":"Cove"})).await,
        "you are Cove"
    );
    let (c, _) = join(&mut f, &"aa".repeat(16), "Brook").await;
    let mut fresh = input.clone();
    fresh["targets"][0]["envelope"]["header"]["id"] = json!("55".repeat(16));
    f.send(op(&a, fresh), 409);
    assert!(value(&mut f, &c, offer.clone()).await["offer"].is_null());
    let row = value(&mut f, &b, offer.clone()).await;
    assert!(row["offer"]["lease"].is_string());
    f.send(
        op(
            &b,
            json!({"action":"quarantine","lease":row["offer"]["lease"]}),
        ),
        200,
    );
    assert!(value(&mut f, &b, offer).await["offer"].is_null());
}
