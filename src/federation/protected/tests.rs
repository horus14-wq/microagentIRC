//! Deterministic wire and delivery checks with synthetic agent identities.

use super::{
    Driver, admin, inbox, maintain, outbox, resolve,
    wire::{LEASE_MS, Packet, VERSION},
};
use crate::{
    core::{Hub, SendLimit, Session, Settings},
    federation::{
        pairs::{self, Pair, tests::approval},
        wire::Outcome,
    },
    protected::{Request, dispatch},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const NOW: i64 = 1_800_000_000_000;

fn vector() -> (Value, Packet) {
    let value: Value = serde_json::from_str(include_str!(
        "../../../testdata/vectors/federation/protected-dm-v2.json"
    ))
    .unwrap();
    let packet = serde_json::from_value(value["packet"].clone()).unwrap();
    (value, packet)
}

fn frame(wire: &str) -> String {
    format!("{:08x}{wire}", wire.len() / 2)
}

#[test]
fn canonical_packet_and_bound_receipts_match_independent_vectors() {
    let (v, packet) = vector();
    assert_eq!(v["protocol"], VERSION);
    assert_eq!(v["digest"], packet.digest());
    for ttl in [300_000, 30_000, 1] {
        let wire = packet.request(ttl).unwrap();
        assert_eq!(frame(&wire), v["requests"][ttl.to_string()]);
        assert_eq!(
            Packet::receive(&wire, &packet.origin, &packet.destination, NOW, 0)
                .unwrap()
                .1,
            NOW + ttl
        );
        assert!(Packet::receive(&wire, &packet.origin, &packet.destination, NOW, ttl).is_none());
        assert!(Packet::receive(&wire, &packet.destination, &packet.origin, NOW, 0).is_none());
        let with_whitespace = format!("{wire}20");
        assert!(
            Packet::receive(
                &with_whitespace,
                &packet.origin,
                &packet.destination,
                NOW,
                0
            )
            .is_none()
        );
    }
    for (label, outcome) in [
        ("accepted", Outcome::Accepted),
        ("rejected", Outcome::Rejected),
        ("retry", Outcome::Retry),
        ("conflict", Outcome::Conflict),
    ] {
        let wire = packet.acknowledge(outcome).unwrap();
        assert_eq!(frame(&wire), v["receipts"][label]);
        assert_eq!(packet.response(&wire), Some(outcome));
        let mut changed = packet.clone();
        changed.envelope.body.replace_range(..1, "A");
        assert_eq!(changed.response(&wire), None);
        changed = packet.clone();
        changed.destination = "99".repeat(16);
        assert_eq!(changed.response(&wire), None);
    }

    let mut packet = packet;
    packet.envelope.body = URL_SAFE_NO_PAD.encode([0; 4096 + 16]);
    let largest = packet.request(300_000).unwrap();
    assert!(largest.len() < 2 * 8192);
    assert!(
        Packet::receive(
            &largest,
            &packet.origin,
            &packet.destination,
            NOW,
            LEASE_MS - 1
        )
        .is_some()
    );
    assert!(
        Packet::receive(&largest, &packet.origin, &packet.destination, NOW, LEASE_MS).is_none()
    );
    assert!(
        Packet::receive(
            &largest,
            &packet.origin,
            &packet.destination,
            NOW + 300_000,
            0
        )
        .is_none()
    );
    packet.envelope.body = URL_SAFE_NO_PAD.encode([0; 4096 + 17]);
    assert!(
        Packet::receive(
            &packet.request(300_000).unwrap(),
            &packet.origin,
            &packet.destination,
            NOW,
            0
        )
        .is_none()
    );
}

fn hub(packet: &Packet, sender: bool) -> (Hub, Pair, Session) {
    let h = &packet.envelope.header;
    let (own, other, local, remote, agent, name) = if sender {
        (
            &packet.origin,
            &packet.destination,
            &h.source_hub,
            &h.destination_hub,
            &h.source,
            "Ember",
        )
    } else {
        (
            &packet.destination,
            &packet.origin,
            &h.destination_hub,
            &h.source_hub,
            &h.recipient,
            "Mica",
        )
    };
    // Exercise the same chat and coordination migrations as a real paired
    // daemon. Renaming checks notice and review grants in those tables.
    let mut hub = Hub::open_memory(Settings::default()).unwrap();
    crate::federation::migrate(&hub.db).unwrap();
    pairs::initialize(&mut hub.db, "LocalHub").unwrap();
    hub.db
        .execute("UPDATE federation_hub SET hub_id=?", [own])
        .unwrap();
    hub.now = NOW;
    hub.federation_enabled = true;
    crate::conversation::hub_id(&mut hub).unwrap();
    hub.db
        .execute("UPDATE conversation_hub_v1 SET hub=?", [local])
        .unwrap();
    let seat = format!("@fedspoke-{agent}/conversation-v1/synthetic");
    hub.db.execute(
        "INSERT INTO conversation_v1(agent,public,machine,generation,attached_ms,seat) VALUES(?,?,'',1,?,?)",
        params![agent,"00".repeat(32),NOW,seat],
    ).unwrap();
    hub.set_name(name, &seat, None).unwrap();

    let mut spec = approval(1);
    spec.hub_id = other.clone();
    let pair = pairs::approve(&mut hub.db, &spec).unwrap();
    let recipients = if sender { Vec::new() } else { vec![agent] };
    admin(
        &mut hub.db,
        "protected_pair",
        &json!({"alias":pair.alias,"conversation":remote,"recipients":recipients}),
    )
    .unwrap();
    let session = Session {
        name: name.into(),
        seat,
        ..Default::default()
    };
    (hub, pair, session)
}

fn admit(hub: &mut Hub, packet: &Packet, pair: &Pair) -> Value {
    let h = &packet.envelope.header;
    let route = resolve(&hub.db, &pair.alias).unwrap().unwrap();
    outbox::enqueue(
        hub,
        outbox::Admission {
            source: &h.source,
            local: &h.source_hub,
            alias: &pair.alias,
            route,
            envelope: packet.envelope.clone(),
        },
    )
    .unwrap()
}

fn step(driver: &mut Driver, hub: &mut Hub, pair: &Pair, event: Value) -> Vec<Value> {
    let routes = BTreeMap::from([(pair.hub_id.clone(), pair.clone())]);
    let mut commands = Vec::new();
    driver
        .poll(hub, &routes, Some(&event), &mut commands)
        .unwrap();
    commands
}

fn child(op: &str, pair: &Pair, id: &Value) -> Value {
    json!({"op":op,"id":id,"hub":pair.hub_id,"peer":pair.peer_id,"generation":pair.generation})
}

#[test]
fn lost_receipt_retries_opaque_bytes_after_restart_and_leases_by_agent() {
    let (_, packet) = vector();
    let (mut a, ab, _) = hub(&packet, true);
    let (mut b, ba, mut bob) = hub(&packet, false);
    let h = &packet.envelope.header;
    assert_eq!(admit(&mut a, &packet, &ab)["federationMessageId"], h.id);
    assert_eq!(admit(&mut a, &packet, &ab)["acceptedAt"], NOW);
    let mut driver = Driver::default();
    let commands = step(
        &mut driver,
        &mut a,
        &ab,
        json!({"op":"ready","protectedDm":2}),
    );
    assert_eq!(commands[0]["op"], "open_protected");
    let mut opened = child("opened", &ab, &commands[0]["id"]);
    opened["version"] = json!("/mairc/federation/dm/1");
    assert!(step(&mut driver, &mut a, &ab, opened.clone()).is_empty());
    opened["version"] = json!(VERSION);
    let sent = step(&mut driver, &mut a, &ab, opened);
    assert_eq!(sent[0]["wire"], packet.request(300_000).unwrap());

    // The protected grant follows the managed ID across a rename. A v1 grant
    // still bars a rename to or from the name that it authorizes.
    assert!(b.set_name("Bob", &bob.seat, None).is_err());
    bob.name = b.set_name("Quartz", &bob.seat, None).unwrap().0;
    assert_eq!(
        inbox::ingest(&mut b, &ba, &packet, NOW + 300_000).unwrap(),
        Outcome::Accepted
    );
    let mut other = packet.clone();
    other.envelope.body.replace_range(..1, "A");
    assert_eq!(
        inbox::ingest(&mut b, &ba, &other, NOW + 300_000).unwrap(),
        Outcome::Conflict
    );

    let offer = |b: &mut Hub, sid| {
        dispatch(
            b,
            &bob,
            &SendLimit::default(),
            &h.destination_hub,
            sid,
            Request::Offer,
        )
        .unwrap()
    };
    let first = offer(&mut b, "winner");
    assert_eq!(
        first["offer"]["envelope"],
        serde_json::to_value(&packet.envelope).unwrap()
    );
    assert_eq!(offer(&mut b, "other")["offer"], Value::Null);
    let lease = first["offer"]["lease"].as_str().unwrap().to_owned();
    assert_eq!(
        dispatch(
            &mut b,
            &bob,
            &SendLimit::default(),
            &h.destination_hub,
            "other",
            Request::Ack {
                lease: lease.clone()
            }
        ),
        Err(409)
    );
    dispatch(
        &mut b,
        &bob,
        &SendLimit::default(),
        &h.destination_hub,
        "winner",
        Request::Ack { lease },
    )
    .unwrap();

    // Drop the transport reply, restart the driver, and advance the fake clock
    // to the first authorized retry without extending the message's expiry.
    a.now += LEASE_MS + 1;
    b.now = a.now;
    let mut restarted = Driver::default();
    let commands = step(
        &mut restarted,
        &mut a,
        &ab,
        json!({"op":"ready","protectedDm":2}),
    );
    let mut opened = child("opened", &ab, &commands[0]["id"]);
    opened["version"] = json!(VERSION);
    let send = step(&mut restarted, &mut a, &ab, opened);
    let (retry, deadline) = Packet::receive(
        send[0]["wire"].as_str().unwrap(),
        &packet.origin,
        &packet.destination,
        b.now,
        0,
    )
    .unwrap();
    assert_eq!(retry.digest(), packet.digest());
    assert_eq!(deadline, NOW + 300_000);
    let outcome = inbox::ingest(&mut b, &ba, &retry, deadline).unwrap();
    assert_eq!(outcome, Outcome::Accepted);
    assert_eq!(offer(&mut b, "other")["offer"], Value::Null);
    let mut result = child("result", &ab, &commands[0]["id"]);
    result["result"] = json!("reply");
    result["wire"] = json!(retry.acknowledge(outcome).unwrap());
    assert!(step(&mut restarted, &mut a, &ab, result).is_empty());
    assert_eq!(
        outbox::status(&a.db, &h.source, &h.id).unwrap().as_deref(),
        Some("accepted")
    );
    assert_eq!(outbox::status(&a.db, &h.recipient, &h.id).unwrap(), None);
    assert_eq!(
        b.db.query_row("SELECT count(*) FROM message", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn old_peer_and_changed_grants_are_scoped_and_fail_closed() {
    let (_, packet) = vector();
    let (mut a, ab, _) = hub(&packet, true);
    let (mut b, ba, bob) = hub(&packet, false);
    let h = &packet.envelope.header;
    admit(&mut a, &packet, &ab);
    let mut driver = Driver::default();
    let commands = step(
        &mut driver,
        &mut a,
        &ab,
        json!({"op":"ready","protectedDm":2}),
    );
    let mut result = child("result", &ab, &commands[0]["id"]);
    result["result"] = json!("incompatible");
    assert!(step(&mut driver, &mut a, &ab, result).is_empty());
    assert_eq!(
        outbox::status(&a.db, &h.source, &h.id).unwrap().as_deref(),
        Some("rejected")
    );
    assert!(!pairs::get(&a.db, &ab.hub_id).unwrap().unwrap().incompatible);
    assert_eq!(
        inbox::ingest(&mut b, &ba, &packet, NOW + 300_000).unwrap(),
        Outcome::Accepted
    );

    let revoked = pairs::revoke(&mut b.db, &ba.hub_id).unwrap();
    assert!(resolve(&b.db, &revoked.alias).unwrap().is_none());
    maintain(&b.db, NOW).unwrap();
    assert_eq!(
        inbox::ingest(&mut b, &ba, &packet, NOW + 300_000).unwrap(),
        Outcome::Retry
    );
    assert_eq!(
        dispatch(
            &mut b,
            &bob,
            &SendLimit::default(),
            &h.destination_hub,
            "reader",
            Request::Offer
        )
        .unwrap()["offer"],
        Value::Null
    );
    b.now += 330_000;
    maintain(&b.db, b.now).unwrap();
    assert_eq!(
        b.db.query_row("SELECT count(*) FROM fed_protected_receipt_v2", [], |r| r
            .get::<_, i64>(
            0
        ))
        .unwrap(),
        0
    );
}
