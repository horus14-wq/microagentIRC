//! Supervised hub transport. The daemon owns both inherited pipes and all policy.
//! No network request can supply a local route, job id, or stream binding.

use std::cell::{OnceCell, RefCell};
use std::future::poll_fn;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use futures_util::future::LocalBoxFuture;
use libp2p_identity::{Keypair, PeerId};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::time::{Instant, timeout};

use crate::dm;
use crate::transport::{self, Role};

const BAD: &str = "invalid controller frame";
const FAILED: &str = "controller unavailable";
const FRAME: usize = 24576;
const CAP: usize = 32;
const IO: Duration = Duration::from_secs(5);
const LEASE: Duration = Duration::from_secs(30);
type Outcome<T> = Result<T, &'static str>;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Command {
    Routes {
        routes: Vec<Route>,
    },
    Open {
        id: String,
        hub: String,
        generation: u64,
    },
    Send {
        id: String,
        wire: String,
    },
    Cancel {
        id: String,
    },
    Reply {
        stream: u64,
        wire: String,
    },
}

#[derive(Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Route {
    hub: String,
    generation: u64,
    peer: String,
    onion: String,
}

fn lower_hex(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn identifier(text: &str) -> bool {
    text.len() == 32 && lower_hex(text)
}

struct Pair {
    route: Route,
    pin: PeerId,
    host: String,
    port: u16,
    slots: Arc<Semaphore>,
}

impl Pair {
    fn new(route: Route, own: PeerId) -> Outcome<Self> {
        let pin = route.peer.parse::<PeerId>().map_err(|_| BAD)?;
        let (host, port) = route.onion.split_once(':').ok_or(BAD)?;
        let port = port.parse::<u16>().map_err(|_| BAD)?;
        if pin == own
            || pin.to_string() != route.peer
            || !identifier(&route.hub)
            || route.generation == 0
            || !transport::valid_endpoint(host, port)
        {
            return Err(BAD);
        }
        Ok(Self {
            host: host.to_owned(),
            port,
            route,
            pin,
            slots: Arc::new(Semaphore::new(4)),
        })
    }
}

async fn commands(tx: mpsc::Sender<Command>) -> Outcome<()> {
    let mut reader = BufReader::new(tokio::io::stdin());
    loop {
        if reader.fill_buf().await.map_err(|_| FAILED)?.is_empty() {
            return Ok(());
        }
        let mut frame = Vec::new();
        timeout(
            IO,
            (&mut reader)
                .take(FRAME as u64)
                .read_until(b'\n', &mut frame),
        )
        .await
        .map_err(|_| BAD)?
        .map_err(|_| FAILED)?;
        if frame.last() != Some(&b'\n') {
            return Err(BAD);
        }
        let command = serde_json::from_slice(&frame).map_err(|_| BAD)?;
        tx.send(command).await.map_err(|_| FAILED)?;
    }
}

async fn emit(event: Value) -> Outcome<()> {
    let mut bytes = serde_json::to_vec(&event).map_err(|_| FAILED)?;
    if bytes.len() >= FRAME {
        return Err(FAILED);
    }
    bytes.push(b'\n');
    let mut out = tokio::io::stdout();
    timeout(IO, async {
        out.write_all(&bytes).await?;
        out.flush().await
    })
    .await
    .map_err(|_| FAILED)?
    .map_err(|_| FAILED)
}

fn result(route: &Route, id: &str, response: Outcome<Vec<u8>>) -> Value {
    let status = match response {
        Ok(_) => "reply",
        Err("incompatible") => "incompatible",
        Err(_) => "unavailable",
    };
    let mut event = json!({"op":"result", "id":id,"peer":route.peer,"generation":route.generation,
        "hub":route.hub,"result":status});
    if let Ok(bytes) = response {
        event["wire"] = Value::String(hex::encode(bytes));
    }
    event
}

// All jobs run on this loop. Dropping a job synchronously drops its socket,
// outstanding controller request, and slot. There are no detached workers.
#[derive(Default, Clone)]
struct Binding {
    pair: Rc<OnceCell<Rc<Pair>>>,
    notice: Rc<RefCell<Option<Value>>>,
}

struct Job {
    id: Option<String>,
    stream: u64,
    binding: Binding,
    waiting: bool,
    body: Option<oneshot::Sender<Vec<u8>>>,
    work: LocalBoxFuture<'static, Outcome<Vec<u8>>>,
}

impl Job {
    fn respond(&mut self, wire: &str) -> Outcome<()> {
        if !self.waiting {
            return Ok(());
        }
        if !(2..=dm::MAX * 2).contains(&wire.len()) || !lower_hex(wire) {
            return Err(BAD);
        }
        if let Some(sender) = self.body.take() {
            let _ = sender.send(hex::decode(wire).map_err(|_| BAD)?);
        }
        Ok(())
    }
}

struct Hub {
    key: Rc<Keypair>,
    proxy: SocketAddr,
    pairs: Vec<Rc<Pair>>,
    jobs: Vec<Job>,
    serial: u64,
}

impl Hub {
    fn replace(&mut self, routes: Vec<Route>) -> Outcome<()> {
        if routes.len() > CAP {
            return Err(BAD);
        }
        let mut pairs: Vec<Rc<Pair>> = Vec::new();
        for route in routes {
            if pairs
                .iter()
                .any(|p| p.route.hub == route.hub || p.route.peer == route.peer)
            {
                return Err(BAD);
            }
            let pair = match self.pairs.iter().find(|p| p.route == route) {
                Some(old) => Rc::clone(old),
                None => Rc::new(Pair::new(route, self.key.public().to_peer_id())?),
            };
            pairs.push(pair);
        }
        if pairs.len() != self.pairs.len()
            || pairs
                .iter()
                .any(|p| !self.pairs.iter().any(|old| Rc::ptr_eq(old, p)))
        {
            // Pending handshakes also carry a registry snapshot. Drop them
            // before any stale snapshot can authorize a newly revoked peer.
            self.jobs.retain(|job| {
                job.binding
                    .pair
                    .get()
                    .is_some_and(|pair| pairs.iter().any(|p| Rc::ptr_eq(pair, p)))
            });
        }
        self.pairs = pairs;
        Ok(())
    }

    fn open(&mut self, id: String, hub: String, generation: u64) -> Outcome<Option<Value>> {
        if !identifier(&id) || !identifier(&hub) || generation == 0 {
            return Err(BAD);
        }
        let Some(pair) = self
            .pairs
            .iter()
            .find(|p| p.route.hub == hub && p.route.generation == generation)
            .cloned()
        else {
            return Ok(None);
        };
        if self.jobs.iter().any(|j| j.id.as_ref() == Some(&id)) {
            return Ok(None);
        }
        let Ok(slot) = pair.slots.clone().try_acquire_owned() else {
            return Ok(Some(result(&pair.route, &id, Err("busy"))));
        };
        if self.jobs.len() >= CAP {
            return Ok(Some(result(&pair.route, &id, Err("busy"))));
        }
        let key = self.key.clone();
        let proxy = self.proxy;
        let binding = Binding::default();
        let _ = binding.pair.set(pair.clone());
        let notice = binding.notice.clone();
        let (tx, rx) = oneshot::channel::<Vec<u8>>();
        let job_id = id.clone();
        let work = Box::pin(async move {
            let _slot = slot;
            let connection = timeout(crate::LIMIT, async {
                let socket = transport::dial(proxy, &pair.host, pair.port).await?;
                socket.set_nodelay(true).map_err(|_| "transport")?;
                transport::authenticate(socket, &key, pair.pin, Role::Dial).await
            })
            .await
            .map_err(|_| "timeout")??;
            timeout(LEASE, dm::transaction(connection, Role::Dial, |version, mut stream| async move {
                let r = &pair.route;
                notice.replace(Some(json!({"op":"opened","version":version,"id":job_id,"hub":r.hub,"generation":r.generation,"peer":r.peer})));
                let bytes = rx.await.map_err(|_| FAILED)?;
                dm::write(&mut stream,&bytes).await?;
                dm::read(&mut stream).await
            })).await.map_err(|_| "timeout")?
        });
        self.jobs.push(Job {
            id: Some(id),
            stream: 0,
            binding,
            waiting: false,
            body: Some(tx),
            work,
        });
        Ok(None)
    }

    fn accept(&mut self, socket: TcpStream) {
        if self.pairs.is_empty()
            || self.jobs.len() >= CAP
            || self
                .jobs
                .iter()
                .filter(|j| j.binding.pair.get().is_none())
                .count()
                >= 8
        {
            return;
        }
        let key = self.key.clone();
        let pairs = self.pairs.clone();
        let binding = Binding::default();
        let task = binding.clone();
        let (tx, rx) = oneshot::channel::<Vec<u8>>();
        let work = Box::pin(async move {
            socket.set_nodelay(true).map_err(|_| "transport")?;
            let mut slot = None;
            let (peer, connection) = timeout(
                LEASE,
                transport::pinned(socket, &key, Role::Accept, |peer| {
                    let Some(pair) = pairs.iter().find(|p| p.pin == peer) else {
                        return false;
                    };
                    let Ok(permit) = pair.slots.clone().try_acquire_owned() else {
                        return false;
                    };
                    slot = Some(permit);
                    task.pair.set(pair.clone()).is_ok()
                }),
            )
            .await
            .map_err(|_| "timeout")??;
            let _slot = slot.ok_or(FAILED)?;
            let start = Instant::now();
            timeout(LEASE, dm::transaction(connection, Role::Accept, |version, mut stream| async move {
                let bytes = dm::read(&mut stream).await?;
                let route = &task.pair.get().ok_or(FAILED)?.route;
                task.notice.replace(Some(json!({"op":"incoming","version":version,"peer":peer.to_string(),"hub":route.hub,
                    "generation":route.generation, "age_ms":start.elapsed().as_millis() as u64,"wire":hex::encode(bytes)})));
                let reply = rx.await.map_err(|_| FAILED)?;
                dm::write(&mut stream,&reply).await?;
                Ok(Vec::new())
            })).await.map_err(|_| "timeout")?
        });
        self.jobs.push(Job {
            id: None,
            stream: 0,
            binding,
            waiting: false,
            body: Some(tx),
            work,
        });
    }

    fn command(&mut self, command: Command) -> Outcome<Option<Value>> {
        match command {
            Command::Routes { routes } => self.replace(routes)?,
            Command::Open {
                id,
                hub,
                generation,
            } => return self.open(id, hub, generation),
            Command::Cancel { id } => self.jobs.retain(|job| job.id.as_ref() != Some(&id)),
            Command::Send { id, wire } => {
                if let Some(job) = self
                    .jobs
                    .iter_mut()
                    .find(|job| job.id.as_ref() == Some(&id))
                {
                    job.respond(&wire)?;
                }
            }
            Command::Reply { stream, wire } => {
                if let Some(job) = self
                    .jobs
                    .iter_mut()
                    .find(|job| stream != 0 && job.stream == stream)
                {
                    job.respond(&wire)?;
                }
            }
        }
        Ok(None)
    }

    async fn progress(&mut self) -> Outcome<Option<Value>> {
        poll_fn(|cx| {
            for (index, job) in self.jobs.iter_mut().enumerate() {
                if let Poll::Ready(response) = job.work.as_mut().poll(cx) {
                    let done = self.jobs.swap_remove(index);
                    let event = match done.id {
                        Some(id) => Some(result(
                            &done.binding.pair.get().ok_or(BAD)?.route,
                            &id,
                            response,
                        )),
                        None => None,
                    };
                    return Poll::Ready(Ok(event));
                }
                if let Some(mut notice) = job.binding.notice.take() {
                    job.waiting = true;
                    if job.id.is_none() {
                        self.serial = self.serial.checked_add(1).ok_or(FAILED)?;
                        job.stream = self.serial;
                        notice["stream"] = self.serial.into();
                    }
                    return Poll::Ready(Ok(Some(notice)));
                }
            }
            Poll::Pending
        })
        .await
    }
}

#[cfg(unix)]
fn pipes() -> bool {
    use rustix::fs::{FileType, fstat};
    [fstat(std::io::stdin()), fstat(std::io::stdout())]
        .into_iter()
        .all(|stat| stat.is_ok_and(|s| FileType::from_raw_mode(s.st_mode) == FileType::Fifo))
}

#[cfg(not(unix))]
fn pipes() -> bool {
    false
}

/// Serve only the inherited controller and a loopback Tor forwarding target.
/// Controller EOF or a failed write ends supervision and drops all active work.
pub(crate) async fn serve(key: Keypair, address: SocketAddr, proxy: SocketAddr) -> Outcome<()> {
    if !pipes() {
        return Err("private pipes required");
    }
    let listener = TcpListener::bind(address)
        .await
        .map_err(|_| "listen failed")?;
    let listen = listener.local_addr().map_err(|_| "listen failed")?;
    emit(json!({"op":"ready","peer":key.public().to_peer_id().to_string(),"listen":listen}))
        .await?;
    let mut hub = Hub {
        key: Rc::new(key),
        proxy,
        pairs: Vec::new(),
        jobs: Vec::new(),
        serial: 0,
    };
    let (tx, mut rx) = mpsc::channel(1);
    let mut input = std::pin::pin!(commands(tx));
    loop {
        let notice = tokio::select! {
            status = &mut input => return status,
            Some(command) = rx.recv() => hub.command(command)?,
            accepted = listener.accept() => {
                let (socket,source) = accepted.map_err(|_| "accept failed")?;
                if source.ip().is_loopback() {hub.accept(socket);}
                None
            }
            progress = hub.progress() => progress?,
        };
        if let Some(notice) = notice {
            emit(notice).await?;
        }
    }
}

#[cfg(test)]
mod controller_contract {
    #[test]
    fn accepts_only_network_role_commands() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../testdata/vectors/federation/ipc.json"
        ))
        .unwrap();
        for command in fixture["commands"].as_array().unwrap() {
            assert!(serde_json::from_value::<super::Command>(command.clone()).is_ok());
        }
        for event in fixture["events"].as_array().unwrap() {
            assert!(serde_json::from_value::<super::Command>(event.clone()).is_err());
        }
    }
}
