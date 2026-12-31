//! Pair-scoped, opt-in Circuit Relay v2 and direct connection upgrades.
//!
//! The relay speaks only the live forwarding protocol. Endpoints run their
//! own Noise session through the relay and return streams to the usual
//! application handshake. Neither the relay nor a direct address grants trust.

mod punch;
mod streams;
#[cfg(test)]
mod tests;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::{StreamExt, stream::FuturesUnordered};
use libp2p::allow_block_list::{AllowedPeers, Behaviour as Allow};
use libp2p::connection_limits::{Behaviour as Limits, ConnectionLimits};
use libp2p::multiaddr::Protocol;
use libp2p::swarm::{
    FromSwarm, NetworkBehaviour, NewExternalAddrCandidate, SwarmEvent, dial_opts::DialOpts,
};
use libp2p::{Multiaddr, Swarm, SwarmBuilder, dcutr, noise, relay, tcp, yamux};
use libp2p_identity::{Keypair, PeerId};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until, timeout};

use crate::paths::{Approval, Dial, Incoming, unicast};
use streams::{Open, Streams};

const INVALID: &str = "invalid relay configuration";
const FAILED: &str = "relay unavailable";
const CONNECT: Duration = Duration::from_secs(8);
const OPEN: Duration = Duration::from_secs(10);

/// Private endpoint settings, limited to one independently authorized pair.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    relay_id: PeerId,
    address: SocketAddr,
    /// Filter against active route generations before starting the adapter.
    pub(crate) peers: Vec<Peer>,
}

/// A paired hub and its optional consent to try a direct connection.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Peer {
    /// Exact hub, Noise pin and generation from the local operator.
    pub(crate) pair: Approval,
    dcutr: Option<Direct>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Direct {
    listen: SocketAddr,
    advertise: SocketAddr,
    remote: SocketAddr,
}

impl Config {
    /// Reject ambiguous roles or addresses before opening any socket.
    pub(crate) fn validate(&self, own: PeerId) -> Result<(), &'static str> {
        let [peer] = self.peers.as_slice() else {
            return Err(INVALID);
        };
        if !unicast(self.address)
            || self.relay_id == own
            || [own, self.relay_id].contains(&peer.pair.peer_id)
        {
            return Err(INVALID);
        }
        if let Some(direct) = &peer.dcutr
            && (![direct.listen, direct.advertise, direct.remote]
                .into_iter()
                .all(unicast)
                || direct.advertise == direct.remote
                || direct.listen == direct.remote
                || direct.remote == self.address
                || direct.listen.is_ipv4() != direct.remote.is_ipv4()
                || direct.listen.is_ipv4() != direct.advertise.is_ipv4())
        {
            return Err(INVALID);
        }
        Ok(())
    }

    fn reservation(&self) -> Multiaddr {
        address(self.address)
            .with(Protocol::P2p(self.relay_id))
            .with(Protocol::P2pCircuit)
    }
}

fn address(addr: SocketAddr) -> Multiaddr {
    Multiaddr::from(addr.ip()).with(Protocol::Tcp(addr.port()))
}

fn multiplexer() -> yamux::Config {
    let mut config = yamux::Config::default();
    config.set_max_num_streams(16);
    config
}

fn limits(total: u32, per_peer: u32) -> Limits {
    Limits::new(
        ConnectionLimits::default()
            .with_max_pending_incoming(Some(8))
            .with_max_pending_outgoing(Some(4))
            .with_max_established(Some(total))
            .with_max_established_per_peer(Some(per_peer)),
    )
}

fn swarm_config(_: libp2p::swarm::Config) -> libp2p::swarm::Config {
    // Poll all connection work inside the owner task. Aborting a revoked
    // adapter must also tear down its listeners, dials and live sockets.
    libp2p::swarm::Config::without_executor()
        .with_max_negotiating_inbound_streams(8)
        .with_idle_connection_timeout(Duration::from_secs(30))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Service {
    listen: SocketAddr,
    peers: [PeerId; 2],
}

/// Compose the protocol handlers after the connection gates.
#[expect(
    unreachable_code,
    reason = "libp2p's NetworkBehaviour derive wraps Infallible events from the connection gates"
)]
mod behaviours {
    use super::*;

    /// Only admitted Noise identities reach the relay handler.
    #[derive(NetworkBehaviour)]
    pub(super) struct Forwarder {
        /// Reject unapproved identities before forwarding protocol setup.
        pub(super) allowed: Allow<AllowedPeers>,
        /// Reserve one authenticated connection for each allowed identity.
        pub(super) limits: Limits,
        /// Live reservations and circuits, scoped to this process.
        pub(super) relay: relay::Behaviour,
    }

    /// Gate both internal relay dials and direct attempts before transport.
    #[derive(NetworkBehaviour)]
    pub(super) struct Endpoint {
        /// Bound concurrent handshakes and connections.
        pub(super) limits: Limits,
        /// Apply address and identity gates before protocol setup.
        pub(super) streams: Streams,
        /// Maintain the one reservation and request circuits.
        pub(super) relay: relay::client::Behaviour,
        /// Negotiate only when local direct consent is present.
        pub(super) punch: punch::Punch,
    }
}

use behaviours::{Endpoint, EndpointEvent, Forwarder};

fn budget() -> relay::Config {
    relay::Config {
        // The library counts the existing reservation during renewal. The
        // one-connection-per-pin gate makes a third reservation impossible.
        max_reservations: 3,
        max_reservations_per_peer: 1,
        reservation_duration: Duration::from_secs(600),
        max_circuits: 2,
        max_circuits_per_peer: 2,
        max_circuit_duration: Duration::from_secs(120),
        max_circuit_bytes: 1024 * 1024,
        ..Default::default()
    }
}

fn forwarder(key: Keypair, cfg: Service) -> Result<Swarm<Forwarder>, &'static str> {
    let own = key.public().to_peer_id();
    // Only the service listener can ask the OS to choose its port.
    let mut checked = cfg.listen;
    checked.set_port(checked.port().max(1));
    if cfg.peers.contains(&own) || cfg.peers[0] == cfg.peers[1] || !unicast(checked) {
        return Err(INVALID);
    }
    let mut allowed = Allow::<AllowedPeers>::default();
    for peer in cfg.peers {
        allowed.allow_peer(peer);
    }
    let mut swarm = SwarmBuilder::with_existing_identity(key)
        .with_tokio()
        .with_tcp(
            tcp::Config::default().nodelay(true),
            noise::Config::new,
            multiplexer,
        )
        .map_err(|_| FAILED)?
        .with_behaviour(|_| Forwarder {
            allowed,
            limits: limits(2, 1),
            relay: relay::Behaviour::new(own, budget()),
        })
        .map_err(|_| FAILED)?
        .with_swarm_config(swarm_config)
        .with_connection_timeout(CONNECT)
        .build();
    swarm.listen_on(address(cfg.listen)).map_err(|_| FAILED)?;
    Ok(swarm)
}

async fn read_service(
    input: &mut (impl tokio::io::AsyncBufRead + Unpin),
) -> Result<Service, &'static str> {
    let mut line = Vec::new();
    input
        .take(2049)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|_| INVALID)?;
    if line.len() > 2048 || !line.ends_with(b"\n") || line.trim_ascii_start().first() != Some(&b'{')
    {
        return Err(INVALID);
    }
    serde_json::from_slice(&line).map_err(|_| INVALID)
}

/// Run one private forwarder until its controller closes stdin.
///
/// Accept a single bounded configuration line. Never echo peers or report
/// traffic. Only read the service identity from the pre-initialized profile.
pub(crate) async fn serve(profile: &Path) -> Result<(), &'static str> {
    let mut input = BufReader::new(tokio::io::stdin());
    let cfg = read_service(&mut input).await?;
    let mut bound = cfg.listen;
    let mut swarm = forwarder(crate::identity::load(profile)?, cfg)?;
    loop {
        tokio::select! {
            result = input.fill_buf() => {
                return if result.is_ok_and(|b| b.is_empty()) { Ok(()) } else { Err(INVALID) };
            }
            event = swarm.select_next_some() => match event {
                SwarmEvent::NewListenAddr { address, .. } => {
                    let Some(Protocol::Tcp(port)) = address.iter().last() else {
                        return Err(FAILED);
                    };
                    bound.set_port(port);
                    swarm.add_external_address(address);
                    crate::output(format_args!("ready {bound}"))?;
                }
                SwarmEvent::ListenerClosed { .. } => return Err(FAILED),
                _ => {}
            }
        }
    }
}

fn endpoint(
    key: Keypair,
    cfg: &Config,
    incoming: mpsc::Sender<Incoming>,
) -> Result<Swarm<Endpoint>, &'static str> {
    let own = key.public().to_peer_id();
    cfg.validate(own)?;
    let direct = cfg.peers[0].dcutr.as_ref();
    let punch = direct.map(|direct| {
        let mut behaviour = dcutr::Behaviour::new(own);
        // Share only the operator-supplied candidate. Do not enable Identify,
        // interface enumeration, public discovery or automatic port mapping.
        behaviour.on_swarm_event(FromSwarm::NewExternalAddrCandidate(
            NewExternalAddrCandidate {
                addr: &address(direct.advertise),
            },
        ));
        behaviour
    });
    let mut swarm = SwarmBuilder::with_existing_identity(key)
        .with_tokio()
        .with_tcp(
            tcp::Config::default().nodelay(true),
            noise::Config::new,
            multiplexer,
        )
        .map_err(|_| FAILED)?
        .with_relay_client(noise::Config::new, multiplexer)
        .map_err(|_| FAILED)?
        .with_behaviour(|_, relay| Endpoint {
            limits: limits(4, 3),
            streams: Streams::new(cfg, incoming),
            relay,
            punch: punch.into(),
        })
        .map_err(|_| FAILED)?
        .with_swarm_config(swarm_config)
        .with_connection_timeout(CONNECT)
        .build();
    if let Some(direct) = direct
        && swarm.listen_on(address(direct.listen)).is_err()
    {
        // No connections exist yet. Keep relay service available without
        // advertising an unusable candidate or allowing any direct attempts.
        swarm.behaviour_mut().punch = None.into();
        swarm.behaviour_mut().streams.disable_direct();
    }
    Ok(swarm)
}

/// Maintain a live reservation and open bounded streams to the active peer.
///
/// Dropping the future revokes the whole swarm. A canceled or expired opening
/// drops its reply channel even if transport negotiation is still in progress.
pub(crate) async fn run(
    config: Config,
    _profile: PathBuf,
    key: Keypair,
    mut outgoing: mpsc::Receiver<Dial>,
    incoming: mpsc::Sender<Incoming>,
) -> Result<(), &'static str> {
    let mut swarm = endpoint(key, &config, incoming)?;
    let peer = config.peers[0].pair.peer_id;
    let reservation = config.reservation();
    let mut listener = Some(swarm.listen_on(reservation.clone()).map_err(|_| FAILED)?);
    let mut retry = Instant::now();
    let mut ready = false;
    let mut attempt = None;
    let mut waiting = Vec::<Open>::new();
    let mut pending = FuturesUnordered::new();

    loop {
        waiting.retain(|open| !open.0.is_closed());
        if !waiting.is_empty() {
            if let Some(id) = swarm.behaviour().streams.preferred() {
                for open in waiting.drain(..) {
                    swarm.behaviour_mut().streams.open(id, open);
                }
            } else if listener.is_none() {
                waiting.clear();
            } else if ready && attempt.is_none() {
                let dial = DialOpts::peer_id(peer)
                    .addresses(vec![reservation.clone().with(Protocol::P2p(peer))])
                    .build();
                let id = dial.connection_id();
                if swarm.dial(dial).is_ok() {
                    attempt = Some(id);
                } else {
                    waiting.clear();
                }
            }
        }
        tokio::select! {
            request = outgoing.recv() => {
                let Some(mut request) = request else { return Ok(()) };
                if request.peer != peer || request.reply.is_closed() || pending.len() >= 4 {
                    continue;
                }
                let (tx, rx) = oneshot::channel();
                waiting.push(Open(tx));
                pending.push(async move {
                    tokio::select! {
                        _ = request.reply.closed() => {}
                        result = timeout(OPEN, rx) => {
                            if let Ok(Ok(stream)) = result {
                                let _ = request.reply.send(Box::new(stream));
                            }
                        }
                    }
                });
            }
            _ = pending.next(), if !pending.is_empty() => {}
            _ = sleep_until(retry), if listener.is_none() => {
                listener = Some(swarm.listen_on(reservation.clone()).map_err(|_| FAILED)?);
            }
            event = swarm.select_next_some() => match event {
                SwarmEvent::Behaviour(EndpointEvent::Relay(relay::client::Event::ReservationReqAccepted { .. })) => {
                    ready = true;
                }
                SwarmEvent::ListenerClosed { listener_id, .. } if listener == Some(listener_id) => {
                    ready = false;
                    listener = None;
                    retry = Instant::now() + Duration::from_secs(10);
                }
                SwarmEvent::ConnectionEstablished { connection_id, .. } if attempt == Some(connection_id) => {
                    attempt = None;
                }
                SwarmEvent::OutgoingConnectionError { connection_id, .. } if attempt == Some(connection_id) => {
                    attempt = None;
                    waiting.clear();
                }
                _ => {}
            }
        }
    }
}
