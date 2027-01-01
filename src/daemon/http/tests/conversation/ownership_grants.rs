//! Name-keyed grants must not transfer to a different managed owner.
use super::*;

#[tokio::test]
async fn managed_name_transitions_refuse_stale_grants() {
    let mut f = fixture();
    let key = SigningKey::from_bytes(&[91; 32]);
    let (sid, _) = pending(&mut f);
    let attach = proof(&mut f, &sid, &key, "attach").await;
    f.send(request(&sid, attach), 200);
    f.server.hub.db.execute(
        "INSERT INTO notice_route(grant_hash,owner_hash,issuer,name,job,deadline,retain_until,ttl_ms) VALUES('g','o','i','Bird','j',1,10,1)",
        [],
    ).unwrap();
    assert_eq!(
        f.tool(HUB, &sid, "irc_name", json!({"name":"Bird"})).await,
        "name taken"
    );
    f.server
        .hub
        .db
        .execute("DELETE FROM notice_route", [])
        .unwrap();
    assert_eq!(
        f.tool(HUB, &sid, "irc_name", json!({"name":"Bird"})).await,
        "you are Bird"
    );
    let seat = f.server.hub.seat_of("Bird").unwrap();
    f.server
        .hub
        .db
        .execute(
            "INSERT INTO review_binding(owner,issuer,name,seat) VALUES('owner','issuer','Bird',?)",
            [&seat],
        )
        .unwrap();
    assert_eq!(
        f.tool(HUB, &sid, "irc_name", json!({"name":"Wing"})).await,
        "name taken"
    );
    f.send(request(&sid, json!({"op":"release","name":"Bird"})), 409);
    assert_eq!(f.server.hub.seat_of("Bird").unwrap(), seat);
    f.server
        .hub
        .db
        .execute("DELETE FROM review_binding", [])
        .unwrap();
    f.send(request(&sid, json!({"op":"release","name":"Bird"})), 200);
    let other = f.attach(HUB, "fresh");
    assert_eq!(
        f.tool(HUB, &other, "irc_name", json!({"name":"Bird"}))
            .await,
        "you are Bird"
    );
}

#[tokio::test]
async fn managed_first_claim_refuses_federation_recipient_grant() {
    let mut f = fixture();
    crate::federation::migrate(&f.server.hub.db).unwrap();
    f.server.hub.db.execute_batch(
        "INSERT INTO federation_pair VALUES('hub','alias','handle','peer','onion','key',1,1,0,1,1);
         INSERT INTO federation_recipient VALUES('hub','Bird');",
    ).unwrap();
    let key = SigningKey::from_bytes(&[92; 32]);
    let (sid, _) = pending(&mut f);
    let attach = proof(&mut f, &sid, &key, "attach").await;
    f.send(request(&sid, attach), 200);
    assert_eq!(
        f.tool(HUB, &sid, "irc_name", json!({"name":"bird"})).await,
        "name taken"
    );
    f.server
        .hub
        .db
        .execute("DELETE FROM federation_recipient", [])
        .unwrap();
    assert_eq!(
        f.tool(HUB, &sid, "irc_name", json!({"name":"Bird"})).await,
        "you are Bird"
    );
}
