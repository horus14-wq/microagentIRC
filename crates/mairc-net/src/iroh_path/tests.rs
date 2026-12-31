//! Offline checks for explicit addresses, pins and profile separation.

use super::*;
use serde_json::json;

fn peer_id() -> PeerId {
    Keypair::generate_ed25519().public().to_peer_id()
}

fn fixture() -> Config {
    serde_json::from_value(json!({
        "allow_direct": true,
        "bind": "127.0.0.1:20001",
        "endpoint_id": SecretKey::generate().public(),
        "peers": [{
            "pair": {
                "hub_id": "a".repeat(32), "peer_id": peer_id(), "generation": 1
            },
            "endpoint_id": SecretKey::generate().public(),
            "direct": "127.0.0.1:20002"
        }]
    }))
    .unwrap()
}

#[test]
fn reject_missing_consent_unknown_options_and_noncanonical_pins() {
    let mut config = json!({
        "endpoint_id": SecretKey::generate().public(),
        "relay": "https://example.invalid/",
        "peers": [{
            "pair": {
                "hub_id": "a".repeat(32), "peer_id": peer_id(), "generation": 1
            },
            "endpoint_id": SecretKey::generate().public()
        }]
    });
    assert!(serde_json::from_value::<Config>(config.clone()).is_err());
    config["allow_direct"] = json!(false);
    serde_json::from_value::<Config>(config.clone()).unwrap();
    let mut discovery = config.clone();
    discovery["discover"] = json!(true);
    assert!(serde_json::from_value::<Config>(discovery).is_err());
    for pin in ["ab".repeat(31), "AB".repeat(32), "not-a-pin".to_owned()] {
        config["peers"][0]["endpoint_id"] = json!(pin);
        assert!(serde_json::from_value::<Config>(config.clone()).is_err());
    }
}

#[test]
fn require_one_distinct_endpoint_and_noise_key_per_peer() {
    let mut config = fixture();
    let own = peer_id();
    config.validate(own).unwrap();
    let mut second = fixture().peers.remove(0);
    second.pair.hub_id = "b".repeat(32);
    second.direct = "127.0.0.1:20003".parse().ok();
    config.peers.push(second);
    config.validate(own).unwrap();
    let mut duplicate = config.clone();
    duplicate.peers[1].endpoint_id = config.peers[0].endpoint_id;
    assert_eq!(duplicate.validate(own), Err(BAD));
    let mut duplicate = config.clone();
    duplicate.peers[1].direct = config.peers[0].direct;
    assert_eq!(duplicate.validate(own), Err(BAD));
    let mut duplicate = config.clone();
    duplicate.peers[1].pair.peer_id = config.peers[0].pair.peer_id;
    assert_eq!(duplicate.validate(own), Err(BAD));
    config.peers[0].endpoint_id = config.endpoint_id;
    assert_eq!(config.validate(own), Err(BAD));
    let same = Keypair::generate_ed25519();
    config.peers[0].pair.peer_id = same.public().to_peer_id();
    config.peers[0].endpoint_id = secret(same).unwrap().public();
    assert_eq!(config.validate(own), Err(BAD));
}

#[test]
fn direct_requires_consent_and_concrete_reachable_addresses() {
    let mut config = fixture();
    let own = peer_id();
    config.allow_direct = false;
    assert_eq!(config.validate(own), Err(BAD));
    config.bind = None;
    config.relay = Some("https://example.invalid/".into());
    assert_eq!(config.validate(own), Err(BAD));
    config.peers[0].direct = None;
    config.validate(own).unwrap();
    config.relay = None;
    assert_eq!(config.validate(own), Err(BAD));
    for addr in [
        "127.0.0.1:0",
        "0.0.0.0:1",
        "[::]:1",
        "224.1.1.1:1",
        "255.255.255.255:1",
        "[::1]:1",
    ] {
        let mut config = fixture();
        config.peers[0].direct = Some(addr.parse().unwrap());
        assert_eq!(config.validate(own), Err(BAD));
    }
}

#[test]
fn relay_requires_an_explicit_https_origin() {
    let mut config = fixture();
    for url in [
        "http://example.invalid/",
        "https://user@example.invalid/",
        "https://example.invalid:0/",
        "https://example.invalid/path/",
        "https://example.invalid/?x",
        "https://example.invalid/#x",
        "https://example.onion./",
        "https://example.invalid../",
        "https://0.0.0.0/",
        "https://[::]/",
        "https://[fe80::1]/",
        "https://224.1.1.1/",
    ] {
        config.relay = Some(url.into());
        assert_eq!(config.validate(peer_id()), Err(BAD));
    }
    config.relay = Some("https://example.invalid:9000/".into());
    config.validate(peer_id()).unwrap();
}

#[test]
fn admission_checks_udp_source_or_both_relay_and_endpoint_before_tls() {
    let config = fixture();
    let pin = config.peers[0].endpoint_id;
    let addr = IncomingAddr::Ip(config.peers[0].direct.unwrap());
    assert_eq!(config.source(&addr, None).unwrap().endpoint_id, pin);
    let unknown = IncomingAddr::Ip("127.0.0.1:1".parse().unwrap());
    assert!(config.source(&unknown, None).is_none());
    let relay: RelayUrl = "https://example.invalid/".parse().unwrap();
    let proxied = |endpoint_id| IncomingAddr::Relay {
        url: relay.clone(),
        endpoint_id,
    };
    assert!(config.source(&proxied(pin), None).is_none());
    assert!(config.source(&proxied(pin), Some(&relay)).is_some());
    assert!(
        config
            .source(&proxied(config.endpoint_id), Some(&relay))
            .is_none()
    );
}

#[cfg(any(unix, windows))]
#[test]
fn endpoint_key_is_persistent_and_separate_from_noise() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = tmp.path().canonicalize().unwrap().join("profile");
    assert!(init(&profile).is_err());
    let noise = identity::init(&profile).unwrap();
    let id = init(&profile).unwrap();
    assert_eq!(id.len(), 64);
    assert_eq!(init(&profile).unwrap(), id);
    assert_ne!(secret(noise).unwrap().public().to_string(), id);
    let key = identity::load(&profile.join("iroh")).unwrap();
    assert_eq!(secret(key).unwrap().public().to_string(), id);
}

#[tokio::test]
async fn relay_only_endpoint_has_no_ip_transports() {
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    let relay = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config = fixture();
    let key = SecretKey::generate();
    config.endpoint_id = key.public();
    config.allow_direct = false;
    config.bind = None;
    config.peers[0].direct = None;
    config.relay = Some(format!("https://{}/", relay.local_addr().unwrap()));
    config.validate(peer_id()).unwrap();
    let url = config.relay_url().unwrap();
    assert!(
        config
            .endpoint(SecretKey::generate(), url.as_ref())
            .await
            .is_err()
    );
    let endpoint = config.endpoint(key, url.as_ref()).await.unwrap();
    assert!(endpoint.address_lookup().unwrap().is_empty());
    assert!(endpoint.bound_sockets().is_empty());
    assert!(endpoint.addr().ip_addrs().next().is_none());
    // Reach the chosen relay through TLS. No test trust roots or certificate
    // bypasses are installed, so stop at the client handshake record.
    timeout(HANDSHAKE, async {
        let (mut attempt, source) = relay.accept().await.unwrap();
        assert!(source.ip().is_loopback());
        let mut record = [0; 2];
        attempt.read_exact(&mut record).await.unwrap();
        assert_eq!(record, [0x16, 0x03]);
    })
    .await
    .unwrap();
    endpoint.close().await;
}

async fn loopback() -> Endpoint {
    let mut config = fixture();
    let key = SecretKey::generate();
    config.endpoint_id = key.public();
    // Test-only ephemeral bind. Operator configuration requires a known port.
    config.bind = Some("127.0.0.1:0".parse().unwrap());
    let endpoint = config.endpoint(key, None).await.unwrap();
    let sockets = endpoint.bound_sockets();
    assert_eq!(sockets.len(), 1);
    assert!(sockets[0].ip().is_loopback());
    assert!(endpoint.addr().relay_urls().next().is_none());
    assert!(endpoint.address_lookup().unwrap().is_empty());
    endpoint
}

#[tokio::test]
async fn withdrawn_endpoint_can_reactivate_immediately_on_the_same_port() {
    let mut config = fixture();
    let first = loopback().await;
    let key = first.secret_key().clone();
    config.endpoint_id = first.id();
    let addr = first.bound_sockets()[0];
    config.bind = Some(addr);
    drop(first);
    let next = config.endpoint(key, None).await.unwrap();
    assert_eq!(next.id(), config.endpoint_id);
    assert_eq!(next.bound_sockets(), [addr]);
    next.close().await;
}

#[tokio::test(start_paused = true)]
async fn occupied_udp_port_fails_closed_after_bounded_retries() {
    let held = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut config = fixture();
    let key = SecretKey::generate();
    config.endpoint_id = key.public();
    config.bind = Some(held.local_addr().unwrap());
    let start = tokio::time::Instant::now();
    let result = timeout(Duration::from_secs(1), config.endpoint(key, None)).await;
    assert!(matches!(result, Ok(Err(FAILED))));
    assert!(start.elapsed() >= Duration::from_millis(440));
}

#[tokio::test]
async fn direct_quic_delivers_both_halves_only_for_the_expected_endpoint() {
    use futures_util::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::oneshot;

    let left = loopback().await;
    let right = loopback().await;
    let target = EndpointAddr::new(right.id()).with_ip_addr(right.bound_sockets()[0]);
    let peer = peer_id();
    for expected in [SecretKey::generate().public(), left.id()] {
        let (reply, opened) = oneshot::channel();
        let (tx, mut incoming) = mpsc::channel(1);
        let dialer = dial(left.clone(), target.clone(), Dial { peer, reply });
        let listener = async {
            let attempt = right.accept().await.unwrap();
            accept(attempt, expected, peer, tx).await;
        };
        let transfer = async {
            if expected != left.id() {
                assert!(incoming.recv().await.is_none());
                return;
            }
            let mut client = opened.await.unwrap();
            client.write_all(b"request").await.unwrap();
            let mut accepted = incoming.recv().await.unwrap();
            assert_eq!(accepted.peer, peer);
            let mut request = [0; 7];
            accepted.socket.read_exact(&mut request).await.unwrap();
            assert_eq!(&request, b"request");
            accepted.socket.write_all(&[42; 8192]).await.unwrap();
            accepted.socket.close().await.unwrap();
            drop(accepted);
            let mut response = [0; 8192];
            client.read_exact(&mut response).await.unwrap();
            assert_eq!(response, [42; 8192]);
        };
        timeout(HANDSHAKE, async {
            tokio::join!(dialer, listener, transfer);
        })
        .await
        .unwrap();
    }
    tokio::join!(left.close(), right.close());
}
