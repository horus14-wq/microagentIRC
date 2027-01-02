//! Loopback SOCKS5, NIP-11 and WSS fixture with a fresh private test CA boundary.

use super::*;
use futures_util::{SinkExt, StreamExt};
use rustls::{
    ServerConfig,
    pki_types::{PrivateKeyDer, pem::PemObject},
};
use serde_json::Value;
use std::{process::Command, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::{
    accept_async, accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
    },
};

fn acceptor(dir: &Path) -> (TlsAcceptor, Vec<u8>) {
    let result = Command::new("openssl")
        .current_dir(dir)
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-subj",
            "/CN=relay.invalid",
            "-addext",
            "subjectAltName=DNS:relay.invalid",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-days",
            "1",
            "-keyout",
            "key.pem",
            "-outform",
            "DER",
            "-out",
            "cert.der",
        ])
        .output()
        .unwrap();
    assert!(result.status.success());
    let cert = std::fs::read(dir.join("cert.der")).unwrap();
    let key = PrivateKeyDer::from_pem_file(dir.join("key.pem")).unwrap();
    let config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.clone().into()], key)
            .unwrap();
    (TlsAcceptor::from(Arc::new(config)), cert)
}

async fn socks(listener: &TcpListener) -> TcpStream {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut greeting = [0; 3];
    stream.read_exact(&mut greeting).await.unwrap();
    assert_eq!(greeting, [5, 1, 0]);
    stream.write_all(&[5, 0]).await.unwrap();
    let mut request = [0; 5];
    stream.read_exact(&mut request).await.unwrap();
    assert_eq!(request, [5, 1, 0, 3, 13]);
    let mut host = [0; 13];
    stream.read_exact(&mut host).await.unwrap();
    assert_eq!(&host, b"relay.invalid");
    assert_eq!(stream.read_u16().await.unwrap(), 443);
    stream
        .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
        .await
        .unwrap();
    stream
}

async fn send_info(mut stream: impl AsyncRead + AsyncWrite + Unpin, expiry: bool) {
    let mut headers = Vec::new();
    while !headers.ends_with(b"\r\n\r\n") {
        assert!(headers.len() < 4096);
        headers.push(stream.read_u8().await.unwrap());
    }
    assert!(
        String::from_utf8(headers)
            .unwrap()
            .contains("application/nostr+json")
    );
    let body = if expiry {
        r#"{"supported_nips":[1,40]}"#
    } else {
        r#"{"supported_nips":[1]}"#
    };
    stream
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    stream.shutdown().await.unwrap();
}

async fn serve(listener: TcpListener, tls: TlsAcceptor, steps: &[&str]) {
    let mut stored = None;
    for step in steps {
        let stream = tls.accept(socks(&listener).await).await.unwrap();
        if step.starts_with("info") {
            send_info(stream, *step == "info").await;
            continue;
        }
        let mut ws = accept_async(stream).await.unwrap();
        let frame = ws.next().await.unwrap().unwrap();
        let request: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
        let response = match *step {
            "find" | "empty" | "auth" => {
                assert_eq!(
                    request,
                    json!(["REQ","list",{"kinds":[39762],"#d":["mairc-hub"],"limit":32}])
                );
                if *step == "find" {
                    ws.send(Message::text(
                        json!(["EVENT", "list", stored.as_ref().unwrap()]).to_string(),
                    ))
                    .await
                    .unwrap();
                }
                if *step == "auth" {
                    json!(["AUTH", "challenge"])
                } else {
                    json!(["EOSE", "list"])
                }
            }
            action => {
                assert_eq!(request[0], "EVENT");
                let event: Wire = serde_json::from_value(request[1].clone()).unwrap();
                event.verify(now().unwrap()).unwrap();
                if action == "retry" {
                    assert_eq!(stored.as_ref(), Some(&request[1]));
                }
                stored = Some(request[1].clone());
                match action {
                    "refuse" => json!(["OK", event.id, false, "rate-limited: wait"]),
                    "mismatch" => json!(["OK", "wrong", true, ""]),
                    "accept" | "retry" => json!(["OK", event.id, true, ""]),
                    _ => panic!("unexpected action"),
                }
            }
        };
        ws.send(Message::text(response.to_string())).await.unwrap();
    }
}

fn query(route: Route) -> Query {
    Query {
        browse_relays: vec!["wss://relay.invalid/".into()],
        route,
        author: None,
        label: Some("Orchard".into()),
        capability: Some(Capability::PairedDirectMessages),
    }
}

#[tokio::test]
async fn separate_installations_publish_find_retry_withdraw() {
    let publisher = home();
    let reader = home();
    let p = publisher.path().to_str().unwrap();
    let r = reader.path().to_str().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (tls, root) = acceptor(publisher.path());
    let route = Route::Fixture {
        proxy: listener.local_addr().unwrap(),
        root,
    };
    let fixture = tokio::spawn(serve(
        listener,
        tls,
        &[
            "empty",
            "info",
            "mismatch",
            "info",
            "retry",
            "find",
            "info",
            "accept",
            "find",
            "auth",
            "info-missing",
            "info",
            "refuse",
        ],
    ));
    let key = SecretKey::generate();
    let t = now().unwrap() - 10;
    let mut active = grant(&key, t, false);
    active.route = route.clone();
    find(r, query(route.clone())).await.unwrap();
    assert!(
        publish_as(p, active.clone(), credential_for(&key))
            .await
            .is_err()
    );
    publish_as(p, active.clone(), credential_for(&key))
        .await
        .unwrap();
    // The fixture now expects a browser REQ. An accepted retry must not even probe.
    publish_as(p, active.clone(), credential_for(&key))
        .await
        .unwrap();
    find(r, query(route.clone())).await.unwrap();
    let check = |expected: State| {
        Store::open(reader.path(), false)
            .unwrap()
            .update(|cache: &mut Cache| {
                assert_eq!(cache.authors.len(), 1);
                assert_eq!(
                    cache.authors[&active.author].event.verify(now()?)?.state,
                    expected
                );
                Ok(())
            })
            .unwrap()
    };
    check(State::Active);
    run(&["inspect".into(), r.into(), active.author.clone()])
        .await
        .unwrap();
    let mut withdrawal = grant(&key, t + 1, true);
    withdrawal.route = route.clone();
    publish_as(p, withdrawal, credential_for(&key))
        .await
        .unwrap();
    find(r, query(route.clone())).await.unwrap();
    check(State::Withdrawn);
    run(&["inspect".into(), r.into(), active.author.clone()])
        .await
        .unwrap();
    assert!(
        publish_as(p, active.clone(), credential_for(&key))
            .await
            .is_err()
    );
    assert!(find(r, query(route.clone())).await.is_err());
    let mut renewal = grant(&key, t + 2, false);
    renewal.route = route.clone();
    assert!(
        publish_as(p, renewal.clone(), credential_for(&key))
            .await
            .is_err()
    );
    assert!(publish_as(p, renewal, credential_for(&key)).await.is_err());
    tokio::time::timeout(Duration::from_secs(3), fixture)
        .await
        .unwrap()
        .unwrap();
    assert!(!reader.path().join("publisher-v1.sqlite").exists());
    assert!(!publisher.path().join("browser-v1.sqlite").exists());
    assert!(find(r, query(route)).await.is_err());
}

#[tokio::test]
async fn partial_publications_preserve_accepted_relay_and_retry_withdrawal() {
    let publisher = home();
    let dir = publisher.path().to_str().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (tls, root) = acceptor(publisher.path());
    let route = Route::Fixture {
        proxy: listener.local_addr().unwrap(),
        root,
    };
    let fixture = tokio::spawn(serve(
        listener,
        tls,
        &[
            "info",
            "accept",
            "info",
            "info",
            "accept",
            "refuse",
            "info",
            "retry",
            "info",
            "info-missing",
            "accept",
            "accept",
            "info",
            "info",
            "accept",
            "mismatch",
            "info",
            "retry",
        ],
    ));
    let key = SecretKey::generate();
    let t = now().unwrap() - 10;
    let mut first = grant(&key, t, false);
    first.route = route.clone();
    publish_as(dir, first, credential_for(&key)).await.unwrap();
    let mut renewal = grant(&key, t + 1, false);
    renewal.route = route;
    renewal
        .publish_relays
        .push("wss://relay.invalid/second".into());
    assert_eq!(
        publish_as(dir, renewal.clone(), credential_for(&key)).await,
        Err("partial coverage, check status")
    );
    Store::open(publisher.path(), true)
        .unwrap()
        .update(|journal: &mut Journal| {
            let current = journal.current.as_ref().unwrap();
            assert_eq!(current.outcomes[&renewal.publish_relays[0]], "accepted");
            assert_eq!(current.outcomes[&renewal.publish_relays[1]], "refused");
            Ok(())
        })
        .unwrap();
    publish_as(dir, renewal.clone(), credential_for(&key))
        .await
        .unwrap();
    let mut edit = renewal;
    edit.created_at += 1;
    edit.listing.label = Some("New Orchard".into());
    edit.nip40 = false;
    publish_as(dir, edit.clone(), credential_for(&key))
        .await
        .unwrap();

    let mut withdrawal = grant(&key, t + 3, true);
    withdrawal.route = edit.route.clone();
    withdrawal.publish_relays = edit.publish_relays;
    let mut smaller = grant(&key, t + 4, false);
    smaller.route = edit.route;
    assert_eq!(
        publish_as(dir, withdrawal.clone(), credential_for(&key)).await,
        Err("partial coverage, check status")
    );
    assert_eq!(
        publish_as(dir, smaller.clone(), credential_for(&key)).await,
        Err("withdraw on previous relays first or wait for expiry")
    );
    publish_as(dir, withdrawal, credential_for(&key))
        .await
        .unwrap();
    Store::open(publisher.path(), true)
        .unwrap()
        .update(|journal: &mut Journal| journal.stage(&smaller, signed(&smaller, &key), now()?))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), fixture)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn public_seed_is_a_separate_choice_after_browsing() {
    let publisher = home();
    let reader = home();
    let p = publisher.path().to_str().unwrap();
    let r = reader.path().to_str().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (tls, root) = acceptor(publisher.path());
    let route = Route::Fixture {
        proxy: listener.local_addr().unwrap(),
        root,
    };
    let relay = tokio::spawn(serve(
        listener,
        tls,
        &["info", "accept", "find", "info", "accept", "find"],
    ));
    let key = SecretKey::generate();
    let t = now().unwrap() - 10;
    let mut active = seed_grant(&key, t);
    active.route = route.clone();
    let author = active.author.clone();
    let id = active.template().unwrap().id;
    let mut browse = query(route.clone());
    browse.capability = Some(Capability::DirectoryV3);
    let network = "a7".repeat(16);
    let select = || seed(reader.path(), &author, &id, &network, now().unwrap());
    publish_as(p, active, credential_for(&key)).await.unwrap();
    assert!(select().is_err());
    find(r, browse).await.unwrap();
    let projection = select().unwrap();
    assert_eq!(projection.seed.network, network);
    assert_eq!(projection.seed.address.to_string(), "1.1.1.1:19451");
    assert_eq!(projection.expires_at, t + 3600);
    run(&[
        "seed".into(),
        r.into(),
        author.clone(),
        id.clone(),
        network.clone(),
    ])
    .await
    .unwrap();
    let mut remove = grant(&key, t + 1, true);
    remove.route = route.clone();
    publish_as(p, remove, credential_for(&key)).await.unwrap();
    find(r, query(route)).await.unwrap();
    assert!(select().is_err());
    relay.await.unwrap();
}

#[tokio::test]
async fn withdrawal_during_handshake_stops_the_old_event_write() {
    let publisher = home();
    let dir = publisher.path().to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (tls, root) = acceptor(publisher.path());
    let route = Route::Fixture {
        proxy: listener.local_addr().unwrap(),
        root,
    };
    let key = SecretKey::generate();
    let t = now().unwrap() - 10;
    let mut active = grant(&key, t, false);
    active.route = route.clone();
    let mut withdrawal = grant(&key, t + 1, true);
    withdrawal.route = route;
    let withdrawal_event = signed(&withdrawal, &key);
    let fixture = tokio::spawn(async move {
        send_info(tls.accept(socks(&listener).await).await.unwrap(), true).await;
        let stream = tls.accept(socks(&listener).await).await.unwrap();
        #[expect(
            clippy::result_large_err,
            reason = "Tungstenite requires an HTTP error response for its handshake callback"
        )]
        let mut ws = accept_hdr_async(stream, |_: &Request, response: Response| {
            Store::open(&dir, true)
                .unwrap()
                .update(|journal: &mut Journal| {
                    journal.stage(&withdrawal, withdrawal_event, now()?)
                })
                .unwrap();
            Ok(response)
        })
        .await
        .unwrap();
        assert!(matches!(ws.next().await, None | Some(Err(_))));
    });
    assert_eq!(
        publish_as(
            publisher.path().to_str().unwrap(),
            active,
            credential_for(&key)
        )
        .await,
        Err("expired or superseded")
    );
    tokio::time::timeout(Duration::from_secs(3), fixture)
        .await
        .unwrap()
        .unwrap();
}
