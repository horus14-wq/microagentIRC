//! Stream from durable cursors, releasing the database between reads and socket writes.
use super::{
    Dispatch, Server,
    auth::Caller,
    header,
    http::{go_json, json_response, response},
    sessions::Sessions,
};
use crate::{core::Session, mcp};
use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue},
    response::Response,
};
use serde_json::json;
use std::{convert::Infallible, time::Duration};
use tokio::{sync::mpsc, time};
use tokio_stream::wrappers::ReceiverStream;

type Sender = mpsc::Sender<Result<Bytes, Infallible>>;

fn pipe(kind: &'static str) -> (Sender, Response) {
    let (tx, rx) = mpsc::channel(1);
    let mut out = response(200, kind, Body::from_stream(ReceiverStream::new(rx)));
    out.headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-cache"));
    out.headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    (tx, out)
}

pub(super) fn watch(d: Dispatch, id: String) -> Response {
    let (tx, rx) = mpsc::channel::<Result<Bytes, Infallible>>(1);
    tokio::spawn(async move {
        tokio::select! {
            _=d.stop.cancelled()=>return,
            _=tx.closed()=>{}
        }
        d.call(move |s| {
            if let Some(c) = s.seats.connections.get_mut(&id) {
                c.watchers -= 1;
                if c.watchers == 0 {
                    s.seats.connections.remove(&id);
                    s.wake();
                }
            }
        })
        .await;
    });
    response(
        200,
        "application/octet-stream",
        Body::from_stream(ReceiverStream::new(rx)),
    )
}

struct Tail {
    room: String,
    age: i64,
    cursor: String,
}

impl Tail {
    fn read(&mut self, s: &mut Server) -> Result<(String, bool), u16> {
        let (messages, _, next) = s
            .hub
            .after("", "room", &self.cursor, self.age, 100)
            .map_err(|_| 500u16)?;
        self.cursor = next;
        let more = messages.len() == 100;
        let mut out = String::new();
        for m in messages {
            if !self.room.is_empty() && m.room != self.room {
                continue;
            }
            let mut line = json!({"id":m.id,"at_ms":m.at,"room":m.room,"sender":m.sender});
            if !m.machine.is_empty() {
                line["machine"] = m.machine.into()
            }
            line["body"] = m.body.into();
            out.push_str(&go_json(&line));
            out.push('\n');
        }
        Ok((out, more))
    }
}
async fn emit(tx: &Sender, text: String) -> bool {
    matches!(
        time::timeout(Duration::from_secs(5), tx.send(Ok(text.into()))).await,
        Ok(Ok(()))
    )
}

pub(super) fn tail(s: &mut Server, d: Dispatch, room: String, age: i64) -> Result<Response, u16> {
    let mut changes = s.changes.subscribe();
    let mut feed = Tail {
        room,
        age,
        cursor: if age == 0 { String::new() } else { "0".into() },
    };
    let mut page = feed.read(s)?;
    let (tx, out) = pipe("application/x-ndjson");
    tokio::spawn(async move {
        loop {
            let (text, more) = page;
            if !text.is_empty() && !emit(&tx, text).await {
                break;
            }
            if !more {
                tokio::select! {
                    _=d.stop.cancelled()=>break,
                    _=tx.closed()=>break,
                    changed=changes.changed()=>if changed.is_err(){break}
                }
            }
            let Some((back, Ok(next))) = d
                .call(move |s| {
                    let page = feed.read(s);
                    (feed, page)
                })
                .await
            else {
                break;
            };
            feed = back;
            page = next;
        }
    });
    Ok(out)
}

struct Audience {
    headers: HeaderMap,
    caller: Caller,
    session: Session,
}

impl Audience {
    fn allowed(&self, s: &mut Server) -> bool {
        let Some(current) = s.authorize(header(&self.headers, "authorization")) else {
            return false;
        };
        let session = &self.session;
        let machine = &self.caller.machine;
        if current.machine != *machine || current.limit.policy != session.limit.policy {
            return false;
        }
        let id = header(&self.headers, "mcp-session-id");
        if !id.is_empty() {
            return s.seats.connections.get(id).is_some_and(|c| {
                c.permitted(&current, s.hub.now)
                    && c.session.name == session.name
                    && c.session.seat == session.seat
            });
        }
        if session.acting {
            return s.seats.acting(&mut s.hub, &self.headers, machine).as_ref()
                == Some(&session.name);
        }
        Sessions::remembered(&mut s.hub, &session.seat).is_ok_and(|name| name == session.name)
    }
}

pub(super) fn events(
    s: &mut Server,
    d: Dispatch,
    headers: &HeaderMap,
    body: &[u8],
    c: &Caller,
    session: Session,
) -> Result<Response, u16> {
    let mut changes = s.changes.subscribe();
    let now = s.hub.now;
    let (mut stream, mut batch) = match mcp::stream_start(&mut s.hub, &session, body, now) {
        mcp::StreamStart::Reply { status, body } => {
            return Ok(if body.is_empty() {
                super::http::empty(202)
            } else {
                json_response(status, body)
            });
        }
        mcp::StreamStart::Started { state, batch } => (state, batch),
    };
    let audience = std::sync::Arc::new(Audience {
        headers: headers.clone(),
        caller: c.clone(),
        session,
    });
    if !audience.allowed(s) {
        return Err(403);
    }
    let (tx, out) = pipe("text/event-stream");
    tokio::spawn(async move {
        loop {
            for frame in batch.frames {
                // A slow reader may leave us waiting for space while the token or
                // role changes. Reserve first, then authorize and enqueue in one job.
                let slot = tokio::select! {
                    _ = d.stop.cancelled() => return,
                    result = time::timeout(Duration::from_secs(5), tx.clone().reserve_owned()) => {
                        let Ok(Ok(slot)) = result else { return };
                        slot
                    }
                };
                let audience = audience.clone();
                let Ok(payload) = String::from_utf8(frame) else {
                    return;
                };
                let data = Bytes::from(format!("data: {payload}\n\n"));
                let sent = d
                    .call(move |s| {
                        if !audience.allowed(s) {
                            return false;
                        }
                        slot.send(Ok(data));
                        true
                    })
                    .await;
                if sent != Some(true) {
                    return;
                }
            }
            let Some(wait) = batch.wait_ms else { break };
            let woke = tokio::select! {
                _=d.stop.cancelled()=>break,
                _=tx.closed()=>break,
                result=changes.changed()=>if result.is_ok(){true}else{break},
                _=time::sleep(Duration::from_millis(wait.max(0) as u64))=>false
            };
            let audience = audience.clone();
            let Some(Some((state, next))) = d
                .call(move |s| {
                    if !audience.allowed(s) {
                        return None;
                    }
                    let now = s.hub.now;
                    s.scope(&audience.caller);
                    let batch = mcp::stream_step(&mut s.hub, &mut stream, woke, now);
                    s.finish(&audience.caller, "/mcp", 200);
                    Some((stream, batch))
                })
                .await
            else {
                break;
            };
            stream = state;
            batch = next;
        }
    });
    Ok(out)
}
