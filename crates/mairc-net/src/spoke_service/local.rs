//! Shared single-request IPC framing and spoke dispatch across local transports.

use super::*;
use std::net::SocketAddr;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::time::timeout;

#[cfg_attr(unix, path = "local/unix.rs")]
#[cfg_attr(windows, path = "local/windows.rs")]
mod platform;

const CALLS: usize = 32;

/// Read only a numeric loopback SOCKS endpoint from the local configuration.
pub(super) fn socks(home: &Path) -> Outcome<SocketAddr> {
    let Some(bytes) = platform::read_socks(home)? else {
        return Ok(SocketAddr::from(([127, 0, 0, 1], 9050)));
    };
    let addr = std::str::from_utf8(&bytes).map_err(|_| LOCAL)?;
    let addr = addr.strip_suffix('\n').unwrap_or(addr);
    addr.parse::<SocketAddr>()
        .ok()
        .filter(|a| a.ip().is_loopback() && a.port() != 0)
        .ok_or(LOCAL)
}

pub(super) use platform::read_config;

/// Dispatch an authenticated local operation to its selected hub's state.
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
        Some("managed") => {
            let seat = input["seat"]
                .as_str()
                .filter(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
                .ok_or(LOCAL)?;
            let session = input["session"]
                .as_str()
                .filter(|s| {
                    s.is_empty() || (s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
                })
                .ok_or(LOCAL)?;
            let body = input
                .get("body")
                .filter(|body| body.is_object())
                .ok_or(LOCAL)?;
            link::managed(state, seat, session, body).await
        }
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

async fn handle(router: &routing::Router, stream: &mut platform::Stream) -> Outcome<()> {
    let mut bytes = Vec::new();
    timeout(
        Duration::from_secs(2),
        BufReader::new(&mut *stream)
            .take(FRAME as u64)
            .read_until(b'\n', &mut bytes),
    )
    .await
    .map_err(|_| LOCAL)?
    .map_err(|_| LOCAL)?;
    if !bytes.ends_with(b"\n") {
        return Err(LOCAL);
    }
    #[cfg(windows)]
    platform::authenticate(stream).map_err(|_| LOCAL)?;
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
    #[cfg(windows)]
    if sent {
        // Keep the pipe instance alive until the client has finished reading.
        // FlushFileBuffers would block this supervisor on a stalled client.
        let _ = timeout(Duration::from_secs(1), stream.read(&mut [0])).await;
    }
    Ok(())
}

/// Accept bounded local calls while the per-hub workers reconnect independently.
pub(super) async fn serve(home: &Path) -> Outcome<()> {
    #[cfg(unix)]
    let mut listener = platform::Listener::bind(home).await?;
    #[cfg(windows)]
    let mut listener = platform::Listener::bind(home)?;
    let router = routing::Router::open(home)?;
    let mut calls = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            Some(_)=calls.join_next()=>{},
            accept=listener.accept()=>{
                if let Some(mut stream) = accept? {
                    if calls.len() >= CALLS {
                        #[cfg(windows)]
                        let _ = stream.disconnect();
                        continue;
                    }
                    let router = router.clone();
                    calls.spawn_local(async move {
                        let result = handle(&router, &mut stream).await;
                        #[cfg(windows)]
                        let _ = stream.disconnect();
                        result
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
