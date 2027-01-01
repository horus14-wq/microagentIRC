//! Optional openings through the real controller, with disposable private keys.

use libp2p_core::muxing::StreamMuxerExt;
use tokio_util::compat::TokioAsyncReadCompatExt;

use super::*;
use crate::{direct, identity, paths};

const ID: &str = "11111111111111111111111111111111";
const HUB: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

struct Fixture {
    hub: Hub,
    listener: TcpListener,
    proxy: TcpListener,
    receiver: Keypair,
    route: Route,
}

async fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let profile = root.join("caller");
    let remote = root.join("receiver");
    let key = identity::init(&profile).unwrap();
    let own = key.public().to_peer_id();
    let receiver = identity::init(&remote).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let request = json!({
        "hub_id": HUB, "recipient_peer": own,
        "address": listener.local_addr().unwrap(), "lifetime_secs": 120
    });
    let response = direct::issue(&remote, format!("{request}\n").as_bytes()).unwrap();
    let offer = serde_json::from_str::<Value>(&response).unwrap();
    let pin = receiver.public().to_peer_id();
    let pair = json!({"hub_id":HUB,"peer_id":pin,"generation":7});
    let file = json!({"version":1,"direct":{"peers":[{"pair":pair,"accept":false,"offer":offer}]}});
    paths::store(&profile, file.to_string().as_bytes()).unwrap();
    let router = Router::load(&profile, &profile.join("paths.json"), own).unwrap();
    let mut hub = Hub::new(key, proxy.local_addr().unwrap(), Some(router));
    let route = Route {
        hub: HUB.into(),
        peer: pin.to_string(),
        generation: 7,
        onion: format!("{}.onion:4278", "a".repeat(56)),
    };
    hub.replace(vec![route.clone()]).unwrap();
    assert!(hub.open(ID.into(), HUB.into(), 7, false).unwrap().is_none());
    Fixture {
        hub,
        listener,
        proxy,
        receiver,
        route,
    }
}

#[tokio::test]
async fn stalled_handshake_uses_only_the_optional_open_budget() {
    let Fixture {
        mut hub,
        listener,
        proxy,
        ..
    } = fixture().await;
    let (_stalled, _) = tokio::select! {
        socket = listener.accept() => socket.unwrap(),
        event = hub.progress() => panic!("unexpected event {event:?}"),
    };
    // Keep the accepted TCP link open but never respond to multistream-select.
    tokio::time::pause();
    tokio::time::advance(ALTERNATE_OPEN).await;
    tokio::time::resume();
    let (fallback, _) = tokio::select! {
        socket = proxy.accept() => socket.unwrap(),
        event = hub.progress() => panic!("unexpected event {event:?}"),
        _ = tokio::time::sleep(IO) => panic!("did not attempt Tor within the opening"),
    };
    drop(fallback);
    let failed = hub.progress().await.unwrap().unwrap();
    assert_eq!(failed["result"], "unavailable");
    assert_eq!(failed["id"], ID);
    assert!(hub.jobs.is_empty());
}

#[tokio::test]
async fn disjoint_versions_on_an_authenticated_optional_path_pause_the_pair() {
    let Fixture {
        mut hub,
        listener,
        receiver,
        proxy,
        ..
    } = fixture().await;
    let pin = hub.key.public().to_peer_id();
    let remote = async {
        let (socket, _) = listener.accept().await.unwrap();
        let mut connection = transport::authenticate(socket, &receiver, pin, Role::Accept)
            .await
            .unwrap();
        let mut stream = poll_fn(|cx| connection.poll_inbound_unpin(cx))
            .await
            .unwrap();
        let selection = dm::select(&mut stream, Role::Accept, &["/other/version"]);
        assert!(transport::drive(&mut connection, selection).await.is_err());
    };
    let controller = async {
        let event = hub.progress().await.unwrap().unwrap();
        assert_eq!(event["result"], "incompatible");
        assert_eq!(event["id"], ID);
    };
    tokio::select! {
        _ = async { tokio::join!(remote, controller); } => {}
        _ = proxy.accept() => panic!("tried Tor after authenticated rejection"),
        _ = tokio::time::sleep(IO) => panic!("unbounded negotiation"),
    }
}

#[tokio::test]
async fn cancelling_after_body_prefers_tor_only_for_the_same_generation() {
    let Fixture {
        mut hub,
        listener,
        receiver,
        mut route,
        ..
    } = fixture().await;
    let pin = hub.key.public().to_peer_id();
    let (observed, body) = oneshot::channel();
    let remote = async {
        let (socket, _) = listener.accept().await.unwrap();
        let connection = transport::authenticate(socket, &receiver, pin, Role::Accept)
            .await
            .unwrap();
        dm::transaction(connection, Role::Accept, |_, mut stream| async move {
            observed.send(dm::read(&mut stream).await?).unwrap();
            std::future::pending::<Outcome<()>>().await
        })
        .await
    };
    let controller = async {
        assert_eq!(hub.progress().await.unwrap().unwrap()["op"], "opened");
        hub.command(Command::Send {
            id: ID.into(),
            wire: "abcd".into(),
        })
        .unwrap();
        tokio::select! {
            value = body => assert_eq!(value.unwrap(), [0xab, 0xcd]),
            event = hub.progress() => panic!("unexpected early receipt {event:?}"),
        }
        hub.command(Command::Cancel { id: ID.into() }).unwrap();
        assert!(hub.jobs.is_empty());
        assert_eq!(hub.dm_slots.available_permits(), CAP);
        hub.replace(vec![route.clone()]).unwrap();
        assert!(hub.pairs[0].tor_until.get().unwrap() > Instant::now());
        route.generation += 1;
        hub.replace(vec![route]).unwrap();
        assert!(hub.pairs[0].tor_until.get().is_none());
        assert!(
            hub.paths
                .as_ref()
                .unwrap()
                .target(hub.pairs[0].pin)
                .is_none()
        );
    };
    tokio::select! {
        _ = controller => {}
        outcome = remote => panic!("unexpected early disconnect {outcome:?}"),
        _ = tokio::time::sleep(IO) => panic!("body not transmitted"),
    }
}

#[tokio::test]
async fn optional_links_cannot_spend_the_spoke_reserve_or_activate_machines() {
    let machine = Keypair::generate_ed25519();
    let peer = machine.public().to_peer_id();
    let mut hub = Hub::new(
        Keypair::generate_ed25519(),
        "127.0.0.1:1".parse().unwrap(),
        None,
    );
    hub.machines(vec![Machine {
        peer: peer.to_string(),
        generation: 1,
    }])
    .unwrap();
    let pin = hub.key.public().to_peer_id();
    let (dial, accept) = tokio::io::duplex(8192);
    hub.accept_stream(Box::new(accept.compat()), Admission::Pinned(peer));
    let (connection, event) = tokio::join!(
        transport::pinned(Box::new(dial.compat()), &machine, Role::Dial, |id| id
            == pin),
        hub.progress(),
    );
    assert!(connection.is_err());
    assert!(event.unwrap().is_none() && hub.jobs.is_empty());
    assert_eq!(hub.machine_slots.available_permits(), CAP);
    for _ in 0..HANDSHAKES {
        let (_, socket) = tokio::io::duplex(8);
        hub.accept_stream(Box::new(socket.compat()), Admission::Pinned(peer));
    }
    assert_eq!(hub.jobs.len(), HANDSHAKES / 2);
    for _ in 0..HANDSHAKES {
        let (_, socket) = tokio::io::duplex(8);
        hub.accept_stream(Box::new(socket.compat()), Admission::Tor);
    }
    assert_eq!(hub.jobs.len(), HANDSHAKES);
}
