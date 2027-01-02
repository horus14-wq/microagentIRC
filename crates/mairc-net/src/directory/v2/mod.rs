//! Explicit bounded replication over the private, operator-approved roster.

mod placement;
mod read;
mod record;
mod replay;
mod roster;
mod rpc;
mod store;
#[cfg(test)]
mod tests;
mod write;

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::{LocalBoxFuture, join_all};
use futures_util::stream::FuturesUnordered;
use futures_util::{FutureExt, StreamExt};
use libp2p_identity::{Keypair, PeerId};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use super::{INVALID, UNAVAILABLE, store::now_ms};
use read::{ReadKind, Readers};
use record::Floor;
use replay::Replay;
use roster::Roster;
use rpc::{Reply, Request};
use store::Store;
use write::Writer;

// Includes the terminator and space for 4,096 worst-case numeric IPv6 entries.
const ROSTER_LIMIT: usize = 1024 * 1024;
const COMMAND_LIMIT: usize = 2048;
const OUTPUT_LIMIT: usize = 64;
const INBOUND_LIMIT: usize = 16;
const MAX_ID: u64 = (1 << 53) - 1;

type Jobs<T> = FuturesUnordered<LocalBoxFuture<'static, T>>;
type Responses = Vec<(String, Result<Reply, &'static str>)>;
type Output = mpsc::Sender<Value>;

struct Clock(Mutex<(u64, Instant)>);

impl Clock {
    fn now(&self) -> Result<u64, &'static str> {
        let wall = now_ms()?;
        let mut anchor = self.0.lock().map_err(|_| "clock unavailable")?;
        let (base, sampled) = *anchor;
        let elapsed =
            u64::try_from(sampled.elapsed().as_millis()).map_err(|_| "clock unavailable")?;
        let estimate = base.saturating_add(elapsed);
        if wall > estimate {
            *anchor = (wall, Instant::now());
        }
        Ok(wall.max(estimate))
    }
}

#[derive(Clone)]
struct Network {
    roster: Rc<Roster>,
    key: Rc<Keypair>,
    store: Rc<RefCell<Store>>,
    clock: Arc<Clock>,
}

impl Network {
    fn batch(&self, targets: Vec<String>, request: Request) -> LocalBoxFuture<'static, Responses> {
        let network = self.clone();
        async move {
            join_all(targets.into_iter().map(|hub| {
                let net = &network;
                let request = request.clone();
                async move {
                    let result = rpc::call(
                        &net.roster.members[&hub],
                        &net.key,
                        &net.roster.scope,
                        request,
                        &net.clock,
                    )
                    .await;
                    (hub, result)
                }
            }))
            .await
        }
        .boxed_local()
    }

    fn accept(&self, socket: TcpStream) -> LocalBoxFuture<'static, ()> {
        rpc::serve(
            socket,
            self.key.clone(),
            self.roster.clone(),
            self.store.clone(),
            self.clock.clone(),
        )
        .boxed_local()
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Command {
    Publish {
        id: u64,
        onion: String,
        lifetime_secs: u64,
    },
    Repair {
        id: u64,
        revision: u64,
        digest: String,
    },
    Lookup {
        id: u64,
        hub_id: String,
        peer_id: String,
    },
    Readback {
        id: u64,
        hub_id: String,
        peer_id: String,
        revision: u64,
        digest: String,
    },
    Cancel {
        id: u64,
        target: u64,
    },
}

impl Command {
    fn id(&self) -> u64 {
        match self {
            Self::Publish { id, .. }
            | Self::Repair { id, .. }
            | Self::Lookup { id, .. }
            | Self::Readback { id, .. }
            | Self::Cancel { id, .. } => *id,
        }
    }

    fn start(
        self,
        network: &Network,
        read: &mut Readers,
        write: &mut Writer,
        output: &Output,
    ) -> Result<(), &'static str> {
        match self {
            Self::Publish {
                id,
                onion,
                lifetime_secs,
            } => write.start(network, id, onion, lifetime_secs),
            Self::Repair {
                id,
                revision,
                digest,
            } => write.restore(network, id, requested_floor(revision, digest)?),
            Self::Lookup {
                id,
                hub_id,
                peer_id,
            } => read.start(network, id, hub_id, pin(&peer_id)?, ReadKind::Lookup),
            Self::Readback {
                id,
                hub_id,
                peer_id,
                revision,
                digest,
            } => {
                let floor = requested_floor(revision, digest)?;
                read.start(
                    network,
                    id,
                    hub_id,
                    pin(&peer_id)?,
                    ReadKind::Readback(floor),
                )
            }
            Self::Cancel { id, target } => {
                read.cancel(target)?;
                send(output, json!({"id":target, "status":"cancelled"}))?;
                send(
                    output,
                    json!({"id":id, "status":"cancelled", "target":target}),
                )
            }
        }
    }
}

fn requested_floor(revision: u64, digest: String) -> Result<Floor, &'static str> {
    if revision == 0 || !crate::contact::lowercase_hex(&digest, 64) {
        return Err(INVALID);
    }
    Ok(Floor { revision, digest })
}

fn pin(value: &str) -> Result<PeerId, &'static str> {
    crate::contact::peer(value).map_err(|_| INVALID)
}

fn command(
    bytes: &[u8],
    network: &Network,
    read: &mut Readers,
    write: &mut Writer,
    output: &Output,
) -> Result<(), &'static str> {
    let command = bytes
        .trim_ascii_start()
        .starts_with(b"{")
        .then(|| serde_json::from_slice::<Command>(bytes).ok())
        .flatten();
    let Some(command) = command else {
        return send(output, json!({"id":null, "status":"refused"}));
    };
    let id = command.id();
    if !(1..=MAX_ID).contains(&id) || read.has(id) || write.has(id) {
        return send(output, json!({"id":null, "status":"refused"}));
    }
    match command.start(network, read, write, output) {
        Err(INVALID) => send(output, json!({"id":id, "status":"refused"})),
        Err("busy") => send(output, json!({"id":id, "status":"busy"})),
        result => result,
    }
}

fn send(output: &Output, value: Value) -> Result<(), &'static str> {
    output.try_send(value).map_err(|_| "output failed")
}

async fn line(
    input: &mut (impl AsyncBufRead + Unpin),
    limit: usize,
) -> Result<Option<Vec<u8>>, &'static str> {
    let mut bytes = Vec::new();
    input
        .take((limit + 1) as u64)
        .read_until(b'\n', &mut bytes)
        .await
        .map_err(|_| INVALID)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    if bytes.len() > limit || bytes.last() != Some(&b'\n') {
        return Err(INVALID);
    }
    Ok(Some(bytes))
}

async fn write_output(
    mut input: mpsc::Receiver<Value>,
    clock: Arc<Clock>,
) -> Result<(), &'static str> {
    let mut output = tokio::io::stdout();
    while let Some(mut value) = input.recv().await {
        // A verified contact can age out while stdout is backpressured.
        if let Some(expires) = value["contact"]["expires_ms"].as_u64()
            && clock.now()? >= expires
        {
            let status = if value["coverage"] == "complete" {
                "missing"
            } else {
                "insufficient"
            };
            let fields = value.as_object_mut().ok_or("output failed")?;
            for field in ["contact", "revision", "digest"] {
                fields.remove(field);
            }
            fields.insert("status".to_owned(), json!(status));
        }
        let mut bytes = serde_json::to_vec(&value).map_err(|_| "output failed")?;
        bytes.push(b'\n');
        output
            .write_all(&bytes)
            .await
            .map_err(|_| "output failed")?;
        output.flush().await.map_err(|_| "output failed")?;
    }
    Ok(())
}

/// Listen on the profile's roster endpoint and handle independently correlated
/// commands until EOF. The directory owns no pairing or daemon authority.
pub(crate) async fn run(profile: &Path) -> Result<(), &'static str> {
    let mut input = BufReader::new(tokio::io::stdin());
    let configuration = line(&mut input, ROSTER_LIMIT).await?.ok_or(INVALID)?;
    let key = Rc::new(crate::identity::load(profile)?);
    let roster = Rc::new(Roster::parse(&configuration, key.public().to_peer_id())?);
    drop(configuration);
    let listener = TcpListener::bind(roster.members[&roster.local].address)
        .await
        .map_err(|_| UNAVAILABLE)?;
    let replay = Replay::open(profile, &roster)?;
    let store = Rc::new(RefCell::new(Store::new(replay)));
    let clock = Arc::new(Clock(Mutex::new((now_ms()?, Instant::now()))));
    let network = Network {
        roster,
        key,
        store,
        clock,
    };
    let (output, receiver) = mpsc::channel(OUTPUT_LIMIT);
    let mut writer = tokio::spawn(write_output(receiver, network.clock.clone()));
    send(
        &output,
        json!({"status":"ready", "scope":network.roster.scope}),
    )?;
    let result = run_loop(&mut input, listener, network, &output, &mut writer).await;
    drop(output);
    if result.is_ok() {
        writer.await.map_err(|_| "output failed")??;
    }
    result
}

fn maintenance_deadline(
    sweep_ms: Option<u64>,
    retry: Option<Instant>,
    now_ms: u64,
    now: Instant,
) -> Option<Instant> {
    let sweep = sweep_ms.map(|when| now + Duration::from_millis(when.saturating_sub(now_ms)));
    sweep.into_iter().chain(retry).min()
}

async fn maintenance_timer(deadline: Option<Instant>) {
    match deadline {
        Some(when) => tokio::time::sleep_until(when.into()).await,
        None => std::future::pending().await,
    }
}

async fn run_loop(
    input: &mut (impl AsyncBufRead + Unpin),
    listener: TcpListener,
    network: Network,
    output: &Output,
    writer: &mut tokio::task::JoinHandle<Result<(), &'static str>>,
) -> Result<(), &'static str> {
    let mut inbound = Jobs::new();
    let mut read = Readers::default();
    let mut write = Writer::default();
    let mut eof = false;
    loop {
        // Do not discard a partially read command when a network event wins.
        let next = line(input, COMMAND_LIMIT);
        tokio::pin!(next);
        loop {
            network.store.borrow().healthy()?;
            if eof && read.len() == 0 && write.id.is_none() {
                return Ok(());
            }
            let deadline = maintenance_deadline(
                network.store.borrow().next_sweep(),
                write.next_retry(),
                network.clock.now()?,
                Instant::now(),
            );
            // Account for outstanding replies and both receipts for a cancel.
            // Re-arm stdin as soon as stdout drains, even on an empty directory.
            let needed = read.len() + usize::from(write.id.is_some()) + 2;
            let readable = output.capacity() >= needed;
            tokio::select! {
                space = output.reserve_many(needed), if !eof && !readable => {
                    drop(space.map_err(|_| "output failed")?);
                }
                result = &mut next, if !eof && readable => {
                    match result? {
                        Some(bytes) => command(&bytes, &network, &mut read, &mut write, output)?,
                        None => eof = true,
                    }
                    break;
                }
                result = listener.accept(), if inbound.len() < INBOUND_LIMIT => {
                    match result {
                        Ok((socket, _)) => inbound.push(network.accept(socket)),
                        Err(error) if error.kind() == std::io::ErrorKind::ConnectionAborted => {}
                        Err(_) => return Err(UNAVAILABLE),
                    }
                }
                _ = inbound.select_next_some(), if !inbound.is_empty() => {}
                result = read.jobs.select_next_some(), if !read.jobs.is_empty() => {
                    read.complete(&network, result, output)?;
                }
                result = write.jobs.select_next_some(), if !write.jobs.is_empty() => {
                    write.complete(&network, result, output)?;
                }
                result = write.repairs.select_next_some(), if !write.repairs.is_empty() => {
                    write.repaired(result);
                }
                _ = maintenance_timer(deadline) => {
                    network.store.borrow_mut().sweep(network.clock.now()?);
                    write.tick(&network, Instant::now())?;
                }
                _ = &mut *writer => return Err("output failed"),
            }
        }
    }
}
