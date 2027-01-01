//! A single opaque request and acknowledgment on an authenticated Yamux stream.

use std::future::poll_fn;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures_util::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use libp2p_core::muxing::StreamMuxerExt;
use libp2p_yamux::Stream;
use multistream_select::NegotiationError;

use crate::transport::{Connection, Role, drive, negotiate};

const VERSIONS: &[&str] = &["/mairc/federation/dm/1"];
const PROTECTED: &str = "/mairc/federation/dm/2";
const ACCEPT: &[&str] = &[PROTECTED, "/mairc/federation/dm/1"];
const FAILED: &str = "transport";

// multistream-select reports both EOF and a final explicit rejection as
// NegotiationError::Failed. Turn EOF during selection into a transport error.
struct Selecting<'a, S>(&'a mut S);

impl<S: AsyncRead + Unpin> AsyncRead for Selecting<'_, S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        match Pin::new(&mut *self.0).poll_read(cx, buf) {
            Poll::Ready(Ok(0)) if !buf.is_empty() => {
                Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()))
            }
            other => other,
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Selecting<'_, S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut *self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.0).poll_flush(cx)
    }
    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.0).poll_close(cx)
    }
}

/// Negotiate the newest common application format, distinguishing rejection from disconnect.
pub(crate) async fn select<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut S,
    role: Role,
    versions: &[&'static str],
) -> Result<&'static str, &'static str> {
    // V1 waits for agreement and flushes its frames before releasing the borrow.
    match negotiate(Selecting(socket), role, versions.iter().copied()).await {
        Ok((protocol, _)) => Ok(protocol),
        Err(NegotiationError::Failed) if matches!(role, Role::Dial) => Err("incompatible"),
        Err(_) => Err(FAILED),
    }
}

/// Open a fresh stream for one attempt. Each direction has an independent
/// connection budget, so a stalled inbound attempt cannot block outbound calls.
pub(crate) async fn transaction<T, F>(
    connection: Connection,
    role: Role,
    operation: impl FnOnce(&'static str, Stream) -> F,
) -> Result<T, &'static str>
where
    F: Future<Output = Result<T, &'static str>>,
{
    let versions = match role {
        Role::Dial => VERSIONS,
        Role::Accept => ACCEPT,
    };
    transaction_with_versions(connection, role, versions, operation).await
}

/// A pinned, negotiated stream awaiting the daemon's authorization to send.
/// No DM bytes have been requested or committed for this attempt yet.
pub(crate) struct Prepared {
    connection: Connection,
    protocol: &'static str,
    stream: Stream,
}

impl Prepared {
    /// Use exactly one authorized payload and complete its acknowledgment.
    pub(crate) async fn exchange<T, F>(
        mut self,
        operation: impl FnOnce(&'static str, Stream) -> F,
    ) -> Result<T, &'static str>
    where
        F: Future<Output = Result<T, &'static str>>,
    {
        let result = drive(&mut self.connection, operation(self.protocol, self.stream)).await?;
        self.connection.close().await.map_err(|_| FAILED)?;
        Ok(result)
    }
}

/// Finish negotiation before committing an optional route to a DM attempt.
pub(crate) async fn prepare(
    connection: Connection,
    protected: bool,
) -> Result<Prepared, &'static str> {
    let versions = if protected { &[PROTECTED] } else { VERSIONS };
    prepare_with_versions(connection, Role::Dial, versions).await
}

async fn transaction_with_versions<T, F>(
    connection: Connection,
    role: Role,
    versions: &[&'static str],
    operation: impl FnOnce(&'static str, Stream) -> F,
) -> Result<T, &'static str>
where
    F: Future<Output = Result<T, &'static str>>,
{
    prepare_with_versions(connection, role, versions)
        .await?
        .exchange(operation)
        .await
}

async fn prepare_with_versions(
    mut connection: Connection,
    role: Role,
    versions: &[&'static str],
) -> Result<Prepared, &'static str> {
    let mut stream = poll_fn(|cx| match role {
        Role::Dial => connection.poll_outbound_unpin(cx),
        Role::Accept => connection.poll_inbound_unpin(cx),
    })
    .await
    .map_err(|_| FAILED)?;
    let protocol = drive(&mut connection, select(&mut stream, role, versions)).await?;
    Ok(Prepared {
        connection,
        protocol,
        stream,
    })
}

/// Application payload ceiling, excluding the u32 length prefix.
pub(crate) const MAX: usize = 8192;

/// Read one frame and require the sender to have finished this half-stream.
pub(crate) async fn read(stream: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>, &'static str> {
    let mut header = [0; 4];
    stream.read_exact(&mut header).await.map_err(|_| FAILED)?;
    let len = u32::from_be_bytes(header) as usize;
    if !(1..=MAX).contains(&len) {
        return Err(FAILED);
    }
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes).await.map_err(|_| FAILED)?;
    if stream.read(&mut [0]).await.map_err(|_| FAILED)? != 0 {
        return Err(FAILED);
    }
    Ok(bytes)
}

/// Emit one frame and close only the sending half of the stream.
pub(crate) async fn write(
    stream: &mut (impl AsyncWrite + Unpin),
    bytes: &[u8],
) -> Result<(), &'static str> {
    if !(1..=MAX).contains(&bytes.len()) {
        return Err(FAILED);
    }
    stream
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .await
        .map_err(|_| FAILED)?;
    stream.write_all(bytes).await.map_err(|_| FAILED)?;
    stream.close().await.map_err(|_| FAILED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::authenticate;
    use libp2p_identity::Keypair;
    use std::time::Duration;
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::timeout;
    use tokio_util::compat::TokioAsyncReadCompatExt;

    async fn pinned_connections(
        listener: &TcpListener,
        dialer: &Keypair,
        recipient: &Keypair,
    ) -> (Connection, Connection) {
        let dial = async {
            let socket = TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            socket.set_nodelay(true).unwrap();
            authenticate(socket, dialer, recipient.public().to_peer_id(), Role::Dial)
                .await
                .unwrap()
        };
        let accept = async {
            let (socket, _) = listener.accept().await.unwrap();
            socket.set_nodelay(true).unwrap();
            authenticate(
                socket,
                recipient,
                dialer.public().to_peer_id(),
                Role::Accept,
            )
            .await
            .unwrap()
        };
        tokio::join!(dial, accept)
    }

    #[tokio::test]
    async fn protected_offer_never_negotiates_an_ordinary_dm() {
        let a = Keypair::generate_ed25519();
        let b = Keypair::generate_ed25519();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        timeout(Duration::from_secs(10), async {
            let (sender, receiver) = pinned_connections(&listener, &a, &b).await;
            let (offer, old) = tokio::join!(
                prepare(sender, true),
                prepare_with_versions(receiver, Role::Accept, VERSIONS),
            );
            assert!(matches!(offer, Err("incompatible")));
            assert!(matches!(old, Err(FAILED)));

            // A fresh ordinary call on the very same authenticated pair still works.
            for (protected, expected) in [(false, VERSIONS[0]), (true, PROTECTED)] {
                let (sender, receiver) = pinned_connections(&listener, &a, &b).await;
                let dial = async {
                    prepare(sender, protected)
                        .await
                        .unwrap()
                        .exchange(|version, mut stream| async move {
                            assert_eq!(version, expected);
                            write(&mut stream, b"opaque").await?;
                            read(&mut stream).await
                        })
                        .await
                };
                let accept =
                    transaction(receiver, Role::Accept, |version, mut stream| async move {
                        assert_eq!(version, expected);
                        assert_eq!(read(&mut stream).await?, b"opaque");
                        write(&mut stream, b"receipt").await
                    });
                let (reply, accepted) = tokio::join!(dial, accept);
                assert_eq!(reply.unwrap(), b"receipt");
                accepted.unwrap();
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn pinned_dm_recovers_from_disjoint_versions_in_either_direction() {
        let current = Keypair::generate_ed25519();
        let newer = Keypair::generate_ed25519();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let newer_only: &[&str] = &["/mairc/federation/dm/2"];
        let overlapping: &[&str] = &[newer_only[0], VERSIONS[0]];
        let frame: serde_json::Value = serde_json::from_str(include_str!(
            "../../../testdata/vectors/federation/frames.json"
        ))
        .unwrap();
        let request = hex::decode(frame["frame"].as_str().unwrap()).unwrap();
        let ack = hex::decode(frame["replies"]["accepted"].as_str().unwrap()).unwrap();
        let request = &request[4..];
        let ack = &ack[4..];

        timeout(Duration::from_secs(10), async {
            for (
                dialer,
                recipient,
                incompatible_dial,
                incompatible_listen,
                compatible_dial,
                compatible_listen,
            ) in [
                (
                    &current,
                    &newer,
                    VERSIONS,
                    newer_only,
                    VERSIONS,
                    overlapping,
                ),
                (
                    &newer,
                    &current,
                    newer_only,
                    VERSIONS,
                    overlapping,
                    VERSIONS,
                ),
            ] {
                let (outbound, inbound) = pinned_connections(&listener, dialer, recipient).await;
                let unexpected = |_: &'static str, _: Stream| async {
                    Err::<(), _>("incompatible peers reached the application")
                };
                let (refused, listener_error) = tokio::join!(
                    transaction_with_versions(outbound, Role::Dial, incompatible_dial, unexpected),
                    transaction_with_versions(
                        inbound,
                        Role::Accept,
                        incompatible_listen,
                        unexpected
                    ),
                );
                assert_eq!(refused, Err("incompatible"));
                assert_eq!(listener_error, Err(FAILED));

                // An overlapping offer resumes the exchange under the same pins.
                let (outbound, inbound) = pinned_connections(&listener, dialer, recipient).await;
                let (answered, received) = tokio::join!(
                    transaction_with_versions(
                        outbound,
                        Role::Dial,
                        compatible_dial,
                        |version, mut stream| async move {
                            assert_eq!(version, VERSIONS[0]);
                            write(&mut stream, request).await?;
                            read(&mut stream).await
                        }
                    ),
                    transaction_with_versions(
                        inbound,
                        Role::Accept,
                        compatible_listen,
                        |version, mut stream| async move {
                            assert_eq!(version, VERSIONS[0]);
                            let body = read(&mut stream).await?;
                            write(&mut stream, ack).await?;
                            Ok(body)
                        }
                    ),
                );
                assert_eq!(answered.unwrap().as_slice(), ack);
                assert_eq!(received.unwrap().as_slice(), request);
            }
        })
        .await
        .expect("pinned DM version exchanges timed out");
    }

    #[tokio::test]
    async fn version_vectors_negotiate_the_expected_common_protocol() {
        const V1: &str = "/mairc/federation/dm/1";
        const V2: &str = "/mairc/federation/dm/2";
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Case {
            dial: Vec<String>,
            listen: Vec<String>,
            expected: String,
        }
        fn protocol(value: &str) -> &'static str {
            match value {
                V1 => V1,
                V2 => V2,
                _ => panic!("unsupported test vector protocol"),
            }
        }
        let cases: Vec<Case> = serde_json::from_str(include_str!(
            "../../../testdata/vectors/federation/versions.json"
        ))
        .unwrap();
        assert_eq!(VERSIONS, &[V1]);
        assert!(!cases.is_empty());
        for case in cases {
            let dial: Vec<_> = case.dial.iter().map(|v| protocol(v)).collect();
            let listen: Vec<_> = case.listen.iter().map(|v| protocol(v)).collect();
            let (a, b) = tokio::io::duplex(512);
            let (actual, accepted) =
                tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    // The incompatible dialer must close its endpoint so
                    // the listener waiting for another offer sees EOF.
                    tokio::join!(
                        async move { select(&mut a.compat(), Role::Dial, &dial).await },
                        async move { select(&mut b.compat(), Role::Accept, &listen).await },
                    )
                })
                .await
                .expect("version negotiation timed out");
            if case.expected == "incompatible" {
                assert_eq!(actual, Err("incompatible"));
                assert!(accepted.is_err());
            } else {
                let expected = protocol(&case.expected);
                assert_eq!(actual, Ok(expected));
                assert_eq!(accepted, Ok(expected));
            }
        }
    }

    #[tokio::test]
    async fn overlap_disjoint_and_disconnect() {
        let old = &["/test/old"][..];
        let new = &["/test/new"][..];
        let both = &["/test/new", "/test/old"][..];
        for (dial, accept, expected) in [
            (old, both, Ok(old[0])),
            (both, old, Ok(old[0])),
            (both, both, Ok(new[0])),
            (new, old, Err("incompatible")),
        ] {
            let (a, b) = tokio::io::duplex(512);
            let dialer = async move { select(&mut a.compat(), Role::Dial, dial).await };
            let listener = async move { select(&mut b.compat(), Role::Accept, accept).await };
            let (actual, accepted) = tokio::join!(dialer, listener);
            assert_eq!(actual, expected);
            if actual.is_ok() {
                assert_eq!(actual, accepted);
            }
        }
        let (a, b) = tokio::io::duplex(512);
        drop(b);
        assert_eq!(select(&mut a.compat(), Role::Dial, old).await, Err(FAILED));
    }

    #[tokio::test]
    async fn reject_invalid_length_truncation_and_trailing_data() {
        for bytes in [
            &[0, 0, 0, 0][..],
            &[0, 0, 32, 1],
            &[0, 0, 0],
            &[0, 0, 0, 2, 1],
            &[0, 0, 0, 1, 1, 1],
        ] {
            assert!(read(&mut &bytes[..]).await.is_err());
        }
        let mut frame = Vec::new();
        write(&mut frame, &[0xff; MAX]).await.unwrap();
        assert_eq!(read(&mut &frame[..]).await.unwrap(), vec![0xff; MAX]);
    }
}
