//! Consent, resource limits, path selection and an isolated DCUtR negotiation.

use super::*;
use libp2p::core::{ConnectedPoint, Endpoint as Role};
use libp2p::swarm::{ConnectionId, behaviour::ConnectionEstablished};

fn local(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

fn config(relay_id: PeerId, address: SocketAddr, peer_id: PeerId) -> Config {
    Config {
        relay_id,
        address,
        peers: vec![Peer {
            pair: Approval {
                hub_id: "a".repeat(32),
                peer_id,
                generation: 1,
            },
            dcutr: None,
        }],
    }
}

#[tokio::test]
async fn service_requires_one_complete_private_configuration_line() {
    let a = PeerId::random();
    let b = PeerId::random();
    let valid = serde_json::json!({ "listen": "127.0.0.1:0", "peers": [a, b] });
    let line = format!("{valid}\n");
    let cfg = read_service(&mut line.as_bytes()).await.unwrap();
    assert_eq!(cfg.peers, [a, b]);
    for frame in [
        valid.to_string(),
        format!("[\"127.0.0.1:0\",[\"{a}\",\"{b}\"]]\n"),
        format!("{valid}{}\n", " ".repeat(2048)),
        format!("{{\"listen\":\"127.0.0.1:0\",\"peers\":[\"{a}\"],\"log\":true}}\n"),
    ] {
        assert_eq!(
            read_service(&mut frame.as_bytes()).await.err(),
            Some(INVALID)
        );
    }
    let key = Keypair::generate_ed25519();
    for peers in [[a, a], [a, key.public().to_peer_id()]] {
        assert_eq!(
            forwarder(
                key.clone(),
                Service {
                    listen: local(0),
                    peers
                }
            )
            .err(),
            Some(INVALID)
        );
    }
}

#[tokio::test]
async fn relay_only_has_no_direct_listener_or_dcutr_protocol() {
    let key = Keypair::generate_ed25519();
    let own = key.public().to_peer_id();
    let peer = PeerId::random();
    let mut cfg = config(PeerId::random(), local(4555), peer);
    let mut swarm = endpoint(key, &cfg, mpsc::channel(1).0).unwrap();
    assert!(!swarm.behaviour().punch.is_enabled());
    assert_eq!(swarm.listeners().count(), 0);
    let streams = &mut swarm.behaviour_mut().streams;
    let id = ConnectionId::new_unchecked(1);
    assert!(
        streams
            .handle_pending_inbound_connection(id, &address(local(1)), &address(local(2)))
            .is_err()
    );
    assert!(
        streams
            .handle_pending_outbound_connection(id, Some(peer), &[address(local(2))], Role::Dialer)
            .is_err()
    );

    assert!(cfg.validate(peer).is_err());
    assert!(cfg.validate(cfg.relay_id).is_err());
    cfg.peers[0].pair.peer_id = cfg.relay_id;
    assert!(cfg.validate(own).is_err());
    cfg.peers.clear();
    assert!(cfg.validate(own).is_err());
}

#[test]
fn relay_and_upgrade_require_unambiguous_unicast_addresses() {
    let own = PeerId::random();
    for invalid in [
        "127.0.0.1:0",
        "255.255.255.255:80",
        "[::ffff:127.0.0.1]:80",
        "[fe80::1]:80",
    ] {
        let addr = invalid.parse().unwrap();
        let mut cfg = config(PeerId::random(), addr, PeerId::random());
        assert!(cfg.validate(own).is_err());
        cfg.address = local(4555);
        cfg.peers[0].dcutr = Some(Direct {
            listen: local(4556),
            advertise: local(4556),
            remote: addr,
        });
        assert!(cfg.validate(own).is_err());
    }
}

#[tokio::test]
async fn occupied_direct_listener_leaves_relay_only_operation() {
    let held = std::net::TcpListener::bind(local(0)).unwrap();
    let listen = held.local_addr().unwrap();
    let mut cfg = config(PeerId::random(), local(4555), PeerId::random());
    cfg.peers[0].dcutr = Some(Direct {
        listen,
        advertise: listen,
        remote: local(2),
    });
    let swarm = endpoint(Keypair::generate_ed25519(), &cfg, mpsc::channel(1).0).unwrap();
    assert!(!swarm.behaviour().punch.is_enabled());
}

#[test]
fn direct_dial_requires_live_circuit_and_exactly_one_pinned_candidate() {
    let peer = PeerId::random();
    let mut cfg = config(PeerId::random(), local(4555), peer);
    cfg.peers[0].dcutr = Some(Direct {
        listen: local(1),
        advertise: local(1),
        remote: local(2),
    });
    let mut streams = Streams::new(&cfg, mpsc::channel(1).0);
    let circuit = ConnectionId::new_unchecked(1);
    let direct = ConnectionId::new_unchecked(2);
    let accepted = |streams: &mut Streams, addresses: &[Multiaddr]| {
        streams
            .handle_pending_outbound_connection(direct, Some(peer), addresses, Role::Dialer)
            .is_ok()
    };
    let expected = address(local(2)).with(Protocol::P2p(peer));
    let extra = address(local(3)).with(Protocol::P2p(peer));
    assert!(!accepted(&mut streams, std::slice::from_ref(&expected)));
    let connected = |streams: &mut Streams, connection_id, local_addr| {
        streams.on_swarm_event(FromSwarm::ConnectionEstablished(ConnectionEstablished {
            peer_id: peer,
            connection_id,
            endpoint: &ConnectedPoint::Listener {
                local_addr,
                send_back_addr: address(local(2)),
            },
            failed_addresses: &[],
            other_established: 0,
        }));
    };
    connected(&mut streams, circuit, cfg.reservation());
    assert_eq!(streams.preferred(), Some(circuit));
    assert!(accepted(&mut streams, std::slice::from_ref(&expected)));
    assert!(!accepted(&mut streams, std::slice::from_ref(&extra)));
    assert!(!accepted(&mut streams, &[expected, extra]));
    connected(&mut streams, direct, address(local(1)));
    assert_eq!(streams.preferred(), Some(direct));
}

#[tokio::test]
async fn two_consents_negotiate_dcutr_on_a_real_circuit() {
    timeout(Duration::from_secs(15), negotiate())
        .await
        .expect("loopback DCUtR attempt");
}

async fn negotiate() {
    let left = Keypair::generate_ed25519();
    let right = Keypair::generate_ed25519();
    let peers = [left.public().to_peer_id(), right.public().to_peer_id()];
    let mut service = forwarder(
        Keypair::generate_ed25519(),
        Service {
            listen: local(0),
            peers,
        },
    )
    .unwrap();
    let relay = *service.local_peer_id();
    let bound = loop {
        if let SwarmEvent::NewListenAddr { address, .. } = service.select_next_some().await {
            let Some(Protocol::Tcp(port)) = address.iter().last() else {
                panic!("TCP listener")
            };
            service.add_external_address(address);
            break local(port);
        }
    };
    assert_eq!(budget().max_circuits, 2);
    assert_eq!(budget().max_circuit_bytes, 1 << 20);
    assert_eq!(budget().max_circuit_duration, Duration::from_secs(120));
    let allowed = service.behaviour().allowed.allowed_peers();
    assert_eq!(allowed.len(), 2);
    assert!(peers.iter().all(|p| allowed.contains(p)));

    // A separate TCP listener witnesses the actual negotiated dial. This does
    // not assume the test host supports simultaneous open or a particular NAT.
    let witness = tokio::net::TcpListener::bind(local(0)).await.unwrap();
    let target = witness.local_addr().unwrap();
    let a = std::net::TcpListener::bind(local(0)).unwrap();
    let b = std::net::TcpListener::bind(local(0)).unwrap();
    let (addr_a, addr_b) = (a.local_addr().unwrap(), b.local_addr().unwrap());
    drop((a, b));
    let mut src = config(relay, bound, peers[1]);
    let mut dst = config(relay, bound, peers[0]);
    src.peers[0].dcutr = Some(Direct {
        listen: addr_a,
        advertise: addr_a,
        remote: target,
    });
    dst.peers[0].dcutr = Some(Direct {
        listen: addr_b,
        advertise: target,
        remote: addr_a,
    });

    let (incoming, mut received) = mpsc::channel(1);
    let mut receiver = endpoint(right, &dst, incoming).unwrap();
    receiver.listen_on(dst.reservation()).unwrap();
    loop {
        tokio::select! {
            _ = service.select_next_some() => {}
            event = receiver.select_next_some() => {
                if matches!(event, SwarmEvent::Behaviour(EndpointEvent::Relay(relay::client::Event::ReservationReqAccepted { .. }))) {
                    break;
                }
            }
        }
    }
    let (tx, rx) = mpsc::channel(1);
    let (reply, result) = oneshot::channel();
    tx.send(Dial {
        peer: peers[1],
        reply,
    })
    .await
    .unwrap();
    let sender = run(src, PathBuf::new(), left, rx, mpsc::channel(1).0);
    let exercise = async {
        use futures_util::io::{AsyncReadExt as _, AsyncWriteExt as _};

        // Reject the attempted direct connection. The original stream must
        // remain usable, with the relay's forwarding budget still in force.
        let (socket, remote) = witness.accept().await.unwrap();
        assert!(remote.ip().is_loopback());
        drop(socket);
        let mut writer = result.await.unwrap();
        let mut input = received.recv().await.unwrap();
        assert_eq!(input.peer, peers[0]);
        writer.write_all(b"live").await.unwrap();
        writer.flush().await.unwrap();
        let mut first = [0; 4];
        input.socket.read_exact(&mut first).await.unwrap();
        assert_eq!(&first, b"live");

        let bytes = vec![0u8; 2 << 20];
        let mut copied = Vec::new();
        let _ = tokio::join!(
            async {
                let _ = writer.write_all(&bytes).await;
                let _ = writer.close().await;
            },
            input.socket.read_to_end(&mut copied),
        );
        assert!(copied.len() < (1 << 20) + (32 << 10));
    };
    tokio::pin!(sender, exercise);
    loop {
        tokio::select! {
            _ = service.select_next_some() => {}
            _ = receiver.select_next_some() => {}
            _ = &mut sender => panic!("sender stopped"),
            _ = &mut exercise => break,
        }
    }
}
