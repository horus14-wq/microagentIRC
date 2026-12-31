//! Authenticate every connection before installing a Kademlia handler.
//!
//! Kademlia can propose addresses from other nodes' replies even when bucket
//! insertion is manual. Replace its entire address source at the swarm boundary.

use std::collections::HashMap;
use std::task::{Context, Poll};
use std::time::Duration;

use libp2p::core::{Endpoint, transport::PortUse, upgrade};
use libp2p::swarm::{
    self, ConnectionDenied, ConnectionId, FromSwarm, NetworkBehaviour, THandler, THandlerInEvent,
    THandlerOutEvent, ToSwarm, dial_opts::DialOpts,
};
use libp2p::{
    Multiaddr, PeerId, StreamProtocol, Swarm, Transport, connection_limits, kad, noise, tcp, yamux,
};
use libp2p_identity::Keypair;

use super::{Contacts, INVALID, UNAVAILABLE};

const DEADLINE: Duration = Duration::from_secs(5);

#[expect(
    unreachable_code,
    reason = "NetworkBehaviour derives an event conversion for the Infallible limits behaviour"
)]
mod combined {
    use super::*;

    /// Limit handshakes and established connections independently of Kademlia.
    #[derive(NetworkBehaviour)]
    pub(in crate::directory) struct Network {
        /// Cap concurrent connections before consulting Kademlia.
        pub(super) limits: connection_limits::Behaviour,
        /// Authenticate peers and restrict outbound addresses.
        pub(super) directory: Pinned,
    }
}

pub(super) use combined::{Network, NetworkEvent};

impl Network {
    /// Listen only at the configured local endpoint with the profile's Noise identity.
    pub(super) fn listen(
        key: &Keypair,
        mut addresses: HashMap<PeerId, Multiaddr>,
        contacts: Contacts,
    ) -> Result<Swarm<Self>, &'static str> {
        let local = key.public().to_peer_id();
        let listen = addresses.remove(&local).ok_or(INVALID)?;
        let protocol =
            StreamProtocol::try_from_owned(format!("/mairc/directory/kad/1/{}", contacts.scope))
                .map_err(|_| INVALID)?;
        let mut config = kad::Config::new(protocol);
        config
            .set_kbucket_inserts(kad::BucketInserts::Manual)
            .set_record_filtering(kad::StoreInserts::FilterBoth)
            .set_caching(kad::Caching::Disabled)
            .set_provider_publication_interval(None)
            .set_publication_interval(None)
            .set_replication_interval(None)
            .set_periodic_bootstrap_interval(None)
            .set_query_timeout(DEADLINE)
            .set_substreams_timeout(DEADLINE)
            .set_max_packet_size(8192);
        let mut kad = kad::Behaviour::with_config(local, contacts, config);
        kad.set_mode(Some(kad::Mode::Server));
        for (peer, address) in &addresses {
            kad.add_address(peer, address.clone());
        }
        let limits = connection_limits::ConnectionLimits::default()
            .with_max_pending_incoming(Some(16))
            .with_max_pending_outgoing(Some(16))
            .with_max_established_per_peer(Some(2));
        let network = Self {
            limits: connection_limits::Behaviour::new(limits),
            directory: Pinned { addresses, kad },
        };
        let mut mux = yamux::Config::default();
        mux.set_max_num_streams(16);
        let transport = tcp::tokio::Transport::new(tcp::Config::default())
            .upgrade(upgrade::Version::V1)
            .authenticate(noise::Config::new(key).map_err(|_| UNAVAILABLE)?)
            .multiplex(mux)
            .timeout(DEADLINE)
            .boxed();
        let config = swarm::Config::with_tokio_executor()
            .with_max_negotiating_inbound_streams(8)
            .with_idle_connection_timeout(Duration::from_secs(30));
        let mut swarm = Swarm::new(transport, network, local, config);
        swarm.listen_on(listen).map_err(|_| UNAVAILABLE)?;
        Ok(swarm)
    }

    /// Access the private Kademlia protocol.
    pub(super) fn kad(&mut self) -> &mut kad::Behaviour<Contacts> {
        &mut self.directory.kad
    }

    /// Replicate only to the explicitly configured remote members.
    pub(super) fn publish(&mut self, record: kad::Record) -> kad::QueryId {
        self.directory.kad.put_record_to(
            record,
            self.directory.addresses.keys().copied(),
            kad::Quorum::All,
        )
    }
}

/// Attach a Kademlia handler only after the authenticated remote is authorized.
pub(super) struct Pinned {
    addresses: HashMap<PeerId, Multiaddr>,
    kad: kad::Behaviour<Contacts>,
}

impl Pinned {
    fn address(&self, peer: Option<PeerId>) -> Result<&Multiaddr, ConnectionDenied> {
        peer.and_then(|id| self.addresses.get(&id))
            .ok_or_else(|| ConnectionDenied::new(INVALID))
    }
}

impl NetworkBehaviour for Pinned {
    type ConnectionHandler = THandler<kad::Behaviour<Contacts>>;
    type ToSwarm = kad::Event;

    fn handle_pending_outbound_connection(
        &mut self,
        _: ConnectionId,
        peer: Option<PeerId>,
        addresses: &[Multiaddr],
        _: Endpoint,
    ) -> Result<Vec<Multiaddr>, ConnectionDenied> {
        // Swarm would append our result to explicit dial options. Accept
        // peer-only requests, so no unchecked address can survive that merge.
        if !addresses.is_empty() {
            return Err(ConnectionDenied::new(INVALID));
        }
        Ok(vec![self.address(peer)?.clone()])
    }

    fn handle_established_inbound_connection(
        &mut self,
        id: ConnectionId,
        peer: PeerId,
        local: &Multiaddr,
        remote: &Multiaddr,
    ) -> Result<THandler<Self>, ConnectionDenied> {
        self.address(Some(peer))?;
        self.kad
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
        self.address(Some(peer))?;
        self.kad
            .handle_established_outbound_connection(id, peer, addr, role, port)
    }

    fn on_swarm_event(&mut self, event: FromSwarm<'_>) {
        self.kad.on_swarm_event(event);
    }

    fn on_connection_handler_event(
        &mut self,
        peer: PeerId,
        id: ConnectionId,
        event: THandlerOutEvent<Self>,
    ) {
        self.kad.on_connection_handler_event(peer, id, event);
    }

    fn poll(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<ToSwarm<Self::ToSwarm, THandlerInEvent<Self>>> {
        let mut action = self.kad.poll(cx);
        if let Poll::Ready(ToSwarm::Dial { opts }) = &mut action
            && let Some(peer) = opts.get_peer_id()
        {
            // Kademlia requests a dial by peer ID and tracks pending RPCs by
            // peer. Reusing the listener port can collide with TIME_WAIT on
            // an immediate restart. Directory traffic needs no hole punching.
            // Keep address selection in handle_pending_outbound_connection.
            *opts = DialOpts::peer_id(peer).allocate_new_port().build();
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lookup_dials_from_a_fresh_port_even_with_a_matching_listener() {
        use futures_util::StreamExt;
        use libp2p::multiaddr::Protocol;
        use libp2p::swarm::SwarmEvent;

        // Observe an actual TCP dial. Whether immediate port reuse would
        // succeed or fail depends on the host's TCP stack.
        let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let remote = probe.local_addr().unwrap();
        let key = Keypair::generate_ed25519();
        let addresses = HashMap::from([
            (
                key.public().to_peer_id(),
                "/ip4/127.0.0.1/tcp/0".parse().unwrap(),
            ),
            (
                PeerId::random(),
                Multiaddr::from(remote.ip()).with(Protocol::Tcp(remote.port())),
            ),
        ]);
        let contacts = Contacts::new("test", Default::default()).unwrap();
        let mut swarm = Network::listen(&key, addresses, contacts).unwrap();
        tokio::time::timeout(DEADLINE, async {
            let listening = loop {
                if let SwarmEvent::NewListenAddr { address, .. } = swarm.select_next_some().await
                    && let Some(Protocol::Tcp(port)) = address.iter().last()
                {
                    break port;
                }
            };
            swarm
                .behaviour_mut()
                .kad()
                .get_record(kad::RecordKey::new(&"lookup"));
            loop {
                tokio::select! {
                    _ = swarm.select_next_some() => {}
                    result = probe.accept() => {
                        let (_socket, source) = result.unwrap();
                        assert_ne!(source.port(), listening);
                        break;
                    }
                }
            }
        })
        .await
        .expect("directory lookup never dialed its configured peer");
    }

    #[test]
    fn pins_guard_handlers_and_the_actual_dial_plan() {
        let local = Keypair::generate_ed25519().public().to_peer_id();
        let peer = Keypair::generate_ed25519().public().to_peer_id();
        let stranger = Keypair::generate_ed25519().public().to_peer_id();
        let contacts = Contacts::new("test", Default::default()).unwrap();
        let approved: Multiaddr = "/ip4/127.0.0.1/tcp/1234".parse().unwrap();
        let learned: Multiaddr = "/ip4/127.0.0.1/tcp/5678".parse().unwrap();
        let mut network = Pinned {
            addresses: HashMap::from([(peer, approved.clone())]),
            kad: kad::Behaviour::new(local, contacts),
        };
        network.kad.add_address(&peer, learned.clone());
        let id = ConnectionId::new_unchecked(1);
        let dialer = Endpoint::Dialer;
        for target in [None, Some(stranger), Some(local)] {
            assert!(
                network
                    .handle_pending_outbound_connection(id, target, &[], dialer)
                    .is_err()
            );
        }
        assert!(
            network
                .handle_established_inbound_connection(id, stranger, &approved, &learned)
                .is_err()
        );
        assert!(
            network
                .handle_established_outbound_connection(
                    id,
                    stranger,
                    &approved,
                    dialer,
                    PortUse::New
                )
                .is_err()
        );
        assert!(
            network
                .handle_pending_outbound_connection(id, Some(peer), &[learned], dialer)
                .is_err()
        );
        assert_eq!(
            network
                .handle_pending_outbound_connection(id, Some(peer), &[], dialer)
                .unwrap(),
            vec![approved]
        );
    }
}
