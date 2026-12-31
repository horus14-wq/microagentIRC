//! Operator-approved paths for existing hub pairs. An adapter carries one
//! duplex stream. The regular Noise handshake and DM protocol run inside it.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::task::{Context, Poll};

use futures_util::future::LocalBoxFuture;
use futures_util::io::{AsyncRead, AsyncWrite};
use libp2p_identity::{Keypair, PeerId};
use serde::Deserialize;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};

use crate::{contact, direct, identity, iroh_path, relay, transport};

const INVALID: &str = "invalid path configuration";
const FAILED: &str = "path unavailable";
const MAX_PAIRS: usize = 32;

/// Require a numeric unicast endpoint without ambiguous IPv6 scope.
pub(crate) fn unicast(addr: SocketAddr) -> bool {
    addr.port() != 0
        && !addr.ip().is_multicast()
        && !addr.ip().is_unspecified()
        && match addr.ip() {
            IpAddr::V4(ip) => !ip.is_broadcast(),
            IpAddr::V6(ip) => ip.to_ipv4_mapped().is_none() && !ip.is_unicast_link_local(),
        }
        && !matches!(addr, SocketAddr::V6(v6) if v6.scope_id() != 0)
}

/// A private opt-in is valid for exactly one active pairing generation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Approval {
    /// Full remote hub identity.
    pub(crate) hub_id: String,
    /// Current Noise pin from the independently verified pairing.
    pub(crate) peer_id: PeerId,
    /// Local generation returned by the operator's status command.
    pub(crate) generation: u64,
}

/// Duplex byte transport before the application Noise handshake.
pub(crate) trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}

/// One owned stream. Dropping it cancels any pending exchange.
pub(crate) type Socket = Box<dyn Duplex>;

/// Request a route to an approved remote endpoint without exposing DM data.
pub(crate) struct Dial {
    /// The expected remote hub peer.
    pub(crate) peer: PeerId,
    /// Dropping this sender signals an unavailable path.
    pub(crate) reply: oneshot::Sender<Socket>,
}

/// An inbound adapter stream bound to its expected inner Noise identity.
pub(crate) struct Incoming {
    /// Noise pin associated with the authenticated outer peer.
    pub(crate) peer: PeerId,
    /// The adapter retains ownership of its listener.
    pub(crate) socket: Socket,
}

/// A new link must pass the matching inner Noise check. Only the loopback
/// listener that receives Tor traffic may serve enrolled machines.
pub(crate) enum Admission {
    /// Existing Tor forwarding port.
    Tor,
    /// An independent TCP listener may only serve explicitly listed pairs.
    Direct(Rc<HashSet<PeerId>>),
    /// A relay or QUIC adapter has already authenticated the outer peer.
    Pinned(PeerId),
}

impl Admission {
    /// Test the verified inner identity against the listener's own consent.
    pub(crate) fn allows(&self, peer: PeerId) -> bool {
        match self {
            Self::Tor => true,
            Self::Direct(allowed) => allowed.contains(&peer),
            Self::Pinned(pin) => *pin == peer,
        }
    }
}

/// The selected non-Tor path for one pair and one generation.
#[derive(Clone)]
pub(crate) enum Target {
    /// Dial only the address covered by the recipient-specific signature.
    Direct(Rc<direct::Offer>),
    /// Ask a bounded adapter for one authenticated stream.
    Adapter(mpsc::Sender<Dial>),
}

impl Target {
    /// Open a single stream within the caller's connection deadline.
    pub(crate) async fn connect(self, peer: PeerId) -> Result<Socket, &'static str> {
        match self {
            Self::Direct(offer) => {
                let addr = offer.destination().ok_or(FAILED)?;
                let socket = TcpStream::connect(addr).await.map_err(|_| FAILED)?;
                transport::tcp(socket)
            }
            Self::Adapter(sender) => {
                let (reply, response) = oneshot::channel();
                sender.try_send(Dial { peer, reply }).map_err(|_| FAILED)?;
                response.await.map_err(|_| FAILED)
            }
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    version: u8,
    direct: Option<direct::Config>,
    relay: Option<relay::Config>,
    iroh: Option<iroh_path::Config>,
}

impl Config {
    fn parse(bytes: &[u8], own: PeerId) -> Result<Self, &'static str> {
        if bytes.len() > identity::PATHS_LIMIT || bytes.trim_ascii().first() != Some(&b'{') {
            return Err(INVALID);
        }
        // Serde also decodes positional arrays into structs. The only arrays
        // in a paths file are lists of peer objects. Decode the original bytes
        // again so duplicate keys still fail validation.
        if !object_shape(&serde_json::from_slice(bytes).map_err(|_| INVALID)?) {
            return Err(INVALID);
        }
        let config: Self = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
        if config.version != 1 {
            return Err(INVALID);
        }
        let mut peers = HashSet::new();
        let mut hubs = HashSet::new();
        for pair in config.approvals() {
            if pair.peer_id == own
                || !(1..=i64::MAX as u64).contains(&pair.generation)
                || !contact::lowercase_hex(&pair.hub_id, 32)
                || !peers.insert(pair.peer_id)
                || !hubs.insert(&pair.hub_id)
                || peers.len() > MAX_PAIRS
            {
                return Err(INVALID);
            }
        }
        if let Some(direct) = &config.direct {
            direct.validate(own)?;
        }
        if let Some(relay) = &config.relay {
            relay.validate(own)?;
        }
        if let Some(iroh) = &config.iroh {
            iroh.validate(own)?;
        }
        Ok(config)
    }

    fn approvals(&self) -> impl Iterator<Item = &Approval> {
        let direct = self
            .direct
            .iter()
            .flat_map(|c| c.peers.iter().map(|p| &p.pair));
        let relay = self
            .relay
            .iter()
            .flat_map(|c| c.peers.iter().map(|p| &p.pair));
        let iroh = self
            .iroh
            .iter()
            .flat_map(|c| c.peers.iter().map(|p| &p.pair));
        direct.chain(relay).chain(iroh)
    }
}

fn object_shape(value: &serde_json::Value) -> bool {
    value.as_object().is_some_and(|fields| {
        fields.iter().all(|(name, field)| match field {
            serde_json::Value::Array(items) => name == "peers" && items.iter().all(object_shape),
            serde_json::Value::Object(_) => object_shape(field),
            _ => true,
        })
    })
}

/// Validate before atomically replacing the private path file. An empty v1
/// configuration explicitly clears all opt-ins on the next supervised start.
pub(crate) fn store(profile: &Path, input: impl Read) -> Result<(), &'static str> {
    let mut bytes = Vec::new();
    input
        .take(identity::PATHS_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| INVALID)?;
    let own = identity::load(profile)?.public().to_peer_id();
    Config::parse(&bytes, own)?;
    identity::store_paths(profile, &bytes)
}

/// Only an explicit operator-supplied file enables optional routes.
pub(crate) struct Router {
    profile: PathBuf,
    config: Config,
    active: Option<Active>,
}

impl Router {
    /// Open a private file once at startup, before any address disclosure.
    pub(crate) fn load(profile: &Path, file: &Path, own: PeerId) -> Result<Self, &'static str> {
        let bytes = identity::load_paths(file)?;
        Ok(Self {
            profile: profile.to_owned(),
            config: Config::parse(&bytes, own)?,
            active: None,
        })
    }

    /// Apply only the intersection of the operator's file and the daemon's
    /// live approvals. Drop old listeners and queued streams before rebinding.
    pub(crate) fn replace(&mut self, key: &Keypair, approved: impl Fn(&Approval) -> bool) {
        let live: Vec<_> = self
            .config
            .approvals()
            .filter(|p| approved(p))
            .cloned()
            .collect();
        if self
            .active
            .as_ref()
            .is_some_and(|paths| paths.pairs == live)
        {
            return;
        }
        if live.is_empty() {
            self.active = None;
        } else {
            let active = self.active.get_or_insert_with(Active::default);
            active.update(self.config.clone(), &self.profile, key, live);
        }
    }

    /// Obtain an optional transport for an already authorized pair.
    pub(crate) fn target(&self, pin: PeerId) -> Option<Target> {
        self.active.as_ref()?.outgoing.get(&pin).cloned()
    }

    /// Drive transports even when one DM or spoke is always ready.
    pub(crate) fn poll_drivers(&mut self, cx: &mut Context<'_>) {
        if let Some(active) = &mut self.active {
            for adapter in active.adapters() {
                if let Some(task) = &mut adapter.driver
                    && task.as_mut().poll(cx).is_ready()
                {
                    adapter.driver = None;
                }
            }
        }
    }

    /// Queued inbound streams are scoped to one set of active pins.
    pub(crate) fn poll_accept(&mut self, cx: &mut Context<'_>) -> Poll<(Socket, Admission)> {
        let Some(active) = &mut self.active else {
            return Poll::Pending;
        };
        for adapter in active.adapters() {
            if let Poll::Ready(Some(inbound)) = adapter.incoming.poll_recv(cx) {
                return Poll::Ready((inbound.socket, Admission::Pinned(inbound.peer)));
            }
        }
        if let Some((listener, peers)) = &active.listener
            && let Poll::Ready(result) = listener.poll_accept(cx)
        {
            match result {
                Ok((socket, _)) => {
                    if let Ok(socket) = transport::tcp(socket) {
                        return Poll::Ready((socket, Admission::Direct(peers.clone())));
                    }
                    cx.waker().wake_by_ref();
                }
                Err(_) => active.listener = None,
            }
        }
        Poll::Pending
    }
}

type Driver = LocalBoxFuture<'static, Result<(), &'static str>>;

struct Adapter {
    pins: HashSet<PeerId>,
    outgoing: mpsc::Sender<Dial>,
    incoming: mpsc::Receiver<Incoming>,
    driver: Option<Driver>,
}

impl Adapter {
    fn update(
        slot: &mut Option<Self>,
        outgoing: &mut HashMap<PeerId, Target>,
        pins: HashSet<PeerId>,
        run: impl FnOnce(mpsc::Receiver<Dial>, mpsc::Sender<Incoming>) -> Driver,
    ) {
        // The immutable file binds each pin to one generation. Preserve live
        // connections on other transports when their approvals are unchanged.
        if pins.is_empty() {
            *slot = None;
            return;
        }
        if slot.as_ref().is_some_and(|old| old.pins != pins) {
            *slot = None;
        }
        let adapter = slot.get_or_insert_with(|| {
            let (tx, dials) = mpsc::channel(MAX_PAIRS);
            let (incoming, rx) = mpsc::channel(MAX_PAIRS);
            Self {
                pins,
                outgoing: tx,
                incoming: rx,
                driver: Some(run(dials, incoming)),
            }
        });
        for pin in &adapter.pins {
            outgoing.insert(*pin, Target::Adapter(adapter.outgoing.clone()));
        }
    }
}

#[derive(Default)]
struct Active {
    pairs: Vec<Approval>,
    listener: Option<(TcpListener, Rc<HashSet<PeerId>>)>,
    outgoing: HashMap<PeerId, Target>,
    relay: Option<Adapter>,
    iroh: Option<Adapter>,
}

impl Active {
    fn adapters(&mut self) -> impl Iterator<Item = &mut Adapter> {
        self.relay.iter_mut().chain(&mut self.iroh)
    }

    fn update(&mut self, config: Config, profile: &Path, key: &Keypair, pairs: Vec<Approval>) {
        self.pairs = pairs;
        self.outgoing.clear();
        if let Some(direct) = config.direct {
            self.direct(direct);
        }
        if let Some(mut relay) = config.relay {
            relay.peers.retain(|p| self.pairs.contains(&p.pair));
            let pins = relay.peers.iter().map(|p| p.pair.peer_id).collect();
            Adapter::update(
                &mut self.relay,
                &mut self.outgoing,
                pins,
                |dials, incoming| {
                    Box::pin(relay::run(
                        relay,
                        profile.to_owned(),
                        key.clone(),
                        dials,
                        incoming,
                    ))
                },
            );
        }
        if let Some(mut iroh) = config.iroh {
            iroh.peers.retain(|p| self.pairs.contains(&p.pair));
            let pins = iroh.peers.iter().map(|p| p.pair.peer_id).collect();
            Adapter::update(
                &mut self.iroh,
                &mut self.outgoing,
                pins,
                |dials, incoming| {
                    Box::pin(iroh_path::run(
                        iroh,
                        profile.to_owned(),
                        key.clone(),
                        dials,
                        incoming,
                    ))
                },
            );
        }
    }

    fn direct(&mut self, direct: direct::Config) {
        let mut incoming = HashSet::new();
        for peer in direct.peers {
            if !self.pairs.contains(&peer.pair) {
                continue;
            }
            if peer.accept {
                incoming.insert(peer.pair.peer_id);
            }
            if let Some(offer) = peer.offer {
                self.outgoing
                    .insert(peer.pair.peer_id, Target::Direct(Rc::new(offer)));
            }
        }
        if incoming.is_empty() {
            self.listener = None;
        } else if let Some((_, pins)) = &mut self.listener {
            *pins = Rc::new(incoming);
        } else if let Some(address) = direct.listen
            && let Ok(listener) = std::net::TcpListener::bind(address)
            && listener.set_nonblocking(true).is_ok()
            && let Ok(listener) = TcpListener::from_std(listener)
        {
            self.listener = Some((listener, Rc::new(incoming)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn config() -> (Value, PeerId, PeerId) {
        let offer: Value = serde_json::from_str(include_str!(
            "../../../testdata/vectors/federation/direct-offer.json"
        ))
        .unwrap();
        let consent = &offer["consent"];
        let pin = consent["peer_id"].as_str().unwrap().parse().unwrap();
        let own = consent["recipient_peer"].as_str().unwrap().parse().unwrap();
        let pair = json!({"hub_id":consent["hub_id"],"peer_id":pin,"generation":3});
        let direct = json!({"peers":[{"pair":pair,"accept":false,"offer":offer}]});
        (json!({"version":1,"direct":direct}), pin, own)
    }

    #[test]
    fn paths_reject_ambiguous_self_unsigned_and_unbounded_inputs() {
        let (valid, pin, own) = config();
        let parse = |value: &Value| Config::parse(&serde_json::to_vec(value).unwrap(), own);
        assert!(parse(&valid).is_ok());
        assert!(Config::parse(&serde_json::to_vec(&valid).unwrap(), pin).is_err());
        let peer = &valid["direct"]["peers"][0];
        let pair = &peer["pair"];
        let mut duplicate = valid.clone();
        duplicate["direct"]["peers"] = json!([peer, peer]);
        assert!(parse(&duplicate).is_err());
        for (path, bad) in [
            ("/version", json!(2)),
            ("/direct/peers", json!([])),
            ("/direct/peers/0/accept", json!(true)),
            ("/direct/peers/0/offer", Value::Null),
            ("/direct/peers/0/pair/generation", json!(0)),
            ("/direct/peers/0/pair/generation", json!(u64::MAX)),
            ("/direct/peers/0/pair", json!([pair["hub_id"], pin, 3])),
        ] {
            let mut changed = valid.clone();
            *changed.pointer_mut(path).unwrap() = bad;
            assert!(parse(&changed).is_err(), "{path}");
        }
        for invalid in [
            r#"{"version":1,"version":1}"#,
            r#"{"version":1,"discover":true}"#,
            "[1,null,null,null]",
        ] {
            assert!(Config::parse(invalid.as_bytes(), own).is_err());
        }
        let oversized = format!(r#"{{"version":1}}{}"#, " ".repeat(identity::PATHS_LIMIT));
        assert!(Config::parse(oversized.as_bytes(), own).is_err());
    }

    #[tokio::test]
    async fn only_live_approvals_activate_and_expired_offers_never_connect() {
        let (valid, pin, own) = config();
        let key = Keypair::ed25519_from_bytes([3; 32]).unwrap();
        assert_eq!(key.public().to_peer_id(), own);
        let mut router = Router {
            profile: PathBuf::new(),
            config: Config::parse(&serde_json::to_vec(&valid).unwrap(), own).unwrap(),
            active: None,
        };
        router.replace(&key, |p| p.generation == 4);
        assert!(router.target(pin).is_none());
        router.replace(&key, |p| p.generation == 3 && p.peer_id == pin);
        assert!(router.target(pin).unwrap().connect(pin).await.is_err());
        router.replace(&key, |_| false);
        assert!(router.target(pin).is_none());
        for admission in [
            Admission::Pinned(pin),
            Admission::Direct(Rc::new(HashSet::from([pin]))),
        ] {
            assert!(admission.allows(pin));
            assert!(!admission.allows(own));
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn private_configuration_replaces_atomically_after_validation() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = tmp.path().canonicalize().unwrap().join("profile");
        let key = identity::init(&profile).unwrap();
        let own = key.public().to_peer_id();
        let file = profile.join("paths.json");
        let empty = br#"{"version":1}"#;
        store(&profile, &empty[..]).unwrap();
        assert!(store(&profile, &br#"{"version":2}"#[..]).is_err());
        assert_eq!(identity::load_paths(&file).unwrap(), empty);
        store(&profile, &br#"{ "version": 1 }"#[..]).unwrap();
        assert!(Router::load(&profile, &file, own).unwrap().active.is_none());
        assert_eq!(identity::load(&profile).unwrap().public(), key.public());
        assert!(identity::load_paths(Path::new("paths.json")).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let link = profile.join("link");
            symlink(&file, &link).unwrap();
            assert!(identity::load_paths(&link).is_err());
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(identity::load_paths(&file).is_err());
            assert!(store(&profile, &empty[..]).is_err());
        }
    }
}
