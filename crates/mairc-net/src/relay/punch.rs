//! Bound DCUtR bookkeeping without interrupting the live circuit.
//!
//! libp2p-dcutr 0.15 retains a connection ID for each negotiated attempt,
//! including failed dials. Its handler can receive repeated attempts on one
//! circuit. Bound the events reaching that behaviour, before it allocates IDs.

use std::task::{Context, Poll};

use libp2p::core::{Endpoint, transport::PortUse};
use libp2p::swarm::{
    ConnectionDenied, ConnectionId, FromSwarm, NetworkBehaviour, THandler, THandlerInEvent,
    THandlerOutEvent, ToSwarm, behaviour::toggle::Toggle,
};
use libp2p::{Multiaddr, PeerId, dcutr};

use super::streams::relayed;

type Upgrade = Toggle<dcutr::Behaviour>;

/// Limit upgrades over one activation of the operator-approved route.
pub(super) struct Punch {
    inner: Upgrade,
    remaining: u16,
}

impl From<Option<dcutr::Behaviour>> for Punch {
    fn from(behaviour: Option<dcutr::Behaviour>) -> Self {
        Self {
            inner: behaviour.into(),
            remaining: 1024,
        }
    }
}

impl Punch {
    /// Check both operator consent and the remaining negotiation limit.
    pub(super) fn is_enabled(&self) -> bool {
        self.remaining != 0 && self.inner.is_enabled()
    }
}

impl NetworkBehaviour for Punch {
    type ConnectionHandler = THandler<Upgrade>;
    type ToSwarm = dcutr::Event;

    fn handle_established_inbound_connection(
        &mut self,
        id: ConnectionId,
        peer: PeerId,
        local: &Multiaddr,
        remote: &Multiaddr,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        // Keep forwarding direct connection lifecycle events to the original
        // behaviour. Only new circuits get an inert protocol handler.
        if relayed(local) && !self.is_enabled() {
            return Upgrade::from(None)
                .handle_established_inbound_connection(id, peer, local, remote);
        }
        self.inner
            .handle_established_inbound_connection(id, peer, local, remote)
    }

    fn handle_established_outbound_connection(
        &mut self,
        id: ConnectionId,
        peer: PeerId,
        addr: &Multiaddr,
        role: Endpoint,
        port: PortUse,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        if relayed(addr) && !self.is_enabled() {
            return Upgrade::from(None)
                .handle_established_outbound_connection(id, peer, addr, role, port);
        }
        self.inner
            .handle_established_outbound_connection(id, peer, addr, role, port)
    }

    fn on_swarm_event(&mut self, event: FromSwarm<'_>) {
        self.inner.on_swarm_event(event);
    }

    fn on_connection_handler_event(
        &mut self,
        peer: PeerId,
        id: ConnectionId,
        event: THandlerOutEvent<Self>,
    ) {
        if let Some(remaining) = self.remaining.checked_sub(1) {
            self.remaining = remaining;
            self.inner.on_connection_handler_event(peer, id, event);
        }
    }

    fn poll(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<ToSwarm<Self::ToSwarm, THandlerInEvent<Self>>> {
        self.inner.poll(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libp2p::core::upgrade::UpgradeInfo;
    use libp2p::multiaddr::Protocol;
    use libp2p::swarm::ConnectionHandler;

    #[test]
    fn exhausted_upgrade_budget_disables_dcutr_on_new_circuits() {
        let mut punch = Punch::from(Some(dcutr::Behaviour::new(PeerId::random())));
        let peer = PeerId::random();
        let addr = Multiaddr::from(Protocol::P2pCircuit);
        for (budget, enabled) in [(1, true), (0, false)] {
            punch.remaining = budget;
            let handler = punch
                .handle_established_outbound_connection(
                    ConnectionId::new_unchecked(1),
                    peer,
                    &addr,
                    Endpoint::Dialer,
                    PortUse::Reuse,
                )
                .unwrap();
            assert_eq!(
                handler
                    .listen_protocol()
                    .upgrade()
                    .protocol_info()
                    .next()
                    .is_some(),
                enabled,
            );
        }
    }
}
