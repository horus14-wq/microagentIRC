//! Supervised hub transport. The daemon owns both inherited pipes and all policy.
//! No network request can supply a local route, job id, or stream binding.

use std::cell::{Cell, OnceCell, RefCell};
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
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::time::{Instant, timeout, timeout_at};

use crate::paths::{Admission, Router, Socket, Target};
use crate::transport::{self, Role};
use crate::{dm, spoke_transport};

const BAD: &str = "invalid controller frame";
const FAILED: &str = "controller unavailable";
const FRAME: usize = 24576;
const CAP: usize = 32;
const HANDSHAKES: usize = 8;
const IO: Duration = Duration::from_secs(5);
const LEASE: Duration = Duration::from_secs(30);
const ALTERNATE_OPEN: Duration = Duration::from_secs(12);
type Outcome<T> = Result<T, &'static str>;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Command {
    Machines {
        machines: Vec<Machine>,
    },
    #[serde(rename = "machine_reply")]
    MachineReply {
        stream: u64,
        body: Value,
    },
    Routes {
        routes: Vec<Route>,
    },
    Open {
        id: String,
        hub: String,
        generation: u64,
    },
    #[serde(rename = "open_protected")]
    OpenProtected {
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
struct Machine {
    peer: String,
    generation: u64,
}

struct Grant {
    pin: PeerId,
    machine: Machine,
    slot: Arc<Semaphore>,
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
    tor_until: Cell<Option<Instant>>,
}

// A daemon cancellation can beat the lease timer after a lost receipt. Make
// both exits prefer Tor on the next authorized attempt for this generation.
struct PendingReceipt<'a>(Option<&'a Pair>);

impl Drop for PendingReceipt<'_> {
    fn drop(&mut self) {
        if let Some(pair) = self.0 {
            pair.tor_until.set(Some(Instant::now() + crate::LIMIT));
        }
    }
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
            tor_until: Cell::new(None),
        })
    }

    async fn alternative(
        &self,
        target: Target,
        key: &Keypair,
        protected: bool,
    ) -> Outcome<dm::Prepared> {
        let socket = target.connect(self.pin).await?;
        let (_, connection) =
            transport::pinned(socket, key, Role::Dial, |id| id == self.pin).await?;
        dm::prepare(connection, protected).await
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
    grant: Rc<OnceCell<Rc<Grant>>>,
    response: Rc<RefCell<Option<oneshot::Sender<Value>>>>,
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
        if !self.waiting || self.binding.grant.get().is_some() {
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
    paths: Option<Router>,
    pairs: Vec<Rc<Pair>>,
    grants: Vec<Rc<Grant>>,
    jobs: Vec<Job>,
    serial: u64,
    dm_slots: Arc<Semaphore>,
    machine_slots: Arc<Semaphore>,
}

// A persistent machine link cannot borrow a DM slot. Inbound and outbound
// DMs share both their global budget and the same four slots per pairing.
fn reserve(
    global: &Arc<Semaphore>,
    peer: &Arc<Semaphore>,
) -> Option<(OwnedSemaphorePermit, OwnedSemaphorePermit)> {
    Some((
        global.clone().try_acquire_owned().ok()?,
        peer.clone().try_acquire_owned().ok()?,
    ))
}

impl Hub {
    fn new(key: Keypair, proxy: SocketAddr, paths: Option<Router>) -> Self {
        Self {
            key: Rc::new(key),
            proxy,
            paths,
            pairs: Vec::new(),
            grants: Vec::new(),
            jobs: Vec::new(),
            serial: 0,
            dm_slots: Arc::new(Semaphore::new(CAP)),
            machine_slots: Arc::new(Semaphore::new(CAP)),
        }
    }

    fn machines(&mut self, machines: Vec<Machine>) -> Outcome<()> {
        // Up to CAP live grants and CAP retired pins for authenticated denial.
        if machines.len() > 2 * CAP {
            return Err(BAD);
        }
        let mut grants: Vec<Rc<Grant>> = Vec::new();
        for machine in machines {
            let pin = machine.peer.parse::<PeerId>().map_err(|_| BAD)?;
            if machine.generation == 0
                || pin.to_string() != machine.peer
                || pin == self.key.public().to_peer_id()
                || grants.iter().any(|g| g.pin == pin)
                || self.pairs.iter().any(|p| p.pin == pin)
            {
                return Err(BAD);
            }
            let grant = match self.grants.iter().find(|g| g.machine == machine) {
                Some(old) => old.clone(),
                None => Rc::new(Grant {
                    pin,
                    machine,
                    slot: Arc::new(Semaphore::new(1)),
                }),
            };
            grants.push(grant);
        }
        if grants.len() != self.grants.len()
            || grants
                .iter()
                .any(|g| !self.grants.iter().any(|old| Rc::ptr_eq(g, old)))
        {
            self.jobs.retain(|job| {
                job.binding.pair.get().is_some()
                    || job
                        .binding
                        .grant
                        .get()
                        .is_some_and(|g| grants.iter().any(|new| Rc::ptr_eq(new, g)))
            });
        }
        self.grants = grants;
        Ok(())
    }

    fn replace(&mut self, routes: Vec<Route>) -> Outcome<()> {
        if routes.len() > CAP {
            return Err(BAD);
        }
        let mut pairs: Vec<Rc<Pair>> = Vec::new();
        for route in routes {
            if self.grants.iter().any(|g| g.machine.peer == route.peer)
                || pairs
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
                job.binding.grant.get().is_some()
                    || job
                        .binding
                        .pair
                        .get()
                        .is_some_and(|pair| pairs.iter().any(|p| Rc::ptr_eq(pair, p)))
            });
        }
        if let Some(paths) = &mut self.paths {
            paths.replace(&self.key, |approval| {
                pairs.iter().any(|pair| {
                    pair.pin == approval.peer_id
                        && pair.route.hub == approval.hub_id
                        && pair.route.generation == approval.generation
                })
            });
        }
        self.pairs = pairs;
        Ok(())
    }

    fn open(
        &mut self,
        id: String,
        hub: String,
        generation: u64,
        protected: bool,
    ) -> Outcome<Option<Value>> {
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
        let Some(slot) = reserve(&self.dm_slots, &pair.slots) else {
            return Ok(Some(result(&pair.route, &id, Err("busy"))));
        };
        let key = self.key.clone();
        let proxy = self.proxy;
        let target = self.paths.as_ref().and_then(|paths| paths.target(pair.pin));
        let binding = Binding::default();
        let _ = binding.pair.set(pair.clone());
        let notice = binding.notice.clone();
        let (tx, rx) = oneshot::channel::<Vec<u8>>();
        let job_id = id.clone();
        let work = Box::pin(async move {
            let _slot = slot;
            let deadline = Instant::now() + crate::LIMIT;
            let route = &pair.route;
            let send = |version: &'static str, mut stream: libp2p_yamux::Stream| async move {
                notice.replace(Some(json!({"op":"opened","version":version,"id":job_id,
                    "hub":route.hub,"generation":route.generation,"peer":route.peer})));
                let bytes = rx.await.map_err(|_| FAILED)?;
                dm::write(&mut stream, &bytes).await?;
                dm::read(&mut stream).await
            };

            // Until negotiation completes there is no body, so we can fall
            // back in this opening without claiming a second attempt. Once
            // opened, only the SQLite owner may authorize a retry.
            if let Some(target) = target
                && pair.tor_until.get().is_none_or(|end| Instant::now() >= end)
            {
                match timeout(ALTERNATE_OPEN, pair.alternative(target, &key, protected)).await {
                    Ok(Ok(path)) => {
                        let mut pending = PendingReceipt(Some(&pair));
                        let reply = timeout(LEASE, path.exchange(send))
                            .await
                            .map_err(|_| "timeout")??;
                        pending.0 = None;
                        return Ok(reply);
                    }
                    // The approved hub explicitly rejected every DM version.
                    // A different transport cannot change the pairing's policy.
                    Ok(Err("incompatible")) => return Err("incompatible"),
                    _ => {}
                }
            }
            let connection = timeout_at(deadline, async {
                let socket = transport::dial(proxy, &pair.host, pair.port).await?;
                socket.set_nodelay(true).map_err(|_| "transport")?;
                transport::authenticate(socket, &key, pair.pin, Role::Dial).await
            })
            .await
            .map_err(|_| "timeout")??;
            timeout(LEASE, async {
                dm::prepare(connection, protected)
                    .await?
                    .exchange(send)
                    .await
            })
            .await
            .map_err(|_| "timeout")?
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
        if let Ok(socket) = transport::tcp(socket) {
            self.accept_stream(socket, Admission::Tor);
        }
    }

    fn accept_stream(&mut self, socket: Socket, admission: Admission) {
        // Only unauthenticated sockets consume the handshake budget. A job
        // must acquire its role's permits before recording a verified pin.
        // Reserve half the capacity for Tor, including enrolled machines.
        let tor = matches!(admission, Admission::Tor);
        let limit = if tor { HANDSHAKES } else { HANDSHAKES / 2 };
        if (self.pairs.is_empty() && self.grants.is_empty())
            || self
                .jobs
                .iter()
                .filter(|j| j.binding.pair.get().is_none() && j.binding.grant.get().is_none())
                .count()
                >= limit
        {
            return;
        }
        let key = self.key.clone();
        let pairs = self.pairs.clone();
        let grants = self.grants.clone();
        let machine_slots = self.machine_slots.clone();
        let dm_slots = self.dm_slots.clone();
        let binding = Binding::default();
        let task = binding.clone();
        let (tx, rx) = oneshot::channel::<Vec<u8>>();
        let work = Box::pin(async move {
            let mut slot = None;
            let (peer, connection) = timeout(
                LEASE,
                transport::pinned(socket, &key, Role::Accept, |peer| {
                    if !admission.allows(peer) {
                        return false;
                    }
                    if tor && let Some(grant) = grants.iter().find(|g| g.pin == peer) {
                        let Some(permit) = reserve(&machine_slots, &grant.slot) else {
                            return false;
                        };
                        slot = Some(permit);
                        return task.grant.set(grant.clone()).is_ok();
                    }
                    let Some(pair) = pairs.iter().find(|p| p.pin == peer) else {
                        return false;
                    };
                    let Some(permit) = reserve(&dm_slots, &pair.slots) else {
                        return false;
                    };
                    slot = Some(permit);
                    task.pair.set(pair.clone()).is_ok()
                }),
            )
            .await
            .map_err(|_| "timeout")??;
            let _slot = slot.ok_or(FAILED)?;
            if let Some(grant) = task.grant.get() {
                let generation = grant.machine.generation;
                spoke_transport::serve(connection,move |body| {
                    let (return_to,reply)=oneshot::channel();
                    task.response.replace(Some(return_to));
                    // Keep opaque machine input nested. No remote field is
                    // interpreted as controller authority or local credentials.
                    task.notice.replace(Some(json!({"op":"machine","peer":peer.to_string(),"generation":generation,"body":body})));
                    async move {reply.await.map_err(|_|FAILED)}
                }).await?;
                return Ok(Vec::new());
            }
            let started_ms = crate::attempt_clock::now_ms().ok_or(FAILED)?;
            timeout(LEASE, dm::transaction(connection, Role::Accept, |version, mut stream| async move {
                let bytes = dm::read(&mut stream).await?;
                let route = &task.pair.get().ok_or(FAILED)?.route;
                task.notice.replace(Some(json!({"op":"incoming","version":version,"peer":peer.to_string(),"hub":route.hub,
                    "generation":route.generation, "started_ms":started_ms,"wire":hex::encode(bytes)})));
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
            Command::Machines { machines } => self.machines(machines)?,
            Command::MachineReply { stream, body } => {
                if let Some(job) = self
                    .jobs
                    .iter_mut()
                    .find(|job| stream != 0 && job.stream == stream)
                    && let Some(sender) = job.binding.response.take()
                {
                    job.stream = 0;
                    job.waiting = false;
                    let _ = sender.send(body);
                }
            }
            Command::Routes { routes } => self.replace(routes)?,
            Command::Open {
                id,
                hub,
                generation,
            } => return self.open(id, hub, generation, false),
            Command::OpenProtected {
                id,
                hub,
                generation,
            } => {
                return self.open(id, hub, generation, true);
            }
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
            if let Some(paths) = &mut self.paths {
                paths.poll_drivers(cx);
            }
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
            if let Some(paths) = &mut self.paths
                && let Poll::Ready((socket, admission)) = paths.poll_accept(cx)
            {
                self.accept_stream(socket, admission);
                return Poll::Ready(Ok(None));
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

#[cfg(windows)]
fn controller_pipe(handle: &impl std::os::windows::io::AsHandle) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{
        Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType},
        System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId},
    };

    let raw = handle.as_handle().as_raw_handle();
    // Windows reports sockets as FILE_TYPE_PIPE too. Require a local pipe
    // query to succeed on either end. CreatePipe uses a uniquely named pipe
    // and stdout can be a write-only handle without FILE_READ_ATTRIBUTES.
    // The parent authenticates the child by creating both private pipes. A
    // reported PID identifies the handle type, never the caller's authority.
    let mut pid = 0;
    // SAFETY: The caller retains the handle. Both functions write at most
    // one u32 and do not retain a pointer after returning.
    unsafe {
        GetFileType(raw) == FILE_TYPE_PIPE
            && (GetNamedPipeServerProcessId(raw, &mut pid) != 0
                || GetNamedPipeClientProcessId(raw, &mut pid) != 0)
            && pid != 0
    }
}

#[cfg(windows)]
fn pipes() -> bool {
    controller_pipe(&std::io::stdin()) && controller_pipe(&std::io::stdout())
}

#[cfg(not(any(unix, windows)))]
fn pipes() -> bool {
    false
}

#[cfg(all(test, windows))]
#[test]
fn controller_requires_two_real_pipe_ends_and_rejects_files() {
    let (read, write) = std::io::pipe().unwrap();
    assert!(controller_pipe(&read));
    assert!(controller_pipe(&write));
    assert!(!controller_pipe(&tempfile::tempfile().unwrap()));
}

/// Serve the inherited controller, Tor forwarding target and approved DM paths.
/// Controller EOF or a failed write ends supervision and drops all active work.
pub(crate) async fn serve(
    key: Keypair,
    address: SocketAddr,
    proxy: SocketAddr,
    paths: Option<Router>,
) -> Outcome<()> {
    if !pipes() {
        return Err("private pipes required");
    }
    let listener = TcpListener::bind(address)
        .await
        .map_err(|_| "listen failed")?;
    let listen = listener.local_addr().map_err(|_| "listen failed")?;
    emit(json!({"op":"ready","peer":key.public().to_peer_id().to_string(),"listen":listen,"protectedDm":2}))
        .await?;
    let mut hub = Hub::new(key, proxy, paths);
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
mod path_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_spoke_population_preserves_bounded_dm_capacity_and_cancel_releases_it() {
        let mut hub = Hub::new(
            Keypair::generate_ed25519(),
            "127.0.0.1:1".parse().unwrap(),
            None,
        );
        let peer = || {
            Keypair::generate_ed25519()
                .public()
                .to_peer_id()
                .to_string()
        };
        hub.replace(
            (0..9)
                .map(|i| Route {
                    hub: format!("{i:032x}"),
                    peer: peer(),
                    generation: 1,
                    onion: format!("{}.onion:4278", "a".repeat(56)),
                })
                .collect(),
        )
        .unwrap();
        hub.machines(
            (0..CAP)
                .map(|_| Machine {
                    peer: peer(),
                    generation: 1,
                })
                .collect(),
        )
        .unwrap();
        // Unpolled futures model established links. No test socket is opened.
        for grant in &hub.grants {
            let slot = reserve(&hub.machine_slots, &grant.slot).unwrap();
            let binding = Binding::default();
            assert!(binding.grant.set(grant.clone()).is_ok());
            hub.jobs.push(Job {
                id: None,
                stream: 0,
                binding,
                waiting: false,
                body: None,
                work: Box::pin(async move {
                    let _slot = slot;
                    std::future::pending().await
                }),
            });
        }
        assert_eq!(hub.machine_slots.available_permits(), 0);
        for id in 0..CAP {
            let route = format!("{:032x}", id / 4);
            assert!(
                hub.open(format!("{id:032x}"), route, 1, false)
                    .unwrap()
                    .is_none()
            );
            if id == 3 {
                // A fifth exchange for one pairing cannot spend a global slot.
                assert!(
                    hub.open("f".repeat(32), "0".repeat(32), 1, false)
                        .unwrap()
                        .is_some()
                );
                assert_eq!(hub.dm_slots.available_permits(), CAP - 4);
            }
        }
        assert_eq!(hub.dm_slots.available_permits(), 0);
        let ninth = format!("{:032x}", 8);
        assert!(
            hub.open("e".repeat(32), ninth.clone(), 1, false)
                .unwrap()
                .is_some()
        );
        hub.command(Command::Cancel { id: "0".repeat(32) }).unwrap();
        assert!(hub.open("e".repeat(32), ninth, 1, false).unwrap().is_none());
        hub.machines(vec![]).unwrap();
        assert_eq!(hub.machine_slots.available_permits(), CAP);
        assert_eq!(hub.dm_slots.available_permits(), 0);
        hub.replace(vec![]).unwrap();
        assert!(hub.jobs.is_empty());
        assert_eq!(hub.dm_slots.available_permits(), CAP);
    }

    #[tokio::test]
    async fn pinned_spoke_correlates_two_sessions_and_drops_revoked_stream() {
        let machine = Keypair::generate_ed25519();
        let peer = machine.public().to_peer_id().to_string();
        let key = Keypair::generate_ed25519();
        let pin = key.public().to_peer_id();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut hub = Hub::new(key, addr, None);
        let grant = Machine {
            peer: peer.clone(),
            generation: 2,
        };
        hub.machines(vec![grant.clone()]).unwrap();
        assert!(
            hub.replace(vec![Route {
                peer: peer.clone(),
                generation: 1,
                hub: "1".repeat(32),
                onion: format!("{}.onion:4278", "a".repeat(56))
            }])
            .is_err()
        );
        let spoke = async {
            let socket = TcpStream::connect(addr).await.unwrap();
            let connection = transport::authenticate(socket, &machine, pin, Role::Dial)
                .await
                .unwrap();
            let (client, worker) = spoke_transport::connect(connection);
            let worker = tokio::task::spawn_local(worker);
            assert_eq!(
                client
                    .call("grant", json!({"op":"activate"}))
                    .await
                    .unwrap()["ok"],
                true
            );
            let (alice, bob) = tokio::join!(
                client.call(
                    "alice",
                    json!({"op":"read","session":"alice","peer":"forged","stream":55})
                ),
                client.call("bob", json!({"op":"read","session":"bob"}))
            );
            assert_eq!(alice.unwrap()["session"], "alice");
            assert_eq!(bob.unwrap()["session"], "bob");
            assert!(client.call("alice", json!({"op":"read"})).await.is_err());
            assert!(worker.await.unwrap().is_err());
        };
        let controller = async {
            let (socket, _) = listener.accept().await.unwrap();
            hub.accept(socket);
            for stream in 1..=4_u64 {
                let event = hub.progress().await.unwrap().unwrap();
                assert_eq!(event["op"], "machine");
                assert_eq!(event["peer"], peer);
                assert_eq!(event["generation"], 2);
                assert_eq!(event["stream"], stream);
                if stream == 4 {
                    assert_eq!(hub.machine_slots.available_permits(), CAP - 1);
                    assert_eq!(hub.dm_slots.available_permits(), CAP);
                    hub.machines(vec![]).unwrap();
                    assert!(hub.jobs.is_empty());
                    assert_eq!(hub.machine_slots.available_permits(), CAP);
                    break;
                }
                hub.machines(vec![grant.clone()]).unwrap();
                hub.command(Command::MachineReply {
                    stream: 55,
                    body: json!({"ok":false}),
                })
                .unwrap();
                hub.command(Command::MachineReply {
                    stream,
                    body: json!({"ok":true,"session":event["body"]["session"]}),
                })
                .unwrap();
            }
        };
        timeout(
            Duration::from_secs(10),
            tokio::task::LocalSet::new().run_until(async { tokio::join!(controller, spoke) }),
        )
        .await
        .unwrap();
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
