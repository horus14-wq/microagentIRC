//! HTTP dispatch and wire-level status codes for the loopback API.
#[cfg(test)]
mod tests;
use super::{Dispatch, Server, auth::Caller, digest, header, streams};
use crate::{
    VERSION, config, coord,
    core::{Session, room_key, valid_room},
    identity::host_of,
    mcp,
};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, Uri},
    response::Response,
};
use hyper::body::Incoming;
use serde_json::{Value, json};
use std::{convert::Infallible, time::Duration};
use tokio::time;

pub(super) struct Input {
    uri: Uri,
    method: Method,
    headers: HeaderMap,
    body: Vec<u8>,
    read_error: Option<u16>,
}

impl Input {
    fn notice_producer(&self) -> bool {
        self.uri.path() == "/v1/notices" && self.get("authorization").starts_with("Notice ")
    }
    fn origin_forbidden(&self) -> bool {
        match self.uri.path() {
            "/mcp" => !self.get("origin").is_empty(),
            "/v1/cards" | "/v1/conversation" | "/v1/reviews" | "/v1/notices" => {
                self.headers.contains_key("origin")
            }
            _ => false,
        }
    }

    fn get(&self, name: &str) -> &str {
        header(&self.headers, name)
    }
    fn arg(&self, key: &str) -> String {
        url::form_urlencoded::parse(self.uri.query().unwrap_or_default().as_bytes())
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default()
    }
    fn room(&self) -> Result<String, u16> {
        let key = self.arg("room");
        if key.is_empty() {
            return Ok(key);
        }
        let room = if key.starts_with('#') {
            key
        } else {
            format!("#{key}")
        };
        if !valid_room(&room) {
            return Err(400);
        }
        Ok(room_key(&room))
    }
}

pub(super) fn response(status: u16, kind: &'static str, body: impl Into<Body>) -> Response {
    let mut out = Response::new(body.into());
    *out.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    if !kind.is_empty() {
        out.headers_mut()
            .insert("content-type", HeaderValue::from_static(kind));
    }
    out
}
pub(super) fn empty(status: u16) -> Response {
    response(status, "", Body::empty())
}
pub(super) fn json_response(status: u16, body: impl Into<Body>) -> Response {
    response(status, "application/json", body)
}
fn plain(status: u16, body: impl Into<Body>) -> Response {
    response(status, "text/plain; charset=utf-8", body)
}
type Reply = Result<Response, u16>;

enum Upload {
    Read(Input),
    Respond(Response),
}

pub(super) async fn serve(
    dispatch: Dispatch,
    req: Request<Incoming>,
) -> Result<Response, Infallible> {
    let (parts, body) = req.into_parts();
    let mut input = Input {
        uri: parts.uri,
        method: parts.method,
        headers: parts.headers,
        body: Vec::new(),
        read_error: None,
    };
    if input.method == Method::POST {
        // Do not solicit a body (including 100 Continue) for rejected requests.
        // The owner checks again after the read in case a credential was revoked.
        let d = dispatch.clone();
        input = match dispatch
            .call(move |s| {
                if s.accepts_upload(&input) {
                    Upload::Read(input)
                } else {
                    Upload::Respond(s.respond(input, d))
                }
            })
            .await
        {
            Some(Upload::Read(input)) => input,
            Some(Upload::Respond(out)) => return Ok(out),
            None => return Ok(empty(503)),
        };
        // Up to 16 independently sealed 4 KiB payloads with base64 and routing data.
        let limit = if input.uri.path() == "/v1/conversation" {
            131072
        } else {
            65536
        };
        match time::timeout(Duration::from_secs(5), to_bytes(Body::new(body), limit)).await {
            Ok(Ok(bytes)) => input.body = bytes.to_vec(),
            Ok(Err(_)) => input.read_error = Some(413),
            Err(_) => input.read_error = Some(400),
        }
    }
    let d = dispatch.clone();
    let mut out = dispatch
        .call(move |s| s.respond(input, d))
        .await
        .unwrap_or_else(|| empty(503));
    if let Some(pending) = out.extensions_mut().remove::<std::sync::Arc<Poll>>()
        && let Some(poll) = std::sync::Arc::into_inner(pending)
    {
        out = poll.wait_for_update(&dispatch, out).await;
    }
    Ok(out)
}

impl Server {
    fn accepts_upload(&self, r: &Input) -> bool {
        if r.origin_forbidden() {
            return false;
        }
        if r.notice_producer() {
            // The job identifier used to verify a notice is in its body.
            return true;
        }
        let Some(caller) = self.authorize(r.get("authorization")) else {
            return false;
        };
        match r.uri.path() {
            "/mcp" | "/v1/cards" | "/v1/conversation" | "/v1/hook" | "/v1/reviews"
            | "/v1/notices" => true,
            "/v1/release" => caller.machine.is_empty(),
            _ => false,
        }
    }

    fn respond(&mut self, r: Input, d: Dispatch) -> Response {
        let path = r.uri.path();
        if path == "/healthz" {
            return if r.method == Method::GET {
                plain(200, "ok")
            } else {
                method_error("GET")
            };
        }
        let auth = r.get("authorization");
        let producer = r.notice_producer();
        let caller = if producer {
            Caller {
                machine: String::new(),
                issuer: String::new(),
                limit: Default::default(),
            }
        } else if let Some(c) = self.authorize(auth) {
            self.record_use(&c);
            c
        } else {
            self.refused(
                path,
                401,
                if auth.strip_prefix("Bearer ").is_some_and(|v| !v.is_empty()) {
                    "unknown"
                } else {
                    "none"
                },
            );
            return empty(401);
        };
        self.scope(&caller);
        let mut out = self.route(&r, d, &caller, producer).unwrap_or_else(empty);
        let status = out.status().as_u16();
        if producer && status == 403 {
            self.refused(path, 403, "notice")
        } else {
            self.finish(&caller, path, status);
        }
        if matches!(
            path,
            "/v1/cards" | "/v1/conversation" | "/v1/notices" | "/v1/reviews"
        ) || (path == "/mcp" && r.headers.contains_key("x-mairc-review"))
        {
            out.headers_mut()
                .insert("cache-control", HeaderValue::from_static("no-store"));
        }
        out
    }

    fn route(&mut self, r: &Input, d: Dispatch, c: &Caller, producer: bool) -> Reply {
        let path = r.uri.path();
        if !c.machine.is_empty() && matches!(path, "/v1/reload" | "/v1/release" | "/v1/tail") {
            return Err(403);
        }
        let method = match path {
            "/v1/watch" | "/v1/status" | "/v1/tail" => "GET",
            "/mcp" | "/v1/cards" | "/v1/conversation" | "/v1/hook" | "/v1/reload"
            | "/v1/release" | "/v1/notices" | "/v1/reviews" => "POST",
            _ => return Err(404),
        };
        if r.method.as_str() != method {
            return Ok(method_error(method));
        }
        if r.origin_forbidden() {
            return Err(403);
        }
        if let Some(code) = r.read_error {
            return Err(code);
        }
        match path {
            "/mcp" => self.rpc(r, d, c),
            "/v1/cards" => {
                let reply =
                    crate::keys::cards::dispatch(&mut self.hub, &c.machine, &c.limit, &r.body)?;
                Ok(json_response(200, go_json(&reply)))
            }
            "/v1/conversation" => {
                if r.headers.get_all("mcp-session-id").iter().count() != 1 {
                    return Err(400);
                }
                let reply =
                    self.seats
                        .conversation(&mut self.hub, c, r.get("mcp-session-id"), &r.body)?;
                self.wake();
                Ok(json_response(200, go_json(&reply)))
            }
            "/v1/hook" => {
                let (code, body) = self.seats.hook(&mut self.hub, &c.machine, &r.body);
                if code == 200 {
                    Ok(plain(code, body))
                } else {
                    Err(code)
                }
            }
            "/v1/status" => self.status(r, c),
            "/v1/watch" => {
                let id = r.get("mcp-session-id");
                if id.is_empty() {
                    return Err(400);
                }
                let Some(conn) = self
                    .seats
                    .connections
                    .get_mut(id)
                    .filter(|s| s.permitted(c, self.hub.now))
                else {
                    return Err(404);
                };
                conn.watchers += 1;
                Ok(streams::watch(d, id.to_owned()))
            }
            "/v1/tail" => {
                let room = r.room()?;
                let since = r.arg("since_ms");
                let age = if since.is_empty() {
                    0
                } else {
                    since
                        .parse::<i64>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or(400u16)?
                        .min(366 * 86_400_000)
                };
                streams::tail(self, d, room, age)
            }
            "/v1/reload" => {
                let settings = match config::load(&self.paths.config) {
                    Ok(settings) => settings,
                    Err(e) => {
                        self.log(&format!("reload failed: {e}"));
                        return Ok(plain(400, e));
                    }
                };
                // Settings take effect even when refreshing credentials fails.
                self.hub.reload(settings);
                self.log("reload");
                if let Err(e) = self.refresh() {
                    self.log(&format!("reload failed: tokens: {e}"));
                    return Ok(plain(400, e));
                }
                Err(204)
            }
            "/v1/release" => Err(self.seats.release(&mut self.hub, &r.body)),
            "/v1/notices" => self.notices(r, c, producer, d),
            "/v1/reviews" => self.reviews(r, c),
            _ => Err(404),
        }
    }

    fn status(&mut self, r: &Input, c: &Caller) -> Reply {
        let show = r.arg("who") == "1";
        if show && !c.machine.is_empty() {
            return Err(403);
        }
        let room = r.room()?;
        let (mut names, mut more) = self.hub.who("").map_err(|_| 500u16)?;
        let mut output = json!({"version":VERSION,"uptime_s":(self.hub.now-self.start)/1000,"agents":names.len(),
            "sessions":self.seats.connections.len(),"who_calls":self.who_calls});
        if show {
            let prefix = if room.is_empty() {
                String::new()
            } else {
                format!("#{room}")
            };
            if !room.is_empty() && room != "all" {
                (names, more) = self.hub.who(&prefix).map_err(|_| 500u16)?;
            }
            if !names.is_empty() {
                output["who"] = Value::Array(
                    names
                        .into_iter()
                        .map(|n| {
                            let mut o = json!({"name":n.name});
                            if !n.doing.is_empty() {
                                o["doing"] = n.doing.into();
                            }
                            if n.age / 1000 != 0 {
                                o["age_s"] = (n.age / 1000).into();
                            }
                            o
                        })
                        .collect(),
                );
            }
            if more != 0 {
                output["who_more"] = more.into();
            }
            let t = self.hub.topic("", &prefix).map_err(|_| 500u16)?;
            if !t.text.is_empty() {
                let mut item = json!({"setter":t.setter});
                if !t.machine.is_empty() {
                    item["machine"] = t.machine.into();
                }
                item["text"] = t.text.into();
                output["topic"] = item;
            }
        }
        Ok(json_response(200, go_json(&output)))
    }

    fn rpc(&mut self, r: &Input, d: Dispatch, c: &Caller) -> Reply {
        let modern = mcp::inspect(&r.body);
        if let Some((version, method, name)) = &modern
            && (r.get("mcp-protocol-version") != version
                || r.get("mcp-method") != method
                || (matches!(
                    method.as_str(),
                    "tools/call" | "events/poll" | "events/stream"
                ) && r.get("mcp-name") != name))
        {
            return Ok(json_response(400, mcp::header_mismatch(&r.body)));
        }
        let raw: Value = serde_json::from_slice(&r.body).unwrap_or_default();
        let initialize = modern.is_none() && raw["method"] == "initialize" && !raw["id"].is_null();
        let sid = r.get("mcp-session-id");
        let mut capability = None;
        let (id, mut session) = if initialize && r.headers.contains_key("x-mairc-conversation") {
            if r.get("x-mairc-conversation") != "1" || r.headers.contains_key("origin") {
                return Err(400);
            }
            let (id, hub) = self.seats.provisional(&mut self.hub, c)?;
            capability = Some(hub);
            (id, Session::default())
        } else if initialize || (sid.is_empty() && modern.is_some()) {
            if !c.machine.is_empty() && host_of(r.get("x-mairc-seat")) != c.machine {
                return Err(403);
            }
            let (id, s) = self
                .seats
                .attach(&mut self.hub, &r.headers, &c.machine, initialize)
                .map_err(|_| 500u16)?;
            (if initialize { id } else { String::new() }, s)
        } else {
            if sid.is_empty() {
                return Err(400);
            }
            let Some(conn) = self
                .seats
                .connections
                .get_mut(sid)
                .filter(|x| x.permitted(c, self.hub.now))
            else {
                return Err(404);
            };
            if conn.provisional()
                && !matches!(
                    raw["method"].as_str(),
                    Some("notifications/initialized" | "ping" | "tools/list" | "server/discover")
                )
            {
                return Err(409);
            }
            conn.touch(self.hub.now);
            (sid.to_owned(), conn.session.clone())
        };
        session.limit = c.limit.clone();
        if modern.is_some() && !id.is_empty() {
            session.send_scope = if let Some(agent) = session.agent_id() {
                digest(&format!("conversation-send:{agent}"))
            } else {
                digest(&format!("send:{id}:{}", session.name.to_ascii_lowercase()))
            };
        }
        if modern
            .as_ref()
            .is_some_and(|(_, method, _)| method == "events/stream")
        {
            return streams::events(self, d, &r.headers, &r.body, c, session);
        }
        session.held_by_other = self
            .seats
            .connections
            .iter()
            .filter(|(key, x)| **key != id && x.live(self.hub.now) && !x.session.name.is_empty())
            .map(|(_, x)| x.session.name.to_ascii_lowercase())
            .collect();
        if modern.is_some() && r.headers.contains_key("x-mairc-review") {
            if session.agent_id().is_some() {
                return Err(403);
            }
            session.review_supplied = true;
            if let Some(key) = self.review_key(r, c) {
                session.review_key = key.into();
                session.issuer = c.issuer.clone();
            }
        }
        let before = session.name.clone();
        self.hub.chat.rebound_name = None;
        let mcp::Reply { status, body, .. } =
            self.protocol.handle(&mut self.hub, &mut session, &r.body);
        // A room update can fail after the name transaction has committed.
        // Never keep operating as the previous name after such a partial failure.
        if session.agent_id().is_some() && raw["params"]["name"] == "irc_name" {
            let Ok(current) = self.hub.name_for_seat(&session.seat) else {
                self.seats.connections.remove(&id);
                return Err(500);
            };
            session.name = if current.starts_with('!') {
                String::new()
            } else {
                current
            };
        }
        // The store knows whether an assignment committed, even if a later
        // part of the tool failed or the client used a one-shot request.
        let rebound = self.hub.chat.rebound_name.take();
        if let Some(name) = &rebound {
            self.seats.detach_holders(name);
        }
        if !id.is_empty() && (session.name != before || rebound.is_some()) {
            self.seats.name_changed(&mut self.hub, &id, &session.name);
        }
        if raw["method"] == "tools/call" {
            match raw["params"]["name"].as_str() {
                Some("irc_name") => self.seats.note_claim(&self.hub, &id),
                Some("irc_send") => {
                    self.wake();
                    if self.hub.federation_enabled && self.hub.charged {
                        d.federation_changed.notify_one();
                    }
                }
                Some("irc_who") => self.who_calls += 1,
                _ => (),
            }
        }
        let mut out = if body.is_empty() {
            empty(202)
        } else {
            json_response(status, body)
        };
        if let Some(hub) = capability {
            out.headers_mut()
                .insert("x-mairc-conversation", HeaderValue::from_static("1"));
            out.headers_mut()
                .insert("x-mairc-hub", hub.parse().map_err(|_| 500u16)?);
        }
        if initialize {
            out.headers_mut()
                .insert("mcp-session-id", id.parse().map_err(|_| 500u16)?);
            if !session.seat.is_empty() {
                out.headers_mut()
                    .insert("x-mairc-seat", session.seat.parse().map_err(|_| 500u16)?);
            }
        }
        Ok(out)
    }

    fn review_key<'a>(&self, r: &'a Input, c: &Caller) -> Option<&'a str> {
        let key = r.get("x-mairc-review");
        let bearer = r.get("authorization").strip_prefix("Bearer ")?;
        (!r.headers.contains_key("origin")
            && r.headers.get_all("authorization").iter().count() == 1
            && r.headers.get_all("x-mairc-review").iter().count() == 1
            && coord::notice_key(key)
            && key != bearer
            && self.hub.review_allowed(&c.issuer, ""))
        .then_some(key)
    }

    fn bound(&self, r: &Input, c: &Caller) -> Result<&Session, u16> {
        let id = r.get("mcp-session-id");
        let conn = self.seats.connections.get(id).ok_or(403u16)?;
        let s = &conn.session;
        if !conn.permitted(c, self.hub.now)
            || s.agent_id().is_some()
            || s.acting
            || s.name.is_empty()
            || s.seat.is_empty()
        {
            return Err(403);
        }
        Ok(s)
    }

    fn reviews(&mut self, r: &Input, c: &Caller) -> Reply {
        let key = self.review_key(r, c).ok_or(403u16)?;
        let input = coord::parse_review(&r.body).ok_or(400u16)?;
        if input.text.chars().count() as i64 > self.hub.settings.max_private_len {
            return Err(400);
        }
        let mut cmd = coord::ReviewCommand {
            action: input.action,
            owner: coord::review_owner(key),
            issuer: c.issuer.clone(),
            id: input.id,
            to: input.to,
            text: input.text,
            state: input.state,
            op: input.op,
            ttl: input.ttl,
            revision: input.revision,
            now: self.hub.now,
            ..Default::default()
        };
        if cmd.action == "bind" {
            if r.headers.get_all("mcp-session-id").iter().count() != 1 {
                return Err(403);
            }
            let s = self.bound(r, c)?;
            cmd.name = s.name.clone();
            cmd.seat = s.seat.clone();
        }
        if cmd.action == "request" && !self.hub.review_allowed(&c.issuer, &cmd.to) {
            return Err(403);
        }
        let page = self
            .hub
            .apply_review(&cmd, coord::Allow::Policy)
            .map_err(|e| e.status())?;
        Ok(json_response(200, page.to_go_json() + "\n"))
    }

    fn notices(&mut self, r: &Input, c: &Caller, producer: bool, d: Dispatch) -> Reply {
        let input = coord::NoticeInput::parse(&r.body).ok_or(400u16)?;
        let mut cmd = input.notice_command(self.hub.now);
        let auth = r.get("authorization");
        if producer {
            let grant = auth.strip_prefix("Notice ").ok_or(403u16)?;
            if !coord::notice_key(grant) || !matches!(cmd.action.as_str(), "report" | "status") {
                return Err(403);
            }
            cmd.grant = coord::notice_digest(grant);
            cmd.issuer = self.hub.notice_issuer(&cmd.grant).map_err(|e| e.status())?;
            if !self.hub.notice_issuer_allowed(&cmd.issuer) {
                return Err(404);
            }
        } else {
            cmd.issuer = c.issuer.clone();
            if !self.hub.notice_issuer_allowed(&cmd.issuer) {
                return Err(403);
            }
            if cmd.action == "check" {
                return Ok(json_response(200, r#"{"items":[],"cursor":0,"notices":1}"#));
            }
            let key = r.get("x-mairc-inbox");
            if !coord::notice_key(key) || matches!(cmd.action.as_str(), "report" | "status") {
                return Err(403);
            }
            cmd.owner = coord::inbox_owner(key);
            if matches!(cmd.action.as_str(), "register" | "resume") {
                let bearer = auth.strip_prefix("Bearer ").ok_or(403u16)?;
                if key == input.grant || key == bearer || input.grant == bearer {
                    return Err(403);
                }
                let s = self.bound(r, c)?;
                cmd.name = s.name.clone();
                cmd.seat = s.seat.clone();
                cmd.grant = digest(&input.grant);
                cmd.origin = coord::notice_origin(r.get("mcp-session-id"));
                cmd.deadline = self.hub.now + input.ttl * 1000;
            }
        }
        let permit = if input.wait_ms > 0 {
            Some(d.waiters.clone().try_acquire_owned().map_err(|_| 429u16)?)
        } else {
            None
        };
        let changes = self.changes.subscribe();
        let page = self.hub.apply_notice(&cmd).map_err(|e| e.status())?;
        if matches!(cmd.action.as_str(), "report" | "revoke") {
            self.wake()
        }
        let mut out = json_response(200, page.to_go_json() + "\n");
        if let Some(permit) = permit
            && !page.gap
            && page.items.is_empty()
        {
            let pending = Poll {
                changes,
                cmd,
                _slot: permit,
                wait: Duration::from_millis(input.wait_ms as u64),
            };
            out.extensions_mut().insert(std::sync::Arc::new(pending));
        }
        Ok(out)
    }
}

struct Poll {
    changes: tokio::sync::watch::Receiver<()>,
    cmd: coord::NoticeCommand,
    _slot: tokio::sync::OwnedSemaphorePermit,
    wait: Duration,
}

impl Poll {
    async fn wait_for_update(mut self, d: &Dispatch, mut out: Response) -> Response {
        let deadline = time::Instant::now() + self.wait;
        loop {
            tokio::select! {
                _=d.stop.cancelled()=>break,
                _=time::sleep_until(deadline)=>break,
                change=self.changes.changed()=>if change.is_err(){break}
            }
            let mut cmd = self.cmd.clone();
            let result = d
                .call(move |s| {
                    if !s.hub.notice_issuer_allowed(&cmd.issuer) {
                        return Err(404u16);
                    }
                    cmd.now = s.hub.now;
                    s.hub.apply_notice(&cmd).map_err(|e| e.status())
                })
                .await;
            match result {
                Some(Ok(page)) => {
                    out = json_response(200, page.to_go_json() + "\n");
                    if page.gap || !page.items.is_empty() {
                        break;
                    }
                }
                Some(Err(status)) => {
                    out = empty(status);
                    break;
                }
                None => {
                    out = empty(503);
                    break;
                }
            }
        }
        out.headers_mut()
            .insert("cache-control", HeaderValue::from_static("no-store"));
        out
    }
}

fn method_error(allowed: &'static str) -> Response {
    let mut out = empty(405);
    out.headers_mut()
        .insert("allow", HeaderValue::from_static(allowed));
    out
}

pub(super) fn go_json(value: &Value) -> String {
    value
        .to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}
