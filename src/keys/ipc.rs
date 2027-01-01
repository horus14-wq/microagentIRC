//! Versioned, length-prefixed private IPC. A lease lives only on one verified
//! connection. A lock shared by all auto-starters protects vault replacement.
use super::{Fault, Lease, Request, Result, Service, clock, storage};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{Mutex, Semaphore, watch},
    time::timeout,
};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as local;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as local;

// Sixteen 4 KiB structured envelopes expand when encoded in base64.
const FRAME: usize = 128 * 1024;
// Status contains up to 4096 public identity summaries; it carries no envelopes.
const STATUS_FRAME: usize = 2 * 1024 * 1024;
const CALL: Duration = Duration::from_secs(4);
const LEASE: Duration = Duration::from_secs(15 * 60);
const CONNECTIONS: usize = 128;

type Work = (Request, mpsc::SyncSender<Result<Value>>);

/// Keep the connection on a single blocking driver thread. Callers may share
/// the handle, but never interleave two requests or start a nested runtime.
pub(super) struct Channel(mpsc::SyncSender<Work>);

impl Channel {
    pub fn open(owner: bool, auto: bool) -> Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<Work>(1);
        let (ready, opened) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("mairc-key-connection".into())
            .spawn(move || {
                let Ok(runtime) = runtime() else { return };
                let connection = runtime.block_on(connect(owner, auto));
                let mut stream = match connection {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                if ready.send(Ok(())).is_err() {
                    return;
                }
                while let Ok((request, reply)) = rx.recv() {
                    let response_limit = if owner && matches!(request, Request::Status) {
                        STATUS_FRAME
                    } else {
                        FRAME
                    };
                    let res = runtime.block_on(async {
                        timeout(CALL, async {
                            send(&mut stream, &request).await?;
                            read_bounded::<Result<Value>>(&mut stream, response_limit).await
                        })
                        .await
                        .unwrap_or(Err(Fault::Offline))
                    });
                    match res {
                        Ok(value) => {
                            if reply.send(value).is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = reply.send(Err(e));
                            break;
                        }
                    }
                }
            })
            .map_err(|_| Fault::Offline)?;
        opened.recv_timeout(CALL).map_err(|_| Fault::Offline)??;
        Ok(Self(tx))
    }

    pub fn call(&self, request: Request) -> Result<Value> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.0.try_send((request, tx)).map_err(|_| Fault::Offline)?;
        rx.recv_timeout(CALL).map_err(|_| Fault::Offline)?
    }
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| Fault::Offline)
}

async fn connect(owner: bool, auto: bool) -> Result<local::Client> {
    let home = storage::home()?;
    if auto {
        storage::ensure(&home)?;
    }
    if let Ok(stream) = local::connect(&home, owner).await {
        return Ok(stream);
    }
    if !auto {
        return Err(Fault::Offline);
    }
    let exe = std::env::current_exe().map_err(|_| Fault::Offline)?;
    let mut command = Command::new(exe);
    command
        .arg("keyd")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|_| Fault::Offline)?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    // Competing auto-starters converge on the instance that owns the home.
    for delay in [5, 10, 20, 40, 80, 160, 320, 500, 500, 500] {
        tokio::time::sleep(Duration::from_millis(delay)).await;
        if let Ok(stream) = local::connect(&home, owner).await {
            return Ok(stream);
        }
    }
    Err(Fault::Locked)
}

async fn read<T: DeserializeOwned>(stream: &mut (impl AsyncRead + Unpin)) -> Result<T> {
    read_bounded(stream, FRAME).await
}

async fn read_bounded<T: DeserializeOwned>(
    stream: &mut (impl AsyncRead + Unpin),
    limit: usize,
) -> Result<T> {
    let version = stream.read_u8().await.map_err(|_| Fault::Offline)?;
    let len = stream.read_u32().await.map_err(|_| Fault::Offline)? as usize;
    if version != 1 || !(1..=limit).contains(&len) {
        return Err(Fault::Invalid);
    }
    let mut data = zeroize::Zeroizing::new(vec![0; len]);
    stream
        .read_exact(&mut data)
        .await
        .map_err(|_| Fault::Offline)?;
    serde_json::from_slice(&data).map_err(|_| Fault::Invalid)
}

async fn send(stream: &mut (impl AsyncWrite + Unpin), v: &impl Serialize) -> Result<()> {
    send_bounded(stream, v, FRAME).await
}

async fn send_bounded(
    stream: &mut (impl AsyncWrite + Unpin),
    v: &impl Serialize,
    limit: usize,
) -> Result<()> {
    let bytes = zeroize::Zeroizing::new(serde_json::to_vec(v).map_err(|_| Fault::Invalid)?);
    if bytes.len() > limit {
        return Err(Fault::Capacity);
    }
    stream.write_u8(1).await.map_err(|_| Fault::Offline)?;
    stream
        .write_u32(bytes.len() as u32)
        .await
        .map_err(|_| Fault::Offline)?;
    stream.write_all(&bytes).await.map_err(|_| Fault::Offline)?;
    stream.flush().await.map_err(|_| Fault::Offline)
}

async fn reply(
    stream: &mut (impl AsyncWrite + Unpin),
    result: &Result<Value>,
    limit: usize,
    ending: bool,
    stop: &watch::Sender<bool>,
) -> Result<()> {
    let sent = timeout(CALL, send_bounded(stream, result, limit))
        .await
        .map_err(|_| Fault::Offline)
        .and_then(|result| result);
    // A disconnected owner must not cancel an already accepted stop request.
    if ending {
        let _ = stop.send(true);
    }
    sent
}

async fn handle(
    mut stream: local::Server,
    owner: bool,
    service: Arc<Mutex<Service>>,
    stop: watch::Sender<bool>,
) -> Result<()> {
    let start = Instant::now();
    let mut lease = Lease::default();
    loop {
        let limit = if lease.attached {
            LEASE.saturating_sub(start.elapsed())
        } else {
            Duration::from_secs(15)
        };
        let request: Request = timeout(limit, read(&mut stream))
            .await
            .map_err(|_| Fault::Stale)??;
        local::authenticate(&stream)?;
        if start.elapsed() >= LEASE {
            return Err(Fault::Stale);
        }
        let ending = owner && matches!(request, Request::Stop);
        let response_limit = if owner && matches!(request, Request::Status) {
            STATUS_FRAME
        } else {
            FRAME
        };
        let now = clock()?;
        let result = if owner {
            service.lock().await.owner(request, now)
        } else {
            service.lock().await.client(&mut lease, request, now)
        };
        reply(&mut stream, &result, response_limit, ending, &stop).await?;
        if owner {
            return Ok(());
        }
    }
}

async fn listen(home: &Path, service: Service) -> Result<()> {
    let mut clients = local::Listener::bind(home, false)?;
    let mut owners = local::Listener::bind(home, true)?;
    let service = Arc::new(Mutex::new(service));
    let calls = Arc::new(Semaphore::new(CONNECTIONS));
    // Keep revocation and stop available even when every agent slot is
    // occupied by a long-running client. Owners can still use ordinary slots.
    let owner_reserve = Arc::new(Semaphore::new(1));
    let (end, mut watch) = watch::channel(false);
    let mut cleanup = tokio::time::interval(Duration::from_secs(60));
    cleanup.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let (stream, owner) = tokio::select! {
            _=watch.changed()=>return Ok(()),
            _=cleanup.tick()=>{
                service.lock().await.expire(clock()?)?;
                continue;
            }
            next=owners.accept()=> (next?,true),
            next=clients.accept()=> (next?,false),
        };
        let permit = match calls.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) if owner => {
                let Ok(permit) = owner_reserve.clone().try_acquire_owned() else {
                    continue;
                };
                permit
            }
            Err(_) => continue,
        };
        let (service, end) = (service.clone(), end.clone());
        tokio::spawn(async move {
            let _permit = permit;
            let _ = handle(stream, owner, service, end).await;
        });
    }
}

pub(super) fn serve() -> Result<()> {
    let home = storage::home()?;
    storage::ensure(&home)?;
    let _lock = crate::daemon::ownership::acquire(&home)
        .map_err(|_| Fault::Locked)?
        .ok_or(Fault::Conflict)?;
    let (store, vault) = storage::Store::open(home.clone())?;
    runtime()?.block_on(listen(
        &home,
        Service {
            store,
            vault,
            live: Default::default(),
            takeover: Default::default(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn maximum_status_fits_only_the_dedicated_response_bound() {
        let entry = json!({
            "agent": "a".repeat(32), "hub": "b".repeat(32),
            "version": u32::MAX, "generation": u64::MAX,
            "public": "c".repeat(64), "revoked": false, "pending": false,
            "verified_peers": usize::MAX, "private": "ordinary"
        });
        let status: Result<Value> = Ok(json!({"agents": vec![entry; 4096]}));
        let bytes = serde_json::to_vec(&status).unwrap();
        assert!(bytes.len() > FRAME && bytes.len() <= STATUS_FRAME);
        assert_eq!(
            send(&mut tokio::io::sink(), &status).await,
            Err(Fault::Capacity)
        );
        let (mut writer, mut reader) = tokio::io::duplex(4096);
        let (sent, received) = tokio::join!(
            send_bounded(&mut writer, &status, STATUS_FRAME),
            read_bounded::<Result<Value>>(&mut reader, STATUS_FRAME)
        );
        sent.unwrap();
        assert_eq!(
            received.unwrap().unwrap()["agents"]
                .as_array()
                .unwrap()
                .len(),
            4096
        );
    }

    #[tokio::test]
    async fn disconnected_stop_requester_still_signals_shutdown() {
        let (mut writer, reader) = tokio::io::duplex(64);
        drop(reader);
        let (stop, mut watching) = watch::channel(false);
        assert_eq!(
            reply(&mut writer, &Ok(json!({"ok": true})), FRAME, true, &stop).await,
            Err(Fault::Offline)
        );
        watching.changed().await.unwrap();
        assert!(*watching.borrow());
    }

    #[tokio::test]
    async fn rejects_oversized_or_unknown_frames_before_body() {
        for bytes in [[1, 0, 2, 0, 1], [2, 0, 0, 0, 1], [1, 0, 0, 0, 0]] {
            let mut input = bytes.as_slice();
            assert_eq!(read::<Value>(&mut input).await, Err(Fault::Invalid));
        }
    }
}
