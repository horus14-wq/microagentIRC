//! Keep public routing separate from private, local and special-use destinations.

use std::net::{IpAddr, SocketAddr};

use super::auth::Access;

pub(super) fn allowed(access: Access, address: SocketAddr) -> bool {
    if !crate::paths::unicast(address) {
        return false;
    }
    match access {
        Access::Loopback => address.ip().is_loopback(),
        Access::Private { .. } => match address.ip() {
            IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
            IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
        },
        Access::Public => public(address),
    }
}

// This allowlist deliberately omits transition mechanisms and special assignments.
// Numeric IPs avoid following DNS changes after review.
fn public(address: SocketAddr) -> bool {
    if address.port() < 1024 {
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
