//! Loopback SOCKS dialing and authenticated libp2p connections for the operator proof.

use libp2p_core::muxing::StreamMuxerExt;
use std::future::poll_fn;
use std::net::SocketAddr;
use std::task::Poll;

use async_socks5::{AddrKind, Error, UnsuccessfulReply};
use futures_util::io::{AsyncRead, AsyncWrite};
use libp2p_core::upgrade::{InboundConnectionUpgrade, OutboundConnectionUpgrade, UpgradeInfo};
use libp2p_identity::{Keypair, PeerId};
use multistream_select::{Negotiated, Version, dialer_select_proto, listener_select_proto};
use tokio::net::TcpStream;
use tokio_util::compat::TokioAsyncReadCompatExt;

use crate::paths::Socket;

/// Which side initiates multistream selection on this connection or stream.
#[derive(Clone, Copy)]
pub(crate) enum Role {
    /// Initiate negotiation.
    Dial,
    /// Respond to negotiation.
    Accept,
}

/// Require a v3 onion label and a nonzero destination port.
pub(crate) fn valid_endpoint(onion: &str, port: u16) -> bool {
    port != 0
        && onion.strip_suffix(".onion").is_some_and(|label| {
            label.len() == 56
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || matches!(b, b'2'..=b'7'))
        })
}

/// Connect through one numeric loopback proxy under the caller's deadline.
///
/// Only Tor validates the onion checksum and version bytes. The target is always
/// a SOCKS domain, never passed to a local resolver or a direct TCP dial.
pub(crate) async fn dial(
    proxy: SocketAddr,
    onion: &str,
    port: u16,
) -> Result<TcpStream, &'static str> {
    dial_classified(proxy, onion, port)
        .await
        .map_err(|error| match error {
            DialError::InvalidProxy => "invalid SOCKS proxy",
            DialError::InvalidEndpoint => "invalid onion endpoint",
            DialError::Refused(UnsuccessfulReply::Unassigned(0xf4)) => "Tor authorization required",
            _ => "SOCKS failed",
        })
}

/// Distinguish a working SOCKS proxy rejecting a target from a broken proxy.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum DialError {
    /// The local SOCKS proxy address is outside the allowed range.
    InvalidProxy,
    /// The destination is not a supported onion endpoint.
    InvalidEndpoint,
    /// The local proxy failed to provide a SOCKS CONNECT response.
    Proxy,
    /// The proxy understood the request and refused the onion endpoint.
    Refused(UnsuccessfulReply),
}

/// Connect through one numeric loopback proxy and retain the failure class.
pub(crate) async fn dial_classified(
    proxy: SocketAddr,
    onion: &str,
    port: u16,
) -> Result<TcpStream, DialError> {
    if !proxy.ip().is_loopback() || proxy.port() == 0 {
        return Err(DialError::InvalidProxy);
    }
    if !valid_endpoint(onion, port) {
        return Err(DialError::InvalidEndpoint);
    }
    let mut socket = TcpStream::connect(proxy)
        .await
        .map_err(|_| DialError::Proxy)?;
    let target = AddrKind::Domain(onion.to_owned(), port);
    async_socks5::connect(&mut socket, target, None)
        .await
        .map_err(|error| match error {
            Error::Response(reply) => DialError::Refused(reply),
            _ => DialError::Proxy,
        })?;
    Ok(socket)
}

/// Await explicit agreement before passing the stream to the next protocol.
pub(crate) async fn negotiate<T: AsyncRead + AsyncWrite + Unpin>(
    socket: T,
    role: Role,
    protocols: impl IntoIterator<Item = &'static str>,
) -> Result<(&'static str, Negotiated<T>), multistream_select::NegotiationError> {
    match role {
        Role::Dial => dialer_select_proto(socket, protocols, Version::V1).await,
        Role::Accept => listener_select_proto(socket, protocols).await,
    }
}

/// Adapt a TCP stream to the same byte interface as a live circuit or QUIC stream.
pub(crate) fn tcp(socket: TcpStream) -> Result<Socket, &'static str> {
    socket.set_nodelay(true).map_err(|_| "transport")?;
    Ok(Box::new(socket.compat()))
}

type Secure = libp2p_noise::Output<Negotiated<Socket>>;

/// A connection returned only after Noise authenticated the pinned peer.
pub(crate) type Connection = libp2p_yamux::Muxer<Negotiated<Secure>>;

/// Authenticate in either role before negotiating Yamux under the caller's deadline.
pub(crate) async fn authenticate(
    socket: TcpStream,
    key: &Keypair,
    expected: PeerId,
    role: Role,
) -> Result<Connection, &'static str> {
    let (_, connection) = pinned(Box::new(socket.compat()), key, role, |peer| {
        peer == expected
    })
    .await?;
    Ok(connection)
}

/// Check an authenticated identity against the current registry before allowing Yamux.
pub(crate) async fn pinned(
    socket: Socket,
    key: &Keypair,
    role: Role,
    approved: impl FnOnce(PeerId) -> bool,
) -> Result<(PeerId, Connection), &'static str> {
    let noise = libp2p_noise::Config::new(key).map_err(|_| "Noise setup failed")?;
    let (protocol, socket) = negotiate(socket, role, noise.protocol_info())
        .await
        .map_err(|_| "Noise negotiation failed")?;
    let (peer, secure) = match role {
        Role::Dial => noise.upgrade_outbound(socket, protocol).await,
        Role::Accept => noise.upgrade_inbound(socket, protocol).await,
    }
    .map_err(|_| "Noise authentication failed")?;
    if !approved(peer) {
        return Err("peer mismatch");
    }

    // Two streams per round. The first pair's FINs may still be in flight.
    let mut yamux = libp2p_yamux::Config::default();
    yamux.set_max_num_streams(4);
    let (protocol, socket) = negotiate(secure, role, yamux.protocol_info())
        .await
        .map_err(|_| "yamux negotiation failed")?;
    let connection = match role {
        Role::Dial => yamux.upgrade_outbound(socket, protocol).await,
        Role::Accept => yamux.upgrade_inbound(socket, protocol).await,
    }
    .map_err(|_| "yamux setup failed")?;
    Ok((peer, connection))
}

/// Drive Yamux until the stream operation finishes or the connection fails.
pub(crate) async fn drive<T>(
    connection: &mut Connection,
    work: impl Future<Output = Result<T, &'static str>>,
) -> Result<T, &'static str> {
    let mut work = std::pin::pin!(work);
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
                return Poll::Ready(Err("transport"));
            }
            return match work.as_mut().poll(cx) {
                Poll::Pending => Poll::Ready(Err("transport")),
                done => done,
            };
        }
        work.as_mut().poll(cx)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::time::timeout;

    const HOST: &str = "abcdefghijklmnopqrstuvwxyz234567abcdefghijklmnopqrstuvyd.onion";

    async fn request(listener: &TcpListener) -> TcpStream {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut greeting = [0; 3];
        socket.read_exact(&mut greeting).await.unwrap();
        assert_eq!(greeting, [5, 1, 0]);
        socket.write_all(&[5, 0]).await.unwrap();
        let mut header = [0; 5];
        socket.read_exact(&mut header).await.unwrap();
        assert_eq!(header, [5, 1, 0, 3, 62]);
        let mut domain = [0; 62];
        socket.read_exact(&mut domain).await.unwrap();
        assert_eq!(domain, HOST.as_bytes());
        assert_eq!(socket.read_u16().await.unwrap(), 4242);
        socket
    }

    #[tokio::test]
    async fn routes_only_valid_targets_through_loopback() {
        let proxy = "127.0.0.1:9050".parse().unwrap();
        for invalid in [
            "example.org",
            "127.0.0.1",
            "short.onion",
            &HOST.replace('a', "1"),
            &HOST.to_uppercase(),
        ] {
            assert_eq!(
                dial(proxy, invalid, 4242).await.unwrap_err(),
                "invalid onion endpoint"
            );
        }
        assert_eq!(
            dial(proxy, HOST, 0).await.unwrap_err(),
            "invalid onion endpoint"
        );
        for addr in ["127.0.0.1:0", "0.0.0.0:9050", "[::]:9050", "192.0.2.1:9050"] {
            assert_eq!(
                dial(addr.parse().unwrap(), HOST, 4242).await.unwrap_err(),
                "invalid SOCKS proxy"
            );
        }
    }

    #[tokio::test]
    async fn classified_dial_keeps_proxy_and_onion_failures_distinct() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cases: &[(&[u8], DialError)] = &[
            (&[], DialError::Proxy),
            (&[4, 5], DialError::Proxy),
            (
                &[5, 5],
                DialError::Refused(UnsuccessfulReply::ConnectionRefused),
            ),
            (
                &[5, 0xf4],
                DialError::Refused(UnsuccessfulReply::Unassigned(0xf4)),
            ),
        ];
        for (reply, expected) in cases {
            let server = async {
                request(&listener).await.write_all(reply).await.unwrap();
            };
            let (result, ()) = timeout(Duration::from_secs(5), async {
                tokio::join!(dial_classified(addr, HOST, 4242), server)
            })
            .await
            .unwrap();
            assert_eq!(&result.unwrap_err(), expected);
        }
    }

    #[tokio::test]
    async fn exact_domain_request_and_fail_closed_replies() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let replies: &[(&[u8], &str)] = &[
            (&[], "SOCKS failed"),
            (&[5, 0, 0, 1, 0], "SOCKS failed"),
            (&[4, 0, 0, 1, 0, 0, 0, 0, 0, 0], "SOCKS failed"),
            (&[5, 0, 1, 1, 0, 0, 0, 0, 0, 0], "SOCKS failed"),
            (&[5, 0, 0, 9], "SOCKS failed"),
            (&[5, 5], "SOCKS failed"),
            (&[5, 0xf4], "Tor authorization required"),
        ];
        for &(reply, error) in replies {
            let server = async {
                request(&listener).await.write_all(reply).await.unwrap();
            };
            let (result, ()) = timeout(Duration::from_secs(5), async {
                tokio::join!(dial(addr, HOST, 4242), server)
            })
            .await
            .unwrap();
            assert_eq!(result.unwrap_err(), error);
        }
    }

    #[tokio::test]
    async fn returned_tunnel_carries_both_rounds_of_real_noise_traffic() {
        use crate::proof::exchange;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = Keypair::generate_ed25519();
        let server = Keypair::generate_ed25519();
        let connect = async {
            let socket = dial(addr, HOST, 4242).await.unwrap();
            exchange(socket, &client, server.public().to_peer_id(), Role::Dial).await
        };
        let accept = async {
            // Terminate the test tunnel at the mock proxy itself.
            let mut socket = request(&listener).await;
            socket
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
            exchange(socket, &server, client.public().to_peer_id(), Role::Accept).await
        };
        timeout(Duration::from_secs(10), async {
            tokio::try_join!(connect, accept)
        })
        .await
        .unwrap()
        .unwrap();
    }

    #[tokio::test]
    async fn deadline_cancels_stalled_proxy_and_drops_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut attempt = Box::pin(dial(addr, HOST, 4242));
        let mut socket = timeout(Duration::from_secs(5), async {
            tokio::select! {
                socket = request(&listener) => socket,
                _ = &mut attempt => panic!("completed before SOCKS response"),
            }
        })
        .await
        .unwrap();
        tokio::time::pause();
        assert!(timeout(Duration::from_secs(10), attempt).await.is_err());
        tokio::time::resume();
        match timeout(Duration::from_secs(5), socket.read(&mut [0]))
            .await
            .unwrap()
        {
            Ok(bytes) => assert_eq!(bytes, 0),
            Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset),
        }
    }
}
