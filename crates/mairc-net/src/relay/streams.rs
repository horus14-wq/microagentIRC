//! Bind one application stream to one authenticated circuit or DCUtR connection.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::future::{Ready, ready};
use std::task::{Context, Poll};

use libp2p::core::{Endpoint, transport::PortUse, upgrade::UpgradeInfo};
use libp2p::multiaddr::Protocol;
use libp2p::swarm::{
    CloseConnection, ConnectionDenied, ConnectionId, FromSwarm, NetworkBehaviour, NotifyHandler,
    OneShotHandler, OneShotHandlerConfig, SubstreamProtocol, THandler, THandlerInEvent,
    THandlerOutEvent, ToSwarm,
};
use libp2p::{InboundUpgrade, Multiaddr, OutboundUpgrade, PeerId, Stream};
use tokio::sync::{mpsc, oneshot};

use super::{Config, FAILED, address};
use crate::paths::Incoming;

const PROTOCOL: &str = "/mairc/federation/relay-stream/1";

/// Advertise the inner handshake only on connections to the paired endpoint.
#[derive(Clone, Debug)]
pub(super) struct Offer(bool);

impl UpgradeInfo for Offer {
    type Info = &'static str;
    type InfoIter = std::option::IntoIter<Self::Info>;

    fn protocol_info(&self) -> Self::InfoIter {
        self.0.then_some(PROTOCOL).into_iter()
    }
}

impl InboundUpgrade<Stream> for Offer {
    type Output = Option<Stream>;
    type Error = Infallible;
    type Future = Ready<Result<Self::Output, Self::Error>>;

    fn upgrade_inbound(self, stream: Stream, _: Self::Info) -> Self::Future {
        ready(Ok(Some(stream)))
    }
}

/// Return a negotiated stream directly to its caller, even for simultaneous opens.
#[derive(Debug)]
pub(super) struct Open(pub(super) oneshot::Sender<Stream>);

impl UpgradeInfo for Open {
    type Info = &'static str;
    type InfoIter = std::iter::Once<Self::Info>;

    fn protocol_info(&self) -> Self::InfoIter {
        std::iter::once(PROTOCOL)
    }
}

impl OutboundUpgrade<Stream> for Open {
    type Output = Option<Stream>;
    type Error = Infallible;
    type Future = Ready<Result<Self::Output, Self::Error>>;

    fn upgrade_outbound(self, stream: Stream, _: Self::Info) -> Self::Future {
        let _ = self.0.send(stream);
        ready(Ok(None))
    }
}

/// Restrict every dial, including libp2p's internally generated upgrade attempts.
pub(super) struct Streams {
    peer: PeerId,
    relay: PeerId,
    relay_addr: Multiaddr,
    circuit: Multiaddr,
    remote: Option<Multiaddr>,
    // True for circuits. Direct connections can outlive their parent circuit.
    connections: Vec<(ConnectionId, bool)>,
    actions: VecDeque<ToSwarm<Infallible, Open>>,
    incoming: mpsc::Sender<Incoming>,
}

impl Streams {
    /// Construct from one validated and currently active route.
    pub(super) fn new(cfg: &Config, incoming: mpsc::Sender<Incoming>) -> Self {
        let target = &cfg.peers[0];
        let peer = target.pair.peer_id;
        Self {
            peer,
            relay: cfg.relay_id,
            relay_addr: address(cfg.address),
            circuit: cfg.reservation().with(Protocol::P2p(peer)),
            remote: target.dcutr.as_ref().map(|direct| address(direct.remote)),
            connections: Vec::new(),
            actions: VecDeque::new(),
            incoming,
        }
    }

    /// Withdraw direct consent when the optional listener could not bind.
    pub(super) fn disable_direct(&mut self) {
        self.remote = None;
    }

    /// Prefer an upgraded connection for future streams without migrating a live stream.
    pub(super) fn preferred(&self) -> Option<ConnectionId> {
        self.connections
            .iter()
            .min_by_key(|(_, circuit)| *circuit)
            .map(|(id, _)| *id)
    }

    /// Negotiate on this exact connection. The swarm drops the request on disconnect.
    pub(super) fn open(&mut self, id: ConnectionId, open: Open) {
        if self.actions.len() >= 8 {
            return;
        }
        self.actions.push_back(ToSwarm::NotifyHandler {
            peer_id: self.peer,
            handler: NotifyHandler::One(id),
            event: open,
        });
    }

    fn can_upgrade(&self) -> bool {
        self.remote.is_some() && self.connections.iter().any(|(_, circuit)| *circuit)
    }

    fn handler(&self, peer: PeerId) -> THandler<Self> {
        OneShotHandler::new(
            SubstreamProtocol::new(Offer(peer == self.peer), ()),
            OneShotHandlerConfig {
                outbound_substream_timeout: super::CONNECT,
                max_dial_negotiated: 4,
            },
        )
    }
}

/// Identify circuit connections independently of transport address family.
pub(super) fn relayed(addr: &Multiaddr) -> bool {
    addr.iter().any(|p| p == Protocol::P2pCircuit)
}

impl NetworkBehaviour for Streams {
    type ConnectionHandler = OneShotHandler<Offer, Open, Option<Stream>>;
    type ToSwarm = Infallible;

    fn handle_pending_inbound_connection(
        &mut self,
        _: ConnectionId,
        local: &Multiaddr,
        remote: &Multiaddr,
    ) -> Result<(), ConnectionDenied> {
        if relayed(local) {
            if *remote == Multiaddr::from(Protocol::P2p(self.peer)) {
                return Ok(());
            }
        } else if self.can_upgrade() && self.remote.as_ref() == Some(remote) {
            return Ok(());
        }
        Err(ConnectionDenied::new(FAILED))
    }

    fn handle_established_inbound_connection(
        &mut self,
        _: ConnectionId,
        peer: PeerId,
        local: &Multiaddr,
        _: &Multiaddr,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        if peer != self.peer || (!relayed(local) && !self.can_upgrade()) {
            return Err(ConnectionDenied::new(FAILED));
        }
        Ok(self.handler(peer))
    }

    fn handle_pending_outbound_connection(
        &mut self,
        _: ConnectionId,
        peer: Option<PeerId>,
        addrs: &[Multiaddr],
        _: Endpoint,
    ) -> Result<Vec<Multiaddr>, ConnectionDenied> {
        // DCUtR suggestions are untrusted even after the remote authenticates.
        // Never pass extra addresses through to the transport, even as fallbacks.
        let [addr] = addrs else {
            return Err(ConnectionDenied::new(FAILED));
        };
        let permitted = match peer {
            Some(id) if id == self.relay => *addr == self.relay_addr,
            Some(id) if id == self.peer && *addr == self.circuit => true,
            Some(id) if id == self.peer && self.can_upgrade() => self
                .remote
                .as_ref()
                .is_some_and(|remote| *addr == remote.clone().with(Protocol::P2p(id))),
            _ => false,
        };
        permitted
            .then(Vec::new)
            .ok_or_else(|| ConnectionDenied::new(FAILED))
    }

    fn handle_established_outbound_connection(
        &mut self,
        _: ConnectionId,
        peer: PeerId,
        addr: &Multiaddr,
        _: Endpoint,
        _: PortUse,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        // Swarm verifies the dial's PeerId against Noise before this callback.
        if peer == self.relay || (peer == self.peer && (relayed(addr) || self.can_upgrade())) {
            return Ok(self.handler(peer));
        }
        Err(ConnectionDenied::new(FAILED))
    }

    fn on_swarm_event(&mut self, event: FromSwarm<'_>) {
        match event {
            FromSwarm::ConnectionEstablished(event) if event.peer_id == self.peer => {
                self.connections
                    .push((event.connection_id, event.endpoint.is_relayed()));
            }
            FromSwarm::ConnectionClosed(event) => {
                self.connections
                    .retain(|(id, _)| *id != event.connection_id);
            }
            _ => {}
        }
    }

    fn on_connection_handler_event(
        &mut self,
        peer: PeerId,
        id: ConnectionId,
        event: THandlerOutEvent<Self>,
    ) {
        match event {
            Ok(Some(stream)) if peer == self.peer => {
                let _ = self.incoming.try_send(Incoming {
                    peer,
                    socket: Box::new(stream),
                });
            }
            Err(_) => self.actions.push_back(ToSwarm::CloseConnection {
                peer_id: peer,
                connection: CloseConnection::One(id),
            }),
            _ => {}
        }
    }

    fn poll(&mut self, _: &mut Context<'_>) -> Poll<ToSwarm<Self::ToSwarm, THandlerInEvent<Self>>> {
        while let Some(action) = self.actions.pop_front() {
            if !matches!(&action, ToSwarm::NotifyHandler { event, .. } if event.0.is_closed()) {
                return Poll::Ready(action);
            }
        }
        Poll::Pending
    }
}
