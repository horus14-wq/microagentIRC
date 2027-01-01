//! Maintain a single selected hub connection and poll named sessions fairly.

use super::*;
use crate::{identity, join, spoke_transport, transport};
use tokio::time::{sleep, timeout};

const TOR: &str = "Tor unavailable";

fn reason(value: &Value) -> &'static str {
    match value.get("error").and_then(Value::as_str) {
        Some("revoked") => "revoked",
        Some("incompatible") => "incompatible",
        _ => HUB,
    }
}

fn dial_result(
    state: &Shared,
    result: Result<tokio::net::TcpStream, transport::DialError>,
) -> Outcome<tokio::net::TcpStream> {
    let tor = result.is_ok() || matches!(result, Err(transport::DialError::Refused(_)));
    state.borrow_mut().tor = tor;
    result.map_err(|_| if tor { HUB } else { TOR })
}

async fn online(state: &Shared, profile: &Path, socks: std::net::SocketAddr) -> Outcome<()> {
    let key = identity::load(profile).map_err(|_| HUB)?;
    let (pin, onion, hub) = join::route(profile).map_err(|_| HUB)?;
    if hub != state.borrow().hub {
        return Err("revoked");
    }
    let (host, port) = onion.rsplit_once(':').ok_or(HUB)?;
    let port = port.parse().map_err(|_| HUB)?;
    let reply = timeout(crate::LIMIT, transport::dial_classified(socks, host, port))
        .await
        .map_err(|_| TOR)?;
    let socket = dial_result(state, reply)?;
    socket.set_nodelay(true).map_err(|_| HUB)?;
    let connection = timeout(
        Duration::from_secs(30),
        transport::authenticate(socket, &key, pin, transport::Role::Dial),
    )
    .await
    .map_err(|_| HUB)?
    .map_err(|e| if e == "peer mismatch" { "revoked" } else { HUB })?;
    let (client, worker) = spoke_transport::connect(connection);
    let mut worker = std::pin::pin!(worker);
    // A denial can finish the worker on the same poll that queues the reply.
    let reply = {
        let mut activation =
            std::pin::pin!(client.call("activate", json!({"op":"activate","hub":hub})));
        tokio::select! {
            result=&mut activation=>result?,
            _=&mut worker=>{
                let final_reply=activation.await?;
                return Err(reason(&final_reply));
            }
        }
    };
    if reply["ok"] != true {
        return Err(reason(&reply));
    }
    if reply["hub"] != hub {
        return Err("revoked");
    }
    let ms = reply["leaseMs"].as_u64().filter(|n| *n > 0).ok_or(HUB)?;
    let stop = {
        let mut s = state.borrow_mut();
        s.lease = Duration::from_millis(ms.min(s.buffer_ms));
        s.client = Some(client);
        s.status = "ready";
        s.stop = Rc::new(Notify::new());
        s.refresh.notify_one();
        s.stop.clone()
    };
    tokio::select! {
        result=&mut worker=>Err(result.err().unwrap_or(HUB)),
        _=stop.notified()=>Err(state.borrow().status),
    }
}

pub(super) async fn maintain(state: Shared, home: &Path, profile: &Path) {
    let mut backoff = 1;
    loop {
        let result = match super::local::socks(home) {
            Ok(socks) => online(&state, profile, socks).await,
            Err(_) => Err(TOR),
        };
        let error = match result {
            Err("incompatible") => "incompatible",
            Err("revoked") => "revoked",
            Err(TOR) => TOR,
            _ => HUB,
        };
        {
            let mut s = state.borrow_mut();
            if s.client.is_some() {
                backoff = 1;
            }
            if error == TOR {
                s.tor = false;
            }
            s.reset(error);
        }
        sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(30);
    }
}

async fn remote(state: &Shared, seat: &str, body: Value) -> Outcome<(Instant, Value)> {
    let (client, epoch) = {
        let s = state.borrow();
        (s.client.clone().ok_or(s.status)?, s.epoch)
    };
    let session = body["session"].as_str().ok_or(LOCAL)?.to_owned();
    let (started, result) = client.call_with_start(seat, body).await.map_err(|_| HUB)?;
    let reply = apply_reply(&mut state.borrow_mut(), epoch, seat, &session, result)?;
    Ok((started, reply))
}

/// Relay managed traffic without entering legacy binding, prefetch or report state.
pub(super) async fn managed(
    state: &Shared,
    seat: &str,
    session: &str,
    body: &Value,
) -> Outcome<Value> {
    let (client, epoch) = {
        let s = state.borrow();
        (s.client.clone().ok_or(s.status)?, s.epoch)
    };
    let reply = client
        .call_with_start(seat, json!({"op":"managed","session":session,"body":body}))
        .await
        .map_err(|_| HUB)?
        .1;
    let mut state = state.borrow_mut();
    if state.epoch != epoch {
        return Err(HUB);
    }
    if reply["ok"] == true {
        return Ok(reply);
    }
    if reply["sessionInvalid"] == true {
        return Err("session expired");
    }
    let error = reason(&reply);
    if matches!(error, "revoked" | "incompatible") {
        state.reset(error);
    }
    Err(error)
}

fn apply_reply(
    s: &mut State,
    epoch: u64,
    seat: &str,
    session: &str,
    result: Value,
) -> Outcome<Value> {
    if epoch != s.epoch {
        return Err(HUB);
    }
    if result["ok"] != true {
        if result["sessionInvalid"] == true {
            // A delayed close or a stale shim may reference the same seat as
            // its replacement. Only invalidate the session the hub rejected.
            if s.seats
                .get(seat)
                .is_some_and(|lane| lane.session == session)
                && let Some(lane) = s.seats.remove(seat)
            {
                s.buffer.invalidate(&lane.key);
            }
            return Err("session expired");
        }
        let error = reason(&result);
        if matches!(error, "revoked" | "incompatible") {
            s.reset(error);
        }
        return Err(error);
    }
    // A fresh session can belong to a replacement binding even when the
    // spelling of the agent and seat is unchanged. Discard the prior lease,
    // room state, pending acknowledgments and report capability together.
    if let Some(current) = result["session"].as_str()
        && s.seats
            .get(seat)
            .is_some_and(|lane| lane.session != current)
        && let Some(old) = s.seats.remove(seat)
    {
        s.buffer.invalidate(&old.key);
    }
    Ok(result)
}

async fn refresh(state: &Shared, seat: &str) -> Outcome<()> {
    let (session, key, ack, room_ack) = {
        let mut s = state.borrow_mut();
        let lane = s.seats.get(seat).ok_or(LOCAL)?;
        let (session, key, room_ack) = (lane.session.clone(), lane.key.clone(), lane.ack.clone());
        let ack = s.buffer.pending(&key, Instant::now());
        (session, key, ack, room_ack)
    };
    if let Some(ack) = ack {
        remote(
            state,
            seat,
            json!({"op":"ack","seat":seat,"session":session,"ids":ack.ids,"position":ack.position}),
        )
        .await?;
        state.borrow_mut().buffer.confirmed(&key, &ack);
    }
    if let Some(position) = room_ack {
        remote(
            state,
            seat,
            json!({"op":"rooms_ack","seat":seat,"session":session,"position":position}),
        )
        .await?;
        let mut s = state.borrow_mut();
        let lane = s.seats.get_mut(seat).ok_or(LOCAL)?;
        if lane.ack.as_ref() == Some(&position) {
            lane.ack = None;
        }
    }
    let offset = state.borrow().seats.get(seat).ok_or(LOCAL)?.topic_offset;
    let mut request = json!({"op":"prefetch","seat":seat,"session":session});
    if offset != 0 {
        request["topicOffset"] = json!(offset);
    }
    let (start, mut answer) = remote(state, seat, request).await?;
    let mut s = state.borrow_mut();
    let lease = s.lease;
    let until = start + lease;
    let lane = s.seats.get_mut(seat).ok_or(LOCAL)?;
    if !lane.reserved(Instant::now()) {
        lane.preview(answer.get_mut("rooms").map(Value::take), start, lease)?;
        lane.until = until;
    }
    if s.buffer.ready_for_prefetch(&key, start) {
        let mut batch = answer.get_mut("batch").ok_or(HUB)?.take();
        let ms = batch["expiresInMs"].as_u64().ok_or(HUB)?;
        batch["expiresInMs"] = json!(ms.min(s.lease.as_millis() as u64));
        s.buffer.store(&key, batch, start).map_err(|_| HUB)?;
    }
    Ok(())
}

fn rotate_seats(seats: &mut [String], next: &mut usize) {
    if seats.is_empty() {
        return;
    }
    seats.sort_unstable();
    *next %= seats.len();
    seats.rotate_left(*next);
    *next += 1;
}

pub(super) async fn prefetch(state: Shared) {
    let mut next = 0;
    let wake = state.borrow().refresh.clone();
    loop {
        let period = match state.borrow().lease {
            Duration::ZERO => Duration::from_secs(2),
            lease => (lease / 2).clamp(Duration::from_millis(100), Duration::from_secs(2)),
        };
        tokio::select! { _=wake.notified()=>{}, _=sleep(period)=>{} }
        let mut seats = {
            let s = state.borrow();
            if s.client.is_none() {
                continue;
            }
            s.seats.keys().cloned().collect::<Vec<_>>()
        };
        // Rotate which seat gets first access even when repeated refreshes
        // coincide with a full transport queue.
        rotate_seats(&mut seats, &mut next);
        // Leave capacity for foreground sessions. Hook lookups never take a
        // gate and never await connection establishment or a remote response.
        for group in seats.chunks(4) {
            let mut jobs = tokio::task::JoinSet::new();
            for seat in group {
                let seat = seat.clone();
                let state = state.clone();
                jobs.spawn_local(async move {
                    let gate = state.borrow_mut().gate(&seat)?;
                    let _lock = gate.try_lock().map_err(|_| LOCAL)?;
                    refresh(&state, &seat).await
                });
            }
            while jobs.join_next().await.is_some() {}
        }
    }
}

pub(super) async fn mcp(state: &Shared, seat: &str, session: &str, body: Value) -> Outcome<Value> {
    let gate = state.borrow_mut().gate(seat)?;
    let _lock = gate.lock().await;
    mcp_locked(state, seat, session, body).await
}

/// Forward one MCP operation while the caller holds this seat's gate.
/// Cross-hub routing also holds the issuing seat's gate until completion.
pub(super) async fn mcp_locked(
    state: &Shared,
    seat: &str,
    session: &str,
    body: Value,
) -> Outcome<Value> {
    let read = body["method"] == "tools/call"
        && body.pointer("/params/name").and_then(Value::as_str) == Some("irc_read");
    let (started, response) = remote(
        state,
        seat,
        json!({"op":"mcp","seat":seat,"session":session,"body":body}),
    )
    .await?;
    let id = response
        .get("session")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 512 && !s.chars().any(char::is_control))
        .ok_or(HUB)?;
    let answer = response
        .get("body")
        .filter(|v| v.is_object() || (v.is_null() && body.get("id").is_none()))
        .ok_or(HUB)?;
    let mut output = json!({"ok":true,"session":id,"body":answer});
    let name = response.get("agent").and_then(Value::as_str).ok_or(HUB)?;
    if name.is_empty() {
        let mut s = state.borrow_mut();
        if let Some(old) = s.seats.remove(seat) {
            s.buffer.invalidate(&old.key);
        }
        return Ok(output);
    }
    let key = Key::new(&state.borrow().hub, seat, name).map_err(|_| HUB)?;
    {
        let mut s = state.borrow_mut();
        let until = started + s.lease;
        if s.seats.get(seat).is_none_or(|lane| lane.key != key) {
            if let Some(old) = s.seats.remove(seat) {
                s.buffer.invalidate(&old.key);
            }
            s.seats
                .insert(seat.into(), cache::Seat::new(key.clone(), id.into(), until));
            s.refresh.notify_one();
        } else if let Some(lane) = s.seats.get_mut(seat) {
            lane.until = until;
            if body.pointer("/params/name").and_then(Value::as_str) == Some("irc_name")
                && body.pointer("/params/arguments/rooms").is_some()
                && answer["result"].is_object()
                && answer["result"]["isError"] != true
            {
                lane.forget_rooms();
                s.refresh.notify_one();
            }
        }
    }
    if read
        && answer["result"].is_object()
        && answer.pointer("/result/isError") != Some(&Value::Bool(true))
    {
        let now = Instant::now();
        let position = response
            .get("readPosition")
            .map(|v| {
                v.as_str()
                    .filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                    .map(str::to_owned)
                    .ok_or(HUB)
            })
            .transpose()?;
        let fetch = state.borrow_mut().buffer.ready_for_prefetch(&key, now);
        if fetch {
            refresh(state, seat).await?;
        }
        let now = Instant::now();
        let mut s = state.borrow_mut();
        let lane = s.seats.get_mut(seat).ok_or(LOCAL)?;
        let mut buffered = false;
        if now < lane.until && !lane.reserved(now) {
            let batch = s.buffer.begin(&key, now);
            buffered = !fetch
                && batch
                    .as_ref()
                    .is_some_and(|page| page.items.iter().any(|item| item.id.starts_with("pm:")));
            s.seats
                .get_mut(seat)
                .ok_or(LOCAL)?
                .read(&mut output, batch.as_ref(), position, now)?;
        }
        let lane = s.seats.get_mut(seat).ok_or(LOCAL)?;
        lane.read_sequence = lane.read_sequence.saturating_add(1);
        lane.buffered_delivery = buffered;
        lane.hub_fetch = fetch;
    }
    Ok(output)
}

/// Release just the requested session. A late close must not remove its successor.
pub(super) async fn close(state: &Shared, seat: &str, session: &str) -> Outcome<Value> {
    let gate = state.borrow_mut().gate(seat)?;
    let _lock = gate.lock().await;
    let (ack, rooms) = {
        let mut s = state.borrow_mut();
        if s.seats
            .get(seat)
            .is_some_and(|lane| lane.session == session)
            && let Some(old) = s.seats.remove(seat)
        {
            let ack = s.buffer.pending(&old.key, Instant::now());
            s.buffer.invalidate(&old.key);
            (ack, old.ack)
        } else {
            (None, None)
        }
    };
    // Only previously reported deliveries may accompany the final close.
    if let Some(ack) = ack {
        let _ = remote(
            state,
            seat,
            json!({"op":"ack","seat":seat,"session":session,"position":ack.position,"ids":ack.ids}),
        )
        .await;
    }
    if let Some(position) = rooms {
        let _ = remote(
            state,
            seat,
            json!({"op":"rooms_ack","seat":seat,"session":session,"position":position}),
        )
        .await;
    }
    remote(
        state,
        seat,
        json!({"op":"close","seat":seat,"session":session}),
    )
    .await?;
    Ok(json!({"ok":true}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_refusal_reports_tor_ready_without_a_hub_connection() {
        let state = State::new("a".repeat(32));
        let rejected =
            transport::DialError::Refused(async_socks5::UnsuccessfulReply::Unassigned(0xf4));
        assert_eq!(dial_result(&state, Err(rejected)).unwrap_err(), HUB);
        assert!(state.borrow().tor);
        assert_eq!(state.borrow().status, HUB);

        assert_eq!(
            dial_result(&state, Err(transport::DialError::Proxy)).unwrap_err(),
            TOR
        );
        assert!(!state.borrow().tor);
    }

    #[test]
    fn polling_rotates_the_first_slot_across_chunk_boundaries_and_shrinking_sets() {
        let mut next = 0;
        let mut seats = ["b", "e", "a", "c", "d"].map(String::from);
        for head in ["a", "b", "c", "d", "e", "a"] {
            rotate_seats(&mut seats, &mut next);
            assert_eq!(seats[0], head);
        }
        rotate_seats(&mut [], &mut next);
        rotate_seats(&mut seats[..1], &mut next);
        assert_eq!(next, 1);
    }

    #[test]
    fn invalid_session_reply_to_late_close_preserves_successor_and_pending_delivery() {
        let hub = "1".repeat(32);
        let state = State::new(hub.clone());
        let now = Instant::now();
        let mut s = state.borrow_mut();
        let key = Key::new(&hub, "s", "alice").unwrap();
        s.seats.insert(
            "s".into(),
            cache::Seat::new(key.clone(), "new".into(), now + Duration::from_secs(15)),
        );
        let page = json!({"position":"p","expiresInMs":15000,"more":false,
            "items":[{"id":"pm:1","line":"pm bob: hi","expiresInMs":15000}]});
        s.buffer.store(&key, page, now).unwrap();
        let report = s.hook("s", false, now).unwrap();
        let secret = report["report"].as_str().unwrap();
        let invalid = json!({"error":HUB,"sessionInvalid":true});
        assert_eq!(
            apply_reply(&mut s, 0, "s", "old", invalid.clone()),
            Err("session expired")
        );
        assert_eq!(s.seats["s"].session, "new");
        s.report(secret, true, now).unwrap();
        assert_eq!(s.buffer.pending(&key, now).unwrap().ids, ["pm:1"]);
        assert_eq!(
            apply_reply(&mut s, 0, "s", "new", invalid),
            Err("session expired")
        );
        assert!(s.seats.is_empty());
        assert!(s.buffer.pending(&key, now).is_none());
    }

    #[test]
    fn replacement_with_the_same_agent_drops_old_leases_and_report_capabilities() {
        let hub = "1".repeat(32);
        let state = State::new(hub.clone());
        let now = Instant::now();
        let mut s = state.borrow_mut();
        let key = Key::new(&hub, "desk", "alice").unwrap();
        s.seats.insert(
            "desk".into(),
            cache::Seat::new(key.clone(), "first".into(), now + Duration::from_secs(15)),
        );
        let page = json!({"position":"p","expiresInMs":15000,"more":false,
            "items":[{"id":"pm:1","line":"pm bob: hi","expiresInMs":15000}]});
        s.buffer.store(&key, page, now).unwrap();
        let old = s.hook("desk", false, now).unwrap();
        let secret = old["report"].as_str().unwrap();
        let reply = json!({"ok":true,"session":"replacement","agent":"alice"});
        apply_reply(&mut s, 0, "desk", "", reply).unwrap();
        assert!(!s.seats.contains_key("desk"));
        assert!(s.report(secret, true, now).is_err());
        assert_eq!(s.hook("desk", false, now).unwrap()["lines"], json!([]));
        assert!(s.buffer.ready_for_prefetch(&key, now));
        assert!(s.buffer.pending(&key, now).is_none());
    }

    #[tokio::test]
    async fn close_of_old_session_preserves_successor_even_when_offline() {
        let hub = "1".repeat(32);
        let state = State::new(hub.clone());
        let key = Key::new(&hub, "s", "alice").unwrap();
        state.borrow_mut().seats.insert(
            "s".into(),
            cache::Seat::new(key, "new".into(), Instant::now() + Duration::from_secs(15)),
        );
        assert_eq!(close(&state, "s", "old").await, Err(HUB));
        assert!(state.borrow().seats.contains_key("s"));
        assert_eq!(close(&state, "s", "new").await, Err(HUB));
        assert!(state.borrow().seats.is_empty());
    }
}
