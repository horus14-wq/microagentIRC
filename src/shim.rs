//! Stdio MCP forwarding shim, detached process launch and private credential reading.
//!
//! The shim owns no chat state. It forwards byte lines to the daemon, keeps one session
//! watch open, forwards event streams beside ordinary requests and answers unavailable
//! without ever replaying a structured send across a replacement session.

pub(crate) mod protected;

use crate::{
    config,
    conversation::{
        client::{Managed, Route, UNSUPPORTED},
        local,
    },
    identity,
};
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue};
use reqwest::{Client, Method, Request, Response, StatusCode, redirect};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;
use tokio::task::{AbortHandle, JoinSet};

const HEALTH_PATH: &str = "/healthz";
const MCP_PATH: &str = "/mcp";
const WATCH_PATH: &str = "/v1/watch";
const ERR_UNAVAILABLE: &str = r#"{"code":-32000,"message":"mairc daemon unavailable"}"#;
const OWN_INIT: &str = concat!(
    r#"{"jsonrpc":"2.0","id":"mairc-stdio","method":"initialize","params":{"protocolVersion":"2025-06-18","#,
    r#""capabilities":{},"clientInfo":{"name":"mairc-stdio","version":"1"}}}"#
);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const HEALTH_TIMEOUT: Duration = Duration::from_millis(500);
const HTTPS_HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

/// Runs `mairc stdio` with arguments after the subcommand name.
///
/// An installed client may supply one explicit family tag. Configuration failures return zero
/// as in Go: the shim itself reports daemon failure to the MCP client instead of stderr.
pub(crate) async fn run(args: &[String]) -> i32 {
    let parsed = match args {
        [] => Some((None, false)),
        [arg] if arg == "--" => Some((None, false)),
        // SDKs pass this in addition to policy in the environment. An old
        // executable must reject the invocation before seeing a private body.
        [arg] if arg == "--private=required" && protected::required() => Some((None, false)),
        [arg] => match arg.split_once('=') {
            Some((tag @ ("--managed-cli" | "--managed-private"), family))
                if local::valid_family(family) =>
            {
                Some((Some(family.to_owned()), tag == "--managed-private"))
            }
            _ => None,
        },
        _ => None,
    };
    let Some((installed, private_tag)) = parsed else {
        eprintln!("usage: mairc stdio");
        return 2;
    };
    let managed = installed.is_some() || local::enabled();
    if protected::configured() && (!managed || !protected::required()) {
        eprintln!("private mode requires a dedicated managed conversation");
        return 2;
    }
    let required = private_tag || protected::required();
    let Ok(paths) = config::resolve_paths() else {
        return 0;
    };
    if crate::spoke::configured(&paths.home) {
        if managed {
            if !required || protected::ordinary_requested() {
                return 2;
            }
            return protected::spoke_stdio(&paths.home, installed).await;
        }
        crate::spoke::stdio(&paths.home, identity::seat()).await;
        return 0;
    }
    let settings = match config::load(&paths.config) {
        Ok(s) => s,
        Err(_) if managed => return 2,
        Err(_) => Default::default(),
    };
    // A pinned loopback endpoint can be an SSH forward. Losing the tunnel
    // must not turn this machine into a replacement hub.
    let can_start = settings.hub.is_empty() && !local::pinned();
    let mut token = config::read_token(&paths.token).unwrap_or_default();
    if token.is_empty() && can_start {
        let _ = start_daemon(&paths);
        token = wait_for_token(&paths.token).await;
    }
    let token_path = paths.token.clone();
    let options = ShimOptions {
        installed,
        required,
        base_url: config::base_url(&settings),
        token,
        review_key: read_review_key(&env_string("MAIRC_REVIEW_KEY_FILE")),
        seat: identity::host_seat(&identity::seat()),
        agent_pid: parent_pid(),
        session: shim_session(),
        start_daemon: if can_start {
            let paths = paths.clone();
            Some(Arc::new(move || {
                start_daemon(&paths).map_err(|err| err.to_string())
            }))
        } else {
            None
        },
        read_token: Some(Arc::new(move || config::read_token(&token_path).ok())),
        startup_wait: Duration::from_millis(3000),
    };
    let forward = run_forward(tokio::io::stdin(), tokio::io::stdout(), options);
    let _ = tokio::select! {
        result = forward => result,
        _ = shutdown_signal() => Ok(()),
    };
    0
}

fn env_string(name: &str) -> String {
    std::env::var_os(name)
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn parent_pid() -> i64 {
    identity::parent_of(std::process::id().into()).unwrap_or(0)
}

fn shim_session() -> String {
    let session = identity::session_from_env();
    if !session.is_empty() {
        return session;
    }
    identity::prime_agent_session(
        std::process::id().into(),
        identity::parent_of,
        identity::env_of,
    )
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {},
                    _ = terminate.recv() => {},
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn wait_for_token(path: &Path) -> String {
    for _ in 0..60 {
        if let Ok(token) = config::read_token(path) {
            return token;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    String::new()
}

/// Starts `<this executable> daemon` detached, with stdin null and output appended to the log.
///
/// The child is intentionally not waited for. Unix uses a new session; Windows requests a
/// detached process group and job breakaway, retrying inside the job when breakaway is refused.
pub(crate) fn start_daemon(paths: &config::Paths) -> io::Result<()> {
    ensure_home(&paths.home)?;
    let out_log = open_log(&paths.log)?;
    let err_log = open_log(&paths.log)?;
    let exe = std::env::current_exe()?;
    let mut make = move || {
        let mut command = Command::new(&exe);
        command.arg("daemon");
        command.stdin(Stdio::null());
        command.stdout(Stdio::from(out_log.try_clone()?));
        command.stderr(Stdio::from(err_log.try_clone()?));
        detach(&mut command);
        Ok(command)
    };
    let child = start_detached(&mut make)?;
    drop(child);
    Ok(())
}

#[cfg(unix)]
fn ensure_home(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    builder.mode(0o700);
    builder.create(path)
}

#[cfg(not(unix))]
fn ensure_home(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)
}

#[cfg(unix)]
fn open_log(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_log(path: &Path) -> io::Result<File> {
    fs::OpenOptions::new().create(true).append(true).open(path)
}

#[cfg(unix)]
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: setsid is async-signal-safe and does not inspect memory shared with the
    // parent. The closure performs no allocation or locking, so it is safe after fork.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
}

#[cfg(any(windows, test))]
fn windows_creation_flags(breakaway: bool) -> u32 {
    const DETACHED_PROCESS: u32 = 0x00000008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x01000000;
    DETACHED_PROCESS
        | CREATE_NEW_PROCESS_GROUP
        | if breakaway {
            CREATE_BREAKAWAY_FROM_JOB
        } else {
            0
        }
}

#[cfg(windows)]
fn detach(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(windows_creation_flags(true));
    command.show_window(0);
}

#[cfg(not(any(unix, windows)))]
fn detach(_command: &mut Command) {}

#[cfg(windows)]
fn start_detached(make: &mut impl FnMut() -> io::Result<Command>) -> io::Result<Child> {
    use std::os::windows::process::CommandExt;
    match make()?.spawn() {
        Ok(child) => Ok(child),
        Err(_) => {
            let mut command = make()?;
            command.creation_flags(windows_creation_flags(false));
            command.spawn()
        }
    }
}

#[cfg(not(windows))]
fn start_detached(make: &mut impl FnMut() -> io::Result<Command>) -> io::Result<Child> {
    make()?.spawn()
}

/// Reads a bound review credential from a private regular file.
///
/// The accepted content is exactly 64 lowercase hexadecimal characters plus at most one
/// trailing newline (LF or CRLF). Every filesystem or validation failure returns an empty
/// string rather than an error, so no credential is accidentally forwarded.
pub(crate) fn read_review_key(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let Ok(file) = open_review_key(path) else {
        return String::new();
    };
    let mut bytes = Vec::new();
    if file.take(67).read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    if bytes.ends_with(b"\r\n") {
        bytes.truncate(bytes.len() - 2);
    } else if bytes.ends_with(b"\n") {
        bytes.truncate(bytes.len() - 1);
    }
    let Ok(key) = String::from_utf8(bytes) else {
        return String::new();
    };
    if valid_review_key(&key) {
        key
    } else {
        String::new()
    }
}

fn valid_review_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(unix)]
fn open_review_key(path: &str) -> io::Result<File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let invalid = || io::Error::new(io::ErrorKind::PermissionDenied, "invalid review key file");
    let before = fs::symlink_metadata(path).map_err(|_| invalid())?;
    if !before.file_type().is_file() {
        return Err(invalid());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    let file = options.open(path).map_err(|_| invalid())?;
    let info = file.metadata().map_err(|_| invalid())?;
    let mode = info.permissions().mode();
    // SAFETY: geteuid is a read-only process query with no memory invariants.
    let euid = unsafe { libc::geteuid() };
    if !info.file_type().is_file()
        || before.dev() != info.dev()
        || before.ino() != info.ino()
        || mode & 0o077 != 0
        || mode & 0o7000 != 0
        || info.uid() != euid
    {
        return Err(invalid());
    }
    Ok(file)
}

#[cfg(windows)]
fn open_review_key(path: &str) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

    let invalid = || io::Error::new(io::ErrorKind::PermissionDenied, "invalid review key file");
    let before = fs::symlink_metadata(path).map_err(|_| invalid())?;
    if !before.file_type().is_file() {
        return Err(invalid());
    }
    // Keep the first handle alive through the check. Neither open should
    // follow a link introduced while the installer is replacing a file.
    let mut options = fs::OpenOptions::new();
    options
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let probe = options.open(path).map_err(|_| invalid())?;
    let file = options.open(path).map_err(|_| invalid())?;
    if !file.metadata().map_err(|_| invalid())?.is_file()
        || !same_windows_file(&probe, &file).map_err(|_| invalid())?
    {
        return Err(invalid());
    }
    Ok(file)
}

#[cfg(windows)]
fn same_windows_file(a: &File, b: &File) -> io::Result<bool> {
    Ok(windows_file_identity(a)? == windows_file_identity(b)?)
}

#[cfg(windows)]
fn windows_file_identity(file: &File) -> io::Result<(u32, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, GetFileInformationByHandle,
    };

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the raw handle is borrowed from a live File and remains owned by it;
    // GetFileInformationByHandle only writes the initialized stack structure.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok((
        info.dwVolumeSerialNumber,
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

#[cfg(not(any(unix, windows)))]
fn open_review_key(path: &str) -> io::Result<File> {
    fs::File::open(path)
}

/// Options for one stdio forwarding session.
pub(crate) struct ShimOptions {
    /// Installer tag for a dedicated family, independent of shell environment inheritance.
    pub installed: Option<String>,
    /// Immutable private delivery policy for this connection, including reconnects.
    pub required: bool,
    pub base_url: String,
    pub token: String,
    pub review_key: String,
    pub seat: String,
    pub agent_pid: i64,
    pub session: String,
    pub start_daemon: Option<Arc<dyn Fn() -> Result<(), String> + Send + Sync>>,
    pub read_token: Option<Arc<dyn Fn() -> Option<String> + Send + Sync>>,
    pub startup_wait: Duration,
}

/// Forwards newline-delimited MCP bytes until input EOF or an input error.
///
/// Writes to the client are serialized across ordinary replies and event-stream frames.
pub(crate) async fn run_forward<R, W>(
    input: R,
    output: W,
    options: ShimOptions,
) -> Result<(), String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let client = shim_client(options.installed.is_some() || local::enabled())?;
    let no_redirect = shim_client(true)?;
    let mut shim = Shim::new(options, client, no_redirect, output);
    shim.start().await?;
    shim.loop_lines(input).await
}

fn shim_client(no_redirect: bool) -> Result<Client, String> {
    let builder = crate::http_client();
    let builder = if no_redirect {
        builder.redirect(redirect::Policy::none())
    } else {
        builder
    };
    builder.build().map_err(|err| err.to_string())
}

fn health_request(client: &Client, base_url: &str) -> Result<Request, reqwest::Error> {
    let mut request = client.get(format!("{base_url}{HEALTH_PATH}")).build()?;
    // TLS over an SSH forward may take multiple network round trips on a cold
    // connection. Local HTTP keeps its short failure-detection bound.
    let timeout = if request.url().scheme() == "https" {
        HTTPS_HEALTH_TIMEOUT
    } else {
        HEALTH_TIMEOUT
    };
    *request.timeout_mut() = Some(timeout);
    Ok(request)
}

type StreamEntry = (u64, AbortHandle);
type OpenStreamMap = HashMap<Vec<u8>, StreamEntry>;
type OpenStreams = Arc<Mutex<OpenStreamMap>>;

struct Shim<W> {
    options: ShimOptions,
    managed: Option<Managed>,
    client: Client,
    no_redirect: Client,
    out: Arc<Mutex<W>>,
    down: bool,
    session_id: String,
    init_line: Vec<u8>,
    watch_task: Option<tokio::task::JoinHandle<()>>,
    streams: JoinSet<()>,
    open: OpenStreams,
    next_stream: u64,
}

impl<W> Shim<W>
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    fn new(options: ShimOptions, client: Client, no_redirect: Client, output: W) -> Self {
        let managed = options.installed.is_some() || local::enabled();
        Self {
            options,
            managed: managed.then(Managed::default),
            client,
            no_redirect,
            out: Arc::new(Mutex::new(output)),
            down: false,
            session_id: String::new(),
            init_line: Vec::new(),
            watch_task: None,
            streams: JoinSet::new(),
            open: Arc::new(Mutex::new(HashMap::new())),
            next_stream: 0,
        }
    }

    async fn start(&mut self) -> Result<(), String> {
        if !self.healthy().await {
            if let Some(start) = &self.options.start_daemon {
                let _ = start();
                let steps = self.options.startup_wait.as_millis().div_ceil(50);
                for _ in 0..steps {
                    if self.healthy().await {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            self.down = !self.healthy().await;
        }
        Ok(())
    }

    async fn healthy(&self) -> bool {
        let request = health_request(&self.client, &self.options.base_url);
        let Ok(request) = request else {
            return false;
        };
        self.client
            .execute(request)
            .await
            .is_ok_and(|response| response.status() == StatusCode::OK)
    }

    async fn loop_lines(&mut self, input: impl AsyncRead + Unpin) -> Result<(), String> {
        let mut reader = BufReader::new(input);
        loop {
            let mut line = Vec::new();
            let count = reader
                .read_until(b'\n', &mut line)
                .await
                .map_err(|err| err.to_string())?;
            let trimmed = trim_space_go(&line);
            if !trimmed.is_empty() {
                self.forward(trimmed).await;
            }
            if count == 0 || !line.ends_with(b"\n") {
                break;
            }
        }
        self.finish().await;
        Ok(())
    }

    async fn finish(&mut self) {
        if self.managed.is_some() {
            self.detach_conversation().await;
        }
        if let Some(task) = self.watch_task.take() {
            task.abort();
        }
        self.streams.abort_all();
        while self.streams.join_next().await.is_some() {}
    }

    /// A closed shim must not keep a conversation occupied until its lease expires.
    async fn detach_conversation(&mut self) {
        let Some(managed) = &mut self.managed else {
            return;
        };
        managed.reset();
        if !self.session_id.is_empty() {
            let route = Route::http(
                self.no_redirect.clone(),
                self.options.base_url.clone(),
                self.options.token.clone(),
                std::mem::take(&mut self.session_id),
            );
            let _ = route.call(serde_json::json!({"op":"detach"})).await;
        }
    }

    async fn ensure_conversation(&mut self, id: Option<Vec<u8>>) -> bool {
        // Restore the proof on a fresh session *before* any user request. A
        // transport error after a send is never a reason to seal it again.
        let live = match self.managed.as_ref().and_then(|m| m.credential.clone()) {
            Some(key) => tokio::task::spawn_blocking(move || key.is_live())
                .await
                .unwrap_or(false),
            None => true,
        };
        if self.managed.is_some()
            && !self.init_line.is_empty()
            && (!live
                || self.session_id.is_empty()
                || self.watch_task.as_ref().is_some_and(|t| t.is_finished()))
        {
            self.detach_conversation().await;
            let init = self.init_line.clone();
            match self.post(&init, true, None).await {
                Ok(response) if response.status() == StatusCode::OK => {
                    self.take_session(&response);
                    self.watch();
                }
                _ => {
                    self.unavailable(id).await;
                    return false;
                }
            }
        }
        let Some(managed) = &mut self.managed else {
            return true;
        };
        let route = Route::http(
            self.no_redirect.clone(),
            self.options.base_url.clone(),
            self.options.token.clone(),
            self.session_id.clone(),
        );
        if let Err(message) = managed
            .attach(
                route,
                self.options.installed.as_deref(),
                self.options.required,
            )
            .await
        {
            self.conversation_error(id, message).await;
            return false;
        }
        true
    }

    async fn conversation_error(&self, id: Option<Vec<u8>>, message: &str) {
        if let Some(id) = id.and_then(|raw| serde_json::from_slice::<Value>(&raw).ok()) {
            let mut line=serde_json::json!({"jsonrpc":"2.0","id":id,"error":{"code":-32001,"message":message}}).to_string();
            line.push('\n');
            write_bytes(self.out.clone(), line.as_bytes()).await;
        }
    }

    async fn forward(&mut self, line: &[u8]) {
        let probe = probe_line(line);
        // A cached workflow tool must not leak arguments after a profile change.
        if probe.workflow && !self.options.required {
            self.conversation_error(probe.id_bytes(), "unavailable in protected mode")
                .await;
            return;
        }
        if self.options.required && !crate::mcp::json::valid_call(line) {
            self.conversation_error(probe.id_bytes(), "invalid protected message")
                .await;
            return;
        }
        if self.down {
            if self.healthy().await {
                self.down = false;
            } else {
                self.unavailable(probe.id_bytes()).await;
                return;
            }
        }
        let is_init = probe.method == "initialize";
        if probe.modern.is_some() && self.init_line.is_empty() && !self.initialize().await {
            self.unavailable(probe.id_bytes()).await;
            return;
        }
        let private = !matches!(
            probe.method.as_str(),
            "initialize"
                | "notifications/initialized"
                | "ping"
                | "tools/list"
                | "server/discover"
                | "notifications/cancelled"
        );
        if private && !self.ensure_conversation(probe.id_bytes()).await {
            return;
        }
        if private && self.options.required && self.protected_request(line, &probe).await {
            return;
        }
        if probe.method == "notifications/cancelled" {
            self.cancel_stream(line).await;
        }
        if probe.modern.is_some()
            && probe.method == "events/stream"
            && let Some(id) = probe.id_bytes()
        {
            if let Some(modern) = probe.modern.clone() {
                self.start_stream(line, id, modern).await;
            }
            return;
        }

        let mut result = self.post(line, is_init, probe.modern.as_ref()).await;
        if result
            .as_ref()
            .is_ok_and(|response| response.status() == StatusCode::UNAUTHORIZED)
            && let Some(read_token) = &self.options.read_token
            && let Some(token) = read_token()
            && !token.is_empty()
            && token != self.options.token
        {
            drop(result);
            self.options.token = token;
            result = self.post(line, is_init, probe.modern.as_ref()).await;
        }
        if result
            .as_ref()
            .is_ok_and(|response| response.status() == StatusCode::NOT_FOUND)
            && !self.init_line.is_empty()
        {
            drop(result);
            let init = self.init_line.clone();
            match self.post(&init, true, None).await {
                Ok(init_response) => {
                    self.take_session(&init_response);
                    drop(init_response);
                    self.watch();
                }
                Err(_) => {
                    self.unavailable(probe.id_bytes()).await;
                    return;
                }
            }
            if probe.has_mairc_message {
                self.unavailable(probe.id_bytes()).await;
                return;
            }
            if private && !self.ensure_conversation(probe.id_bytes()).await {
                return;
            }
            result = self.post(line, is_init, probe.modern.as_ref()).await;
        }
        let response = match result {
            Ok(response) => response,
            Err(_) => {
                self.unavailable(probe.id_bytes()).await;
                return;
            }
        };
        if is_init
            && self.managed.is_some()
            && header_text(response.headers(), "x-mairc-conversation") != "1"
        {
            self.conversation_error(probe.id_bytes(), UNSUPPORTED).await;
            return;
        }
        if is_init && response.status() == StatusCode::OK {
            self.take_session(&response);
            self.init_line = line.to_vec();
            self.watch();
            if self.options.required && self.managed.is_some() {
                if let Ok(mut response) = response.json::<Value>().await {
                    protected::mark_protected(&mut response);
                    let mut bytes = response.to_string().into_bytes();
                    bytes.push(b'\n');
                    write_bytes(self.out.clone(), &bytes).await;
                } else {
                    self.unavailable(probe.id_bytes()).await;
                }
                return;
            }
        }
        if probe.method == "tools/list"
            && self.options.required
            && self.managed.is_some()
            && response.status() == StatusCode::OK
        {
            if let Ok(body) = response.bytes().await
                && let Some(line) = protected::workflow::catalogue(&body)
            {
                write_bytes(self.out.clone(), &line).await;
            } else {
                self.unavailable(probe.id_bytes()).await;
            }
            return;
        }
        Self::answer(response, probe.id_bytes(), self.out.clone()).await;
    }

    async fn initialize(&mut self) -> bool {
        let response = match self.post(OWN_INIT.as_bytes(), true, None).await {
            Ok(response) => response,
            Err(_) => return false,
        };
        let ok = response.status() == StatusCode::OK
            && !header_text(response.headers(), "mcp-session-id").is_empty();
        if ok {
            self.take_session(&response);
            self.init_line = OWN_INIT.as_bytes().to_vec();
        }
        let _ = response.bytes().await;
        if ok {
            self.watch();
        }
        ok
    }

    async fn post(
        &self,
        body: &[u8],
        is_init: bool,
        modern: Option<&ModernRequest>,
    ) -> Result<Response, reqwest::Error> {
        let review = self.uses_review_key(is_init, modern);
        let client = if review {
            &self.no_redirect
        } else {
            &self.client
        };
        let mut request = self.build_request(client, body, is_init, modern)?;
        request.timeout_mut().replace(DEFAULT_REQUEST_TIMEOUT);
        client.execute(request).await
    }

    fn build_request(
        &self,
        client: &Client,
        body: &[u8],
        is_init: bool,
        modern: Option<&ModernRequest>,
    ) -> Result<Request, reqwest::Error> {
        let mut builder = client
            .request(Method::POST, format!("{}{MCP_PATH}", self.options.base_url))
            .body(body.to_vec());
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::AUTHORIZATION,
            header_value(&format!("Bearer {}", self.options.token)),
        );
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        if is_init && self.managed.is_some() {
            headers.insert("x-mairc-conversation", HeaderValue::from_static("1"));
            headers.insert("x-mairc-watch", HeaderValue::from_static("1"));
        } else if is_init {
            headers.insert("x-mairc-seat", header_value(&self.options.seat));
            headers.insert(
                "x-mairc-pid",
                header_value(&self.options.agent_pid.to_string()),
            );
            if !self.options.session.is_empty() {
                headers.insert("x-mairc-session", header_value(&self.options.session));
            }
            headers.insert("x-mairc-watch", HeaderValue::from_static("1"));
        }
        if !self.session_id.is_empty() && !(is_init && self.managed.is_some()) {
            headers.insert("mcp-session-id", header_value(&self.session_id));
        }
        if let Some(modern) = modern {
            if !modern.version.is_empty() {
                headers.insert("mcp-protocol-version", header_value(&modern.version));
            }
            headers.insert("mcp-method", header_value(&modern.method));
            if !modern.name.is_empty() {
                headers.insert("mcp-name", header_value(&modern.name));
            }
        }
        if self.uses_review_key(is_init, modern) {
            headers.insert("x-mairc-review", header_value(&self.options.review_key));
        }
        builder = builder.headers(headers);
        builder.build()
    }

    fn uses_review_key(&self, is_init: bool, modern: Option<&ModernRequest>) -> bool {
        !is_init
            && !self.options.required
            && self.options.review_key != self.options.token
            && valid_review_key(&self.options.review_key)
            && modern.is_some_and(review_request)
    }

    fn take_session(&mut self, response: &Response) {
        if let Some(managed) = &mut self.managed {
            managed.reset();
            self.session_id.clear();
            managed.hub = if header_text(response.headers(), "x-mairc-conversation") == "1" {
                header_text(response.headers(), "x-mairc-hub")
            } else {
                String::new()
            };
        }
        let id = header_text(response.headers(), "mcp-session-id");
        if !id.is_empty() {
            self.session_id = id;
        }
        let seat = header_text(response.headers(), "x-mairc-seat");
        if !seat.is_empty() {
            self.options.seat = seat;
        }
    }

    fn watch(&mut self) {
        if let Some(task) = self.watch_task.take() {
            task.abort();
        }
        if self.session_id.is_empty() {
            return;
        }
        let client = self.client.clone();
        let url = format!("{}{WATCH_PATH}", self.options.base_url);
        let token = self.options.token.clone();
        let session = self.session_id.clone();
        self.watch_task = Some(tokio::spawn(async move {
            let Ok(request) = client
                .get(url)
                .bearer_auth(token)
                .header("mcp-session-id", session)
                .build()
            else {
                return;
            };
            let Ok(response) = client.execute(request).await else {
                return;
            };
            let mut stream = response.bytes_stream();
            while stream.next().await.is_some() {}
        }));
    }

    async fn start_stream(&mut self, line: &[u8], id: Vec<u8>, modern: ModernRequest) {
        let key = trim_space_go(&id).to_vec();
        let generation = self.next_stream.wrapping_add(1);
        self.next_stream = generation;
        let request = self.build_request(&self.client, line, false, Some(&modern));
        let Ok(request) = request else {
            self.unavailable(Some(id)).await;
            return;
        };
        let client = self.client.clone();
        let out = self.out.clone();
        let open = self.open.clone();
        let body_key = key.clone();
        let body_id = id.clone();
        let (start_tx, start_rx) = tokio::sync::oneshot::channel::<()>();
        let task = self.streams.spawn(async move {
            if start_rx.await.is_err() {
                remove_open(&open, &body_key, generation).await;
                return;
            }
            let result = client.execute(request).await;
            let response = match result {
                Ok(response) => response,
                Err(_) => {
                    write_unavailable(out.clone(), Some(body_id)).await;
                    remove_open(&open, &body_key, generation).await;
                    return;
                }
            };
            let is_sse = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.starts_with("text/event-stream"));
            if !is_sse {
                Self::answer_static(response, Some(body_id), out.clone()).await;
                remove_open(&open, &body_key, generation).await;
                return;
            }
            forward_sse(response, out.clone()).await;
            write_unavailable(out.clone(), Some(body_id)).await;
            remove_open(&open, &body_key, generation).await;
        });
        self.open.lock().await.insert(key, (generation, task));
        let _ = start_tx.send(());
    }

    async fn cancel_stream(&mut self, line: &[u8]) {
        let Some(id) = cancellation_request_id(line) else {
            return;
        };
        let key = trim_space_go(&id).to_vec();
        let entry = self.open.lock().await.remove(&key);
        if let Some((_, abort)) = entry {
            abort.abort();
        }
    }

    async fn unavailable(&self, id: Option<Vec<u8>>) {
        write_unavailable(self.out.clone(), id).await;
    }

    async fn answer(response: Response, id: Option<Vec<u8>>, out: Arc<Mutex<W>>) {
        Self::answer_static(response, id, out).await;
    }

    async fn answer_static(response: Response, id: Option<Vec<u8>>, out: Arc<Mutex<W>>) {
        match response.status().as_u16() {
            200 | 400 => match response.bytes().await {
                Ok(body) if !trim_space_go(&body).is_empty() => {
                    let mut line = trim_right_body(&body).to_vec();
                    line.push(b'\n');
                    write_bytes(out, &line).await;
                }
                _ => write_unavailable(out, id).await,
            },
            202 => {}
            _ => write_unavailable(out, id).await,
        }
    }
}

impl<W> Drop for Shim<W> {
    fn drop(&mut self) {
        if let Some(task) = self.watch_task.take() {
            task.abort();
        }
        self.streams.abort_all();
    }
}

async fn remove_open(open: &OpenStreams, key: &[u8], generation: u64) {
    let mut guard = open.lock().await;
    if guard.get(key).is_some_and(|(own, _)| *own == generation) {
        guard.remove(key);
    }
}

async fn write_bytes<W: AsyncWrite + Unpin>(out: Arc<Mutex<W>>, bytes: &[u8]) {
    let mut guard = out.lock().await;
    let _ = guard.write_all(bytes).await;
}

async fn write_unavailable<W: AsyncWrite + Unpin>(out: Arc<Mutex<W>>, id: Option<Vec<u8>>) {
    let Some(id) = id else {
        return;
    };
    let mut line = Vec::with_capacity(id.len() + 96);
    line.extend_from_slice(br#"{"jsonrpc":"2.0","id":"#);
    line.extend_from_slice(&id);
    line.extend_from_slice(br#","error":"#);
    line.extend_from_slice(ERR_UNAVAILABLE.as_bytes());
    line.extend_from_slice(b"}\n");
    write_bytes(out, &line).await;
}

async fn forward_sse<W: AsyncWrite + Unpin>(response: Response, out: Arc<Mutex<W>>) {
    let mut stream = response.bytes_stream();
    let mut pending = Vec::new();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            break;
        };
        pending.extend_from_slice(&chunk);
        while let Some(position) = pending.iter().position(|byte| *byte == b'\n') {
            let frame = pending.drain(..=position).collect::<Vec<_>>();
            forward_sse_frame(&frame, out.clone()).await;
        }
    }
    if !pending.is_empty() {
        forward_sse_frame(&pending, out).await;
    }
}

async fn forward_sse_frame<W: AsyncWrite + Unpin>(frame: &[u8], out: Arc<Mutex<W>>) {
    let frame = trim_right_crlf(frame);
    if let Some(data) = frame.strip_prefix(b"data: ") {
        let mut line = data.to_vec();
        line.push(b'\n');
        write_bytes(out, &line).await;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ModernRequest {
    version: String,
    method: String,
    name: String,
}

struct Probe<'a> {
    id: Option<&'a RawValue>,
    method: String,
    modern: Option<ModernRequest>,
    workflow: bool,
    has_mairc_message: bool,
}

impl Probe<'_> {
    fn id_bytes(&self) -> Option<Vec<u8>> {
        self.id.map(|id| id.get().as_bytes().to_vec())
    }
}

#[derive(Deserialize)]
struct WireProbe<'a> {
    #[serde(borrow)]
    id: Option<&'a RawValue>,
    method: Option<&'a RawValue>,
    params: Option<&'a RawValue>,
}

#[derive(Default, Deserialize)]
struct WireParams<'a> {
    #[serde(rename = "_meta", default, borrow)]
    meta: HashMap<String, &'a RawValue>,
    #[serde(borrow)]
    name: Option<&'a RawValue>,
    #[serde(rename = "requestId", borrow)]
    request_id: Option<&'a RawValue>,
}

fn probe_line(line: &[u8]) -> Probe<'_> {
    let Ok(wire) = serde_json::from_slice::<WireProbe<'_>>(line) else {
        return Probe {
            id: None,
            method: String::new(),
            modern: None,
            workflow: false,
            has_mairc_message: false,
        };
    };
    let id = wire.id.or_else(|| raw_null_if_key(line, &["id"]));
    let method = raw_string(wire.method);
    let params = wire
        .params
        .and_then(|raw| serde_json::from_str::<WireParams<'_>>(raw.get()).ok())
        .unwrap_or_default();
    let modern = params
        .meta
        .get("io.modelcontextprotocol/protocolVersion")
        .map(|version| ModernRequest {
            version: raw_string(Some(*version)),
            method: method.clone(),
            name: raw_string(params.name),
        });
    let workflow = method == "tools/call"
        && matches!(
            raw_string(params.name).as_str(),
            "irc_protected_review" | "irc_protected_notice"
        );
    Probe {
        id,
        workflow,
        method,
        modern,
        has_mairc_message: params.meta.contains_key("mairc/message"),
    }
}

fn cancellation_request_id(line: &[u8]) -> Option<Vec<u8>> {
    let wire = serde_json::from_slice::<WireProbe<'_>>(line).ok()?;
    let params = serde_json::from_str::<WireParams<'_>>(wire.params?.get()).ok()?;
    params
        .request_id
        .or_else(|| raw_null_if_key(line, &["params", "requestId"]))
        .map(|raw| raw.get().as_bytes().to_vec())
}

fn raw_null_if_key(line: &[u8], path: &[&str]) -> Option<&'static RawValue> {
    let root: Value = serde_json::from_slice(line).ok()?;
    let (last, parents) = path.split_last()?;
    let mut current = &root;
    for key in parents {
        current = current.get(*key)?;
    }
    current
        .as_object()?
        .contains_key(*last)
        .then_some(RawValue::NULL)
}

fn raw_string(raw: Option<&RawValue>) -> String {
    raw.and_then(|raw| serde_json::from_str::<String>(raw.get()).ok())
        .unwrap_or_default()
}

fn review_request(modern: &ModernRequest) -> bool {
    if modern.version != "2026-07-28" {
        return false;
    }
    match modern.method.as_str() {
        "server/discover" | "tools/list" | "tasks/get" | "tasks/cancel" | "tasks/update" => true,
        "tools/call" => modern.name == "irc_review",
        _ => false,
    }
}

fn header_text(headers: &HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

fn header_value(text: &str) -> HeaderValue {
    HeaderValue::from_bytes(text.as_bytes()).unwrap_or_else(|_| HeaderValue::from_static(""))
}

fn trim_space_go(bytes: &[u8]) -> &[u8] {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.trim().as_bytes();
    }
    trim_ascii(bytes)
}

fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while bytes.first().is_some_and(|byte| byte.is_ascii_whitespace()) {
        bytes = &bytes[1..];
    }
    while bytes.last().is_some_and(|byte| byte.is_ascii_whitespace()) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

fn trim_right_body(mut bytes: &[u8]) -> &[u8] {
    while bytes
        .last()
        .is_some_and(|byte| matches!(byte, b' ' | b'\r' | b'\n' | b'\t'))
    {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

fn trim_right_crlf(mut bytes: &[u8]) -> &[u8] {
    while bytes
        .last()
        .is_some_and(|byte| matches!(byte, b'\r' | b'\n'))
    {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub(crate) struct TestRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

#[cfg(test)]
impl TestRequest {
    pub(crate) fn header(&self, name: &str) -> String {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
pub(crate) enum TestBody {
    Bytes(Vec<u8>),
    Hang,
    Sse(tokio::sync::mpsc::Receiver<Vec<u8>>),
}

#[cfg(test)]
pub(crate) struct TestResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: TestBody,
}

#[cfg(test)]
impl TestResponse {
    pub(crate) fn bytes(status: u16, body: impl AsRef<[u8]>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: TestBody::Bytes(body.as_ref().to_vec()),
        }
    }

    pub(crate) fn hang() -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: TestBody::Hang,
        }
    }

    pub(crate) fn sse(receiver: tokio::sync::mpsc::Receiver<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: vec![("content-type".into(), "text/event-stream".into())],
            body: TestBody::Sse(receiver),
        }
    }
}

#[cfg(test)]
pub(crate) struct TestServer {
    pub base_url: String,
    pub requests: Arc<std::sync::Mutex<Vec<TestRequest>>>,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(test)]
impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
pub(crate) async fn start_test_server(
    handler: Arc<dyn Fn(&TestRequest) -> TestResponse + Send + Sync>,
) -> TestServer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let accept_requests = requests.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let requests = accept_requests.clone();
            let handler = handler.clone();
            tokio::spawn(async move {
                let _ = serve_test_connection(stream, requests, handler).await;
            });
        }
    });
    TestServer {
        base_url: format!("http://{address}"),
        requests,
        task,
    }
}

#[cfg(test)]
async fn serve_test_connection(
    stream: tokio::net::TcpStream,
    requests: Arc<std::sync::Mutex<Vec<TestRequest>>>,
    handler: Arc<dyn Fn(&TestRequest) -> TestResponse + Send + Sync>,
) -> io::Result<()> {
    use tokio::io::AsyncReadExt;

    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    loop {
        let Some(request_line) = read_test_line(&mut reader).await? else {
            return Ok(());
        };
        let request_line = String::from_utf8_lossy(&request_line).into_owned();
        let mut parts = request_line.split_whitespace();
        let (Some(method), Some(path)) = (parts.next(), parts.next()) else {
            return Ok(());
        };
        let mut headers = Vec::new();
        let mut length = 0usize;
        loop {
            let Some(line) = read_test_line(&mut reader).await? else {
                return Ok(());
            };
            if line.is_empty() {
                break;
            }
            let line = String::from_utf8_lossy(&line).into_owned();
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().to_string();
            if name == "content-length" {
                length = value.parse().unwrap_or(0);
            }
            headers.push((name, value));
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).await?;
        let request = TestRequest {
            method: method.into(),
            path: path.into(),
            headers,
            body,
        };
        requests.lock().unwrap().push(request.clone());
        let response = handler(&request);
        write_test_response(&mut write, response).await?;
    }
}

#[cfg(test)]
async fn read_test_line<R>(reader: &mut R) -> io::Result<Option<Vec<u8>>>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    let mut line = Vec::new();
    let count = reader.read_until(b'\n', &mut line).await?;
    if count == 0 {
        return Ok(None);
    }
    while matches!(line.last(), Some(b'\r' | b'\n')) {
        line.pop();
    }
    Ok(Some(line))
}

#[cfg(test)]
async fn write_test_response(
    write: &mut tokio::net::tcp::OwnedWriteHalf,
    response: TestResponse,
) -> io::Result<()> {
    let reason = match response.status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Status",
    };
    match response.body {
        TestBody::Bytes(body) => {
            let mut head = format!("HTTP/1.1 {} {}\r\n", response.status, reason);
            for (name, value) in &response.headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str(&format!("content-length: {}\r\n\r\n", body.len()));
            write.write_all(head.as_bytes()).await?;
            write.write_all(&body).await?;
            write.flush().await
        }
        TestBody::Hang => std::future::pending().await,
        TestBody::Sse(mut receiver) => {
            let mut head = format!(
                "HTTP/1.1 {} {}\r\nconnection: close\r\n",
                response.status, reason
            );
            for (name, value) in &response.headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str("\r\n");
            write.write_all(head.as_bytes()).await?;
            while let Some(frame) = receiver.recv().await {
                if write.write_all(&frame).await.is_err() {
                    break;
                }
                let _ = write.flush().await;
            }
            write.shutdown().await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_detach_requests_job_breakaway_and_retries_without_it() {
        assert_eq!(windows_creation_flags(true), 0x0100_0208);
        assert_eq!(windows_creation_flags(false), 0x0000_0208);
    }

    #[derive(Clone, Default)]
    struct SharedWriter {
        bytes: Arc<std::sync::Mutex<Vec<u8>>>,
    }

    impl SharedWriter {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.bytes.lock().unwrap()).into_owned()
        }
    }

    impl AsyncWrite for SharedWriter {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<io::Result<usize>> {
            self.bytes.lock().unwrap().extend_from_slice(buf);
            std::task::Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    fn options(base_url: String) -> ShimOptions {
        ShimOptions {
            installed: None,
            required: false,
            base_url,
            token: "old-token".into(),
            review_key: String::new(),
            seat: "@host/tty:test".into(),
            agent_pid: 44,
            session: "session-a".into(),
            start_daemon: None,
            read_token: None,
            startup_wait: Duration::ZERO,
        }
    }

    fn response_with_session(session: &str, body: &str) -> TestResponse {
        let mut response = TestResponse::bytes(200, body);
        response
            .headers
            .push(("mcp-session-id".into(), session.into()));
        response
    }

    #[tokio::test]
    async fn forwards_initialize_then_tools_list() {
        let server = start_test_server(Arc::new(|request: &TestRequest| {
            match request.path.as_str() {
                "/healthz" | "/v1/watch" => TestResponse::bytes(200, ""),
                "/mcp"
                    if String::from_utf8_lossy(&request.body)
                        .contains("\"method\":\"initialize\"") =>
                {
                    response_with_session("s1", r#"{"jsonrpc":"2.0","id":1,"result":{}}"#)
                }
                "/mcp" => {
                    TestResponse::bytes(200, r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}"#)
                }
                _ => TestResponse::bytes(404, ""),
            }
        }))
        .await;
        let writer = SharedWriter::default();
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
            "\n"
        );
        run_forward(
            input.as_bytes(),
            writer.clone(),
            options(server.base_url.clone()),
        )
        .await
        .unwrap();
        assert_eq!(
            writer.text(),
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[]}}\n"
        );
        let requests = server.requests.lock().unwrap();
        let mcp = requests
            .iter()
            .filter(|request| request.path == "/mcp")
            .collect::<Vec<_>>();
        assert_eq!(mcp.len(), 2);
        assert_eq!(mcp[0].header("authorization"), "Bearer old-token");
        assert_eq!(mcp[0].header("x-mairc-seat"), "@host/tty:test");
        assert_eq!(mcp[0].header("x-mairc-pid"), "44");
        assert_eq!(mcp[0].header("x-mairc-session"), "session-a");
        assert_eq!(mcp[0].header("x-mairc-watch"), "1");
        assert_eq!(mcp[1].header("mcp-session-id"), "s1");
    }

    #[tokio::test]
    async fn modern_client_gets_the_shims_own_initialize_first() {
        let server = start_test_server(Arc::new(|request: &TestRequest| {
            match request.path.as_str() {
                "/healthz" | "/v1/watch" => TestResponse::bytes(200, ""),
                "/mcp" if request.body == OWN_INIT.as_bytes() => response_with_session(
                    "s-own",
                    r#"{"jsonrpc":"2.0","id":"mairc-stdio","result":{}}"#,
                ),
                "/mcp" => {
                    TestResponse::bytes(200, r#"{"jsonrpc":"2.0","id":7,"result":{"tools":[]}}"#)
                }
                _ => TestResponse::bytes(404, ""),
            }
        }))
        .await;
        let writer = SharedWriter::default();
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#,
            "\n"
        );
        run_forward(
            input.as_bytes(),
            writer.clone(),
            options(server.base_url.clone()),
        )
        .await
        .unwrap();
        assert_eq!(
            writer.text(),
            "{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"tools\":[]}}\n"
        );
        let requests = server.requests.lock().unwrap();
        let mcp = requests
            .iter()
            .filter(|request| request.path == "/mcp")
            .collect::<Vec<_>>();
        assert_eq!(mcp.len(), 2);
        assert_eq!(mcp[0].body, OWN_INIT.as_bytes());
        assert_eq!(mcp[1].header("mcp-session-id"), "s-own");
        assert_eq!(mcp[1].header("mcp-protocol-version"), "2026-07-28");
        assert_eq!(mcp[1].header("mcp-method"), "tools/list");
    }

    #[tokio::test]
    async fn notifications_write_nothing() {
        let server = start_test_server(Arc::new(|request: &TestRequest| {
            if request.path == "/mcp" {
                TestResponse::bytes(202, "")
            } else {
                TestResponse::bytes(200, "")
            }
        }))
        .await;
        let writer = SharedWriter::default();
        let input = b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n";
        run_forward(&input[..], writer.clone(), options(server.base_url.clone()))
            .await
            .unwrap();
        assert_eq!(writer.text(), "");
    }

    #[tokio::test]
    async fn daemon_never_coming_up_gets_the_exact_error() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let writer = SharedWriter::default();
        let input = b"{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"tools/list\"}\n";
        run_forward(
            &input[..],
            writer.clone(),
            options(format!("http://{address}")),
        )
        .await
        .unwrap();
        assert_eq!(
            writer.text(),
            "{\"jsonrpc\":\"2.0\",\"id\":9,\"error\":{\"code\":-32000,\"message\":\"mairc daemon unavailable\"}}\n"
        );
    }

    #[tokio::test]
    async fn unauthorized_rereads_a_rotated_token_once() {
        let calls = Arc::new(std::sync::Mutex::new(0usize));
        let handler_calls = calls.clone();
        let server = start_test_server(Arc::new(move |request: &TestRequest| {
            if request.path != "/mcp" {
                return TestResponse::bytes(200, "");
            }
            let call = {
                let mut count = handler_calls.lock().unwrap();
                *count += 1;
                *count
            };
            if call == 1 {
                TestResponse::bytes(401, "")
            } else {
                TestResponse::bytes(200, r#"{"jsonrpc":"2.0","id":3,"result":{"ok":true}}"#)
            }
        }))
        .await;
        let writer = SharedWriter::default();
        let input = b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/list\"}\n";
        let mut options = options(server.base_url.clone());
        options.read_token = Some(Arc::new(|| Some("new-token".into())));
        run_forward(&input[..], writer.clone(), options)
            .await
            .unwrap();
        assert_eq!(
            writer.text(),
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"ok\":true}}\n"
        );
        let requests = server.requests.lock().unwrap();
        let mcp = requests
            .iter()
            .filter(|request| request.path == "/mcp")
            .collect::<Vec<_>>();
        assert_eq!(mcp.len(), 2);
        assert_eq!(mcp[0].header("authorization"), "Bearer old-token");
        assert_eq!(mcp[1].header("authorization"), "Bearer new-token");
    }

    #[tokio::test]
    async fn structured_send_is_not_replayed_across_a_session_restart() {
        let tool_posts = Arc::new(std::sync::Mutex::new(0usize));
        let handler_tool_posts = tool_posts.clone();
        let initialize_posts = Arc::new(std::sync::Mutex::new(0usize));
        let handler_initialize_posts = initialize_posts.clone();
        let server = start_test_server(Arc::new(move |request: &TestRequest| {
            if request.path == "/healthz" || request.path == "/v1/watch" {
                return TestResponse::bytes(200, "");
            }
            if request.path != "/mcp" {
                return TestResponse::bytes(404, "");
            }
            let body = String::from_utf8_lossy(&request.body);
            if body.contains("\"method\":\"initialize\"") {
                let session = {
                    let mut count = handler_initialize_posts.lock().unwrap();
                    *count += 1;
                    format!("s{}", *count)
                };
                return response_with_session(&session, r#"{"jsonrpc":"2.0","id":1,"result":{}}"#);
            }
            if body.contains("\"method\":\"tools/call\"") {
                let mut count = handler_tool_posts.lock().unwrap();
                *count += 1;
                return TestResponse::bytes(404, "");
            }
            TestResponse::bytes(400, "{}")
        }))
        .await;
        let writer = SharedWriter::default();
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"irc_send","_meta":{"mairc/message":{"v":1},"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#,
            "\n"
        );
        run_forward(
            input.as_bytes(),
            writer.clone(),
            options(server.base_url.clone()),
        )
        .await
        .unwrap();
        assert_eq!(
            writer.text(),
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{\"code\":-32000,\"message\":\"mairc daemon unavailable\"}}\n"
        );
        assert_eq!(*tool_posts.lock().unwrap(), 1);
        assert_eq!(*initialize_posts.lock().unwrap(), 2);
    }

    async fn wait_for_text(writer: &SharedWriter, needle: &str) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while !writer.text().contains(needle) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn event_stream_runs_beside_the_line_loop() {
        let (stream_tx, stream_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(4);
        let sender_slot = Arc::new(std::sync::Mutex::new(Some(stream_tx.clone())));
        let receiver_slot = Arc::new(std::sync::Mutex::new(Some(stream_rx)));
        let handler_sender = sender_slot.clone();
        let handler_receiver = receiver_slot.clone();
        let server = start_test_server(Arc::new(move |request: &TestRequest| {
            if request.path == "/healthz" || request.path == "/v1/watch" {
                return TestResponse::bytes(200, "");
            }
            if request.path != "/mcp" {
                return TestResponse::bytes(404, "");
            }
            let body = String::from_utf8_lossy(&request.body);
            if body.contains("\"method\":\"initialize\"") {
                return response_with_session(
                    "s-stream",
                    r#"{"jsonrpc":"2.0","id":"mairc-stdio","result":{}}"#,
                );
            }
            if body.contains("\"method\":\"events/stream\"") {
                if let Some(sender) = handler_sender.lock().unwrap().take() {
                    sender
                        .try_send(
                            b"data: {\"jsonrpc\":\"2.0\",\"method\":\"events/message\"}\n\n"
                                .to_vec(),
                        )
                        .unwrap();
                }
                let receiver = handler_receiver.lock().unwrap().take().unwrap();
                return TestResponse::sse(receiver);
            }
            if body.contains("\"method\":\"tools/list\"") {
                return TestResponse::bytes(
                    200,
                    r#"{"jsonrpc":"2.0","id":8,"result":{"tools":[]}}"#,
                );
            }
            TestResponse::bytes(400, "{}")
        }))
        .await;
        let writer = SharedWriter::default();
        let (mut input_write, input_read) = tokio::io::duplex(8192);
        let task = tokio::spawn(run_forward(
            input_read,
            writer.clone(),
            options(server.base_url.clone()),
        ));
        let lines = concat!(
            r#"{"jsonrpc":"2.0","id":7,"method":"events/stream","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#,
            "\n"
        );
        input_write.write_all(lines.as_bytes()).await.unwrap();
        wait_for_text(&writer, r#""result":{"tools":[]}"#).await;
        drop(stream_tx);
        wait_for_text(&writer, "mairc daemon unavailable").await;
        input_write.shutdown().await.unwrap();
        task.await.unwrap().unwrap();
        let text = writer.text();
        assert!(text.contains("{\"jsonrpc\":\"2.0\",\"method\":\"events/message\"}\n"));
        assert!(text.contains("{\"jsonrpc\":\"2.0\",\"id\":8,\"result\":{\"tools\":[]}}\n"));
        assert!(text.contains("{\"jsonrpc\":\"2.0\",\"id\":7,\"error\":{\"code\":-32000,\"message\":\"mairc daemon unavailable\"}}\n"));
        assert_eq!(text.lines().count(), 3, "{text}");
    }

    #[tokio::test]
    async fn cancelled_stream_writes_no_unavailable_error() {
        let (stream_tx, stream_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(4);
        let sender_slot = Arc::new(std::sync::Mutex::new(Some(stream_tx.clone())));
        let receiver_slot = Arc::new(std::sync::Mutex::new(Some(stream_rx)));
        let handler_sender = sender_slot.clone();
        let handler_receiver = receiver_slot.clone();
        let server = start_test_server(Arc::new(move |request: &TestRequest| {
            if request.path == "/healthz" || request.path == "/v1/watch" {
                return TestResponse::bytes(200, "");
            }
            if request.path != "/mcp" {
                return TestResponse::bytes(404, "");
            }
            let body = String::from_utf8_lossy(&request.body);
            if body.contains("\"method\":\"initialize\"") {
                return response_with_session(
                    "s-cancel",
                    r#"{"jsonrpc":"2.0","id":"mairc-stdio","result":{}}"#,
                );
            }
            if body.contains("\"method\":\"events/stream\"") {
                if let Some(sender) = handler_sender.lock().unwrap().take() {
                    sender
                        .try_send(b"data: {\"active\":1}\n\n".to_vec())
                        .unwrap();
                }
                let receiver = handler_receiver.lock().unwrap().take().unwrap();
                return TestResponse::sse(receiver);
            }
            if body.contains("\"method\":\"notifications/cancelled\"") {
                return TestResponse::bytes(202, "");
            }
            TestResponse::bytes(200, r#"{"jsonrpc":"2.0","result":{}}"#)
        }))
        .await;
        let writer = SharedWriter::default();
        let (mut input_write, input_read) = tokio::io::duplex(8192);
        let task = tokio::spawn(run_forward(
            input_read,
            writer.clone(),
            options(server.base_url.clone()),
        ));
        input_write
            .write_all(
                br#"{"jsonrpc":"2.0","id":"st","method":"events/stream","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}
"#,
            )
            .await
            .unwrap();
        wait_for_text(&writer, "{\"active\":1}\n").await;
        input_write
            .write_all(
                br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"st"}}
"#,
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if server.requests.lock().unwrap().iter().any(|request| {
                    String::from_utf8_lossy(&request.body).contains("notifications/cancelled")
                }) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        input_write.shutdown().await.unwrap();
        task.await.unwrap().unwrap();
        drop(stream_tx);
        assert!(writer.text().contains("{\"active\":1}\n"));
        assert!(!writer.text().contains("mairc daemon unavailable"));
    }

    #[tokio::test]
    async fn review_credential_does_not_follow_redirect() {
        let destination = start_test_server(Arc::new(|_request: &TestRequest| {
            TestResponse::bytes(200, r#"{"jsonrpc":"2.0","result":{}}"#)
        }))
        .await;
        let target = format!("{}{MCP_PATH}", destination.base_url);
        let source = start_test_server(Arc::new(move |_request: &TestRequest| {
            let mut response = TestResponse::bytes(307, "");
            response.headers.push(("location".into(), target.clone()));
            response
        }))
        .await;
        let mut options = options(source.base_url.clone());
        options.review_key = "a".repeat(64);
        let modern = ModernRequest {
            version: "2026-07-28".into(),
            method: "tools/list".into(),
            name: String::new(),
        };
        let shim = Shim::new(
            options,
            shim_client(false).unwrap(),
            shim_client(true).unwrap(),
            tokio::io::sink(),
        );
        let response = shim.post(&[], false, Some(&modern)).await.unwrap();
        assert_eq!(response.status(), StatusCode::TEMPORARY_REDIRECT);
        assert!(destination.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn health_deadline_distinguishes_configured_https_from_local_http() {
        let client = shim_client(false).unwrap();
        for (base, expected) in [
            ("http://127.0.0.1:4242", Duration::from_millis(500)),
            ("http://[::1]:4242", Duration::from_millis(500)),
            ("https://127.0.0.1:4242", Duration::from_secs(2)),
            ("https://example.test", Duration::from_secs(2)),
            ("HTTPS://example.test", Duration::from_secs(2)),
        ] {
            let request = health_request(&client, base).unwrap();
            assert_eq!(request.method(), Method::GET);
            assert_eq!(request.url().path(), HEALTH_PATH);
            assert_eq!(request.timeout(), Some(&expected), "{base}");
        }
        assert!(health_request(&client, "not a URL").is_err());
    }

    #[tokio::test]
    async fn starts_the_daemon_when_health_fails() {
        let up = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let handler_up = up.clone();
        let server = start_test_server(Arc::new(move |request: &TestRequest| {
            if request.path == "/healthz" {
                return if handler_up.load(std::sync::atomic::Ordering::SeqCst) {
                    TestResponse::bytes(200, "")
                } else {
                    TestResponse::bytes(503, "")
                };
            }
            TestResponse::bytes(200, r#"{"jsonrpc":"2.0","id":1,"result":{}}"#)
        }))
        .await;
        let starts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let start_starts = starts.clone();
        let start_up = up.clone();
        let mut options = options(server.base_url.clone());
        options.start_daemon = Some(Arc::new(move || {
            start_starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            start_up.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }));
        options.startup_wait = Duration::from_millis(1);
        let writer = SharedWriter::default();
        let input = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n";
        run_forward(&input[..], writer.clone(), options)
            .await
            .unwrap();
        assert_eq!(starts.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            writer.text(),
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n"
        );
    }

    #[tokio::test]
    async fn daemon_restart_reinitializes_and_retries_an_idempotent_request() {
        let posts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let handler_posts = posts.clone();
        let server = start_test_server(Arc::new(move |request: &TestRequest| {
            if request.path == "/healthz" || request.path == "/v1/watch" {
                return TestResponse::bytes(200, "");
            }
            if request.path != "/mcp" {
                return TestResponse::bytes(404, "");
            }
            let post = handler_posts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            let body = String::from_utf8_lossy(&request.body);
            if body.contains("\"method\":\"initialize\"") {
                return response_with_session(
                    &format!("sess-{post}"),
                    r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
                );
            }
            if post == 2 {
                return TestResponse::bytes(404, "");
            }
            TestResponse::bytes(
                200,
                r#"{"jsonrpc":"2.0","id":9,"result":{"tools":["irc_who"]}}"#,
            )
        }))
        .await;
        let writer = SharedWriter::default();
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":9,"method":"tools/list"}"#,
            "\n"
        );
        run_forward(
            input.as_bytes(),
            writer.clone(),
            options(server.base_url.clone()),
        )
        .await
        .unwrap();
        assert_eq!(posts.load(std::sync::atomic::Ordering::SeqCst), 4);
        assert_eq!(
            writer.text(),
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n{\"jsonrpc\":\"2.0\",\"id\":9,\"result\":{\"tools\":[\"irc_who\"]}}\n"
        );
    }

    #[tokio::test]
    async fn reinitialize_reuses_the_seat_the_daemon_assigned() {
        let initialize_posts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let tool_posts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let init_count = initialize_posts.clone();
        let tool_count = tool_posts.clone();
        let server = start_test_server(Arc::new(move |request: &TestRequest| {
            if request.path == "/healthz" || request.path == "/v1/watch" {
                return TestResponse::bytes(200, "");
            }
            if request.path != "/mcp" {
                return TestResponse::bytes(404, "");
            }
            let body = String::from_utf8_lossy(&request.body);
            if body.contains("\"method\":\"initialize\"") {
                let post = init_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                let mut response = response_with_session(
                    &format!("sess-{post}"),
                    r#"{"jsonrpc":"2.0","id":1,"result":{}}"#,
                );
                response
                    .headers
                    .push(("x-mairc-seat".into(), "seat-a#0011aabb".into()));
                return response;
            }
            if tool_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                return TestResponse::bytes(404, "");
            }
            TestResponse::bytes(200, r#"{"jsonrpc":"2.0","id":9,"result":{"tools":[]}}"#)
        }))
        .await;
        let writer = SharedWriter::default();
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":9,"method":"tools/list"}"#,
            "\n"
        );
        let mut options = options(server.base_url.clone());
        options.seat = "seat-a".into();
        run_forward(input.as_bytes(), writer.clone(), options)
            .await
            .unwrap();
        let requests = server.requests.lock().unwrap();
        let seats = requests
            .iter()
            .filter(|request| {
                request.path == "/mcp"
                    && String::from_utf8_lossy(&request.body).contains("\"method\":\"initialize\"")
            })
            .map(|request| request.header("x-mairc-seat"))
            .collect::<Vec<_>>();
        assert_eq!(seats, vec!["seat-a", "seat-a#0011aabb"]);
    }

    #[tokio::test]
    async fn unchanged_token_is_not_retried_after_unauthorized() {
        let server = start_test_server(Arc::new(|request: &TestRequest| {
            if request.path == "/mcp" {
                TestResponse::bytes(401, "")
            } else {
                TestResponse::bytes(200, "")
            }
        }))
        .await;
        let writer = SharedWriter::default();
        let input = b"{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"tools/list\"}\n";
        let mut options = options(server.base_url.clone());
        options.read_token = Some(Arc::new(|| Some("old-token".into())));
        run_forward(&input[..], writer.clone(), options)
            .await
            .unwrap();
        assert!(writer.text().contains("mairc daemon unavailable"));
        let posts = server
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.path == "/mcp")
            .count();
        assert_eq!(posts, 1);
    }

    #[tokio::test]
    async fn one_mib_line_passes_byte_for_byte() {
        let server = start_test_server(Arc::new(|request: &TestRequest| {
            if request.path == "/mcp" {
                TestResponse::bytes(200, request.body.clone())
            } else {
                TestResponse::bytes(200, "")
            }
        }))
        .await;
        let big = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"x\",\"pad\":\"{}\"}}",
            "y".repeat((1 << 20) - 64)
        );
        let input = format!("{big}\n");
        let writer = SharedWriter::default();
        run_forward(
            input.as_bytes(),
            writer.clone(),
            options(server.base_url.clone()),
        )
        .await
        .unwrap();
        assert_eq!(writer.text(), format!("{big}\n"));
    }

    #[tokio::test]
    async fn invalid_json_is_forwarded_as_bytes() {
        let server = start_test_server(Arc::new(|request: &TestRequest| {
            if request.path == "/mcp" {
                assert_eq!(request.body, b"not json");
                TestResponse::bytes(200, r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}"#)
            } else {
                TestResponse::bytes(200, "")
            }
        }))
        .await;
        let writer = SharedWriter::default();
        run_forward(
            &b"not json\n"[..],
            writer.clone(),
            options(server.base_url.clone()),
        )
        .await
        .unwrap();
        assert!(writer.text().contains("parse error"));
    }

    #[tokio::test]
    async fn eof_and_a_final_line_without_newline_are_clean() {
        let server = start_test_server(Arc::new(|request: &TestRequest| {
            if request.path == "/mcp" {
                TestResponse::bytes(200, "{}")
            } else {
                TestResponse::bytes(200, "")
            }
        }))
        .await;
        let writer = SharedWriter::default();
        run_forward(&[][..], writer.clone(), options(server.base_url.clone()))
            .await
            .unwrap();
        assert_eq!(writer.text(), "");
        let writer = SharedWriter::default();
        run_forward(
            &br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#[..],
            writer.clone(),
            options(server.base_url.clone()),
        )
        .await
        .unwrap();
        assert_eq!(writer.text(), "{}\n");
    }

    #[test]
    fn review_key_validation_and_file_rules() {
        let key = "a1".repeat(32);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        for (contents, want) in [
            (key.clone(), key.clone()),
            (format!("{key}\n"), key.clone()),
            (format!("{key}\r\n"), key.clone()),
            (key.to_uppercase(), String::new()),
            (format!("{key}\n\n"), String::new()),
            (format!("{key}x"), String::new()),
            ("a".repeat(1024), String::new()),
        ] {
            fs::write(&path, contents).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            }
            assert_eq!(read_review_key(path.to_str().unwrap()), want);
        }
    }

    #[cfg(unix)]
    #[test]
    fn review_key_rejects_group_or_world_readable_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        fs::write(&path, "a".repeat(64)).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(read_review_key(path.to_str().unwrap()), "");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(read_review_key(path.to_str().unwrap()), "a".repeat(64));
    }

    #[cfg(windows)]
    #[test]
    fn windows_review_key_compares_file_identities() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

        let key = "a".repeat(64);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        fs::write(&path, &key).unwrap();
        let probe = fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&path)
            .unwrap();
        let file = fs::File::open(&path).unwrap();
        assert!(same_windows_file(&probe, &file).unwrap());
        let other_path = dir.path().join("other");
        fs::write(&other_path, &key).unwrap();
        let other = fs::File::open(&other_path).unwrap();
        assert!(!same_windows_file(&probe, &other).unwrap());
        assert_eq!(read_review_key(path.to_str().unwrap()), key);
        let link = dir.path().join("linked-key");
        if std::os::windows::fs::symlink_file(&path, &link).is_ok() {
            assert!(read_review_key(link.to_str().unwrap()).is_empty());
        }
    }

    #[test]
    fn review_credential_scope_matches_go_table() {
        let key = "a".repeat(64);
        let options = ShimOptions {
            installed: None,
            required: false,
            base_url: "http://example.test".into(),
            token: String::new(),
            review_key: key,
            seat: String::new(),
            agent_pid: 0,
            session: String::new(),
            start_daemon: None,
            read_token: None,
            startup_wait: Duration::ZERO,
        };
        let client = shim_client(false).unwrap();
        let no_redirect = shim_client(true).unwrap();
        let mut shim = Shim::new(options, client, no_redirect, tokio::io::sink());
        for (version, method, name, init, want) in [
            ("2026-07-28", "server/discover", "", false, true),
            ("2026-07-28", "tools/list", "", false, true),
            ("2026-07-28", "tools/call", "irc_review", false, true),
            ("2026-07-28", "tasks/get", "", false, true),
            ("2026-07-28", "tasks/cancel", "", false, true),
            ("2026-07-28", "tasks/update", "", false, true),
            ("2026-07-28", "tools/call", "irc_send", false, false),
            ("2026-07-28", "events/stream", "", false, false),
            ("2026-07-28", "initialize", "", false, false),
            ("2026-07-28", "tools/list", "", true, false),
            ("2025-06-18", "tools/list", "", false, false),
        ] {
            let modern = ModernRequest {
                version: version.into(),
                method: method.into(),
                name: name.into(),
            };
            let request = shim
                .build_request(&shim.client, &[], init, Some(&modern))
                .unwrap();
            assert_eq!(
                request.headers().get("x-mairc-review").is_some(),
                want,
                "{method} {name}"
            );
        }
        let legacy = shim.build_request(&shim.client, &[], false, None).unwrap();
        assert!(legacy.headers().get("x-mairc-review").is_none());
        let modern = ModernRequest {
            version: "2026-07-28".into(),
            method: "tools/list".into(),
            name: String::new(),
        };
        shim.options.review_key = "invalid".into();
        let invalid = shim
            .build_request(&shim.client, &[], false, Some(&modern))
            .unwrap();
        assert!(invalid.headers().get("x-mairc-review").is_none());
        shim.options.review_key = "a".repeat(64);
        shim.options.token = shim.options.review_key.clone();
        let shared = shim
            .build_request(&shim.client, &[], false, Some(&modern))
            .unwrap();
        assert!(shared.headers().get("x-mairc-review").is_none());
    }

    #[test]
    fn modern_headers_and_structured_send_marker_are_read() {
        let line = br#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"irc_send","_meta":{"mairc/message":{"v":1},"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#;
        let probe = probe_line(line);
        assert_eq!(probe.method, "tools/call");
        assert!(probe.has_mairc_message);
        let modern = probe.modern.as_ref().unwrap();
        assert_eq!(modern.version.as_str(), "2026-07-28");
        assert_eq!(modern.name.as_str(), "irc_send");
        assert_eq!(probe.id_bytes().unwrap(), b"9");
    }

    #[test]
    fn cancellation_id_uses_raw_json() {
        let line =
            br#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"st"}}"#;
        assert_eq!(cancellation_request_id(line).unwrap(), br#""st""#.to_vec());
        assert_eq!(
            probe_line(br#"{"jsonrpc":"2.0","id":null,"method":"tools/list"}"#)
                .id_bytes()
                .unwrap(),
            b"null"
        );
    }

    #[test]
    fn unavailable_echoes_the_raw_id_bytes() {
        let line = test_unavailable_line(br#""abc-1""#);
        assert_eq!(
            line,
            br#"{"jsonrpc":"2.0","id":"abc-1","error":{"code":-32000,"message":"mairc daemon unavailable"}}
"#
        );
    }

    fn test_unavailable_line(id: &[u8]) -> Vec<u8> {
        let mut line = Vec::new();
        line.extend_from_slice(br#"{"jsonrpc":"2.0","id":"#);
        line.extend_from_slice(id);
        line.extend_from_slice(br#","error":"#);
        line.extend_from_slice(ERR_UNAVAILABLE.as_bytes());
        line.extend_from_slice(b"}\n");
        line
    }
}
