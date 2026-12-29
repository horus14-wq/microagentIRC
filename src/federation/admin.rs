//! Authenticated local operator commands for federation pair administration.

use crate::{
    daemon::Dispatch,
    federation::{ipc::Options, pairs},
};
use serde_json::{Value, json};
use std::path::Path;
#[cfg(unix)]
use std::{path::PathBuf, sync::Arc, time::Duration};
#[cfg(unix)]
use subtle::ConstantTimeEq;

#[cfg(unix)]
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    task::JoinSet,
    time,
};

/// Holds an operator socket and its separately provisioned credential.
#[cfg(unix)]
pub(crate) struct Endpoint {
    listener: UnixListener,
    path: PathBuf,
    credential: Arc<Vec<u8>>,
}

#[cfg(unix)]
impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Bind a private Unix endpoint after checking the operator secret and parent directory.
#[cfg(unix)]
pub(crate) async fn bind(options: &Options, home: &Path) -> Result<Endpoint, String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let secret_path = std::fs::canonicalize(&options.admin_credential)
        .map_err(|_| "operator credential unavailable")?;
    let home = std::fs::canonicalize(home).map_err(|_| "daemon home unavailable")?;
    if secret_path.starts_with(home) {
        return Err("operator credential must be outside daemon home".into());
    }
    let meta = std::fs::symlink_metadata(&options.admin_credential)
        .map_err(|_| "operator credential unavailable")?;
    let uid = unsafe { libc::geteuid() };
    if !meta.file_type().is_file()
        || meta.uid() != uid
        || meta.permissions().mode() & 0o077 != 0
        || meta.len() < 32
        || meta.len() > 1024
    {
        return Err("invalid operator credential permissions or length".into());
    }
    let secret =
        std::fs::read(&options.admin_credential).map_err(|_| "operator credential unavailable")?;
    if std::str::from_utf8(&secret).is_err() {
        return Err("operator credential must be UTF-8".into());
    }
    let parent = options
        .admin_socket
        .parent()
        .ok_or("invalid operator socket path")?;
    let meta =
        std::fs::symlink_metadata(parent).map_err(|_| "operator socket directory unavailable")?;
    if !meta.file_type().is_dir()
        || meta.file_type().is_symlink()
        || meta.uid() != uid
        || meta.permissions().mode() & 0o077 != 0
    {
        return Err("invalid operator socket directory permissions".into());
    }
    if std::fs::symlink_metadata(&options.admin_socket).is_ok() {
        return Err("operator socket path already exists".into());
    }
    let listener =
        UnixListener::bind(&options.admin_socket).map_err(|_| "operator socket bind failed")?;
    if std::fs::set_permissions(
        &options.admin_socket,
        std::fs::Permissions::from_mode(0o600),
    )
    .is_err()
    {
        let _ = std::fs::remove_file(&options.admin_socket);
        return Err("operator socket permissions failed".into());
    }
    Ok(Endpoint {
        listener,
        path: options.admin_socket.clone(),
        credential: Arc::new(secret),
    })
}

/// Windows federation administration is unavailable until restricted IPC is implemented.
#[cfg(not(unix))]
pub(crate) struct Endpoint;
/// Refuse federation startup when an authenticated operator endpoint is unavailable.
#[cfg(not(unix))]
pub(crate) async fn bind(_options: &Options, _home: &Path) -> Result<Endpoint, String> {
    Err("federation operator IPC unavailable on this platform".into())
}

/// Serve bounded local requests and terminate all clients at shutdown.
#[cfg(unix)]
pub(crate) async fn serve(endpoint: Endpoint, dispatch: Dispatch) {
    let mut jobs = JoinSet::new();
    loop {
        tokio::select! {
            _ = dispatch.stop.cancelled() => break,
            Some(_) = jobs.join_next(), if !jobs.is_empty() => {},
            accepted = endpoint.listener.accept(), if jobs.len() < 32 => match accepted {
                Ok((stream, _)) => { let d = dispatch.clone(); let secret = endpoint.credential.clone(); jobs.spawn(async move { let _ = time::timeout(Duration::from_secs(5), handle(stream, d, secret)).await; }); }
                Err(_) => break,
            },
        }
    }
    jobs.shutdown().await;
}

/// Unreachable on platforms without the restricted operator endpoint.
#[cfg(not(unix))]
pub(crate) async fn serve(_endpoint: Endpoint, _dispatch: Dispatch) {}

#[cfg(unix)]
async fn handle(stream: UnixStream, dispatch: Dispatch, secret: Arc<Vec<u8>>) {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let mut bytes = Vec::new();
    loop {
        let Ok(buf) = reader.fill_buf().await else {
            return;
        };
        if buf.is_empty() {
            return;
        }
        let n = buf
            .iter()
            .position(|b| *b == b'\n')
            .map_or(buf.len(), |i| i + 1);
        if bytes.len() + n > 24_576 {
            return;
        }
        bytes.extend_from_slice(&buf[..n]);
        let end = buf[n - 1] == b'\n';
        reader.consume(n);
        if end {
            break;
        }
    }
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return;
    };
    let Some(credential) = value.get("credential").and_then(Value::as_str) else {
        return;
    };
    if !bool::from(credential.as_bytes().ct_eq(secret.as_slice())) {
        return;
    }
    let result = dispatch
        .call(move |server| command(&mut server.hub.db, value))
        .await;
    let response = match result {
        Some(Ok(value)) => value,
        _ => json!({"error":"request refused"}),
    };
    dispatch.federation_changed.notify_one();
    if let Ok(mut data) = serde_json::to_vec(&response)
        && data.len() < 24_576
    {
        data.push(b'\n');
        let _ = write.write_all(&data).await;
    }
}

#[cfg_attr(
    not(unix),
    allow(
        dead_code,
        reason = "operator endpoint requires protected Unix sockets"
    )
)]
fn command(db: &mut rusqlite::Connection, request: Value) -> Result<Value, String> {
    let field = |key: &str| {
        request
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| "invalid request".to_string())
    };
    let op = field("op")?;
    match op.as_str() {
        "initialize" => {
            let local = pairs::initialize(db, &field("display")?)?;
            Ok(json!({"hub_id":local.hub_id,"display":local.display,"handle":local.handle}))
        }
        "rename" => {
            let local = pairs::rename(db, &field("display")?)?;
            Ok(json!({"hub_id":local.hub_id,"display":local.display,"handle":local.handle}))
        }
        "status" => {
            let local = pairs::local(db)?;
            let pairs = pairs::list(db)?;
            Ok(
                json!({"state":if local.is_some() {"enabled"} else {"disabled"},"hub":local.map(|h| json!({"hub_id":h.hub_id,"display":h.display,"handle":h.handle})),"pairs":pairs.into_iter().map(|p| json!({"hub_id":p.hub_id,"alias":p.alias,"handle":p.handle,"generation":p.generation,"state":if !p.active {"revoked"} else if p.incompatible {"incompatible"} else {"active"}})).collect::<Vec<_>>() }),
            )
        }
        "approve" => {
            let recipients = request
                .get("recipients")
                .and_then(Value::as_array)
                .ok_or("invalid request")?
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| "invalid request".to_string())
                })
                .collect::<Result<Vec<_>, _>>()?;
            let approval = pairs::PairApproval {
                hub_id: field("hub_id")?,
                alias: field("alias")?,
                handle: field("handle")?,
                peer_id: field("peer_id")?,
                onion: field("onion")?,
                auth_public_key: field("auth_public_key")?,
                recipients,
                ingress_per_minute: pairs::DEFAULT_INGRESS_PER_MINUTE,
                ingress_burst: pairs::DEFAULT_INGRESS_BURST,
            };
            let pair = pairs::approve(db, &approval)?;
            Ok(json!({"hub_id":pair.hub_id,"generation":pair.generation}))
        }
        "move" => {
            let p = pairs::move_address(db, &field("hub_id")?, &field("onion")?)?;
            Ok(json!({"hub_id":p.hub_id,"generation":p.generation}))
        }
        "replace" => {
            let p = pairs::replace_peer(
                db,
                &field("hub_id")?,
                &field("peer_id")?,
                &field("auth_public_key")?,
            )?;
            Ok(json!({"hub_id":p.hub_id,"generation":p.generation}))
        }
        "revoke" => {
            let p = pairs::revoke(db, &field("hub_id")?)?;
            Ok(json!({"hub_id":p.hub_id,"generation":p.generation}))
        }
        "retry" => {
            let id = field("hub_id")?;
            let p = pairs::get(db, &id)?.ok_or("unknown pair")?;
            if !p.active || !pairs::set_incompatible(db, &id, p.generation, false)? {
                return Err("request refused".into());
            }
            Ok(json!({"hub_id":id,"generation":p.generation}))
        }
        _ => Err("invalid request".into()),
    }
}
