//! Explicit Iroh QUIC paths for paired hubs.
//!
//! The outer endpoint pin selects exactly one expected inner Noise identity.
//! All streams still pass through the shared pairing and DM protocol.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};
use iroh::dns::DnsResolver;
use iroh::endpoint::{BindError, Builder, IncomingAddr, QuicTransportConfig, presets};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, NetReportConfig, RelayConfig, RelayMode,
    RelayProtocolVersion, RelayUrl, SecretKey,
};
use libp2p_identity::{Keypair, PeerId, PublicKey, ed25519};
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_util::compat::TokioAsyncReadCompatExt;

use crate::identity;
use crate::paths::{Approval, Dial, Incoming, Socket, unicast};

#[cfg(test)]
mod tests;

const ALPN: &[u8] = b"mairc/federation/iroh/1";
const BAD: &str = "invalid iroh configuration";
const FAILED: &str = "iroh unavailable";
const HANDSHAKE: Duration = Duration::from_secs(8);
const LIMIT: usize = 32;

/// Operator choices shared by all approved peers of one endpoint.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    #[serde(deserialize_with = "endpoint_id")]
    endpoint_id: EndpointId,
    allow_direct: bool,
    bind: Option<SocketAddr>,
    relay: Option<String>,
    /// Only the active subset is supplied to the running endpoint.
    pub(crate) peers: Vec<Peer>,
}

/// Pin the outer TLS identity separately from the inner Noise public key.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Peer {
    /// Complete pair binding including its generation.
    pub(crate) pair: Approval,
    #[serde(deserialize_with = "endpoint_id")]
    endpoint_id: EndpointId,
    direct: Option<SocketAddr>,
}

fn endpoint_id<'de, D: serde::Deserializer<'de>>(de: D) -> Result<EndpointId, D::Error> {
    let text = String::deserialize(de)?;
    text.parse::<EndpointId>()
        .ok()
        .filter(|id| id.to_string() == text)
        .ok_or_else(|| serde::de::Error::custom(BAD))
}

fn secret(key: Keypair) -> Result<SecretKey, &'static str> {
    let seed = key.try_into_ed25519().map_err(|_| BAD)?.secret();
    Ok(SecretKey::from_bytes(
        seed.as_ref().try_into().map_err(|_| BAD)?,
    ))
}

/// Initialize the separate private endpoint key under an existing network profile.
/// Returns only the public Endpoint ID. Never replaces an existing key.
pub(crate) fn init(profile: &Path) -> Result<String, &'static str> {
    let noise = identity::load(profile)?;
    let outer = identity::init(&profile.join("iroh"))?;
    if noise.public() == outer.public() {
        return Err(BAD);
    }
    Ok(secret(outer)?.public().to_string())
}

impl Config {
    fn relay_url(&self) -> Result<Option<RelayUrl>, &'static str> {
        let Some(text) = &self.relay else {
            return Ok(None);
        };
        // Reject userinfo before Iroh can normalize or trace the URL.
        if !text.ends_with('/') || text.contains(['@', '?', '#']) {
            return Err(BAD);
        }
        let url = text.parse::<RelayUrl>().map_err(|_| BAD)?;
        let host = url.host_str().ok_or(BAD)?;
        if url.scheme() != "https"
            || url.as_str() != text
            || url.port() == Some(0)
            || url.path() != "/"
            || url.signature_canonical().is_none()
            || host.trim_end_matches('.').ends_with(".onion")
        {
            return Err(BAD);
        }
        if url.domain().is_none() {
            let ip = host.trim_matches(['[', ']']).parse().map_err(|_| BAD)?;
            if !unicast(SocketAddr::new(ip, url.port().unwrap_or(443))) {
                return Err(BAD);
            }
        }
        Ok(Some(url))
    }

    /// Reject ambiguous pins and any implicit direct or relay access before binding.
    pub(crate) fn validate(&self, own: PeerId) -> Result<(), &'static str> {
        let relay = self.relay_url()?;
        if self.peers.is_empty()
            || self.allow_direct != self.bind.is_some()
            || self.bind.is_some_and(|addr| !unicast(addr))
        {
            return Err(BAD);
        }
        let mut endpoints = HashSet::from([self.endpoint_id]);
        let mut noise = HashSet::from([own]);
        let mut addresses = HashSet::new();
        addresses.extend(self.bind);
        for peer in &self.peers {
            if !endpoints.insert(peer.endpoint_id) || !noise.insert(peer.pair.peer_id) {
                return Err(BAD);
            }
            match (self.bind, peer.direct) {
                (Some(bind), Some(addr))
                    if unicast(addr)
                        && addr.is_ipv4() == bind.is_ipv4()
                        && addresses.insert(addr) => {}
                (_, None) if relay.is_some() => {}
                _ => return Err(BAD),
            }
        }
        for id in endpoints {
            let key = ed25519::PublicKey::try_from_bytes(id.as_bytes()).map_err(|_| BAD)?;
            if noise.contains(&PublicKey::from(key).to_peer_id()) {
                return Err(BAD);
            }
        }
        Ok(())
    }

    fn builder(&self, key: SecretKey, relay: Option<&RelayUrl>) -> Result<Builder, &'static str> {
        if key.public() != self.endpoint_id {
            return Err(BAD);
        }
        // Minimal supplies only the TLS crypto provider. Remove both default
        // wildcard sockets before adding the single opt-in address, if any.
        let mode = match relay {
            None => RelayMode::Disabled,
            Some(url) => RelayMode::Custom(RelayConfig::new(url.clone(), None).into()),
        };
        // Without QUIC address discovery Iroh needs its HTTPS latency probe
        // to select the configured home relay for incoming connections.
        let mut report = NetReportConfig::minimal();
        report.https_probes = relay.is_some();
        let resolver = DnsResolver::builder()
            .with_system_defaults()
            .disable_fallback()
            .build();
        let mut builder = Endpoint::builder(presets::Minimal)
            .secret_key(key)
            .alpns(vec![ALPN.to_vec()])
            .clear_address_lookup()
            .clear_ip_transports()
            .relay_mode(mode)
            .min_relay_protocol_version(RelayProtocolVersion::V3)
            .net_report_config(report)
            .dns_resolver(resolver)
            .transport_config(
                QuicTransportConfig::builder()
                    .max_concurrent_uni_streams(0u8.into())
                    .max_concurrent_bidi_streams(1u8.into())
                    .datagram_receive_buffer_size(None)
                    .build(),
            );
        if let Some(addr) = self.bind {
            builder = builder.bind_addr(addr).map_err(|_| BAD)?;
        }
        Ok(builder)
    }

    async fn endpoint(
        &self,
        key: SecretKey,
        relay: Option<&RelayUrl>,
    ) -> Result<Endpoint, &'static str> {
        // A registry change drops the old endpoint synchronously. Iroh's
        // canceled QUIC driver may still own the socket until it runs again.
        // Retry only the approved address and bound the total backoff to 440 ms.
        let mut delays = [10, 30, 100, 300].into_iter();
        loop {
            match self.builder(key.clone(), relay)?.bind().await {
                Ok(endpoint) => return Ok(endpoint),
                Err(BindError::Sockets { source, .. }) if source.kind() == ErrorKind::AddrInUse => {
                    let delay = delays.next().ok_or(FAILED)?;
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                Err(_) => return Err(FAILED),
            }
        }
    }

    fn source(&self, source: &IncomingAddr, relay: Option<&RelayUrl>) -> Option<&Peer> {
        match source {
            IncomingAddr::Ip(addr) if self.allow_direct => {
                self.peers.iter().find(|peer| peer.direct == Some(*addr))
            }
            IncomingAddr::Relay { url, endpoint_id } if Some(url) == relay => self
                .peers
                .iter()
                .find(|peer| peer.endpoint_id == *endpoint_id),
            _ => None,
        }
    }
}

async fn dial(endpoint: Endpoint, addr: EndpointAddr, mut request: Dial) {
    let open = async {
        let expected = addr.id;
        let conn = endpoint.connect(addr, ALPN).await.ok()?;
        if conn.remote_id() != expected || conn.alpn() != ALPN {
            return None;
        }
        let (send, recv) = conn.open_bi().await.ok()?;
        // Both QUIC stream halves retain the connection.
        let socket: Socket = Box::new(tokio::io::join(recv, send).compat());
        Some(socket)
    };
    tokio::select! {
        _ = request.reply.closed() => {}
        result = timeout(HANDSHAKE, open) => {
            if let Ok(Some(socket)) = result {
                let _ = request.reply.send(socket);
            }
        }
    }
}

async fn accept(
    attempt: iroh::endpoint::Incoming,
    expected: EndpointId,
    peer: PeerId,
    incoming: mpsc::Sender<Incoming>,
) {
    let open = async {
        let conn = attempt.await.ok()?;
        if conn.remote_id() != expected || conn.alpn() != ALPN {
            return None;
        }
        conn.accept_bi().await.ok()
    };
    let Ok(Some((send, recv))) = timeout(HANDSHAKE, open).await else {
        return;
    };
    // Closing the last handle immediately after Yamux flushes can discard
    // the final reply. Keep its QUIC send alive until acknowledged or canceled.
    let drained = send.stopped();
    let socket = Box::new(tokio::io::join(recv, send).compat());
    if incoming.try_send(Incoming { peer, socket }).is_ok() {
        let _ = timeout(Duration::from_secs(40), drained).await;
    }
}

/// Serve one immutable active-pair snapshot. Dropping this future aborts
/// pending handshakes and drains, and releases the endpoint and UDP listener.
pub(crate) async fn run(
    config: Config,
    profile: PathBuf,
    key: Keypair,
    mut outgoing: mpsc::Receiver<Dial>,
    incoming: mpsc::Sender<Incoming>,
) -> Result<(), &'static str> {
    config.validate(key.public().to_peer_id())?;
    let relay = config.relay_url()?;
    let local = secret(identity::load(&profile.join("iroh"))?)?;
    let endpoint = config.endpoint(local, relay.as_ref()).await?;
    // Poll in the router's scope. Replacing an approval must synchronously
    // drop every outstanding dial, accept and endpoint handle.
    let mut inbound = FuturesUnordered::new();
    let mut outbound = FuturesUnordered::new();
    loop {
        tokio::select! {
            _ = incoming.closed() => break,
            _ = inbound.next(), if !inbound.is_empty() => {}
            _ = outbound.next(), if !outbound.is_empty() => {}
            request = outgoing.recv() => {
                let Some(request) = request else { break };
                let Some(peer) = config.peers.iter().find(|peer| peer.pair.peer_id == request.peer) else {
                    continue;
                };
                if outbound.len() >= LIMIT || request.reply.is_closed() {
                    continue;
                }
                let mut addr = EndpointAddr::new(peer.endpoint_id);
                if let Some(direct) = peer.direct {
                    addr = addr.with_ip_addr(direct);
                }
                if let Some(url) = &relay {
                    addr = addr.with_relay_url(url.clone());
                }
                outbound.push(dial(endpoint.clone(), addr, request));
            }
            attempt = endpoint.accept() => {
                let attempt = attempt.ok_or(FAILED)?;
                let addr = attempt.remote_addr();
                let Some(peer) = config.source(&addr, relay.as_ref()) else {
                    attempt.ignore();
                    continue;
                };
                if inbound.len() >= LIMIT {
                    attempt.ignore();
                } else if matches!(addr, IncomingAddr::Ip(_)) && !attempt.remote_addr_validated() {
                    let _ = attempt.retry();
                } else {
                    inbound.push(accept(attempt, peer.endpoint_id, peer.pair.peer_id, incoming.clone()));
                }
            }
        }
    }
    drop(inbound);
    drop(outbound);
    endpoint.close().await;
    Ok(())
}
