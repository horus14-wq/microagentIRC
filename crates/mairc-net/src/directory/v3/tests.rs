//! Dynamic directory configuration, routing and recovery fixtures.

mod scale;

use std::net::SocketAddr;

use super::*;
use auth::{Access, Member, Scope};
use store::Admission;

const VECTOR: &str = include_str!("../../../../../testdata/vectors/federation/directory-v3.json");

fn keys(n: u32) -> Keypair {
    let mut seed = [0; 32];
    seed[..4].copy_from_slice(&n.to_be_bytes());
    Keypair::ed25519_from_bytes(seed).unwrap()
}

fn peer(n: u32) -> PeerId {
    keys(n).public().to_peer_id()
}

fn fixture() -> Value {
    serde_json::from_str(VECTOR).unwrap()
}

fn config(value: &Value, now: u64) -> Result<Config> {
    Config::parse(&auth::encode(value)?, peer(2), now)
}

fn member(n: u32, address: Option<SocketAddr>) -> Member {
    Member {
        peer_id: peer(n),
        address,
        grant: None,
    }
}

fn private() -> (Scope, Member, u64) {
    let row = fixture();
    let now = row["now_ms"].as_u64().unwrap();
    let config = config(&row["client_config"], now).unwrap();
    (config.scope, config.local, now)
}

fn onion(label: &str) -> Contact {
    Contact::Onion(format!("{}.onion:9451", label.repeat(56)))
}

#[test]
fn grants_routes_and_records_match_independent_vectors() {
    let row = fixture();
    let now = row["now_ms"].as_u64().unwrap();
    let config = config(&row["client_config"], now).unwrap();
    assert!(config.bind.is_none());
    assert_eq!(config.scope.id, row["scope"]);
    let request: Issue = config::parse(
        &auth::encode(&json!({
            "network":config.scope.network,"peer_id":peer(2),"lifetime_secs":3600
        }))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(request.issue(&keys(1), now).unwrap(), config.local);
    let advert = config
        .scope
        .advertise(&keys(3), &config.seeds[0], now)
        .unwrap();
    assert_eq!(json!(advert), row["seed_advert"]);
    assert!(config.scope.verify(&advert, now + 1_800_000).is_err());
    let record =
        Record::issue(&config.scope, &config.local, &keys(2), onion("a"), 60, now).unwrap();
    assert_eq!(json!(record), row["record"]);
    assert_eq!(record.digest().unwrap(), row["digest"]);
    assert_eq!(
        hex::encode(routing::record_key(&config.scope.id, peer(2))),
        row["record_key"]
    );
}

#[test]
fn private_credentials_bind_scope_role_pin_and_expiry() {
    let row = fixture();
    let now = row["now_ms"].as_u64().unwrap();
    let initial = &row["client_config"];
    assert!(config(initial, now - 1).is_err());
    assert!(config(initial, now + 3_600_000).is_err());
    for (pointer, bad) in [
        ("/access/authority", json!(peer(4))),
        ("/network", json!("bc".repeat(16))),
        ("/member/grant/body/expires_ms", json!(now + 3_700_000)),
        ("/member/peer_id", json!(peer(6))),
        ("/seeds/0/address", json!("127.0.0.1:12345")),
        ("/seeds/0/grant/signature", json!("0".repeat(128))),
        ("/role", json!("server")),
        ("/access", json!({"mode":"public"})),
        ("/seeds", json!([])),
        ("/seeds", json!([initial["seeds"][0], initial["seeds"][0]])),
    ] {
        let mut value = initial.clone();
        *value.pointer_mut(pointer).unwrap() = bad;
        assert!(config(&value, now).is_err(), "{pointer}");
    }
    let mut no_ticket = initial.clone();
    no_ticket["member"].as_object_mut().unwrap().remove("grant");
    assert!(config(&no_ticket, now).is_err());
    let mut listen = initial.clone();
    listen["listen"] = json!("127.0.0.1:18000");
    assert!(config(&listen, now).is_err());
}

#[test]
fn public_routes_refuse_local_and_reserved_destinations() {
    for addr in [
        "0.0.0.0:4500",
        "127.1.2.3:4500",
        "10.1.2.3:4500",
        "100.64.0.1:4500",
        "169.254.169.254:4500",
        "172.30.1.2:4500",
        "192.168.1.1:4500",
        "192.0.2.1:4500",
        "192.0.0.8:4500",
        "192.88.99.1:4500",
        "198.19.0.1:4500",
        "203.0.113.44:4500",
        "224.0.0.1:4500",
        "255.255.255.255:4500",
        "[::ffff:127.0.0.1]:4500",
        "[fe80::a]:4500",
        "[::1]:4500",
        "[fd00::f]:4500",
        "[ff05::a]:4500",
        "[2001:db8::1]:4500",
        "[2002::1]:4500",
        "[3fff::1]:4500",
        "[64:ff9b::1]:4500",
        "1.1.1.1:80",
    ] {
        assert!(
            !endpoint::allowed(Access::Public, addr.parse().unwrap()),
            "{addr}"
        );
    }
    for addr in ["1.1.1.1:4500", "[2606:4700:4700::1111]:4500"] {
        let addr = addr.parse().unwrap();
        assert!(endpoint::allowed(Access::Public, addr));
        assert!(!endpoint::allowed(Access::Loopback, addr));
        assert!(!endpoint::allowed(
            Access::Private { authority: peer(1) },
            addr
        ));
    }
}

#[test]
fn public_and_private_contact_types_are_disjoint() {
    let (private, alice, now) = private();
    let public = Scope::new(private.network.clone(), Access::Public).unwrap();
    let public_alice = member(2, None);
    let public_key = Contact::PublicKey("ab".repeat(32));
    assert!(Record::issue(&public, &public_alice, &keys(2), onion("a"), 60, now).is_err());
    assert!(Record::issue(&private, &alice, &keys(2), public_key.clone(), 60, now).is_err());
    let mut record = Record::issue(&public, &public_alice, &keys(2), public_key, 60, now).unwrap();
    assert!(record.validate(&private, peer(2), now).is_err());
    assert!(record.validate(&public, peer(3), now).is_err());
    assert!(record.validate(&public, peer(2), now + 60_000).is_err());
    record.body.expires_ms += 1;
    assert!(record.validate(&public, peer(2), now).is_err());
    assert!(Record::issue(&private, &alice, &keys(2), onion("a"), 60, now + 3_550_000).is_err());
}

#[test]
fn server_routes_are_bounded_ordered_and_expire() {
    let now = 1000;
    let net = Scope::new("11".repeat(16), Access::Loopback).unwrap();
    let mut table = Table::new(peer(1), net.access);
    let addr = "127.0.0.1:18335".parse().unwrap();
    table.observe(net.advertise(&keys(2), &member(2, None), now).unwrap(), now);
    assert_eq!(table.len(), 0);
    for i in 3..131 {
        table.observe(
            net.advertise(&keys(i), &member(i, Some(addr)), now)
                .unwrap(),
            now,
        );
    }
    assert!(table.len() >= routing::K && table.len() < 128);
    let target = routing::node_key(peer(3));
    let nearest = table.closest(&target, peer(1), now);
    assert_eq!(nearest.len(), routing::K);
    let order: Vec<_> = nearest
        .iter()
        .map(|a| routing::distance(&routing::node_key(a.body.member.peer_id), &target))
        .collect();
    assert!(order.is_sorted());
    let chosen = &nearest[0].body.member;
    table.failed(chosen);
    assert!(table.contains(chosen.peer_id, now));
    table.failed(chosen);
    assert!(!table.contains(chosen.peer_id, now));
    table.prune(now + 1_800_000);
    assert_eq!(table.len(), 0);
}

#[test]
fn restart_rejects_replays_after_shorter_record_expires() {
    let (scope, who, now) = private();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().canonicalize().unwrap().join("live");
    let local = crate::identity::init(&path).unwrap().public().to_peer_id();
    let mut store = Store::open(&path, &scope, local).unwrap();
    let old = Record::issue(&scope, &who, &keys(2), onion("a"), 3600, now).unwrap();
    let new = Record::issue(&scope, &who, &keys(2), onion("b"), 1, now + 1).unwrap();
    let conflict = Record::issue(&scope, &who, &keys(2), onion("c"), 1, now + 1).unwrap();
    assert_eq!(
        store.admit(old.clone(), now, true).unwrap(),
        Admission::Stored
    );
    assert_eq!(
        store.admit(new.clone(), now + 1, true).unwrap(),
        Admission::Stored
    );
    assert_eq!(
        store.admit(conflict, now + 1, true).unwrap(),
        Admission::Conflict
    );
    assert!(Store::open(&path, &scope, local).is_err());
    drop(store);
    let mut store = Store::open(&path, &scope, local).unwrap();
    assert_eq!(store.len(), 0);
    assert_eq!(store.admit(new, now + 2, true).unwrap(), Admission::Stored);
    store.sweep(now + 1001);
    assert_eq!(store.admit(old, now + 1001, true).unwrap(), Admission::Old);
    assert_eq!(store.len(), 0);
    drop(store);
    let changed = Scope::new(scope.network.clone(), Access::Public).unwrap();
    assert!(Store::open(&path, &changed, local).is_err());
    std::fs::rename(path.join("directory-v3-3.json"), path.join("saved")).unwrap();
    assert!(Store::open(&path, &scope, local).is_err());
}

#[test]
fn bounded_clock_skew_never_extends_expiry_or_membership() {
    let (scope, alice, now) = private();
    let skew = auth::SKEW_MS;
    let ad = scope.advertise(&keys(2), &alice, now + skew).unwrap();
    scope.verify(&ad, now).unwrap();
    let too_early = scope.advertise(&keys(2), &alice, now + skew + 1).unwrap();
    assert!(scope.verify(&too_early, now).is_err());
    let fast = Record::issue(&scope, &alice, &keys(2), onion("a"), 30, now + skew).unwrap();
    fast.validate(&scope, peer(2), now).unwrap();
    assert!(fast.validate(&scope, peer(2), now - 1).is_err());
    assert!(
        fast.validate(&scope, peer(2), fast.body.expires_ms)
            .is_err()
    );
    let later = Record::issue(&scope, &alice, &keys(2), onion("a"), 30, now + skew + 1).unwrap();
    assert!(later.validate(&scope, peer(2), now).is_err());
    let just_issued = Record::issue(&scope, &alice, &keys(2), onion("a"), 60, now).unwrap();
    assert!(just_issued.validate(&scope, peer(2), now - 1).is_err());
}

#[test]
fn newest_for_repair_and_read_is_order_independent() {
    use record::{Selection, newest};
    let (scope, alice, now) = private();
    let make =
        |label, when| Record::issue(&scope, &alice, &keys(2), onion(label), 2, when).unwrap();
    let first = make("a", now);
    let alternate = make("b", now);
    let last = make("c", now + 1);
    assert!(matches!(
        newest([&first, &alternate, &first], now),
        Selection::Conflict
    ));
    for order in [[&first, &alternate, &last], [&last, &first, &alternate]] {
        assert!(matches!(newest(order, now + 1), Selection::Live(r) if r == &last));
        assert!(matches!(newest(order, now + 2001), Selection::Absent));
    }
}

#[test]
fn frontier_falls_back_when_close_servers_are_down() {
    let local = peer(1);
    let addr = "127.0.0.1:18431".parse().unwrap();
    let target = routing::node_key(peer(2));
    let mut walk = search::Frontier::new(local, target);
    let mut servers: Vec<_> = (2..25).map(|n| member(n, Some(addr))).collect();
    servers.sort_by_key(|s| routing::distance(&target, &routing::node_key(s.peer_id)));
    walk.offer(member(1, Some(addr)));
    walk.offer(member(50, None));
    for s in servers.iter().rev() {
        walk.offer(s.clone());
    }
    let first = walk.batch();
    assert_eq!(first, servers[..3]);
    let mut requests = 3;
    // No response from the nearest three. A repeated referral must not
    // take up another query, and the nearest live K must still be found.
    loop {
        walk.offer(first[0].clone());
        let batch = walk.batch();
        if batch.is_empty() {
            break;
        }
        assert!(batch.len() <= 3);
        requests += batch.len();
        for server in batch {
            walk.answered(server);
        }
    }
    assert!(requests <= 3 + routing::K + 2);
    assert_eq!(walk.nearest(), servers[3..3 + routing::K]);
    let mut dead = search::Frontier::new(local, target);
    for i in 2..60 {
        dead.offer(member(i, Some(addr)));
    }
    let mut requests = 0;
    loop {
        let batch = dead.batch();
        if batch.is_empty() {
            break;
        }
        requests += batch.len();
    }
    assert_eq!(requests, 32);
}

#[test]
fn public_prefix_budget_counts_only_servers_in_the_same_bucket() {
    let net = Scope::new("11".repeat(16), Access::Public).unwrap();
    let now = 10_000;
    let mut table = Table::new(peer(1), net.access);
    let present = routing::node_key(peer(1))[0] >> 7;
    let mut seen = 0;
    for i in 2..100 {
        if routing::node_key(peer(i))[0] >> 7 == present {
            continue;
        }
        let addr = format!("1.1.1.{i}:4500").parse().unwrap();
        table.observe(
            net.advertise(&keys(i), &member(i, Some(addr)), now)
                .unwrap(),
            now,
        );
        seen += 1;
        if seen == 6 {
            break;
        }
    }
    assert_eq!(seen, 6);
    assert_eq!(table.len(), 2);
    let rotated = table.refresh_target(0, [0; 32]);
    assert_ne!(rotated[0] >> 7, present);
}

#[test]
fn nostr_bootstrap_is_public_only_bounded_and_expires_between_walks() {
    // Shared with discovery. This test parses projected data and never dials.
    let wire: Value = serde_json::from_str(include_str!(
        "../../../../../testdata/vectors/federation/nostr/seed.json"
    ))
    .unwrap();
    let listing: Value = serde_json::from_str(wire["content"].as_str().unwrap()).unwrap();
    let seed = &listing["introduction"]["value"];
    let seconds = listing["expires_at"].as_u64().unwrap();
    let now = seconds * 1000 - 1;
    let imported = json!({"seed":seed,"expires_at":seconds});
    let input = json!({
        "version":3, "network":seed["network"], "access":{"mode":"public"},
        "role":"client","member":{"peer_id":peer(2)}, "seeds":[], "nostr_seeds":[imported]
    });
    let public = config(&input, now).unwrap();
    let hint = public.bootstrap(now).next().unwrap();
    assert_eq!(json!(hint.peer_id), seed["peer_id"]);
    assert_eq!(json!(hint.address), seed["address"]);
    assert!(hint.grant.is_none());
    assert!(public.bootstrap(now + 1).next().is_none());
    assert!(config(&input, now + 1).is_err());
    for (field, bad) in [
        ("/access", json!({"mode":"loopback"})),
        ("/network", json!("b1".repeat(16))),
        ("/nostr_seeds/0/expires_at", json!(seconds + 86_400)),
        ("/nostr_seeds/0/seed/address", json!("127.0.0.1:4500")),
        ("/nostr_seeds/0/seed/peer_id", json!(peer(2))),
        ("/seeds", json!([hint])),
        ("/nostr_seeds", json!([imported, imported])),
        ("/nostr_seeds", json!([])),
    ] {
        let mut bad_input = input.clone();
        *bad_input.pointer_mut(field).unwrap() = bad;
        assert!(config(&bad_input, now).is_err(), "{field}");
    }
    let mut private = fixture()["client_config"].clone();
    let private_now = fixture()["now_ms"].as_u64().unwrap();
    private["nostr_seeds"] = json!([imported]);
    private["nostr_seeds"][0]["seed"]["network"] = private["network"].clone();
    private["nostr_seeds"][0]["expires_at"] = json!(private_now / 1000 + 600);
    assert!(config(&private, private_now).is_err());
}

#[tokio::test]
async fn selected_public_seed_is_pinned_over_noise_before_use() {
    // Use the same public reference as the independent signed Nostr fixture.
    // The connector can only open the test listener, even for the wrong pin.
    let wire: Value = serde_json::from_str(include_str!(
        "../../../../../testdata/vectors/federation/nostr/seed.json"
    ))
    .unwrap();
    let listing: Value = serde_json::from_str(wire["content"].as_str().unwrap()).unwrap();
    let seed = &listing["introduction"]["value"];
    let now = now_ms().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bind = listener.local_addr().unwrap();
    let address: SocketAddr = serde_json::from_value(seed["address"].clone()).unwrap();
    let profile = tempfile::tempdir().unwrap();
    let node = |id, input: Value| {
        let config = Config::parse(&auth::encode(&input).unwrap(), peer(id), now).unwrap();
        let path = profile
            .path()
            .canonicalize()
            .unwrap()
            .join(format!("server-{id}"));
        crate::identity::init(&path).unwrap();
        Node::new(&path, keys(id), config).unwrap()
    };
    let client = node(
        2,
        json!({
            "version":3,"network":seed["network"],"access":{"mode":"public"},
            "role":"client","member":member(2,None),"seeds":[],
            "nostr_seeds":[{"seed":seed,"expires_at":now/1000+60}]
        }),
    );
    let target = client.config.bootstrap(now).next().unwrap();
    assert_eq!(target.peer_id, peer(3));
    for id in [4, 3] {
        let server = node(
            id,
            json!({
                "version":3,"network":seed["network"],"access":{"mode":"public"},
                "role":"server","member":member(id,Some(address)),"seeds":[],"listen":bind
            }),
        );
        let accept = async {
            let (socket, source) = listener.accept().await.unwrap();
            server.serve(socket, source).await;
        };
        let request = client.exchange(&target, rpc::Request::Ping, |remote| {
            assert_eq!(remote, address);
            tokio::net::TcpStream::connect(bind)
        });
        let (reply, ()) = timeout(Duration::from_secs(8), async {
            tokio::join!(request, accept)
        })
        .await
        .unwrap();
        if id == 3 {
            assert!(matches!(reply, Ok(rpc::Reply::Alive)));
            assert!(client.routes.borrow().contains(peer(3), now));
        } else {
            assert!(reply.is_err());
            assert_eq!(client.routes.borrow().len(), 0);
        }
    }
}
