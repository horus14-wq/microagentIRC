//! Deterministic placement and replay fixtures, plus real pinned transport tests.

use super::*;
use std::collections::HashSet;

const VECTOR: &str = include_str!("../../../../../testdata/vectors/federation/directory-v2.json");

fn key(n: u8) -> Keypair {
    Keypair::ed25519_from_bytes([n; 32]).unwrap()
}

fn hub(n: u8) -> String {
    format!("{n:032x}")
}

fn fixture() -> Value {
    serde_json::from_str(VECTOR).unwrap()
}

fn configuration(rows: &Value, replicas: usize, confirmations: usize) -> Value {
    json!({
        "version":2, "group":rows["group"], "members":rows["members"],
        "replicas":replicas, "confirmations":confirmations
    })
}

fn roster(config: &Value, own: u8) -> Roster {
    Roster::parse(
        &serde_json::to_vec(config).unwrap(),
        key(own).public().to_peer_id(),
    )
    .unwrap()
}

fn endpoint(label: &str) -> String {
    format!("{}.onion:9451", label.repeat(56))
}

#[test]
fn placement_and_signature_match_independent_fixture_at_each_policy() {
    let rows = fixture();
    let subject = hub(1);
    for placement in rows["placements"].as_array().unwrap() {
        let replicas = placement["replicas"].as_u64().unwrap() as usize;
        let confirmations = placement["confirmations"].as_u64().unwrap() as usize;
        let mut config = configuration(&rows, replicas, confirmations);
        let origin = roster(&config, 1);
        config["members"].as_array_mut().unwrap().reverse();
        let reader = roster(&config, 17);
        assert_eq!(placement["scope"], origin.scope);
        assert_eq!(origin.scope, reader.scope);
        assert_eq!(placement["targets"], json!(reader.replicas(&subject)));
        let targets = origin.replicas(&subject);
        assert_eq!(targets, reader.replicas(&subject));
        assert_eq!(targets.iter().collect::<HashSet<_>>().len(), replicas);
        assert!(!targets.contains(&subject));
        if replicas == 5 {
            let signed =
                record::Signed::issue(&origin, &key(1), 1, endpoint("a"), 60, 100).unwrap();
            let floor = signed.verify(&reader, 100).unwrap();
            assert_eq!(rows["value"], json!(signed));
            assert_eq!(rows["value_sha256"], floor.digest);
        }
    }
}

#[test]
fn scope_uses_policy_and_roster_and_refuses_ambiguous_configuration() {
    let rows = fixture();
    let base = configuration(&rows, 5, 3);
    let original = roster(&base, 1);
    for (field, value) in [
        ("version", json!(1)),
        ("replicas", json!(8)),
        ("confirmations", json!(6)),
    ] {
        let mut changed = base.clone();
        changed[field] = value;
        assert!(
            Roster::parse(
                &serde_json::to_vec(&changed).unwrap(),
                key(1).public().to_peer_id()
            )
            .is_err()
        );
    }

    let mut changed = base.clone();
    changed["members"][1]["address"] = json!("127.0.0.1:16848");
    assert_ne!(original.scope, roster(&changed, 1).scope);
    changed["members"][1]["address"] = json!("192.0.2.9:16848");
    assert!(
        Roster::parse(
            &serde_json::to_vec(&changed).unwrap(),
            key(1).public().to_peer_id()
        )
        .is_err()
    );
    let ambiguous = serde_json::to_string(&base)
        .unwrap()
        .replace("\"version\":2", "\"version\":2,\"version\":2");
    assert!(Roster::parse(ambiguous.as_bytes(), key(1).public().to_peer_id()).is_err());
}

#[tokio::test]
async fn explicit_v2_rosters_have_separate_bounded_input() {
    let members: Vec<_> = (1..=129)
        .map(|n| {
            json!({
                "hub_id":hub(n),
                "peer_id":key(n).public().to_peer_id(),
                "address":format!("127.0.0.1:{}", 15_450 + u16::from(n))
            })
        })
        .collect();
    for size in [2, 16, 17, 128, 129] {
        let configuration = json!({
            "version":2, "group":"a".repeat(32), "replicas":1, "confirmations":1,
            "members":members[..size]
        });
        let mut frame = serde_json::to_vec(&configuration).unwrap();
        frame.push(b'\n');
        let own = key(1).public().to_peer_id();
        if size > 128 {
            assert!(Roster::parse(&frame, own).is_err());
            continue;
        }
        let roster = Roster::parse(&frame, own).unwrap();
        assert_eq!(roster.members.len(), size);
        if size == 128 {
            assert!(super::super::line(&mut frame.as_slice()).await.is_err());
            assert_eq!(
                line(&mut frame.as_slice(), ROSTER_LIMIT).await.unwrap(),
                Some(frame)
            );
        }
    }
}

#[test]
fn replay_floor_survives_restart_and_distinguishes_repair_from_conflict() {
    let rows = fixture();
    let config = configuration(&rows, 5, 3);
    let roster = roster(&config, 1);
    let temporary = tempfile::tempdir().unwrap();
    let profile = temporary.path().canonicalize().unwrap().join("replay");
    crate::identity::init(&profile).unwrap();
    let old = record::Signed::issue(&roster, &key(1), 1, endpoint("a"), 60, 100).unwrap();
    let new = record::Signed::issue(&roster, &key(1), 2, endpoint("b"), 1, 100).unwrap();
    let equivocation = record::Signed::issue(&roster, &key(1), 2, endpoint("c"), 60, 100).unwrap();
    let old_floor = old.verify(&roster, 100).unwrap();
    let new_floor = new.verify(&roster, 100).unwrap();
    let other_floor = equivocation.verify(&roster, 100).unwrap();

    {
        let mut store = Store::new(Replay::open(&profile, &roster).unwrap());
        assert!(Replay::open(&profile, &roster).is_err());
        store
            .accept(new.clone(), new_floor.clone(), false, 100)
            .unwrap();
        assert!(store.replica(&hub(1), 100).is_none());
        store
            .accept(new.clone(), new_floor.clone(), true, 101)
            .unwrap();
        assert!(store.replica(&hub(1), 101).is_some());
    }

    let file = profile.join(format!("directory-v2-{}.json", roster.group));
    let contents = std::fs::read_to_string(file).unwrap();
    assert!(!contents.contains(".onion"));
    assert!(!contents.contains("signature"));

    let mut store = Store::new(Replay::open(&profile, &roster).unwrap());
    assert_eq!(store.next_revision(&hub(1)).unwrap(), 3);
    assert!(store.replica(&hub(1), 102).is_none());
    assert_eq!(store.accept(old, old_floor, true, 102), Err(INVALID));
    assert_eq!(
        store.accept(equivocation, other_floor, true, 102),
        Err(INVALID)
    );
    store.accept(new, new_floor, true, 102).unwrap();
    assert!(store.replica(&hub(1), 102).is_some());
    store.sweep(1_100);
    assert!(store.replica(&hub(1), 1_100).is_none());
}

#[test]
fn changed_roster_requires_a_fresh_group_and_fresh_signed_publications() {
    let rows = fixture();
    let config = configuration(&rows, 5, 3);
    let initial = roster(&config, 1);
    let old = record::Signed::issue(&initial, &key(1), 1, endpoint("a"), 60, 100).unwrap();
    let temporary = tempfile::tempdir().unwrap();
    let profile = temporary.path().canonicalize().unwrap().join("scope");
    crate::identity::init(&profile).unwrap();
    drop(Replay::open(&profile, &initial).unwrap());

    let mut changed = config;
    changed["members"].as_array_mut().unwrap().pop();
    assert!(Replay::open(&profile, &roster(&changed, 1)).is_err());
    changed["group"] = json!("b".repeat(32));
    let rotated = roster(&changed, 1);
    assert!(Replay::open(&profile, &rotated).is_ok());
    assert!(old.verify(&rotated, 100).is_err());
    assert!(!rotated.allows(key(17).public().to_peer_id()));
}

#[tokio::test]
async fn real_noise_rpc_enforces_scope_membership_publisher_and_exact_reply() {
    let config = configuration(&fixture(), 5, 3);
    let origin = roster(&config, 1);
    let chosen = u8::from_str_radix(&origin.replicas(&hub(1))[0], 16).unwrap();
    let other = (2..=17).find(|id| *id != chosen).unwrap();
    let replica = Rc::new(roster(&config, chosen));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = roster::Member {
        address: listener.local_addr().unwrap(),
        peer_id: key(chosen).public().to_peer_id(),
    };
    let temporary = tempfile::tempdir().unwrap();
    let profile = temporary.path().canonicalize().unwrap().join("rpc");
    crate::identity::init(&profile).unwrap();
    let store = Rc::new(RefCell::new(Store::new(
        Replay::open(&profile, &replica).unwrap(),
    )));
    let clock = Arc::new(Clock(Mutex::new((now_ms().unwrap(), Instant::now()))));
    let now = clock.now().unwrap();
    let record = record::Signed::issue(&origin, &key(1), 1, endpoint("a"), 60, now).unwrap();
    let floor = record.verify(&replica, now).unwrap();
    let put = Request::Put { record };
    for (caller, scope, request, expects) in [
        (99, replica.scope.as_str(), put.clone(), "disconnect"),
        (1, "old-scope", put.clone(), "disconnect"),
        (other, replica.scope.as_str(), put.clone(), "refused"),
        (1, replica.scope.as_str(), put.clone(), "stored"),
        (1, replica.scope.as_str(), put, "stored"),
        (
            other,
            replica.scope.as_str(),
            Request::Get {
                hub_id: hub(1),
                peer_id: key(1).public().to_peer_id(),
            },
            "read",
        ),
    ] {
        let serve = async {
            let (socket, _) = listener.accept().await.unwrap();
            rpc::serve(
                socket,
                Rc::new(key(chosen)),
                replica.clone(),
                store.clone(),
                clock.clone(),
            )
            .await;
        };
        let sender = key(caller);
        let (reply, ()) = tokio::join!(rpc::call(&target, &sender, scope, request, &clock), serve);
        match (expects, reply) {
            ("disconnect", Err(_)) | ("refused", Ok(Reply::Refused)) => {}
            ("stored", Ok(Reply::Stored { floor: got })) => assert_eq!(got, floor),
            ("read", Ok(Reply::Read { record: Some(got) })) => {
                assert_eq!(got.verify(&replica, clock.now().unwrap()).unwrap(), floor);
            }
            (expected, _) => panic!("expected {expected}"),
        }
    }
}
