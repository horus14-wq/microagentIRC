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

#[test]
fn borrowed_roster_rows_require_objects_and_unique_fields() {
    let value = configuration(&fixture(), 5, 3);
    let own = key(1).public().to_peer_id();
    let pretty = serde_json::to_string_pretty(&value).unwrap();
    let canonical = Roster::parse(pretty.as_bytes(), own).unwrap();
    let whitespace = format!(" \n {pretty}\n");
    assert_eq!(
        Roster::parse(whitespace.as_bytes(), own).unwrap().scope,
        canonical.scope
    );
    let positional = json!([2, value["group"], 5, 3, value["members"]]);
    assert!(Roster::parse(&serde_json::to_vec(&positional).unwrap(), own).is_err());
    let first = &value["members"][0];
    for bad in [
        json!([first["hub_id"], first["peer_id"], first["address"]]),
        json!(null),
        json!(first.to_string()),
        json!({"hub_id":first["hub_id"],"peer_id":first["peer_id"],"address":first["address"],"extra":0}),
    ] {
        let mut input = value.clone();
        input["members"][0] = bad;
        assert!(Roster::parse(&serde_json::to_vec(&input).unwrap(), own).is_err());
    }
    let duplicate = pretty.replacen("\"hub_id\":", "\"hub_id\":\"duplicate\",\"hub_id\":", 1);
    assert_ne!(pretty, duplicate);
    assert!(Roster::parse(duplicate.as_bytes(), own).is_err());
    let ordered = canonical.ordered_hubs();
    assert!(ordered.is_sorted());
    assert!(!canonical.is_replica("unknown"));
}

fn large_member(n: u32) -> (PeerId, Value) {
    let mut seed = [0; 32];
    seed[..4].copy_from_slice(&n.to_be_bytes());
    let id = Keypair::ed25519_from_bytes(seed)
        .unwrap()
        .public()
        .to_peer_id();
    (
        id,
        json!({
            "hub_id": format!("{n:032x}"),
            "peer_id": id,
            "address":format!("127.0.0.1:{}", 15_450 + n)
        }),
    )
}

fn large_config(size: u32) -> Value {
    let members: Vec<_> = (1..=size).map(|n| large_member(n).1).collect();
    json!({
        "version":2, "group":"a".repeat(32), "replicas":5, "confirmations":3,
        "members":members
    })
}

#[tokio::test]
async fn explicit_v2_rosters_have_separate_bounded_input() {
    let vector: Value = serde_json::from_str(include_str!(
        "../../../../../testdata/vectors/federation/directory-v2-scale.json"
    ))
    .unwrap();
    assert_eq!(vector["max_frame"], ROSTER_LIMIT);
    assert_eq!(vector["max_members"], roster::MAX_MEMBERS);
    let rows = large_config(4097);
    let own = large_member(1).0;
    for size in [2, 16, 17, 128, 129, 256, 512, 1024, 4096, 4097] {
        let configuration = json!({
            "version":2, "group":"a".repeat(32), "replicas":1, "confirmations":1,
            "members":rows["members"].as_array().unwrap()[..size]
        });
        let mut frame = serde_json::to_vec(&configuration).unwrap();
        frame.push(b'\n');
        if size > 4096 {
            assert!(Roster::parse(&frame, own).is_err());
            continue;
        }
        let roster = Roster::parse(&frame, own).unwrap();
        assert_eq!(roster.members.len(), size);
        if size >= 128 {
            let case = vector["cases"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["members"] == size)
                .unwrap();
            assert_eq!(case["scope"], roster.scope);
            assert_eq!(case["frame_bytes"], frame.len());
            assert_eq!(case["first_replica"], roster.replicas(&hub(1))[0]);
            assert!(super::super::line(&mut frame.as_slice()).await.is_err());
            assert_eq!(
                line(&mut frame.as_slice(), ROSTER_LIMIT).await.unwrap(),
                Some(frame)
            );
        }
    }
    let mut oversized = vec![b' '; ROSTER_LIMIT];
    oversized.push(b'\n');
    assert_eq!(
        line(&mut oversized.as_slice(), ROSTER_LIMIT).await,
        Err(INVALID)
    );
}

#[test]
fn indexed_placement_matches_full_rank_for_every_subject() {
    use libp2p::kad::KBucketKey;

    let mut rows = large_config(257);
    rows["members"].as_array_mut().unwrap().reverse();
    rows["replicas"] = json!(7);
    let roster = Roster::parse(&serde_json::to_vec(&rows).unwrap(), large_member(15).0).unwrap();
    let candidates: Vec<_> = roster
        .members
        .iter()
        .map(|(hub, member)| (hub.as_str(), KBucketKey::new(member.peer_id.to_bytes())))
        .collect();
    for subject in roster.members.keys() {
        let key = KBucketKey::new(
            format!("mairc/directory/key/v2\0{}{subject}", roster.scope).into_bytes(),
        );
        let mut all: Vec<_> = candidates
            .iter()
            .filter(|(hub, _)| hub != subject)
            .map(|(hub, peer)| (key.distance(peer), *hub))
            .collect();
        all.sort_unstable();
        let expected: Vec<_> = all.into_iter().take(7).map(|(_, hub)| hub).collect();
        assert_eq!(roster.replicas(subject), expected);
    }
}

#[test]
fn large_checkpoint_is_incremental_and_refuses_missing_or_swapped_parts() {
    let roster = Roster::parse(
        &serde_json::to_vec(&large_config(257)).unwrap(),
        large_member(1).0,
    )
    .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let profile = temp.path().canonicalize().unwrap().join("parts");
    crate::identity::init(&profile).unwrap();
    let part = |i: usize| profile.join(format!("directory-v2-{}-{i}.json", roster.group));
    let root = profile.join(format!("directory-v2-{}.json", roster.group));
    let mut replay = Replay::open(&profile, &roster).unwrap();
    let floor = Floor {
        revision: u64::MAX,
        digest: "c".repeat(64),
    };
    for hub in roster.members.keys() {
        replay.advance(hub, floor.clone()).unwrap();
    }
    assert!((0..3).all(|i| std::fs::metadata(part(i)).unwrap().len() < 32 * 1024));
    assert_eq!(
        replay.advance("absent", floor.clone()),
        Err(replay::STATE_ERROR)
    );
    drop(replay);
    let replay = Replay::open(&profile, &roster).unwrap();
    assert!(
        roster
            .members
            .keys()
            .all(|h| replay.floor(h) == Some(&floor))
    );
    drop(replay);
    let saved = std::fs::read(part(1)).unwrap();
    std::fs::write(part(1), std::fs::read(part(0)).unwrap()).unwrap();
    assert!(Replay::open(&profile, &roster).is_err());
    std::fs::write(part(1), b"{}").unwrap();
    assert!(Replay::open(&profile, &roster).is_err());
    std::fs::write(part(1), saved).unwrap();
    std::fs::rename(&root, profile.join("saved-index")).unwrap();
    assert!(Replay::open(&profile, &roster).is_err());
    std::fs::rename(profile.join("saved-index"), &root).unwrap();
    std::fs::rename(part(1), profile.join("saved-part")).unwrap();
    assert!(Replay::open(&profile, &roster).is_err());
}

#[test]
fn maintenance_sleeps_until_the_earliest_real_deadline() {
    let now = Instant::now();
    let retry = now + Duration::from_secs(1);
    assert_eq!(maintenance_deadline(None, None, 500, now), None);
    assert!(maintenance_timer(None).now_or_never().is_none());
    assert_eq!(
        maintenance_deadline(None, Some(retry), 500, now),
        Some(retry)
    );
    assert_eq!(
        maintenance_deadline(Some(2_500), Some(retry), 500, now),
        Some(retry)
    );
    assert_eq!(
        maintenance_deadline(Some(750), Some(retry), 500, now),
        Some(now + Duration::from_millis(250))
    );
    assert_eq!(maintenance_deadline(Some(499), None, 500, now), Some(now));
}

#[tokio::test]
async fn empty_directory_resumes_input_when_output_drains() {
    let (config, mut listeners) = listening_roster(4, 2).await;
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let clock = Arc::new(Clock(Mutex::new((now_ms().unwrap(), Instant::now()))));
    let origin = test_peer(&config, 1, &base.join("idle"), &clock);
    let (output, mut replies) = mpsc::channel(2);
    send(&output, json!("first")).unwrap();
    let mut writer = tokio::spawn(std::future::pending());
    let mut input = b"{}\n".as_slice();
    {
        let task = run_loop(
            &mut input,
            listeners.remove(0),
            origin,
            &output,
            &mut writer,
        );
        tokio::pin!(task);
        assert!(task.as_mut().now_or_never().is_none());
        let drain = async {
            assert_eq!(replies.recv().await.unwrap(), json!("first"));
            assert_eq!(replies.recv().await.unwrap()["status"], "refused");
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(biased; task, drain)
        })
        .await
        .expect("output capacity must wake the input loop");
        result.unwrap();
    }
    writer.abort();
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
    assert_eq!(store.next_sweep(), None);
    assert_eq!(store.next_revision(&hub(1)).unwrap(), 3);
    assert!(store.replica(&hub(1), 102).is_none());
    assert_eq!(store.accept(old, old_floor, true, 102), Err(INVALID));
    assert_eq!(
        store.accept(equivocation, other_floor, true, 102),
        Err(INVALID)
    );
    store.accept(new, new_floor, true, 102).unwrap();
    assert!(store.replica(&hub(1), 102).is_some());
    assert_eq!(store.next_sweep(), Some(1_100));
    let other = record::Signed::issue(&self::roster(&config, 2), &key(2), 1, endpoint("d"), 3, 100)
        .unwrap();
    let other_floor = other.verify(&roster, 102).unwrap();
    store.accept(other, other_floor, true, 102).unwrap();
    store.sweep(1_099);
    assert_eq!(store.next_sweep(), Some(1_100));
    store.sweep(1_100);
    assert!(store.replica(&hub(1), 1_100).is_none());
    assert_eq!(store.next_sweep(), Some(3_100));
    store.sweep(3_100);
    assert_eq!(store.next_sweep(), None);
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

fn test_peer(config: &Value, own: u8, profile: &Path, clock: &Arc<Clock>) -> Network {
    crate::identity::init(profile).unwrap();
    let roster = Rc::new(roster(config, own));
    Network {
        store: Rc::new(RefCell::new(Store::new(
            Replay::open(profile, &roster).unwrap(),
        ))),
        roster,
        key: Rc::new(key(own)),
        clock: clock.clone(),
    }
}

async fn accept_one(listener: &TcpListener) -> TcpStream {
    tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .expect("expected a dial to a designated replica")
        .unwrap()
        .0
}

async fn listening_roster(size: usize, replicas: usize) -> (Value, Vec<TcpListener>) {
    let mut config = configuration(&fixture(), replicas, replicas);
    let members = config["members"].as_array_mut().unwrap();
    members.truncate(size);
    let mut listeners = Vec::new();
    for member in members {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        member["address"] = json!(listener.local_addr().unwrap().to_string());
        listeners.push(listener);
    }
    (config, listeners)
}

#[tokio::test]
async fn lost_authenticated_put_reply_retries_only_uncertain_replica() {
    let (config, listeners) = listening_roster(4, 2).await;
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let clock = Arc::new(Clock(Mutex::new((now_ms().unwrap(), Instant::now()))));
    let origin = test_peer(&config, 1, &base.join("origin"), &clock);
    let subject = &origin.roster.local;
    let targets = origin.roster.replicas(subject);
    let known_id = u8::from_str_radix(&targets[0], 16).unwrap();
    let uncertain_id = u8::from_str_radix(&targets[1], 16).unwrap();
    let known = test_peer(&config, known_id, &base.join("known"), &clock);
    let uncertain_profile = base.join("uncertain");
    let uncertain = test_peer(&config, uncertain_id, &uncertain_profile, &clock);
    let known_listener = &listeners[usize::from(known_id - 1)];
    let uncertain_listener = &listeners[usize::from(uncertain_id - 1)];

    let mut writer = Writer::default();
    writer.start(&origin, 1, endpoint("a"), 60).unwrap();
    let drop_reply = async {
        rpc::serve_with_reply(
            accept_one(uncertain_listener).await,
            uncertain.key.clone(),
            uncertain.roster.clone(),
            uncertain.store.clone(),
            clock.clone(),
            |reply| {
                assert!(matches!(reply, Reply::Stored { .. }));
                None
            },
        )
        .await;
    };
    let serve_known = async { known.accept(accept_one(known_listener).await).await };
    let (publication, (), ()) =
        tokio::join!(writer.jobs.select_next_some(), serve_known, drop_reply);
    let (record, (floor, replies)) = &publication;
    assert!(replies[1].1.is_err());
    let expected = serde_json::to_vec(record).unwrap();
    let floor = floor.clone();
    let (output, mut receipts) = mpsc::channel(2);
    writer.complete(&origin, publication, &output).unwrap();
    let receipt = receipts.try_recv().unwrap();
    assert_eq!(receipt["id"], 1);
    assert_eq!(receipt["status"], "unconfirmed");
    assert_eq!(receipt["targets"], json!(targets));
    assert_eq!(receipt["acked"], 1);
    assert_eq!(receipt["acked_hubs"], json!([targets[0]]));

    // Read through a fresh pinned GET before any retry, and check the durable floor.
    let get = Request::Get {
        hub_id: subject.clone(),
        peer_id: origin.key.public().to_peer_id(),
    };
    let read_back = || async {
        let call = rpc::call(
            &origin.roster.members[&targets[1]],
            &origin.key,
            &origin.roster.scope,
            get.clone(),
            &clock,
        );
        let serve = async { uncertain.accept(accept_one(uncertain_listener).await).await };
        let (reply, ()) = tokio::join!(call, serve);
        let Reply::Read { record: Some(copy) } = reply.unwrap() else {
            panic!("expected the admitted live copy");
        };
        assert_eq!(serde_json::to_vec(&copy).unwrap(), expected);
    };
    read_back().await;
    let checkpoint = uncertain_profile.join(format!("directory-v2-{}.json", origin.roster.group));
    let before = std::fs::read(&checkpoint).unwrap();
    let state: Value = serde_json::from_slice(&before).unwrap();
    assert_eq!(state["floors"].as_object().unwrap().len(), 1);
    assert_eq!(state["floors"][subject.as_str()], json!(floor));

    let due = writer.next_retry().unwrap();
    writer
        .tick(&origin, due - Duration::from_millis(1))
        .unwrap();
    assert!(writer.repairs.is_empty());
    writer.tick(&origin, due).unwrap();
    assert_eq!(writer.next_retry(), None);
    let serve_uncertain = async { uncertain.accept(accept_one(uncertain_listener).await).await };
    let (repair, ()) = tokio::join!(writer.repairs.select_next_some(), serve_uncertain);
    assert_eq!(repair.1.len(), 1);
    assert_eq!(repair.1[0].0, targets[1]);
    assert!(matches!(&repair.1[0].1, Ok(Reply::Stored { floor: got }) if *got == floor));
    writer.repaired(repair);
    assert_eq!(writer.next_retry(), None);
    writer
        .tick(&origin, Instant::now() + Duration::from_secs(30))
        .unwrap();
    assert!(writer.repairs.is_empty());
    assert!(receipts.try_recv().is_err());
    read_back().await;
    assert_eq!(std::fs::read(checkpoint).unwrap(), before);
    for listener in &listeners {
        assert!(
            listener.accept().now_or_never().is_none(),
            "unexpected extra dial"
        );
    }
}

#[tokio::test]
async fn cancelling_the_last_waiter_aborts_the_read_before_an_empty_retry() {
    let (config, listeners) = listening_roster(2, 1).await;
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let clock = Arc::new(Clock(Mutex::new((now_ms().unwrap(), Instant::now()))));
    let origin = test_peer(&config, 1, &base.join("origin"), &clock);
    let replica = test_peer(&config, 2, &base.join("replica"), &clock);
    let pin = origin.key.public().to_peer_id();
    let subject = &origin.roster.local;
    let listener = &listeners[1];
    let mut readers = Readers::default();
    readers
        .start(&origin, 1, subject.clone(), pin, ReadKind::Lookup)
        .unwrap();
    let stalled = tokio::select! {
        socket = accept_one(listener) => socket,
        _ = readers.jobs.select_next_some() => panic!("read ended before cancellation"),
    };
    readers.cancel(1).unwrap();
    // The peer has not sent a response. The next poll must drop the batch on cancellation.
    assert!(matches!(
        readers.jobs.next().now_or_never(),
        Some(Some(None))
    ));
    drop(stalled);

    readers
        .start(&origin, 2, subject.clone(), pin, ReadKind::Lookup)
        .unwrap();
    let serve = async { replica.accept(accept_one(listener).await).await };
    let (finished, ()) = tokio::join!(readers.jobs.select_next_some(), serve);
    let (output, mut receipts) = mpsc::channel(2);
    readers.complete(&origin, finished, &output).unwrap();
    let result = receipts.try_recv().unwrap();
    assert_eq!(result["id"], 2);
    assert_eq!(result["status"], "missing");
    assert_eq!(result["coverage"], "complete");
    assert_eq!(result["responses"], 1);
    assert!(result.get("contact").is_none());
    assert!(
        origin
            .store
            .borrow()
            .live(subject, clock.now().unwrap())
            .is_none()
    );
    assert!(
        replica
            .store
            .borrow()
            .live(subject, clock.now().unwrap())
            .is_none()
    );
    assert!(receipts.try_recv().is_err());
}
