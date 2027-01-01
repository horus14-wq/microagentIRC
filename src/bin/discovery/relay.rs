//! Bounded relay sessions. HTTPS and WSS share one route and trust policy.

use super::{
    Result, now,
    state::{Journal, Store},
    wire::{ADDRESS, KIND, LIMIT, Wire},
};
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::{Request, body::Bytes, client::conn::http1};
use hyper_util::rt::TokioIo;
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use serde::{Deserialize, Serialize};
use serde_json::{json, value::RawValue};
use std::{future::poll_fn, net::SocketAddr, sync::Arc, task::Poll, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::TlsConnector;
use tokio_socks::tcp::Socks5Stream;
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use url::Url;

const DEADLINE: Duration = Duration::from_secs(6);
const EVENTS: usize = 32;
const BYTES: u64 = 192 * 1024;

/// Direct or exclusively through a numeric loopback SOCKS5 listener.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Route {
    /// Use the system resolver and a direct TLS connection.
    Direct,
    /// Resolve the domain remotely through the selected SOCKS5 proxy.
    Tor(SocketAddr),
    #[cfg(test)]
    /// Test-only SOCKS endpoint with an ephemeral local trust anchor.
    Fixture { proxy: SocketAddr, root: Vec<u8> },
}

impl Route {
    /// Reject unreviewed proxy hosts and ambiguous relay spellings before I/O.
    pub(super) fn validate(&self, relays: &[String]) -> Result<()> {
        if matches!(self,Self::Tor(addr) if !addr.ip().is_loopback() || addr.port()==0) {
            return Err("expected local Tor proxy");
        }
        if !(1..=6).contains(&relays.len()) {
            return Err("expected one to six relays");
        }
        for (i, raw) in relays.iter().enumerate() {
            let url = Url::parse(raw).map_err(|_| "invalid relay")?;
            if raw.len() > 256
                || raw != url.as_str()
                || url.scheme() != "wss"
                || url.domain().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.port() == Some(0)
                || url.query().is_some()
                || url.fragment().is_some()
                || relays[..i].contains(raw)
                || raw.contains(['@', '%'])
                || url.host_str().is_some_and(|h| {
                    h.ends_with('.') || h.ends_with(".onion") && *self == Self::Direct
                })
            {
                return Err("expected unique canonical wss relay URLs");
            }
        }
        Ok(())
    }

    fn proxy(&self) -> Result<SocketAddr> {
        match self {
            Self::Tor(proxy) => Ok(*proxy),
            #[cfg(test)]
            Self::Fixture { proxy, .. } => Ok(*proxy),
            Self::Direct => Err("no proxy configured"),
        }
    }

    async fn connect(&self, host: &str, port: u16) -> Result<TcpStream> {
        match self {
            Self::Direct => TcpStream::connect((host, port))
                .await
                .map_err(|_| "offline"),
            _ => Socks5Stream::connect(self.proxy()?, (host, port))
                .await
                .map(|s| s.into_inner())
                .map_err(|_| "proxy failed"),
        }
    }

    async fn tls(&self, url: &Url) -> Result<impl AsyncRead + AsyncWrite + Unpin + use<>> {
        let host = url.domain().ok_or("missing domain")?;
        let name = ServerName::try_from(host.to_owned()).map_err(|_| "invalid domain")?;
        let stream = self
            .connect(host, url.port_or_known_default().ok_or("missing port")?)
            .await?;
        let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        #[cfg(test)]
        let roots = if let Self::Fixture { root, .. } = self {
            let mut local = RootCertStore::empty();
            local
                .add(root.clone().into())
                .map_err(|_| "invalid fixture root")?;
            local
        } else {
            roots
        };
        let config =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(|_| "TLS unavailable")?
                .with_root_certificates(roots)
                .with_no_client_auth();
        let stream = TlsConnector::from(Arc::new(config))
            .connect(name, stream)
            .await
            .map_err(|_| "TLS failed")?;
        let (read, write) = tokio::io::split(stream);
        Ok(tokio::io::join(read.take(BYTES), write))
    }

    async fn info(&self, url: &Url) -> Result<bool> {
        let io = TokioIo::new(self.tls(url).await?);
        let (mut sender, connection) = http1::handshake(io)
            .await
            .map_err(|_| "NIP-11 unavailable")?;
        let request = Request::get(url.path())
            .header(
                "host",
                &url[url::Position::BeforeHost..url::Position::AfterPort],
            )
            .header("accept", "application/nostr+json")
            .body(Empty::<Bytes>::new())
            .map_err(|_| "invalid request")?;
        let read = async move {
            let reply = sender
                .send_request(request)
                .await
                .map_err(|_| "NIP-11 unavailable")?;
            if reply.status() != 200 {
                return Ok(false);
            }
            let data = Limited::new(reply.into_body(), 16384)
                .collect()
                .await
                .map_err(|_| "invalid NIP-11")?
                .to_bytes();
            #[derive(Deserialize)]
            struct Info {
                supported_nips: Vec<u32>,
            }
            Ok(serde_json::from_slice::<Info>(&data).is_ok_and(|i| i.supported_nips.contains(&40)))
        };
        tokio::pin!(read);
        tokio::select! {result=&mut read=>result, _=connection=>read.await}
    }

    async fn socket(
        &self,
        url: &Url,
    ) -> Result<WebSocketStream<impl AsyncRead + AsyncWrite + Unpin + use<>>> {
        let config = WebSocketConfig::default()
            .max_message_size(Some(8192))
            .max_frame_size(Some(8192));
        client_async_with_config(url.as_str(), self.tls(url).await?, Some(config))
            .await
            .map(|x| x.0)
            .map_err(|_| "WSS failed")
    }

    /// Check NIP-11 on this route before sending an expiration tag.
    pub(super) async fn supports_expiry(&self, raw: &str) -> bool {
        let Ok(url) = Url::parse(raw) else {
            return false;
        };
        matches!(timeout(DEADLINE, self.info(&url)).await, Ok(Ok(true)))
    }

    /// One submission. Serialize each write poll with local revision changes.
    pub(super) async fn publish(&self, raw: &str, event: &Wire, store: &mut Store) -> Result<()> {
        timeout(DEADLINE, async {
            let url = Url::parse(raw).map_err(|_| "invalid relay")?;
            let mut socket = self.socket(&url).await?;
            // Persist the uncertain outcome before a write can reach the relay.
            let outcome = store
                .update(|j: &mut Journal| j.record_outcome(&event.id, raw, "unknown", now()?))?;
            if outcome == "accepted" {
                return Ok(());
            }
            if send_event(&mut socket, event, raw, store).await? {
                confirm(&mut socket, event).await?;
            }
            Ok(())
        })
        .await
        .unwrap_or(Err("unknown"))
    }

    /// One finite request. Preserve received events on timeout or refusal.
    pub(super) async fn query(
        &self,
        raw: &str,
        author: Option<&str>,
        out: &mut Vec<Wire>,
    ) -> Result<()> {
        timeout(DEADLINE, async {
            let url = Url::parse(raw).map_err(|_| "invalid relay")?;
            let mut socket = self.socket(&url).await?;
            fetch(&mut socket, author, out).await
        })
        .await
        .unwrap_or(Err("timeout"))
    }
}

async fn frame<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
) -> Result<Vec<Box<RawValue>>> {
    let Some(Ok(Message::Text(data))) = ws.next().await else {
        return Err("incomplete");
    };
    let parts: Vec<Box<RawValue>> = serde_json::from_str(&data).map_err(|_| "invalid response")?;
    if parts.first().is_some_and(|v| v.get() == r#""AUTH""#) {
        return Err("authentication declined");
    }
    Ok(parts)
}

async fn send_event<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
    event: &Wire,
    relay: &str,
    store: &mut Store,
) -> Result<bool> {
    let send = ws.send(Message::text(json!(["EVENT", event]).to_string()));
    tokio::pin!(send);
    // Release the transaction on Pending, while the socket waits for readiness.
    // A withdrawal can take effect before the next poll writes more bytes.
    poll_fn(|cx| {
        match store.update(|journal: &mut Journal| {
            if journal.live(&event.id, now()?)?.accepted(relay) {
                return Ok(Poll::Ready(Ok(false)));
            }
            Ok(send
                .as_mut()
                .poll(cx)
                .map(|r| r.map(|()| true).map_err(|_| "unknown")))
        }) {
            Ok(poll) => poll,
            Err(err) => Poll::Ready(Err(err)),
        }
    })
    .await
}

async fn confirm<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
    event: &Wire,
) -> Result<()> {
    let parts = frame(ws).await?;
    let [command, id, accepted, reason] = parts.as_slice() else {
        return Err("unknown");
    };
    if command.get() != r#""OK""#
        || id.get() != format!("\"{}\"", event.id)
        || !reason.get().starts_with('"')
    {
        return Err("unknown");
    }
    match accepted.get() {
        "true" => Ok(()),
        "false" => Err("refused"),
        _ => Err("unknown"),
    }
}

async fn fetch<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
    author: Option<&str>,
    out: &mut Vec<Wire>,
) -> Result<()> {
    let mut filter = json!({"kinds":[KIND],"#d":[ADDRESS],"limit":EVENTS});
    if let Some(a) = author {
        filter["authors"] = json!([a]);
    }
    ws.send(Message::text(json!(["REQ", "list", filter]).to_string()))
        .await
        .map_err(|_| "offline")?;
    let mut invalid = false;
    for _ in 0..=EVENTS {
        let parts = frame(ws).await?;
        match parts.as_slice() {
            [cmd, sub] if cmd.get() == r#""EOSE""# && sub.get() == r#""list""# => {
                if invalid || out.len() >= EVENTS {
                    return Err("partial");
                }
                return Ok(());
            }
            [cmd, sub, data]
                if cmd.get() == r#""EVENT""# && sub.get() == r#""list""# && out.len() < EVENTS =>
            {
                if data.get().starts_with('{')
                    && data.get().len() <= LIMIT
                    && let Ok(event) = serde_json::from_str::<Wire>(data.get())
                    && author.is_none_or(|a| event.pubkey == a)
                {
                    out.push(event);
                } else {
                    invalid = true
                }
            }
            _ => return Err("incomplete"),
        }
    }
    Err("limit")
}
