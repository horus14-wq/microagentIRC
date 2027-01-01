//! Exercise the actual HTTP dispatcher, SQLite restart, and Ed25519 verifier.
mod ownership_grants;
mod protected;
use super::*;
use crate::conversation::Challenge;
use ed25519_dalek::{Signer, SigningKey};

const AGENT: &str = "0123456789abcdef0123456789abcdef";

fn request(id: &str, body: Value) -> Input {
    input("/v1/conversation", HUB, body).with("mcp-session-id", id)
}

fn pending(f: &mut Fixture) -> (String, String) {
    let response = f.send(init(HUB, "old").with("x-mairc-conversation", "1"), 200);
    assert_eq!(header(response.headers(), "x-mairc-conversation"), "1");
    assert!(!response.headers().contains_key("x-mairc-seat"));
    (
        header(response.headers(), "mcp-session-id").into(),
        header(response.headers(), "x-mairc-hub").into(),
    )
}

fn challenge(id: &str, key: &SigningKey, operation: &str) -> Input {
    request(
        id,
        json!({"op":operation,"agent":AGENT,"public":hex::encode(key.verifying_key().to_bytes())}),
    )
}

async fn proof(f: &mut Fixture, id: &str, key: &SigningKey, operation: &str) -> Value {
    let response = f.send(challenge(id, key, operation), 200);
    let offer: Challenge = serde_json::from_str(&text(response).await).unwrap();
    assert_eq!(offer.session, id);
    assert_eq!(offer.operation, operation);
    let signature = key.sign(&offer.bytes().unwrap());
    json!({"op":"prove","signature":hex::encode(signature.to_bytes())})
}

fn read(id: &str) -> Input {
    input("/mcp",HUB,json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"irc_read","arguments":{}}})).with("mcp-session-id",id)
}

#[tokio::test]
async fn conversation_proof_is_single_use_scoped_and_generation_fenced() {
    let mut f = fixture();
    let key = SigningKey::from_bytes(&[17; 32]);
    let (a, hub) = pending(&mut f);
    let (b, other) = pending(&mut f);
    assert_eq!(hub, other);
    f.send(read(&a), 409);
    f.send(request(&a, json!({"op":"hook","start":false})), 409);
    let pa = proof(&mut f, &a, &key, "attach").await;
    let pb = proof(&mut f, &b, &key, "attach").await;
    f.send(request(&b, pa.clone()), 403);
    f.send(request(&b, pb), 409);
    let stale = proof(&mut f, &b, &key, "takeover").await;
    f.send(
        input("/v1/conversation", PC, pa.clone()).with("mcp-session-id", &a),
        404,
    );
    f.send(request(&a, pa.clone()), 200);
    f.send(request(&a, pa), 409);
    f.send(request(&b, stale), 409);
    f.send(
        challenge(&b, &SigningKey::from_bytes(&[18; 32]), "attach"),
        403,
    );
    let overlap = proof(&mut f, &b, &key, "attach").await;
    f.send(request(&b, overlap), 409);
    let expired = proof(&mut f, &b, &key, "takeover").await;
    f.server.hub.now += 30_000;
    f.send(request(&b, expired), 409);
    let claim = proof(&mut f, &b, &key, "takeover").await;
    f.send(request(&b, claim), 200);
    f.send(read(&a), 404);
    f.send(request(&a, json!({"op":"hook","start":false})), 404);
    assert_eq!(
        f.server.seats.connections[&b].session.agent_id(),
        Some(AGENT)
    );
    f.server.hub.now += 60_000;
    f.send(read(&b), 404);
}

#[tokio::test]
async fn conversation_restart_rename_and_legacy_isolation() {
    let mut f = fixture();
    let key = SigningKey::from_bytes(&[23; 32]);
    let sender = f.attach(HUB, "old");
    assert_eq!(
        f.tool(HUB, &sender, "irc_name", json!({"name":"Alex"}))
            .await,
        "you are Alex"
    );
    let (sid, hub_id) = pending(&mut f);
    let first = proof(&mut f, &sid, &key, "attach").await;
    f.send(request(&sid, first), 200);
    assert_eq!(
        f.tool(HUB, &sid, "irc_name", json!({"name":"Bea","rooms":"#dev"}))
            .await,
        "you are Bea in #dev"
    );
    assert_eq!(
        f.tool(
            HUB,
            &sender,
            "irc_send",
            json!({"to":"bea","text":"private"})
        )
        .await,
        "sent"
    );
    assert_eq!(
        f.tool(HUB, &sid, "irc_name", json!({"name":"Cy"})).await,
        "you are Cy in #dev"
    );
    f.send(request(&sid, json!({"op":"detach"})), 200);
    f.send(input("/v1/release", HUB, json!({"name":"CY"})), 409);
    f.send(
        input("/v1/hook", HUB, json!({"name":"cy","seat":"old"})),
        204,
    );
    let seat = f.server.hub.seat_of("Cy").unwrap();
    f.send(init(HUB, &seat), 500);
    assert!(f.server.hub.release_name("cy").is_err());
    let legacy = f.attach(HUB, "fresh");
    assert_eq!(
        f.tool(HUB, &legacy, "irc_name", json!({"name":"cy"})).await,
        "name taken"
    );
    assert_eq!(
        f.tool(HUB, &legacy, "irc_name", json!({"name":"Bea"}))
            .await,
        "you are Bea"
    );
    assert!(
        !f.tool(HUB, &legacy, "irc_read", json!({}))
            .await
            .contains("private")
    );
    let Fixture {
        dir,
        server,
        dispatch,
    } = f;
    let paths = server.paths;
    let now = server.hub.now;
    drop(server.hub);
    let mut hub = Hub::open(&paths.db, Settings::default()).unwrap();
    hub.now = now + 30;
    f = Fixture {
        dir,
        server: Server::open(paths, server.file, hub).unwrap(),
        dispatch,
    };
    let (new, reopened) = pending(&mut f);
    assert_eq!(hub_id, reopened);
    let resume = proof(&mut f, &new, &key, "attach").await;
    f.send(request(&new, resume), 200);
    assert_eq!(
        f.tool(HUB, &new, "irc_name", json!({})).await,
        "you are Cy in #dev"
    );
    let hook = json!({"op":"hook","start":false});
    let result = text(f.send(request(&new, hook.clone()), 200)).await;
    assert_eq!(
        serde_json::from_str::<Value>(&result).unwrap(),
        json!({"lines":["pm Alex: private"]})
    );
    assert_eq!(
        text(f.send(request(&new, hook), 200)).await,
        r#"{"lines":[]}"#
    );
}

#[tokio::test]
async fn conversation_release_parks_mail_and_removes_hook_authority() {
    let mut f = fixture();
    let key = SigningKey::from_bytes(&[72; 32]);
    let (sid, _) = pending(&mut f);
    let proof1 = proof(&mut f, &sid, &key, "attach").await;
    f.send(request(&sid, proof1), 200);
    assert_eq!(
        f.tool(HUB, &sid, "irc_name", json!({"name":"Bird"})).await,
        "you are Bird"
    );
    let sender = f.attach(HUB, "desk");
    f.tool(HUB, &sender, "irc_name", json!({"name":"Cat"}))
        .await;
    assert_eq!(
        f.tool(
            HUB,
            &sender,
            "irc_send",
            json!({"to":"Bird","text":"protected"})
        )
        .await,
        "sent"
    );
    f.send(request(&sid, json!({"op":"release","name":"Cat"})), 409);
    f.send(request(&sid, json!({"op":"release","name":"Bird"})), 200);
    f.send(request(&sid, json!({"op":"hook","start":false})), 404);
    f.send(read(&sid), 404);
    let other = f.attach(HUB, "reused");
    assert_eq!(
        f.tool(HUB, &other, "irc_name", json!({"name":"Bird"}))
            .await,
        "you are Bird"
    );
    assert_eq!(
        f.tool(HUB, &other, "irc_read", json!({})).await,
        "nothing new"
    );
    let (sid, _) = pending(&mut f);
    let proof2 = proof(&mut f, &sid, &key, "attach").await;
    f.send(request(&sid, proof2), 200);
    assert_eq!(
        f.tool(HUB, &sid, "irc_name", json!({"name":"Wing"})).await,
        "you are Wing"
    );
    assert_eq!(
        f.tool(HUB, &sid, "irc_read", json!({})).await,
        "pm Cat: protected"
    );
}
