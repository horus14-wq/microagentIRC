//! Fixed-clock checks for directory authorization, expiration and replay.

use super::*;
use libp2p::kad::{KBucketKey, ProviderRecord, store::RecordStore};
use serde_json::Value;

const VECTOR: &str = include_str!("../../../../testdata/vectors/federation/directory-contact.json");

fn key(n: u8) -> Keypair {
    Keypair::ed25519_from_bytes([n; 32]).unwrap()
}

fn roster() -> Config {
    Config {
        group: "a".repeat(32),
        members: (1..=3)
            .map(|n| Member {
                hub_id: format!("{n:032x}"),
                peer_id: key(n).public().to_peer_id().to_string(),
                address: format!("127.0.0.1:100{n}").parse().unwrap(),
            })
            .collect(),
    }
}

fn contacts() -> Contacts {
    roster().validate().unwrap().0
}

fn onion() -> String {
    format!("{}.onion:9451", "b".repeat(56))
}

#[test]
fn wire_format_matches_independently_signed_fixture() {
    let vector: Value = serde_json::from_str(VECTOR).unwrap();
    let roster = roster();
    let pins: BTreeMap<_, _> = roster
        .members
        .iter()
        .map(|m| (&m.hub_id, &m.peer_id))
        .collect();
    assert_eq!(vector["group"], roster.group);
    assert_eq!(vector["pins"], json!(pins));
    let mut store = contacts();
    let record = store.issue(&key(1), onion(), 60, 100).unwrap();
    assert_eq!(vector["scope"], store.scope);
    assert_eq!(
        vector["value"],
        serde_json::from_slice::<Value>(&record.value).unwrap()
    );
    assert_eq!(
        vector["value_sha256"],
        hex::encode(KBucketKey::new(record.value.clone()).hashed_bytes())
    );
    assert_eq!(record.key, RecordKey::new(&roster.members[0].hub_id));
    assert_eq!(record.publisher, Some(key(1).public().to_peer_id()));
    store.accept(record, 100).unwrap();
}

#[test]
fn positional_arrays_and_duplicate_fields_are_refused_at_each_boundary() {
    for input in [
        r#"["group",[]]"#,
        r#"{"group":"group","members":[["hub","peer","127.0.0.1:1"]]}"#,
        r#"{"group":"a","group":"b","members":[]}"#,
        r#"{"group":"a","members":[{"hub_id":"h","hub_id":"h","peer_id":"p","address":"[::1]:1"}]}"#,
    ] {
        assert!(Config::parse(input.as_bytes()).is_err());
    }
    for input in [
        r#"["publish","onion",60]"#,
        r#"{"op":"publish","op":"publish","onion":"onion","lifetime_secs":60}"#,
        r#"{"op":"lookup","hub_id":"h","peer_id":"p","peer_id":"p"}"#,
    ] {
        assert!(Command::parse(input.as_bytes()).is_err());
    }

    // All these representations would have the same signature after normalizing.
    let mut store = contacts();
    let mut record = store.issue(&key(1), onion(), 60, 100).unwrap();
    let canonical = String::from_utf8(record.value.clone()).unwrap();
    let value: Value = serde_json::from_str(&canonical).unwrap();
    let c = &value["contact"];
    let positional = json!([
        c["hub_id"],
        c["onion"],
        c["peer_id"],
        c["issued_ms"],
        c["expires_ms"]
    ]);
    for malformed in [
        json!([c, value["signature"]]).to_string(),
        json!({"contact": positional, "signature": value["signature"]}).to_string(),
        canonical.replace(r#""issued_ms":100"#, r#""issued_ms":100,"issued_ms":100"#),
        canonical.replace(
            r#""signature":"#,
            &format!(r#""signature":{},"signature":"#, value["signature"]),
        ),
    ] {
        record.value = malformed.into_bytes();
        assert_eq!(store.accept(record.clone(), 100), Err(INVALID));
    }
}

#[test]
fn roster_rejects_ambiguous_pins_and_public_addresses() {
    for addr in [
        "0.0.0.0:1",
        "127.0.0.1:0",
        "192.0.2.1:1000",
        "[::]:1",
        "[2001:db8::1]:1000",
    ] {
        let mut r = roster();
        r.members[0].address = addr.parse().unwrap();
        assert!(r.validate().is_err());
    }
    let mut r = roster();
    r.members[0].hub_id = r.members[1].hub_id.clone();
    assert!(r.validate().is_err());
    let mut r = roster();
    r.members[0].peer_id = r.members[1].peer_id.clone();
    assert!(r.validate().is_err());
    let mut r = roster();
    r.members[0].address = r.members[1].address;
    assert!(r.validate().is_err());
    let mut r = roster();
    r.members[0].peer_id = PeerId::random().to_string();
    assert!(r.validate().is_err());
}

#[test]
fn scope_is_order_independent_and_changes_on_revocation_rotation_or_addition() {
    let value = contacts().issue(&key(1), onion(), 60, 100).unwrap();
    let mut reordered = roster();
    reordered.members.reverse();
    reordered
        .validate()
        .unwrap()
        .0
        .accept(value.clone(), 100)
        .unwrap();

    let mut removed = roster();
    removed.members.pop();
    let mut rotated = roster();
    rotated.group = "b".repeat(32);
    let mut replaced = roster();
    replaced.members[2].peer_id = key(4).public().to_peer_id().to_string();
    let mut added = roster();
    added.members.push(Member {
        hub_id: "4".repeat(32),
        peer_id: key(4).public().to_peer_id().to_string(),
        address: "[::1]:1004".parse().unwrap(),
    });
    for config in [removed, rotated, replaced, added] {
        let mut store = config.validate().unwrap().0;
        assert_eq!(store.accept(value.clone(), 100), Err(INVALID));
    }
}

#[test]
fn contact_validation_precedes_storage_and_blocks_unsigned_data() {
    let mut store = contacts();
    assert!(store.issue(&key(4), onion(), 1, 100).is_err());
    assert!(store.issue(&key(1), "invalid".into(), 1, 100).is_err());
    for lifetime in [0, 86_401, u64::MAX] {
        assert!(store.issue(&key(1), onion(), lifetime, 100).is_err());
    }
    let value = store.issue(&key(1), onion(), 86_400, 100).unwrap();
    let mut wrong_key = value.clone();
    wrong_key.key = RecordKey::new(&"x");
    let mut wrong_peer = value.clone();
    wrong_peer.publisher = Some(key(2).public().to_peer_id());
    let mut tampered = value.clone();
    let offset = tampered
        .value
        .windows(56)
        .position(|v| v == [b'b'; 56])
        .unwrap();
    tampered.value[offset] = b'c';
    let mut extended = value.clone();
    extended.value.push(b' ');
    for record in [wrong_key, wrong_peer, tampered, extended] {
        assert_eq!(store.accept(record, 100), Err(INVALID));
    }
    assert!(store.put(value.clone()).is_err());
    assert!(
        store
            .add_provider(ProviderRecord::new(
                value.key.clone(),
                value.publisher.unwrap(),
                vec![]
            ))
            .is_err()
    );
    assert!(store.contact(&value.key, 100).is_none());
    assert!(store.accept(value, 100).is_ok());
}

#[test]
fn expiry_and_newest_issue_time_survive_longer_lived_replay() {
    let mut store = contacts();
    let old = store.issue(&key(1), onion(), 60, 100).unwrap();
    let fresh = store.issue(&key(1), onion(), 1, 101).unwrap();
    assert_eq!(store.accept(fresh.clone(), 100), Err(INVALID));
    assert_eq!(store.accept(fresh.clone(), 1101), Err(INVALID));
    store.accept(old.clone(), 100).unwrap();
    store.accept(fresh.clone(), 101).unwrap();
    assert_eq!(store.accept(fresh.clone(), 102), Err(INVALID));
    assert!(store.contact(&fresh.key, 1100).is_some());
    assert!(store.contact(&fresh.key, 1101).is_none());
    store.sweep(1101);
    assert_eq!(store.accept(old, 1101), Err(INVALID));
    assert!(store.contact(&fresh.key, 1100).is_none());
}

#[tokio::test]
async fn bounded_operator_lines_require_newlines_and_clean_eof() {
    let mut lines = b"{}\n".as_slice();
    assert_eq!(line(&mut lines).await, Ok(Some(b"{}\n".to_vec())));
    assert_eq!(line(&mut lines).await, Ok(None));
    assert_eq!(line(&mut b"{}".as_slice()).await, Err(INVALID));
    let oversized = format!("{}\n", " ".repeat(LINE_LIMIT));
    assert_eq!(line(&mut oversized.as_bytes()).await, Err(INVALID));
}
