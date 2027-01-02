//! Operator-only fixed and dynamic contact directories. No access to hub state.

mod files;
mod frame;
mod network;
mod public_seed;
mod store;
#[cfg(test)]
mod tests;
pub(crate) mod v2;
pub(crate) mod v3;

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use libp2p::futures::StreamExt;
use libp2p::kad::{Event, GetRecordOk, InboundRequest, QueryId, QueryResult, RecordKey};
use libp2p::multiaddr::Protocol;
use libp2p::swarm::SwarmEvent;
use libp2p::{Multiaddr, PeerId};
use libp2p_identity::{KeyType, Keypair, PublicKey};
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, BufReader};

use crate::contact::{lowercase_hex, peer};
use network::{Network, NetworkEvent};
use store::{Contacts, now_ms};

const INVALID: &str = "invalid directory input";
const UNAVAILABLE: &str = "directory unavailable";
const LINE_LIMIT: usize = 8192;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    group: String,
    members: Vec<Member>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    hub_id: String,
    peer_id: String,
    address: SocketAddr,
}

impl Config {
    fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        // Serde accepts positional arrays for structs. Check the shape, then
        // deserialize from the original bytes to catch duplicate fields too.
        let shape: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
        let members = shape
            .get("members")
            .and_then(|v| v.as_array())
            .ok_or(INVALID)?;
        if !members.iter().all(|member| member.is_object()) {
            return Err(INVALID);
        }
        serde_json::from_slice(bytes).map_err(|_| INVALID)
    }

    fn validate(self) -> Result<(Contacts, HashMap<PeerId, Multiaddr>), &'static str> {
        if !lowercase_hex(&self.group, 32) || !(2..=16).contains(&self.members.len()) {
            return Err(INVALID);
        }
        let mut pins = BTreeMap::new();
        let mut addresses = HashMap::new();
        for member in self.members {
            let id = peer(&member.peer_id).map_err(|_| INVALID)?;
            let key = PublicKey::try_decode_protobuf(id.as_ref().digest()).map_err(|_| INVALID)?;
            let addr = member.address;
            let private = match addr.ip() {
                IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
                IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
            };
            let endpoint = Multiaddr::from(addr.ip()).with(Protocol::Tcp(addr.port()));
            if !private
                || addr.port() == 0
                || matches!(addr, SocketAddr::V6(v6) if v6.scope_id() != 0)
                || key.key_type() != KeyType::Ed25519
                || key.to_peer_id() != id
                || !lowercase_hex(&member.hub_id, 32)
                || pins.insert(member.hub_id, member.peer_id).is_some()
                || addresses.values().any(|other| *other == endpoint)
                || addresses.insert(id, endpoint).is_some()
            {
                return Err(INVALID);
            }
        }
        Ok((Contacts::new(&self.group, pins)?, addresses))
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Command {
    Publish { onion: String, lifetime_secs: u64 },
    Lookup { hub_id: String, peer_id: String },
}

struct Pending {
    id: QueryId,
    key: RecordKey,
}

impl Command {
    fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.trim_ascii_start().first() != Some(&b'{') {
            return Err(INVALID);
        }
        serde_json::from_slice(bytes).map_err(|_| INVALID)
    }

    fn start(self, network: &mut Network, identity: &Keypair) -> Result<Pending, &'static str> {
        let store = network.kad().store_mut();
        match self {
            Self::Publish {
                onion,
                lifetime_secs,
            } => {
                let record = store.issue(identity, onion, lifetime_secs, now_ms()?)?;
                let key = record.key.clone();
                store.accept(record.clone(), now_ms()?)?;
                Ok(Pending {
                    id: network.publish(record),
                    key,
                })
            }
            Self::Lookup { hub_id, peer_id } => {
                let key = store.lookup_key(&hub_id, &peer_id)?;
                Ok(Pending {
                    id: network.kad().get_record(key.clone()),
                    key,
                })
            }
        }
    }
}

fn handle(
    event: Event,
    store: &mut Contacts,
    pending: &mut Option<Pending>,
) -> Result<(), &'static str> {
    match event {
        Event::InboundRequest {
            request:
                InboundRequest::PutRecord {
                    source,
                    record: Some(record),
                    ..
                },
        } if Some(source) == record.publisher => {
            let _ = store.accept(record, now_ms()?);
        }
        Event::OutboundQueryProgressed {
            id, result, step, ..
        } => {
            let Some(query) = pending.as_ref().filter(|query| query.id == id) else {
                return Ok(());
            };
            match result {
                QueryResult::GetRecord(Ok(GetRecordOk::FoundRecord(found))) => {
                    if found.record.key == query.key {
                        let _ = store.accept(found.record, now_ms()?);
                    }
                }
                QueryResult::GetRecord(_) if step.last => {
                    let response = match store.contact(&query.key, now_ms()?) {
                        Some(contact) => json!({"status":"found", "contact":contact}),
                        None => json!({"status":"missing"}),
                    };
                    crate::output(format_args!("{response}"))?;
                    *pending = None;
                }
                QueryResult::PutRecord(result) if step.last => {
                    // A Kademlia ACK reports receipt, never durable storage.
                    let status = if result.is_ok() && store.contact(&query.key, now_ms()?).is_some()
                    {
                        "published"
                    } else {
                        "unconfirmed"
                    };
                    crate::output(format_args!("{}", json!({"status":status})))?;
                    *pending = None;
                }
                _ => {}
            }
        }
        _ => {}
    }
    Ok(())
}

async fn line(input: &mut (impl AsyncBufRead + Unpin)) -> Result<Option<Vec<u8>>, &'static str> {
    let mut bytes = Vec::new();
    input
        .take((LINE_LIMIT + 1) as u64)
        .read_until(b'\n', &mut bytes)
        .await
        .map_err(|_| INVALID)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    if bytes.len() > LINE_LIMIT || bytes.last() != Some(&b'\n') {
        return Err(INVALID);
    }
    Ok(Some(bytes))
}

/// Serve one private roster until operator EOF. Process one command at a
/// time while continuously accepting authenticated requests and expiring data.
pub(crate) async fn run(profile: &Path) -> Result<(), &'static str> {
    let mut input = BufReader::new(tokio::io::stdin());
    let config = line(&mut input).await?.ok_or(INVALID)?;
    let (contacts, addresses) = Config::parse(&config)?.validate()?;
    let identity = crate::identity::load(profile)?;
    let mut swarm = Network::listen(&identity, addresses, contacts)?;
    let mut ready = false;
    let mut pending = None;
    let mut sweep = tokio::time::interval(Duration::from_secs(1));
    loop {
        // Keep a partial line and its byte budget across swarm events.
        let read = line(&mut input);
        tokio::pin!(read);
        loop {
            tokio::select! {
                result = &mut read, if ready && pending.is_none() => {
                    let Some(bytes) = result? else { return Ok(()) };
                    match Command::parse(&bytes).and_then(|cmd| cmd.start(swarm.behaviour_mut(), &identity))
                    {
                        Ok(query) => pending = Some(query),
                        Err(INVALID) => crate::output(format_args!("{{\"status\":\"refused\"}}"))?,
                        Err(error) => return Err(error),
                    }
                    break;
                }
                _ = sweep.tick() => swarm.behaviour_mut().kad().store_mut().sweep(now_ms()?),
                event = swarm.select_next_some() => match event {
                    SwarmEvent::NewListenAddr { .. } if !ready => {
                        ready = true;
                        crate::output(format_args!("{{\"status\":\"ready\"}}"))?;
                    }
                    // The TCP transport backs off and retries transient accept
                    // errors. Only a closed listener has lost the binding.
                    SwarmEvent::ListenerClosed { .. } => return Err(UNAVAILABLE),
                    SwarmEvent::Behaviour(NetworkEvent::Directory(event)) => {
                        handle(event, swarm.behaviour_mut().kad().store_mut(), &mut pending)?;
                    }
                    _ => {}
                }
            }
        }
    }
}
