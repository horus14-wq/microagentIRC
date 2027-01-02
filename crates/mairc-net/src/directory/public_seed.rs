//! Shared validation for an opt-in public bootstrap endpoint.
//!
//! Compiled by mairc-net and the optional discovery executable. This module
//! never performs I/O and has no access to credentials or private rosters.

use std::net::{IpAddr, SocketAddr};

use libp2p_identity::{KeyType, PeerId, PublicKey};
use serde::{Deserialize, Serialize};

/// The only fields an operator may put in a public directory reference.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Seed {
    /// Independent 16-byte public network ID as lowercase hex.
    pub(crate) network: String,
    /// Full Ed25519 Peer ID to pin in Noise.
    pub(crate) peer_id: PeerId,
    /// Numeric public routing endpoint.
    pub(crate) address: SocketAddr,
}

/// A selected listing projected to bootstrap data, with no relay metadata.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Approved {
    /// Explicitly chosen public server and network.
    pub(crate) seed: Seed,
    /// Exclusive signed event expiry in Unix seconds.
    pub(crate) expires_at: u64,
}

impl Seed {
    /// Check the public disclosure boundary before export and again before import.
    pub(crate) fn valid(&self) -> bool {
        self.network.len() == 32
            && self
                .network
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && ed25519(self.peer_id).is_some()
            && public(self.address)
    }
}

/// Decode the inline key and require an exact Ed25519 identity round trip.
pub(crate) fn ed25519(id: PeerId) -> Option<PublicKey> {
    let key = PublicKey::try_decode_protobuf(id.as_ref().digest()).ok()?;
    (key.key_type() == KeyType::Ed25519 && key.to_peer_id() == id).then_some(key)
}

// This allowlist deliberately omits transition mechanisms and special assignments.
// Numeric IPs avoid following DNS changes after review.
/// Allow only public unicast endpoints with an unprivileged port.
pub(crate) fn public(address: SocketAddr) -> bool {
    if address.port() < 1024 || matches!(address, SocketAddr::V6(v6) if v6.scope_id() != 0) {
        return false;
    }
    match address.ip() {
        IpAddr::V4(ip) => !matches!(
            ip.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 168, ..]
                | [192, 0, 0 | 2, _]
                | [192, 88, 99, _]
                | [198, 18..=19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
        ),
        IpAddr::V6(ip) => {
            let [first, second, ..] = ip.segments();
            (0x2000..=0x3fff).contains(&first)
                && !matches!(
                    (first, second),
                    (0x2001, 0..=0x01ff | 0x0db8) | (0x2002, _) | (0x3fff, 0..=0x0fff)
                )
        }
    }
}
