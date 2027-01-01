//! Authenticated local operator commands for federation pair administration.

use crate::{
    daemon::Dispatch,
    federation::{bindings, grants, ipc::Options, pairs},
};
use serde_json::{Value, json};
use std::{fs::File, path::Path};
#[cfg(any(unix, windows))]
use std::{sync::Arc, time::Duration};
#[cfg(any(unix, windows))]
use subtle::ConstantTimeEq;

#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
#[cfg(any(unix, windows))]
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    task::JoinSet,
    time,
};

#[cfg(unix)]
mod socket;
#[cfg(windows)]
pub(crate) mod windows;

/// Holds an operator socket and its separately provisioned credential.
#[cfg(unix)]
pub(crate) struct Endpoint {
    listener: UnixListener,
    _names: socket::Names,
    credential: Arc<Vec<u8>>,
}

/// Bind a private Unix endpoint after checking the operator secret and parent directory.
#[cfg(unix)]
pub(crate) async fn bind(
    options: &Options,
    home: &Path,
    home_lock: &mut File,
) -> Result<Endpoint, String> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let secret_path = std::fs::canonicalize(&options.admin_credential)
        .map_err(|_| "operator credential unavailable")?;
    let home = std::fs::canonicalize(home).map_err(|_| "daemon home unavailable")?;
    if secret_path.starts_with(home) {
        return Err("operator credential must be outside daemon home".into());
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&options.admin_credential)
        .map_err(|_| "operator credential unavailable")?;
    let meta = file
        .metadata()
        .map_err(|_| "operator credential unavailable")?;
    let uid = unsafe { libc::geteuid() };
    if !meta.file_type().is_file()
        || meta.nlink() != 1
        || meta.uid() != uid
        || meta.permissions().mode() & 0o077 != 0
        || meta.len() < 32
        || meta.len() > 1024
    {
        return Err("invalid operator credential permissions or length".into());
    }
    let mut secret = Vec::new();
    file.take(1025)
        .read_to_end(&mut secret)
        .map_err(|_| "operator credential unavailable")?;
    if !(32..=1024).contains(&secret.len()) {
        return Err("invalid operator credential permissions or length".into());
    }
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
    let (listener, names) = socket::bind(&options.admin_socket, home_lock)
        .await
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::AlreadyExists => "operator socket path already exists",
            _ => "operator socket bind failed",
        })?;
    Ok(Endpoint {
        listener,
        _names: names,
        credential: Arc::new(secret),
    })
}

/// Hold a private Windows operator pipe and its separately provisioned credential.
#[cfg(windows)]
pub(crate) struct Endpoint {
    listener: windows::Listener,
    credential: Arc<Vec<u8>>,
}

/// Bind a private named pipe after validating the separate operator credential.
#[cfg(windows)]
pub(crate) async fn bind(
    options: &Options,
    home: &Path,
    _home_lock: &mut File,
) -> Result<Endpoint, String> {
    let credential = windows::credential(&options.admin_credential, Some(home))?;
    let listener = windows::Listener::bind(&options.admin_socket)
        .map_err(|_| "operator socket bind failed")?;
    Ok(Endpoint {
        listener,
        credential: Arc::new(credential),
    })
}

#[cfg(not(any(unix, windows)))]
pub(crate) struct Endpoint;
/// Refuse federation startup when an authenticated operator endpoint is unavailable.
#[cfg(not(any(unix, windows)))]
pub(crate) async fn bind(
    _options: &Options,
    _home: &Path,
    _home_lock: &mut File,
) -> Result<Endpoint, String> {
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
                Ok((stream, _)) => { let d = dispatch.clone(); let secret = endpoint.credential.clone(); jobs.spawn(async move {
                    if operator_principal(&stream, unsafe { libc::geteuid() }) {
                        let _ = time::timeout(Duration::from_secs(5), handle(stream, d, secret, |_| true)).await;
                    }
                }); }
                Err(_) => break,
            },
        }
    }
    jobs.shutdown().await;
}

/// Serve bounded Windows operator requests and terminate clients at shutdown.
#[cfg(windows)]
pub(crate) async fn serve(mut endpoint: Endpoint, dispatch: Dispatch) {
    let mut jobs = JoinSet::new();
    loop {
        tokio::select! {
            _ = dispatch.stop.cancelled() => break,
            Some(_) = jobs.join_next(), if !jobs.is_empty() => {},
            accepted = endpoint.listener.accept(), if jobs.len() < 32 => match accepted {
                Ok(stream) => { let d = dispatch.clone(); let secret = endpoint.credential.clone(); jobs.spawn(async move {
                    let _ = time::timeout(Duration::from_secs(5), handle(stream, d, secret, |pipe| windows::authenticate_client(pipe).is_ok())).await;
                }); }
                Err(_) => break,
            },
        }
    }
    jobs.shutdown().await;
}

#[cfg(not(any(unix, windows)))]
pub(crate) async fn serve(_endpoint: Endpoint, _dispatch: Dispatch) {}

#[cfg(unix)]
fn operator_principal(stream: &UnixStream, owner: libc::uid_t) -> bool {
    stream.peer_cred().is_ok_and(|cred| cred.uid() == owner)
}

#[cfg(any(unix, windows))]
async fn handle<S, F>(stream: S, dispatch: Dispatch, secret: Arc<Vec<u8>>, authenticate: F)
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnOnce(&S) -> bool,
{
    let mut reader = BufReader::new(stream);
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
    if !authenticate(reader.get_ref()) {
        return;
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
        .call(move |server| {
            let recovery = if matches!(
                value["op"].as_str(),
                Some("recover_machine" | "restore_legacy_seat")
            ) {
                value["name"].as_str().map(str::to_owned)
            } else {
                None
            };
            let result = command(&mut server.hub.db, server.hub.now, value);
            if let Some(agent) = recovery
                && result.as_ref().is_ok_and(|reply| reply["replayed"] != true)
            {
                server.invalidate_recovered(&agent);
            }
            result
        })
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
        let _ = reader.get_mut().write_all(&data).await;
    }
}

#[cfg_attr(
    not(any(unix, windows)),
    allow(
        dead_code,
        reason = "operator endpoint requires protected Unix sockets"
    )
)]
fn command(db: &mut rusqlite::Connection, now: i64, request: Value) -> Result<Value, String> {
    let field = |key: &str| {
        request
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| "invalid request".to_string())
    };
    let op = field("op")?;
    match op.as_str() {
        "protected_conversation" | "protected_pair" | "protected_revoke" | "protected_status" => {
            super::protected::admin(db, &op, &request)
        }
        "configure_endpoint" | "move_endpoint" => {
            let address = field("onion")?;
            let pin = field("pin")?;
            let endpoint = if op == "configure_endpoint" {
                grants::configure_endpoint(db, &address, &pin)?
            } else {
                grants::move_address(db, &address, &pin)?
            };
            Ok(json!({"hub":endpoint.hub}))
        }
        "approve_machine" => {
            let body = request.get("request").ok_or("invalid request")?;
            let document = body
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| body.to_string());
            let parsed = grants::parse_request(document.as_bytes())?;
            let grant = grants::approve(db, now, &parsed)?;
            let approved = grants::encode_approval(&grant)?;
            let approval: Value =
                serde_json::from_str(&approved).map_err(|_| "invalid approval")?;
            Ok(json!({"approval":approval}))
        }
        "revoke_machine" => {
            let grant = grants::revoke(db, &field("peer")?)?.ok_or("unknown machine")?;
            Ok(json!({"state":grant.state.as_str(),"generation":grant.generation}))
        }
        "machines" => {
            let rows=grants::list(db,now)?.into_iter().map(|grant|{
                use sha2::{Digest,Sha256};
                let digest=Sha256::digest(grant.peer.as_bytes());
                json!({"id":hex::encode(&digest[..16]),"peer":grant.peer,"state":grant.state.as_str(),"generation":grant.generation,"expiresMs":grant.expires_ms})
            }).collect::<Vec<_>>();
            Ok(json!({"machines":rows}))
        }
        "recover_machine" => {
            let generation = request["generation"].as_i64().ok_or("invalid request")?;
            let agent = bindings::recover(
                db,
                now,
                &field("peer")?,
                generation,
                &field("seat")?,
                &field("name")?,
                &field("oldSeat")?,
            )?;
            Ok(json!({"name":agent.name,"auditId":agent.audit_id}))
        }
        "restore_legacy_seat" => {
            let request = bindings::LegacyReturn {
                peer: request["peer"].as_str().ok_or("invalid request")?,
                generation: request["generation"].as_i64().ok_or("invalid request")?,
                seat: request["seat"].as_str().ok_or("invalid request")?,
                name: request["name"].as_str().ok_or("invalid request")?,
                old_seat: request["oldSeat"].as_str().ok_or("invalid request")?,
                audit_id: request["auditId"].as_str().ok_or("invalid request")?,
            };
            let replayed = bindings::restore_legacy(db, now, &request)?;
            Ok(json!({"name":request.name, "auditId":request.audit_id, "replayed":replayed}))
        }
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

#[cfg(all(test, unix))]
#[tokio::test]
async fn operator_socket_requires_matching_principal_and_has_no_ingress_command() {
    let (stream, _client) = UnixStream::pair().unwrap();
    // Compare the real kernel peer credential with two expected owners.
    // No UID switch or alternate user account is required.
    let owner = stream.peer_cred().unwrap().uid();
    assert!(operator_principal(&stream, owner));
    assert!(!operator_principal(&stream, owner.wrapping_add(1)));

    let mut db = pairs::tests::fixture();
    let fixtures: Value =
        serde_json::from_str(include_str!("../../testdata/vectors/federation/ipc.json")).unwrap();
    for event in fixtures["events"].as_array().unwrap() {
        assert_eq!(
            command(&mut db, 1, event.clone()).unwrap_err(),
            "invalid request"
        );
    }
}

#[cfg(test)]
mod return_tests {
    use super::*;
    use crate::federation::{
        bindings::tests::{NOW, machine, setup},
        delivery,
        pairs::tests::{add_agent, fixture},
    };
    use rusqlite::{Connection, params};

    fn prepare() -> (Connection, Value, Value) {
        let mut db = fixture();
        setup(&mut db);
        delivery::migrate(&db).unwrap();
        let grant = machine(&mut db, 0);
        add_agent(&db, "Alice");
        add_agent(&db, "Bob");
        db.execute_batch(
            "INSERT INTO agent_room VALUES('Alice','work',101);
             INSERT INTO message(at_ms,sender,kind,body) VALUES(1,'Bob','pm','unread');
             INSERT INTO delivery(message_id,recipient) VALUES(1,'Alice');",
        )
        .unwrap();
        let cases: Value = serde_json::from_str(include_str!(
            "../../testdata/vectors/federation/legacy-return.json"
        ))
        .unwrap();
        let mut input = cases["input"].clone();
        input["op"] = json!("recover_machine");
        input["peer"] = json!(grant.peer);
        input["generation"] = json!(grant.generation);
        let approval = command(&mut db, NOW, input.clone()).unwrap();
        input["auditId"] = approval["auditId"].clone();
        input["op"] = cases["operation"].clone();
        (db, input, cases)
    }

    fn seat(db: &Connection) -> String {
        db.query_row("SELECT seat FROM agent WHERE name='Alice'", [], |r| {
            r.get(0)
        })
        .unwrap()
    }

    #[test]
    fn legacy_return_refuses_substitution_and_preserves_unread_state_and_cursors() {
        let (mut db, input, cases) = prepare();
        let initial = seat(&db);
        for (key, value) in [
            ("name", json!("Bob")),
            ("seat", json!("other")),
            ("peer", json!("OtherMachine")),
            ("oldSeat", json!("other-seat")),
            ("oldSeat", json!(initial)),
            ("auditId", json!("a".repeat(32))),
            ("generation", json!(77)),
        ] {
            let mut changed = input.clone();
            changed[key] = value;
            let result = command(&mut db, NOW, changed)
                .unwrap_or_else(|_| json!({"error":"request refused"}));
            assert_eq!(result, cases["refusal"]);
            assert_eq!(seat(&db), initial);
        }
        db.execute("UPDATE agent SET seat='seat-Alice' WHERE name='Bob'", [])
            .unwrap();
        assert!(command(&mut db, NOW, input.clone()).is_err());
        db.execute("UPDATE agent SET seat='seat-Bob' WHERE name='Bob'", [])
            .unwrap();

        for kind in ["result", "repeat"] {
            let mut expected = cases[kind].clone();
            expected["auditId"] = input["auditId"].clone();
            let answer = command(&mut db, NOW, input.clone()).unwrap();
            assert_eq!(answer, expected);
        }
        assert_eq!(seat(&db), "seat-Alice");
        let summary: (i64,i64,i64) = db.query_row(
            "SELECT (SELECT count(*) FROM federation_agent_binding),
                    (SELECT count(*) FROM delivery WHERE recipient='Alice' AND delivered_ms IS NULL),
                    (SELECT cursor FROM agent_room WHERE name='Alice' AND room='work')",
            [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))
        ).unwrap();
        assert_eq!(summary, (0, 1, 101));
        db.execute("UPDATE agent SET seat='other' WHERE name='Alice'", [])
            .unwrap();
        db.execute("UPDATE agent SET seat='seat-Alice' WHERE name='Alice'", [])
            .unwrap();
        assert!(command(&mut db, NOW, input).is_err());
    }

    #[test]
    fn legacy_return_requires_a_live_grant_and_reconciliation_of_active_offers() {
        let (mut db, input, _) = prepare();
        let generation = input["generation"].as_i64().unwrap();
        db.execute("INSERT INTO federation_delivery_batch(position,binding_id,generation,expires_ms,retain_until_ms,has_more)
            SELECT 'pos',binding_id,?1,?2,?3,0 FROM federation_agent_binding",
            params![generation, NOW + 10, NOW + 100]).unwrap();
        db.execute(
            "INSERT INTO federation_delivery_item(position,delivery_id,ordinal,expires_ms)
            VALUES('pos','first',1,?1)",
            [NOW + 10],
        )
        .unwrap();
        assert!(command(&mut db, NOW, input.clone()).is_err());
        command(&mut db, NOW + 10, input).unwrap();
        assert_eq!(seat(&db), "seat-Alice");

        let (mut db, input, _) = prepare();
        grants::revoke(&mut db, input["peer"].as_str().unwrap()).unwrap();
        assert!(command(&mut db, NOW, input).is_err());
        assert!(bindings::is_scoped_seat(&seat(&db)));
    }
}
