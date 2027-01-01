//! One bounded request on a direct, pinned Noise connection.

use std::cell::RefCell;
use std::future::poll_fn;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use futures_util::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use libp2p_core::muxing::StreamMuxerExt;
use libp2p_identity::{Keypair, PeerId};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::net::TcpStream;
use tokio::time::timeout;

use super::super::{INVALID, UNAVAILABLE};
use super::Clock;
use super::record::{Floor, Signed};
use super::roster::{Member, Roster};
use super::store::Store;
use crate::transport::{self, Role};

const PROTOCOL: &str = "/mairc/directory/rpc/2";
const PACKET_LIMIT: usize = 2048;
const DEADLINE: Duration = Duration::from_secs(5);

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Put { record: Signed },
    Get { hub_id: String, peer_id: PeerId },
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Reply {
    Stored { floor: Floor },
    Read { record: Option<Signed> },
    Refused,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Packet<T> {
    scope: String,
    message: T,
}

pub(super) async fn call(
    member: &Member,
    key: &Keypair,
    scope: &str,
    request: Request,
    clock: &Clock,
) -> Result<Reply, &'static str> {
    timeout(request.budget(clock)?, async {
        let socket = TcpStream::connect(member.address)
            .await
            .map_err(|_| UNAVAILABLE)?;
        let socket = transport::tcp(socket)?;
        let (_, mut connection) =
            transport::pinned(socket, key, Role::Dial, |peer| peer == member.peer_id).await?;
        let stream = poll_fn(|cx| connection.poll_outbound_unpin(cx))
            .await
            .map_err(|_| UNAVAILABLE)?;
        let reply = transport::drive(&mut connection, async {
            let (_, mut stream) = transport::negotiate(stream, Role::Dial, [PROTOCOL])
                .await
                .map_err(|_| UNAVAILABLE)?;
            request.budget(clock)?;
            send(&mut stream, scope, request).await?;
            receive(&mut stream, scope).await
        })
        .await?;
        // The reply was read through FIN. Closing the transport is best effort.
        Ok(reply)
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

impl Request {
    fn budget(&self, clock: &Clock) -> Result<Duration, &'static str> {
        if let Self::Put { record } = self {
            let now = clock.now()?;
            if !record.contact.live(now) {
                return Err(INVALID);
            }
            return Ok(DEADLINE.min(Duration::from_millis(record.contact.expires_ms - now)));
        }
        Ok(DEADLINE)
    }
}

pub(super) async fn serve(
    socket: TcpStream,
    key: Rc<Keypair>,
    roster: Rc<Roster>,
    store: Rc<RefCell<Store>>,
    clock: Arc<Clock>,
) {
    serve_with_reply(socket, key, roster, store, clock, Some).await;
}

/// Serve a pinned request and let the transport test drop the post-admission reply.
pub(super) async fn serve_with_reply(
    socket: TcpStream,
    key: Rc<Keypair>,
    roster: Rc<Roster>,
    store: Rc<RefCell<Store>>,
    clock: Arc<Clock>,
    reply_to_send: impl FnOnce(Reply) -> Option<Reply>,
) {
    let _ = timeout(DEADLINE, async {
        let socket = transport::tcp(socket)?;
        let (peer, mut connection) =
            transport::pinned(socket, &key, Role::Accept, |peer| roster.allows(peer)).await?;
        let stream = poll_fn(|cx| connection.poll_inbound_unpin(cx))
            .await
            .map_err(|_| UNAVAILABLE)?;
        transport::drive(&mut connection, async {
            let (_, mut stream) = transport::negotiate(stream, Role::Accept, [PROTOCOL])
                .await
                .map_err(|_| UNAVAILABLE)?;
            let request = receive(&mut stream, &roster.scope).await?;
            let now = clock.now()?;
            let reply = match handle(request, peer, &roster, &mut store.borrow_mut(), now) {
                Ok(reply) => reply,
                Err(INVALID) => Reply::Refused,
                Err(error) => return Err(error),
            };
            send(
                &mut stream,
                &roster.scope,
                reply_to_send(reply).ok_or(UNAVAILABLE)?,
            )
            .await
        })
        .await?;
        connection.close().await.map_err(|_| UNAVAILABLE)
    })
    .await;
}

fn handle(
    request: Request,
    source: PeerId,
    roster: &Roster,
    store: &mut Store,
    now: u64,
) -> Result<Reply, &'static str> {
    store.healthy()?;
    match request {
        Request::Put { record } => {
            if source != record.contact.peer_id || !roster.is_replica(&record.contact.hub_id) {
                return Err(INVALID);
            }
            let floor = record.verify(roster, now)?;
            store.accept(record, floor.clone(), true, now)?;
            Ok(Reply::Stored { floor })
        }
        Request::Get { hub_id, peer_id } => {
            roster.require_pin(&hub_id, peer_id)?;
            if !roster.is_replica(&hub_id) {
                return Err(INVALID);
            }
            Ok(Reply::Read {
                record: store.replica(&hub_id, now),
            })
        }
    }
}

async fn send<S, T>(stream: &mut S, scope: &str, message: T) -> Result<(), &'static str>
where
    S: AsyncWrite + Unpin,
    T: Serialize,
{
    let bytes = serde_json::to_vec(&Packet {
        scope: scope.to_owned(),
        message,
    })
    .map_err(|_| INVALID)?;
    if bytes.len() > PACKET_LIMIT {
        return Err(INVALID);
    }
    let size = u16::try_from(bytes.len()).map_err(|_| INVALID)?;
    stream
        .write_all(&size.to_be_bytes())
        .await
        .map_err(|_| UNAVAILABLE)?;
    stream.write_all(&bytes).await.map_err(|_| UNAVAILABLE)?;
    stream.close().await.map_err(|_| UNAVAILABLE)
}

async fn receive<S, T>(stream: &mut S, scope: &str) -> Result<T, &'static str>
where
    S: AsyncRead + Unpin,
    T: DeserializeOwned + Serialize,
{
    let mut header = [0; 2];
    stream
        .read_exact(&mut header)
        .await
        .map_err(|_| UNAVAILABLE)?;
    let size = usize::from(u16::from_be_bytes(header));
    if !(1..=PACKET_LIMIT).contains(&size) {
        return Err(INVALID);
    }
    let mut bytes = vec![0; size];
    stream
        .read_exact(&mut bytes)
        .await
        .map_err(|_| UNAVAILABLE)?;
    if stream.read(&mut [0]).await.map_err(|_| UNAVAILABLE)? != 0 {
        return Err(INVALID);
    }
    let packet: Packet<T> = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    if packet.scope != scope || serde_json::to_vec(&packet).map_err(|_| INVALID)? != bytes {
        return Err(INVALID);
    }
    Ok(packet.message)
}
