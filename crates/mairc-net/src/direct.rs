//! Bilateral TCP offers for the normal Noise transport.
//!
//! A caller must name the current pair and install an offer signed by that
//! peer for the caller. A listener separately opts in to each incoming pin.
//! Neither side learns candidate addresses from unauthenticated network input.

use std::io::BufRead;
use std::net::SocketAddr;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use libp2p_identity::{Keypair, PeerId, PublicKey};
use serde::{Deserialize, Serialize};

use crate::contact::lowercase_hex;
use crate::paths::{Approval, unicast};

const DOMAIN: &[u8] = b"mairc/direct-offer/v1\0";
const INVALID: &str = "invalid direct offer";
const DAY: u64 = 86_400;

/// Listener and consent for each direct pair. A dial-only hub omits listen.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    /// Numeric local bind address. An operator may advertise a different NAT address.
    pub(crate) listen: Option<SocketAddr>,
    /// At most one entry per active pair, checked by the common route registry.
    pub(crate) peers: Vec<Peer>,
}

/// A listener opt-in, an outbound offer, or both.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Peer {
    /// The exact local pairing this consent belongs to.
    pub(crate) pair: Approval,
    /// Allow the corresponding Noise peer on the direct listener.
    pub(crate) accept: bool,
    /// Independent permission to dial the other operator's endpoint.
    pub(crate) offer: Option<Offer>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    hub_id: String,
    recipient_peer: PeerId,
    address: SocketAddr,
    lifetime_secs: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Consent {
    version: u8,
    hub_id: String,
    peer_id: PeerId,
    recipient_peer: PeerId,
    address: SocketAddr,
    issued_ms: u64,
    expires_ms: u64,
}

/// A signed address disclosure, usable by one independently authorized peer.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Offer {
    consent: Consent,
    signature: String,
}

fn now_ms() -> Result<u64, &'static str> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| INVALID)?;
    elapsed.as_millis().try_into().map_err(|_| INVALID)
}

impl Consent {
    fn signing_bytes(&self) -> Result<Vec<u8>, &'static str> {
        let mut bytes = DOMAIN.to_vec();
        serde_json::to_writer(&mut bytes, self).map_err(|_| INVALID)?;
        Ok(bytes)
    }

    fn valid(&self) -> bool {
        self.version == 1
            && lowercase_hex(&self.hub_id, 32)
            && self.peer_id != self.recipient_peer
            && unicast(self.address)
            && self
                .expires_ms
                .checked_sub(self.issued_ms)
                .is_some_and(|lifetime| (1000..=DAY * 1000).contains(&lifetime))
    }

    fn live(&self, now: u64) -> bool {
        self.issued_ms <= now && now < self.expires_ms
    }
}

impl Offer {
    fn issue(key: &Keypair, request: Request, now: u64) -> Result<Self, &'static str> {
        if !(1..=DAY).contains(&request.lifetime_secs) {
            return Err(INVALID);
        }
        let consent = Consent {
            version: 1,
            hub_id: request.hub_id,
            peer_id: key.public().to_peer_id(),
            recipient_peer: request.recipient_peer,
            address: request.address,
            issued_ms: now,
            expires_ms: now
                .checked_add(request.lifetime_secs * 1000)
                .ok_or(INVALID)?,
        };
        if !consent.valid() {
            return Err(INVALID);
        }
        let signature = key.sign(&consent.signing_bytes()?).map_err(|_| INVALID)?;
        Ok(Self {
            consent,
            signature: hex::encode(signature),
        })
    }

    fn verify(&self, pair: &Approval, own: PeerId) -> Result<(), &'static str> {
        if !self.consent.valid()
            || self.consent.hub_id != pair.hub_id
            || self.consent.peer_id != pair.peer_id
            || self.consent.recipient_peer != own
            || !lowercase_hex(&self.signature, 128)
        {
            return Err(INVALID);
        }
        let public =
            PublicKey::try_decode_protobuf(pair.peer_id.as_ref().digest()).map_err(|_| INVALID)?;
        let signature = hex::decode(&self.signature).map_err(|_| INVALID)?;
        if public.to_peer_id() != pair.peer_id
            || !public.verify(&self.consent.signing_bytes()?, &signature)
        {
            return Err(INVALID);
        }
        Ok(())
    }

    /// Recheck time on every dial. An expired offer quietly falls back to Tor.
    pub(crate) fn destination(&self) -> Option<SocketAddr> {
        self.consent
            .live(now_ms().ok()?)
            .then_some(self.consent.address)
    }
}

impl Config {
    /// Check both operators' choices before binding or connecting any sockets.
    pub(crate) fn validate(&self, own: PeerId) -> Result<(), &'static str> {
        if self.peers.is_empty()
            || self.listen.is_some_and(|addr| !unicast(addr))
            || self.listen.is_some() != self.peers.iter().any(|p| p.accept)
        {
            return Err(INVALID);
        }
        for peer in &self.peers {
            if let Some(offer) = &peer.offer {
                offer.verify(&peer.pair, own)?;
            } else if !peer.accept {
                return Err(INVALID);
            }
        }
        Ok(())
    }
}

/// Sign a bounded address offer using the operator's existing identity.
pub(crate) fn issue(profile: &Path, input: impl BufRead) -> Result<String, &'static str> {
    let mut bytes = Vec::new();
    input
        .take(2049)
        .read_until(b'\n', &mut bytes)
        .map_err(|_| INVALID)?;
    if bytes.len() > 2048
        || bytes.last() != Some(&b'\n')
        || bytes.trim_ascii().first() != Some(&b'{')
    {
        return Err(INVALID);
    }
    let request = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    let key = crate::identity::load(profile)?;
    let offer = Offer::issue(&key, request, now_ms()?)?;
    serde_json::to_string(&offer).map_err(|_| INVALID)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const VECTOR: &str = include_str!("../../../testdata/vectors/federation/direct-offer.json");

    fn fixture() -> (Offer, Approval, PeerId) {
        let offer: Offer = serde_json::from_str(VECTOR).unwrap();
        let pair = Approval {
            hub_id: offer.consent.hub_id.clone(),
            peer_id: offer.consent.peer_id,
            generation: 7,
        };
        let own = offer.consent.recipient_peer;
        (offer, pair, own)
    }

    #[test]
    fn independent_signature_and_half_open_dial_window() {
        let (offer, pair, own) = fixture();
        let key = Keypair::ed25519_from_bytes([1; 32]).unwrap();
        let request = Request {
            hub_id: pair.hub_id.clone(),
            recipient_peer: own,
            address: "127.0.0.1:9452".parse().unwrap(),
            lifetime_secs: 60,
        };
        let issued = Offer::issue(&key, request, 100_000).unwrap();
        assert_eq!(
            serde_json::to_value(issued).unwrap(),
            serde_json::from_str::<Value>(VECTOR).unwrap()
        );
        offer.verify(&pair, own).unwrap();
        for (time, live) in [
            (99_999, false),
            (100_000, true),
            (159_999, true),
            (160_000, false),
        ] {
            assert_eq!(offer.consent.live(time), live);
        }
    }

    #[test]
    fn cannot_redirect_retarget_or_extend_an_offer() {
        let (offer, mut pair, own) = fixture();
        let other = Keypair::generate_ed25519().public().to_peer_id();
        assert!(offer.verify(&pair, other).is_err());
        for (field, replacement) in [
            ("address", json!("127.0.0.1:9453")),
            ("issued_ms", json!(99_999)),
            ("expires_ms", json!(160_001)),
            ("version", json!(2)),
        ] {
            let mut value: Value = serde_json::from_str(VECTOR).unwrap();
            value["consent"][field] = replacement;
            let changed: Offer = serde_json::from_value(value).unwrap();
            assert!(changed.verify(&pair, own).is_err());
        }
        pair.hub_id = "01".repeat(16);
        assert!(offer.verify(&pair, own).is_err());
        pair.hub_id = offer.consent.hub_id.clone();
        pair.peer_id = other;
        assert!(offer.verify(&pair, own).is_err());
    }

    #[test]
    fn direct_offer_limits_and_both_address_families() {
        let (_, pair, own) = fixture();
        let key = Keypair::ed25519_from_bytes([1; 32]).unwrap();
        let request = |address: &str, lifetime_secs| Request {
            hub_id: pair.hub_id.clone(),
            recipient_peer: own,
            address: address.parse().unwrap(),
            lifetime_secs,
        };
        for address in [
            "0.0.0.0:80",
            "224.0.0.1:80",
            "255.255.255.255:80",
            "127.0.0.1:0",
            "[::]:80",
            "[ff02::1]:80",
            "[::ffff:127.0.0.1]:80",
            "[fe80::1%3]:80",
        ] {
            assert!(
                Offer::issue(&key, request(address, 1), 1).is_err(),
                "{address}"
            );
        }
        for seconds in [0, DAY + 1, u64::MAX] {
            assert!(Offer::issue(&key, request("[::1]:80", seconds), 1).is_err());
        }
        assert!(Offer::issue(&key, request("[::1]:80", DAY), u64::MAX).is_err());
        for seconds in [1, DAY] {
            let offer = Offer::issue(&key, request("[::1]:9452", seconds), 1).unwrap();
            offer.verify(&pair, own).unwrap();
        }
    }
}
