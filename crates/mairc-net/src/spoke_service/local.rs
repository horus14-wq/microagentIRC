//! Unix peer authentication and bounded single-request IPC.

use super::*;
use rustix::fs::{FlockOperation, Mode, OFlags, flock};
use rustix::process::geteuid;
use std::fs::{self, File};
use std::io::Read;
use std::net::SocketAddr;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;

pub(super) fn socks(home: &Path) -> Outcome<SocketAddr> {
    let file = match rustix::fs::open(
        home.join("spoke-socks"),
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(SocketAddr::from(([127, 0, 0, 1], 9050))),
        Err(_) => return Err(LOCAL),
    };
    let m = file.metadata().map_err(|_| LOCAL)?;
    if !m.is_file() || m.uid() != geteuid().as_raw() || m.mode() & 0o022 != 0 || m.len() > 128 {
        return Err(LOCAL);
    }
    let mut addr = String::new();
    file.take(129)
        .read_to_string(&mut addr)
        .map_err(|_| LOCAL)?;
    let addr = addr.strip_suffix('\n').unwrap_or(&addr);
    addr.parse::<SocketAddr>()
        .ok()
        .filter(|a| a.ip().is_loopback() && a.port() != 0)
        .ok_or(LOCAL)
}

fn listen(home: &Path) -> Outcome<(File, UnixListener)> {
    if !home.is_absolute() || fs::canonicalize(home).map_err(|_| LOCAL)? != home {
        return Err(LOCAL);
    }
    let dir = File::open(home).map_err(|_| LOCAL)?;
    let m = dir.metadata().map_err(|_| LOCAL)?;
    if !m.is_dir() || m.uid() != geteuid().as_raw() || m.mode() & 0o7777 != 0o700 {
        return Err(LOCAL);
    }
    flock(&dir, FlockOperation::NonBlockingLockExclusive).map_err(|_| LOCAL)?;
    let socket = home.join("spoke.sock");
    match fs::symlink_metadata(&socket) {
        Ok(meta) if meta.file_type().is_socket() && meta.uid() == m.uid() => {
            fs::remove_file(&socket).map_err(|_| LOCAL)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(LOCAL),
    }
    let listener = UnixListener::bind(&socket).map_err(|_| LOCAL)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).map_err(|_| LOCAL)?;
    Ok((dir, listener))
}

pub(super) async fn request(state: &Shared, mut input: Value) -> Outcome<Value> {
    match input.get("op").and_then(Value::as_str) {
        Some("diagnostic")
            if std::env::var_os("MAIRC_STAGE_READ_METRICS").as_deref()
                == Some(std::ffi::OsStr::new("1")) =>
        {
            // Only staged, same-UID comparisons get this aggregate. Never return
            // bodies, internal positions, message IDs or the session capability.
            let seat = input["seat"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 256)
                .ok_or(LOCAL)?;
            let s = state.borrow();
            let lane = s.seats.get(seat);
            Ok(json!({
                "ok": true,
                "sequence": lane.map_or(0, |l| l.read_sequence),
                "buffered_delivery": lane.is_some_and(|l| l.buffered_delivery),
                "hub_fetch": lane.is_some_and(|l| l.hub_fetch),
            }))
        }
        Some("status") => {
            let s = state.borrow();
            Ok(
                json!({"ok":true,"service":"ready","tor":if s.tor {"ready"} else {"unavailable"},
                "hub":match s.status {"ready"|"revoked"|"incompatible"=>s.status,_=>"unavailable"}}),
            )
        }
        Some("report") => {
            state
                .borrow_mut()
                .report(input["report"].as_str().ok_or(LOCAL)?, true, Instant::now())
        }
        Some("hook") => state.borrow_mut().hook(
            input["seat"].as_str().ok_or(LOCAL)?,
            input["start"] == true,
            Instant::now(),
        ),
        Some("mcp" | "close") => {
            let closing = input["op"] == "close";
            let body = if closing {
                Value::Null
            } else {
                input
                    .get_mut("body")
                    .filter(|v| v.is_object())
                    .ok_or(LOCAL)?
                    .take()
            };
            let seat = input["seat"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
                .ok_or(LOCAL)?;
            let session = input["session"]
                .as_str()
                .filter(|s| s.len() <= 512 && !s.chars().any(char::is_control))
                .ok_or(LOCAL)?;
            if closing {
                if session.is_empty() {
                    return Err(LOCAL);
                }
                link::close(state, seat, session).await
            } else {
                link::mcp(state, seat, session, body).await
            }
        }
        _ => Err(LOCAL),
    }
}

async fn handle(router: Rc<routing::Router>, mut stream: UnixStream) -> Outcome<()> {
    let mut bytes = Vec::new();
    timeout(
        Duration::from_secs(2),
        BufReader::new(&mut stream)
            .take(FRAME as u64)
            .read_until(b'\n', &mut bytes),
    )
    .await
    .map_err(|_| LOCAL)?
    .map_err(|_| LOCAL)?;
    if !bytes.ends_with(b"\n") {
        return Err(LOCAL);
    }
    let input = serde_json::from_slice(&bytes).map_err(|_| LOCAL)?;
    let output = timeout(Duration::from_secs(13), router.dispatch(input))
        .await
        .unwrap_or(Err(HUB))
        .unwrap_or_else(|error| match error {
            "session expired" => json!({"error":HUB,"sessionInvalid":true}),
            _ => json!({"error":error}),
        });
    let mut bytes = serde_json::to_vec(&output).map_err(|_| LOCAL)?;
    // Local modern reads may contain the same escaped lines twice, plus room history.
    let fits = bytes.len() < 64 * 1024;
    if !fits {
        bytes = serde_json::to_vec(&json!({"error":LOCAL})).map_err(|_| LOCAL)?;
    }
    bytes.push(b'\n');
    let sent = matches!(
        timeout(Duration::from_secs(1), stream.write_all(&bytes)).await,
        Ok(Ok(()))
    );
    if (!fits || !sent)
        && let Some(secret) = output.get("report").and_then(Value::as_str)
    {
        let _ = router.failed(secret);
    }
    Ok(())
}

pub(super) async fn serve(home: &Path) -> Outcome<()> {
    let (_lock, listener) = listen(home)?;
    let router = routing::Router::open(home)?;
    let mut calls = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            Some(_)=calls.join_next()=>{},
            accept=listener.accept()=>{
                let (stream,_)=accept.map_err(|_|LOCAL)?;
                if calls.len()<32 && stream.peer_cred().is_ok_and(|c|c.uid()==geteuid().as_raw()) {
                    calls.spawn_local(handle(router.clone(),stream));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn socket_ownership_exclusivity_and_bounded_proxy_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let held = listen(&path).unwrap();
        assert_eq!(
            fs::metadata(path.join("spoke.sock")).unwrap().mode() & 0o7777,
            0o600
        );
        assert!(listen(&path).is_err());
        assert_eq!(socks(&path).unwrap().port(), 9050);
        let file = path.join("spoke-socks");
        for bad in [
            "localhost:9050",
            "192.0.2.1:9050",
            "127.0.0.1:0",
            "127.0.0.1:1\n127.0.0.1:2",
        ] {
            fs::write(&file, bad).unwrap();
            assert!(socks(&path).is_err());
        }
        fs::write(&file, "127.0.0.1:19050\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(socks(&path).unwrap().port(), 19050);
        drop(held);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(listen(&path).is_err());
    }

    #[tokio::test]
    async fn disconnected_calls_and_forged_reports_fail_locally() {
        let state = State::new("a".repeat(32));
        let call = json!({"op":"mcp","seat":"s","session":"","body":{"method":"notifications/initialized"}});
        assert_eq!(request(&state, call).await, Err(HUB));
        let hook = request(
            &state,
            json!({"op":"hook","seat":"s","session":"","start":true}),
        )
        .await
        .unwrap();
        assert_eq!(hook["lines"], json!([]));
        assert_eq!(
            request(&state, json!({"op":"report","report":"spoof"})).await,
            Err(LOCAL)
        );
    }
}
