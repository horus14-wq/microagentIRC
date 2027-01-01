//! The local daemon owns SQLite, token state, session bindings and HTTP lifetimes.
mod auth;
mod http;
pub(crate) mod ownership;
mod sessions;
mod socket;
mod streams;

use self::auth::{Audit, Auth};
use self::sessions::Sessions;
use crate::{
    config::{self, Paths},
    coord,
    core::{Hub, now_ms},
};
use axum::http::HeaderMap;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, mpsc, oneshot, watch},
    task::JoinSet,
    time,
};
use tokio_util::sync::CancellationToken;

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default()
}
pub(crate) fn digest(input: &str) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))
}

pub(crate) struct Server {
    paths: Paths,
    file: File,
    pub(crate) hub: Hub,
    protocol: crate::mcp::Server,
    seats: Sessions,
    auth: Auth,
    audit: Audit,
    start: i64,
    who_calls: u64,
    changes: watch::Sender<()>,
    pub(crate) federation: crate::federation::dispatch::Driver,
}

impl Server {
    fn log(&self, message: &str) {
        log(&self.file, message);
    }

    pub(crate) fn wake(&self) {
        self.changes.send_replace(());
    }

    /// Drop stale local sessions immediately after a verified operator transfer commits.
    #[cfg(any(unix, windows))]
    pub(crate) fn invalidate_recovered(&mut self, name: &str) {
        self.seats.forget_recovered(name);
        self.hub.forget_recovered(name);
        self.wake();
    }

    fn tick(&mut self) {
        if crate::protected::maintain(&self.hub).is_err() {
            self.log("error: prune protected mail");
        }
        if self.hub.federation_enabled && crate::federation::maintain(&mut self.hub).is_err() {
            self.log("error: prune federation");
        }
        if self.hub.prune().is_err() {
            self.log("error: prune")
        }
        if coord::prune(&mut self.hub.db, self.hub.now).is_err() {
            self.log("error: prune coordination")
        }
        if self.seats.prune(&mut self.hub).is_err() {
            self.log("error: prune sessions")
        }
        if self.refresh().is_err() {
            self.log("reload failed: tokens")
        }
        self.flush_audit(false);
    }

    fn open(paths: Paths, file: File, mut hub: Hub) -> Result<Self, String> {
        let seats = Sessions::load(&mut hub)?;
        let start = hub.now;
        let last = config::load_used(&config::used_path(&paths.token)).unwrap_or_default();
        let mut server = Self {
            paths,
            file,
            hub,
            protocol: crate::mcp::Server::production(),
            seats,
            auth: Auth::default(),
            audit: Audit::new(start, last),
            start,
            who_calls: 0,
            changes: watch::channel(()).0,
            federation: Default::default(),
        };
        server.refresh()?;
        Ok(server)
    }
}

// One short operation at a time. Socket and child process waits run elsewhere.
type Job = Box<dyn FnOnce(&mut Server) + Send>;
#[derive(Clone)]
pub(crate) struct Dispatch {
    tx: mpsc::Sender<Job>,
    pub(crate) stop: CancellationToken,
    waiters: Arc<Semaphore>,
    pub(crate) federation_changed: Arc<tokio::sync::Notify>,
}
impl Dispatch {
    fn start(mut server: Server, clock: fn() -> i64) -> (Self, tokio::task::JoinHandle<()>) {
        let (tx, mut rx) = mpsc::channel::<Job>(256);
        let dispatch = Self {
            tx,
            stop: CancellationToken::new(),
            waiters: Arc::new(Semaphore::new(128)),
            federation_changed: Arc::new(tokio::sync::Notify::new()),
        };
        let owner = tokio::task::spawn_blocking(move || {
            while let Some(job) = rx.blocking_recv() {
                server.hub.now = clock();
                job(&mut server);
            }
            server.flush_audit(true);
            server.log("stop");
        });
        (dispatch, owner)
    }

    pub(crate) async fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Server) -> T + Send + 'static,
    ) -> Option<T> {
        let (tx, rx) = oneshot::channel();
        let job: Job = Box::new(move |server| {
            if !tx.is_closed() {
                let _ = tx.send(f(server));
            }
        });
        self.tx.send(job).await.ok()?;
        rx.await.ok()
    }

    async fn maintain(self) {
        let mut interval = time::interval(Duration::from_secs(60));
        interval.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            tokio::select! {
                _=self.stop.cancelled()=>break,
                _=interval.tick()=>{if self.call(Server::tick).await.is_none(){break}}
            }
        }
    }
}

fn private_file() -> OpenOptions {
    let mut opts = OpenOptions::new();
    opts.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts
}

fn ensure_token(path: &Path) -> io::Result<()> {
    if path.try_exists()? {
        return Ok(());
    }
    match private_file().create_new(true).open(path) {
        Ok(mut file) => file.write_all(hex::encode(rand::random::<[u8; 32]>()).as_bytes()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

async fn healthy(addr: &str) -> bool {
    let Ok(client) = crate::http_client()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return false;
    };
    match client.get(format!("http://{addr}/healthz")).send().await {
        Ok(mut r) if r.status() == 200 => {
            let mut body = Vec::new();
            loop {
                match r.chunk().await {
                    Ok(Some(chunk)) if chunk.len() <= 16 - body.len() => {
                        body.extend_from_slice(&chunk)
                    }
                    Ok(None) => return body == b"ok",
                    _ => return false,
                }
            }
        }
        _ => false,
    }
}

#[cfg(unix)]
async fn shutdown() {
    use tokio::signal::unix::{SignalKind, signal};
    let Ok(mut term) = signal(SignalKind::terminate()) else {
        return;
    };
    tokio::select! {_=term.recv()=>(),_=tokio::signal::ctrl_c()=>()}
}
#[cfg(windows)]
async fn shutdown() {
    // CLI supervisors send CTRL_BREAK_EVENT to stop an isolated process group.
    let Ok(mut interrupt) = tokio::signal::windows::ctrl_break() else {
        let _ = tokio::signal::ctrl_c().await;
        return;
    };
    tokio::select! {_=interrupt.recv()=>(),_=tokio::signal::ctrl_c()=>()}
}
#[cfg(not(any(unix, windows)))]
async fn shutdown() {
    let _ = tokio::signal::ctrl_c().await;
}

struct PidFile(std::path::PathBuf);
impl Drop for PidFile {
    fn drop(&mut self) {
        if fs::read_to_string(&self.0).is_ok_and(|v| v.trim() == std::process::id().to_string()) {
            let _ = fs::remove_file(&self.0);
        }
    }
}

pub(crate) async fn run() -> Result<(), String> {
    run_with(None).await
}

/// Start the ordinary daemon or an explicitly configured federation daemon.
pub(crate) async fn run_with(
    federation: Option<crate::federation::ipc::Options>,
) -> Result<(), String> {
    let paths = config::resolve_paths()?;
    if crate::spoke::configured(&paths.home) {
        return Err("spoke cannot start a local daemon".into());
    }
    #[cfg(unix)]
    if !paths.home.is_dir() {
        ownership::check_migration(&paths.home)
            .map_err(|error| format!("daemon home lock unavailable: {error}"))?;
    }
    config::ensure_home(&paths)?;
    let mut home_lock = match ownership::acquire(&paths.home)
        .map_err(|error| format!("daemon home lock unavailable: {error}"))?
    {
        Some(lock) => lock,
        None => {
            // Preserve the existing duplicate-start record for running
            // daemons. An offline migration must not create or change a log.
            #[cfg(unix)]
            ownership::check_migration(&paths.home)
                .map_err(|error| format!("daemon home lock unavailable: {error}"))?;
            let log = if paths.pid.is_file() && federation.is_none() {
                private_file().append(true).open(&paths.log).ok()
            } else {
                None
            };
            return duplicate_start(log.as_ref(), federation.is_some());
        }
    };
    let file = private_file()
        .create(true)
        .append(true)
        .open(&paths.log)
        .map_err(|e| e.to_string())?;
    let result = serve(paths, &file, federation, &mut home_lock.record).await;
    if let Err(e) = &result {
        log(&file, &format!("fatal: {e}"));
    }
    result
}

fn log(mut file: &File, message: &str) {
    let _ = writeln!(file, "{} {}", crate::core::rfc3339(now_ms()), message);
}

fn remove_stale_pid(path: &Path, file: &File) {
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    let message = match raw.trim().parse::<i64>() {
        Ok(pid) if pid > 0 && crate::identity::pid_alive(pid) => return,
        Ok(pid) => format!("removed stale daemon.pid (pid {pid})"),
        Err(_) => "removed stale daemon.pid".into(),
    };
    if fs::remove_file(path).is_ok() {
        log(file, &message);
    }
}

fn duplicate_start(file: Option<&File>, federation: bool) -> Result<(), String> {
    if federation {
        return Err("daemon already running without requested federation configuration".into());
    }
    if let Some(file) = file {
        log(file, "already running");
    }
    Ok(())
}

async fn serve(
    paths: Paths,
    file: &File,
    federation: Option<crate::federation::ipc::Options>,
    home_lock: &mut File,
) -> Result<(), String> {
    remove_stale_pid(&paths.pid, file);
    let settings = config::load(&paths.config)?;
    if !settings.hub.is_empty() {
        return Err(format!(
            "hub is set: this machine uses the daemon at {}; unset hub to run one here",
            settings.hub
        ));
    }
    ensure_token(&paths.token).map_err(|e| e.to_string())?;
    let addr = settings.listen.clone();
    let listener = match TcpListener::bind(&addr).await {
        Ok(l) => l,
        Err(e) if e.kind() == io::ErrorKind::AddrInUse && healthy(&addr).await => {
            return duplicate_start(Some(file), federation.is_some());
        }
        Err(e) => return Err(e.to_string()),
    };
    let hub = Hub::open(&paths.db, settings)?;
    let mut server = Server::open(paths, file.try_clone().map_err(|e| e.to_string())?, hub)?;
    if federation.is_some() {
        crate::federation::migrate(&server.hub.db)?;
        server.hub.federation_enabled = true;
        server.protocol = crate::mcp::Server::federated();
    }
    let admin = match &federation {
        Some(options) => {
            Some(crate::federation::admin::bind(options, &server.paths.home, home_lock).await?)
        }
        None => None,
    };
    let mut pid = private_file()
        .create(true)
        .truncate(true)
        .open(&server.paths.pid)
        .map_err(|e| e.to_string())?;
    writeln!(pid, "{}", std::process::id()).map_err(|e| e.to_string())?;
    drop(pid);
    let _pid = PidFile(server.paths.pid.clone());
    server.log(&format!("start {} {addr}", crate::VERSION));
    let (dispatch, owner) = Dispatch::start(server, now_ms);

    let mut tasks = JoinSet::new();
    tasks.spawn(dispatch.clone().maintain());
    if let Some(options) = federation {
        if let Some(admin) = admin {
            tasks.spawn(crate::federation::admin::serve(admin, dispatch.clone()));
        }
        if let Some(network) = options.network {
            tasks.spawn(crate::federation::ipc::supervise(network, dispatch.clone()));
        }
    }
    if let Some(bin) = bridge_path() {
        tasks.spawn(dispatch.clone().bridge(bin));
    }
    let signal = shutdown();
    tokio::pin!(signal);
    let result = loop {
        tokio::select! {
            _=&mut signal=>break Ok(()),
            _=dispatch.tx.closed()=>break Err("daemon state stopped".into()),
            Some(done)=tasks.join_next(),if !tasks.is_empty()=>{
                if done.is_err(){break Err("daemon task stopped".to_owned())}
            }
            connection=listener.accept()=>{
                let (socket,_)=match connection{Ok(pair)=>pair,Err(e)=>break Err(e.to_string())};
                tasks.spawn(socket::serve(socket,dispatch.clone()));
            }
        }
    };
    dispatch.stop.cancel();
    drop(listener);
    drop(dispatch);
    let _ = time::timeout(Duration::from_secs(2), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    tasks.shutdown().await;
    owner
        .await
        .map_err(|_| "daemon state stopped".to_string())?;
    result
}

fn bridge_path() -> Option<std::path::PathBuf> {
    let exe = if cfg!(windows) {
        "prime-agent.exe"
    } else {
        "prime-agent"
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|d| d.join(exe))
        .find(|p| p.is_file())
}

fn bridge_args<'a>(id: &'a str, text: &'a str) -> [&'a str; 4] {
    ["send", id, "--", text]
}

impl Server {
    fn bridge_batch(&mut self) -> Vec<(String, String)> {
        let mut targets = std::collections::BTreeMap::new();
        for c in self.seats.connections.values() {
            if let Some(id) = c.hook.strip_prefix("prime-agent:")
                && !id.is_empty()
                && !c.session.name.is_empty()
            {
                targets.insert(c.session.name.clone(), (id.to_owned(), c.machine.clone()));
            }
        }
        let mut batch = Vec::new();
        for (name, (id, machine)) in targets {
            if !self.seats.on_machine(&mut self.hub, &name, &machine) {
                continue;
            }
            self.hub.policy = self.auth.role(&machine);
            if !machine.is_empty() && self.auth.restricted() && self.hub.policy.is_none() {
                continue;
            }
            let messages = self.hub.hook_event(&name, false);
            self.hub.policy = None;
            if let Ok(messages) = messages
                && !messages.is_empty()
            {
                let mut out = String::from(crate::hook::CHAT_HEADER);
                for message in messages {
                    out.push('\n');
                    out.push_str(&message.line());
                }
                batch.push((id, out));
            }
        }
        batch
    }
}
impl Dispatch {
    async fn bridge(self, bin: std::path::PathBuf) {
        let mut tick = time::interval(Duration::from_secs(5));
        tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
        tick.tick().await;
        loop {
            tokio::select! {
                _=self.stop.cancelled()=>break,
                _=tick.tick()=>{}
            }
            let Some(batch) = self.call(Server::bridge_batch).await else {
                break;
            };
            for (id, text) in batch {
                use std::process::Stdio;
                let mut cmd = tokio::process::Command::new(&bin);
                cmd.args(bridge_args(&id, &text))
                    .kill_on_drop(true)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                let sent = time::timeout(Duration::from_secs(10), cmd.status()).await;
                if !matches!(sent,Ok(Ok(s)) if s.success()) {
                    self.call(|s| s.log("error: bridge: prime-agent send failed"))
                        .await;
                }
            }
        }
    }
}
