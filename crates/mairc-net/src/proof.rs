//! A fixed request and reply on fresh streams in both directions, twice.

use std::future::poll_fn;
use std::pin::pin;
use std::task::Poll;
use std::time::{Duration, Instant};

use futures_util::io::{AsyncReadExt, AsyncWriteExt};
use libp2p_core::muxing::StreamMuxerExt;
use libp2p_identity::{Keypair, PeerId};
use libp2p_yamux::Stream;
use tokio::net::TcpStream;

use crate::transport::{Connection, Role, authenticate, negotiate};

const PROTOCOL: &str = "/mairc/proof/1";
const STREAM_ERROR: &str = "proof stream failed";

/// Prove bidirectional stream creation and reopening under the caller's deadline.
///
/// The cold measurement includes Noise, pin verification, Yamux and the first
/// exchange. The warm measurement covers local completion of two fresh streams.
/// Neither measurement includes final connection shutdown or proves a clean TCP close.
/// Completion closes the connection and grants no further access.
pub(crate) async fn exchange(
    socket: TcpStream,
    key: &Keypair,
    expected: PeerId,
    role: Role,
) -> Result<[Duration; 2], &'static str> {
    let cold = Instant::now();
    let mut connection = authenticate(socket, key, expected, role).await?;
    round(&mut connection, 1).await?;
    let first = cold.elapsed();
    let warm = Instant::now();
    round(&mut connection, 2).await?;
    let second = warm.elapsed();
    connection.close().await.map_err(|_| "yamux close failed")?;
    Ok([first, second])
}

async fn round(connection: &mut Connection, number: u8) -> Result<(), &'static str> {
    let stream = poll_fn(|cx| connection.poll_outbound_unpin(cx))
        .await
        .map_err(|_| STREAM_ERROR)?;
    let mut outbound = pin!(proof_stream(stream, Role::Dial, number));

    // Yamux sends the opening frame only on the first write. Poll the outbound
    // negotiation while waiting for the other peer's opening frame.
    let mut incoming = pin!(poll_fn(|cx| connection.poll_inbound_unpin(cx)));
    let (stream, sent) = tokio::select! {
        stream = &mut incoming => (stream, false),
        result = &mut outbound => {
            result?;
            (incoming.await, true)
        }
    };
    let inbound = proof_stream(stream.map_err(|_| STREAM_ERROR)?, Role::Accept, number);
    let mut work = pin!(async {
        tokio::try_join!(inbound, async {
            if !sent {
                outbound.await?;
            }
            Ok(())
        })
        .map(|_| ())
    });

    // Keep the connection moving while streams wait for data. A single poll
    // may deliver the last reply and a peer close, so drain buffered data first.
    poll_fn(|cx| {
        let progress = connection.poll_unpin(cx);
        if let Poll::Ready(Err(error)) = progress {
            let error = std::io::Error::from(error);
            let cause = error
                .get_ref()
                .and_then(|e| e.downcast_ref::<yamux::ConnectionError>());
            if !matches!(cause, Some(yamux::ConnectionError::Closed)) {
                return Poll::Ready(Err(STREAM_ERROR));
            }
            return match work.as_mut().poll(cx) {
                Poll::Pending => Poll::Ready(Err(STREAM_ERROR)),
                done => done,
            };
        }
        work.as_mut().poll(cx)
    })
    .await
}

async fn proof_stream(stream: Stream, role: Role, number: u8) -> Result<(), &'static str> {
    let (_, mut stream) = negotiate(stream, role, [PROTOCOL])
        .await
        .map_err(|_| "proof negotiation failed")?;
    let request = [b'?', number];
    let reply = [b'!', number];
    let mut received = [0; 2];
    let (send, expect) = match role {
        Role::Dial => (request, reply),
        Role::Accept => (reply, request),
    };
    if matches!(role, Role::Dial) {
        stream.write_all(&send).await.map_err(|_| STREAM_ERROR)?;
        stream.close().await.map_err(|_| STREAM_ERROR)?;
    }
    stream
        .read_exact(&mut received)
        .await
        .map_err(|_| STREAM_ERROR)?;
    if received != expect || stream.read(&mut [0]).await.map_err(|_| STREAM_ERROR)? != 0 {
        return Err("invalid proof");
    }
    if matches!(role, Role::Accept) {
        stream.write_all(&send).await.map_err(|_| STREAM_ERROR)?;
        stream.close().await.map_err(|_| STREAM_ERROR)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio::time::timeout;

    #[tokio::test]
    async fn pins_gate_both_roles_before_yamux_then_reconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let alice = Keypair::generate_ed25519();
        let bob = Keypair::generate_ed25519();
        let a = alice.public().to_peer_id();
        let b = bob.public().to_peer_id();
        let unknown = Keypair::generate_ed25519().public().to_peer_id();
        for (server_pin, client_pin) in [(b, a), (unknown, a), (b, unknown), (b, a)] {
            let client = async {
                let socket = TcpStream::connect(addr).await.unwrap();
                exchange(socket, &alice, server_pin, Role::Dial).await
            };
            let server = async {
                let (socket, _) = listener.accept().await.unwrap();
                exchange(socket, &bob, client_pin, Role::Accept).await
            };
            let (dialed, accepted) = timeout(Duration::from_secs(10), async {
                tokio::join!(client, server)
            })
            .await
            .unwrap();
            if server_pin != b {
                assert_eq!(dialed, Err("peer mismatch"));
                assert_eq!(accepted, Err("yamux negotiation failed"));
            } else if client_pin != a {
                assert_eq!(accepted, Err("peer mismatch"));
                assert_eq!(dialed, Err("yamux negotiation failed"));
            } else {
                dialed.unwrap();
                accepted.unwrap();
            }
        }
    }
}
