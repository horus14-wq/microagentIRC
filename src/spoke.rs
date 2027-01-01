//! Restricted local spoke IPC used by the stdio shim and short-lived hook.

use serde_json::{Value, json};
use std::{io, path::Path, time::Duration};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

#[cfg(windows)]
pub(crate) mod pipe_name;
#[cfg(windows)]
pub(crate) mod windows;

const MAX_LINE: usize = 16 * 1024;
const CONNECT: Duration = Duration::from_millis(250);
const CALL: Duration = Duration::from_secs(15);
const UNAVAILABLE: &str = "spoke service unavailable";

/// Detect a persisted role conservatively so errors never trigger daemon fallback.
pub(crate) fn configured(home: &Path) -> bool {
    match std::fs::symlink_metadata(home.join("spoke")) {
        Ok(_) => true,
        Err(error) => error.kind() != io::ErrorKind::NotFound,
    }
}

/// Validate a local alias before using it in an enrollment path or routing hint.
pub(crate) fn alias(name: &str) -> bool {
    (1..=48).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphabetic()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Resolve the process's explicit hub without silently falling back on invalid input.
pub(crate) fn selected() -> Result<Option<String>, &'static str> {
    match std::env::var("MAIRC_SPOKE_HUB") {
        Ok(name) if alias(&name) => Ok(Some(name)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        _ => Err(UNAVAILABLE),
    }
}

/// Print only known service, Tor and hub states within the local IPC deadline.
pub(crate) async fn status(home: &Path, out: &mut dyn io::Write) -> i32 {
    let query = json!({"op":"status"});
    let result = tokio::time::timeout(CONNECT, request(home, &query)).await;
    let (service, tor, hub) = match &result {
        Ok(Ok(v)) if v["service"] == "ready" => (
            "ready",
            if v["tor"] == "ready" {
                "ready"
            } else {
                "unavailable"
            },
            v["hub"]
                .as_str()
                .filter(|s| matches!(*s, "ready" | "revoked" | "incompatible"))
                .unwrap_or("unavailable"),
        ),
        _ => ("unavailable", "unknown", "unknown"),
    };
    let _ = writeln!(out, "spoke service {service}, Tor {tor}, hub {hub}");
    i32::from(tor != "ready" || hub != "ready")
}

#[cfg(unix)]
async fn connect_unix(home: &Path) -> Result<tokio::net::UnixStream, &'static str> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let home_meta = std::fs::symlink_metadata(home).map_err(|_| UNAVAILABLE)?;
    let uid = unsafe { libc::geteuid() };
    if !home_meta.is_dir() || home_meta.uid() != uid || home_meta.mode() & 0o7777 != 0o700 {
        return Err(UNAVAILABLE);
    }
    let socket = home.join("spoke.sock");
    let meta = std::fs::symlink_metadata(&socket).map_err(|_| UNAVAILABLE)?;
    if !meta.file_type().is_socket() || meta.uid() != uid || meta.mode() & 0o7777 != 0o600 {
        return Err(UNAVAILABLE);
    }
    let stream = tokio::time::timeout(CONNECT, tokio::net::UnixStream::connect(socket))
        .await
        .map_err(|_| UNAVAILABLE)?
        .map_err(|_| UNAVAILABLE)?;
    if stream.peer_cred().map_err(|_| UNAVAILABLE)?.uid() != uid {
        return Err(UNAVAILABLE);
    }
    Ok(stream)
}

/// Send a bounded JSON request using a fresh authenticated local connection.
///
/// The overall deadline belongs to the caller. Returned errors are fixed protocol
/// status strings and contain no peer-provided text.
#[cfg(any(unix, windows))]
pub(crate) async fn request(home: &Path, value: &Value) -> Result<Value, &'static str> {
    let mut routed;
    let value = if let Some(selected) = selected()? {
        routed = value.clone();
        routed
            .as_object_mut()
            .ok_or(UNAVAILABLE)?
            .insert("hub".into(), selected.into());
        &routed
    } else {
        value
    };
    let mut bytes = serde_json::to_vec(value).map_err(|_| UNAVAILABLE)?;
    if bytes.len() + 1 > MAX_LINE {
        return Err(UNAVAILABLE);
    }
    bytes.push(b'\n');
    #[cfg(unix)]
    let mut stream = connect_unix(home).await?;
    #[cfg(windows)]
    let mut stream = tokio::time::timeout(CONNECT, windows::connect(home))
        .await
        .map_err(|_| UNAVAILABLE)?
        .map_err(|_| UNAVAILABLE)?;
    stream.write_all(&bytes).await.map_err(|_| UNAVAILABLE)?;
    let mut reader = BufReader::new(stream);
    let line = bounded_line(&mut reader, 64 * 1024)
        .await
        .map_err(|_| UNAVAILABLE)?
        .ok_or(UNAVAILABLE)?;
    let response: Value = serde_json::from_slice(&line).map_err(|_| UNAVAILABLE)?;
    if let Some(error) = response.get("error").and_then(Value::as_str) {
        if response.get("sessionInvalid") == Some(&Value::Bool(true)) {
            return Err("session expired");
        }
        return Err(match error {
            "Tor unavailable" => "Tor unavailable",
            "hub unavailable" => "hub unavailable",
            "incompatible" => "incompatible",
            "revoked" => "revoked",
            _ => UNAVAILABLE,
        });
    }
    if response.get("ok") != Some(&Value::Bool(true)) {
        return Err(UNAVAILABLE);
    }
    Ok(response)
}

/// Return an unavailable status on platforms without the restricted local transport.
#[cfg(not(any(unix, windows)))]
pub(crate) async fn request(_home: &Path, _value: &Value) -> Result<Value, &'static str> {
    Err(UNAVAILABLE)
}

async fn read_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    bounded_line(reader, MAX_LINE).await
}

pub(crate) async fn bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let mut oversized = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if line.is_empty() && !oversized {
                Ok(None)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "partial frame",
                ))
            };
        }
        let take = available
            .iter()
            .position(|b| *b == b'\n')
            .map_or(available.len(), |i| i + 1);
        if line.len() + take > limit {
            oversized = true;
        }
        if !oversized {
            line.extend_from_slice(&available[..take]);
        }
        let done = available[take - 1] == b'\n';
        reader.consume(take);
        if done {
            return if oversized {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "frame too large",
                ))
            } else {
                Ok(Some(line))
            };
        }
    }
}

/// Forward stdio JSON-RPC through the local spoke service until EOF.
pub(crate) async fn stdio(home: &Path, seat: String) {
    let _ = forward(home, seat, tokio::io::stdin(), tokio::io::stdout()).await;
}

async fn forward<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    home: &Path,
    seat: String,
    input: R,
    mut output: W,
) -> io::Result<()> {
    let mut reader = BufReader::new(input);
    let mut session = String::new();
    let mut initialize = None::<Value>;
    let mut initialized = false;
    let result = async {
    loop {
        let raw = match read_line(&mut reader).await {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                output.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32600,\"message\":\"invalid request\"}}\n").await?;
                output.flush().await?;
                continue;
            }
            Err(error) => return Err(error),
        };
        let body: Value = match serde_json::from_slice::<Value>(&raw) {
            Ok(value) if value.is_object() => value,
            Ok(_) => {
                output.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32600,\"message\":\"invalid request\"}}\n").await?;
                output.flush().await?;
                continue;
            }
            Err(_) => {
                output.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32700,\"message\":\"parse error\"}}\n").await?;
                output.flush().await?;
                continue;
            }
        };
        let id = body.get("id").cloned();
            let method = body.get("method").and_then(Value::as_str).unwrap_or("");
            if method == "tools/call"
                && matches!(body["params"]["name"].as_str(), Some("irc_protected_review" | "irc_protected_notice"))
            {
                if let Some(id) = id {
                    let reply = json!({"jsonrpc":"2.0","id":id,
                        "error":{"code":-32001,"message":"unavailable in protected mode"}});
                    let mut wire = serde_json::to_vec(&reply).map_err(io::Error::other)?;
                    wire.push(b'\n');
                    output.write_all(&wire).await?;
                    output.flush().await?;
                }
                continue;
            }
            if method == "initialize" {
                initialize = Some(body.clone());
            }
            if method == "notifications/initialized" {
                initialized = true;
            }
        let deadline = tokio::time::Instant::now() + CALL;
            let response = tokio::time::timeout_at(deadline, async {
                if session.is_empty() && method != "initialize" && let Some(init) = &initialize {
                    let answer = request(home, &json!({"op":"mcp", "seat":seat, "session":"", "body":init})).await?;
                    if answer.pointer("/body/result").is_none() {
                        return Err(UNAVAILABLE);
                    }
                    session = answer.get("session").and_then(Value::as_str)
                        .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
                        .ok_or(UNAVAILABLE)?.to_owned();
                    if initialized && method != "notifications/initialized" {
                        let notification = json!({"jsonrpc":"2.0", "method":"notifications/initialized"});
                        request(home, &json!({"op":"mcp", "seat":seat, "session":session, "body":notification})).await?;
                    }
                }
                request(home, &json!({"op":"mcp", "seat":seat, "session":session, "body":body})).await
            })
            .await
            .unwrap_or(Err(UNAVAILABLE));
        let mut report = None;
        let answer = match response {
            Ok(response) => {
                report = response.get("report").and_then(Value::as_str)
                    .filter(|id| !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
                    .map(str::to_owned);
                if let Some(new_session) = response.get("session").and_then(Value::as_str)
                    && new_session.len() <= 512 && !new_session.chars().any(char::is_control) {
                    session = new_session.to_owned();
                }
                match response.get("body") {
                    Some(Value::Null) if id.is_none() => None,
                    Some(value) if value.is_object() => Some(value.clone()),
                    _ => id.map(|id| json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":UNAVAILABLE}})),
                }
            }
            Err(error) => {
                if matches!(error, "session expired" | "revoked") {
                    session.clear();
                }
                let error = if error == "session expired" {"hub unavailable"} else {error};
                id.map(|id| json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":error}}))
            },
        };
        if let Some(answer) = answer {
            let mut line = serde_json::to_vec(&answer).map_err(io::Error::other)?;
            line.push(b'\n');
            output.write_all(&line).await?;
            output.flush().await?;
            if let Some(report) = report {
                let _ = tokio::time::timeout_at(deadline, request(home, &json!({"op":"report", "report":report}))).await;
            }
        }
    }
    Ok(())
    }.await;
    if !session.is_empty() {
        let close = json!({"op":"close", "seat":seat, "session":session});
        let _ = tokio::time::timeout(CONNECT, request(home, &close)).await;
    }
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use tokio::net::UnixListener;

    #[tokio::test]
    async fn status_lines_are_exact_and_no_local_service_is_distinct() {
        let vectors: Value =
            serde_json::from_str(include_str!("../testdata/vectors/federation/spoke.json"))
                .unwrap();
        for case in vectors["status"].as_array().unwrap() {
            let home = tempfile::tempdir().unwrap();
            std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            let task = if case["service"] == "ready" {
                let path = home.path().join("spoke.sock");
                let listener = UnixListener::bind(&path).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
                let mut reply = case.clone();
                reply["ok"] = true.into();
                Some(tokio::spawn(async move {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut reader = BufReader::new(&mut stream);
                    let req = read_line(&mut reader).await.unwrap().unwrap();
                    assert_eq!(
                        serde_json::from_slice::<Value>(&req).unwrap()["op"],
                        "status"
                    );
                    stream
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .unwrap();
                }))
            } else {
                None
            };
            let mut out = Vec::new();
            assert_eq!(
                status(home.path(), &mut out).await,
                case["exit"].as_i64().unwrap() as i32
            );
            assert_eq!(String::from_utf8(out).unwrap(), case["line"]);
            if let Some(task) = task {
                task.await.unwrap()
            }
        }
    }

    #[tokio::test]
    async fn reconnect_and_session_survive_late_service_start() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(dir.path().join("spoke"), "").unwrap();
        assert!(configured(dir.path()));
        let (mut client_in, shim_in) = tokio::io::duplex(4096);
        let (shim_out, client_out) = tokio::io::duplex(4096);
        let mut answers = BufReader::new(client_out);
        let home = dir.path().to_owned();
        let task = tokio::spawn(async move {
            forward(&home, "cwd:/work".into(), shim_in, shim_out)
                .await
                .unwrap()
        });
        client_in
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
            .await
            .unwrap();
        let mut line = String::new();
        answers.read_line(&mut line).await.unwrap();
        assert!(line.contains(UNAVAILABLE));
        let path = dir.path().join("spoke.sock");
        let listener = UnixListener::bind(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let service = tokio::spawn(async move {
            for index in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut input = BufReader::new(read);
                let request: Value =
                    serde_json::from_slice(&read_line(&mut input).await.unwrap().unwrap()).unwrap();
                assert_eq!(request["seat"], "cwd:/work");
                assert_eq!(request["session"], if index == 0 { "" } else { "abc" });
                let response = json!({"ok":true,"session":"abc","body":{"jsonrpc":"2.0","id":index+2,"result":{}}});
                write
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .unwrap();
            }
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut input = BufReader::new(read);
            let close: Value =
                serde_json::from_slice(&read_line(&mut input).await.unwrap().unwrap()).unwrap();
            assert_eq!(
                close,
                json!({"op":"close", "seat":"cwd:/work", "session":"abc"})
            );
            write.write_all(b"{\"ok\":true}\n").await.unwrap();
        });
        for id in [2, 3] {
            client_in
                .write_all(
                    format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"ping\"}}\n").as_bytes(),
                )
                .await
                .unwrap();
            line.clear();
            answers.read_line(&mut line).await.unwrap();
            assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["id"], id);
        }
        drop(client_in);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), service)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn insecure_socket_and_oversized_frames_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.path().join("spoke.sock");
        let _listener = UnixListener::bind(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert_eq!(
            request(dir.path(), &json!({"op":"status"}))
                .await
                .unwrap_err(),
            UNAVAILABLE
        );
        let (mut writer, reader) = tokio::io::duplex(MAX_LINE + 2);
        writer.write_all(&vec![b'x'; MAX_LINE]).await.unwrap();
        writer.write_all(b"\n").await.unwrap();
        let mut reader = BufReader::new(reader);
        assert_eq!(
            read_line(&mut reader).await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
