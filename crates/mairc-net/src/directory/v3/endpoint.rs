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
        Access::Public => super::super::public_seed::public(address),
    }
}
