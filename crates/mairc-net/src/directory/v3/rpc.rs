//! A single scoped request per pinned Noise/Yamux connection.

use std::future::poll_fn;
use std::net::SocketAddr;
use std::time::Duration;

use libp2p_core::muxing::StreamMuxerExt;
use libp2p_identity::PeerId;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::time::timeout;

use super::super::{INVALID, UNAVAILABLE, frame};
use super::Node;
use super::auth::{Advert, Member, Result, check, key};
use super::record::Record;
use super::routing::{self, K, Key};
use super::store::Admission;
use crate::transport::{self, Role};

const PROTOCOL: &str = "/mairc/directory/rpc/3";
const LIMIT: usize = 16 * 1024;
const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Envelope<T> {
    sender: Advert,
    message: T,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Ping,
    Find { target: Key },
    Get { subject: PeerId },
    Put { record: Box<Record> },
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Reply {
    Alive,
    Neighbors {
        nodes: Vec<Advert>,
        record: Option<Box<Record>>,
    },
    Stored {
        digest: String,
    },
    Refused,
}

impl Node {
    pub(super) async fn call(&self, to: &Member, request: Request) -> Result<Reply> {
        let outcome = timeout(TIMEOUT, self.exchange(to, request, TcpStream::connect))
            .await
            .unwrap_or(Err(UNAVAILABLE));
        if outcome.is_err() {
            self.routes.borrow_mut().failed(to);
        }
        outcome
    }

    /// Validate the endpoint before transport setup and the remote pin
    /// before sending any application data. Tests supply a loopback connector.
    pub(super) async fn exchange<F>(
        &self,
        to: &Member,
        request: Request,
        connect: impl FnOnce(SocketAddr) -> F,
    ) -> Result<Reply>
    where
        F: Future<Output = std::io::Result<TcpStream>>,
    {
        let scope = &self.config.scope;
        // Private referrals need a current grant for this exact endpoint
        // before we dial, even if another server just vouched for them.
        scope.validate(to, self.now()?)?;
        check(to.peer_id != self.local())?;
        let socket = connect(to.address.ok_or(INVALID)?)
            .await
            .map_err(|_| UNAVAILABLE)?;
        let (_, mut mux) =
            transport::pinned(transport::tcp(socket)?, &self.key, Role::Dial, |peer| {
                peer == to.peer_id
            })
            .await?;
        let stream = poll_fn(|cx| mux.poll_outbound_unpin(cx))
            .await
            .map_err(|_| UNAVAILABLE)?;
        let reply: Envelope<Reply> = transport::drive(&mut mux, async {
            let (_, mut stream) = transport::negotiate(stream, Role::Dial, [PROTOCOL])
                .await
                .map_err(|_| UNAVAILABLE)?;
            let now = self.now()?;
            check(now < to.deadline())?;
            if let Request::Put { record } = &request {
                check(record.live(now))?;
            }
            let packet = Envelope {
                sender: self.advert(now)?,
                message: &request,
            };
            frame::send(&mut stream, &scope.id, LIMIT, packet).await?;
            frame::receive(&mut stream, &scope.id, LIMIT).await
        })
        .await?;
        let now = self.now()?;
        scope.verify(&reply.sender, now)?;
        let member = &reply.sender.body.member;
        check(member.peer_id == to.peer_id && member.address == to.address)?;
        match (&request, &reply.message) {
            (Request::Ping, Reply::Alive) | (Request::Put { .. }, Reply::Refused) => (),
            (Request::Put { record }, Reply::Stored { digest }) => {
                check(&record.digest()? == digest)?
            }
            (
                Request::Find { .. },
                Reply::Neighbors {
                    nodes,
                    record: None,
                },
            ) => check(nodes.len() <= K)?,
            (Request::Get { subject }, Reply::Neighbors { nodes, record }) => {
                check(nodes.len() <= K)?;
                if let Some(record) = record {
                    record.validate(scope, *subject, now)?;
                }
            }
            _ => return Err(INVALID),
        }
        self.routes.borrow_mut().observe(reply.sender, now);
        Ok(reply.message)
    }

    pub(super) async fn serve(&self, socket: TcpStream, source: SocketAddr) {
        if let Ok(Ok(Some(server))) = timeout(TIMEOUT, self.incoming(socket, source)).await {
            // Never relay an address learned from an inbound connection
            // until it accepts a fresh, pinned outbound challenge.
            let _ = self.call(&server, Request::Ping).await;
        }
    }

    async fn incoming(&self, socket: TcpStream, source: SocketAddr) -> Result<Option<Member>> {
        let scope = &self.config.scope;
        let (peer, mut mux) =
            transport::pinned(transport::tcp(socket)?, &self.key, Role::Accept, |peer| {
                peer != self.local() && key(peer).is_ok()
            })
            .await?;
        let stream = poll_fn(|cx| mux.poll_inbound_unpin(cx))
            .await
            .map_err(|_| UNAVAILABLE)?;
        let visit = transport::drive(&mut mux, async {
            let (_, mut stream) = transport::negotiate(stream, Role::Accept, [PROTOCOL])
                .await
                .map_err(|_| UNAVAILABLE)?;
            let incoming: Envelope<Request> = frame::receive(&mut stream, &scope.id, LIMIT).await?;
            let now = self.now()?;
            scope.verify(&incoming.sender, now)?;
            let member = incoming.sender.body.member;
            check(member.peer_id == peer)?;
            let probe = !matches!(incoming.message, Request::Ping)
                && member.address.is_some_and(|a| a.ip() == source.ip())
                && !self.routes.borrow().contains(peer, now);
            let message = self.handle(&member, incoming.message, now)?;
            let packet = Envelope {
                sender: self.advert(self.now()?)?,
                message,
            };
            frame::send(&mut stream, &scope.id, LIMIT, packet).await?;
            Ok(probe.then_some(member))
        })
        .await?;
        let _ = mux.close().await;
        Ok(visit)
    }

    fn handle(&self, source: &Member, request: Request, now: u64) -> Result<Reply> {
        check(self.config.bind.is_some())?;
        self.store.borrow().healthy()?;
        let closest = |target: &Key| self.routes.borrow().closest(target, source.peer_id, now);
        match request {
            Request::Ping => Ok(Reply::Alive),
            Request::Find { target } => Ok(Reply::Neighbors {
                nodes: closest(&target),
                record: None,
            }),
            Request::Get { subject } => {
                key(subject)?;
                let target = routing::record_key(&self.config.scope.id, subject);
                let record = self.store.borrow().get(subject, now).cloned().map(Box::new);
                Ok(Reply::Neighbors {
                    nodes: closest(&target),
                    record,
                })
            }
            Request::Put { record } => {
                let owner = record.body.owner.peer_id;
                // A router may forward a live signed value during repair.
                // A client may only originate its own publication.
                check(owner == source.peer_id || source.address.is_some())?;
                record.validate(&self.config.scope, owner, now)?;
                let digest = record.digest()?;
                match self.store.borrow_mut().admit(*record, now, true)? {
                    Admission::Stored => Ok(Reply::Stored { digest }),
                    _ => Ok(Reply::Refused),
                }
            }
        }
    }
}
