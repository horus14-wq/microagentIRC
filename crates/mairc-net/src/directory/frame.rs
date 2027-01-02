//! One canonical scoped JSON packet per half stream across both RPC versions.

use futures_util::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{INVALID, UNAVAILABLE};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Packet<T> {
    scope: String,
    message: T,
}

pub(super) async fn send<S, T>(
    stream: &mut S,
    scope: &str,
    limit: usize,
    message: T,
) -> Result<(), &'static str>
where
    S: AsyncWrite + Unpin,
    T: Serialize,
{
    let bytes = serde_json::to_vec(&Packet {
        scope: scope.to_owned(),
        message,
    })
    .map_err(|_| INVALID)?;
    if bytes.len() > limit {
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

pub(super) async fn receive<S, T>(
    stream: &mut S,
    scope: &str,
    limit: usize,
) -> Result<T, &'static str>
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
    if !(1..=limit).contains(&size) {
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
