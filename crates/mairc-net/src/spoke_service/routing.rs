//! Resolve joined hub aliases locally without exporting any directory to the network.

use super::*;
use std::path::PathBuf;

const LIMIT: usize = 8;
const DEFAULT: &str = "default";

fn alias(name: &str) -> bool {
    (1..=48).contains(&name.len())
        && name.as_bytes()[0].is_ascii_alphabetic()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn profile(home: &Path, name: &str) -> Outcome<PathBuf> {
    if !alias(name) {
        return Err(HUB);
    }
    Ok(if name == DEFAULT {
        home.join("spoke-profile")
    } else {
        home.join(format!("spoke-profile-{name}"))
    })
}

fn buffer_ms(home: &Path) -> Outcome<u64> {
    let Some(bytes) = local::read_config(home)? else {
        return Ok(30_000);
    };
    let config: Value = serde_json::from_slice(&bytes).map_err(|_| LOCAL)?;
    match config.as_object().ok_or(LOCAL)?.get("spoke_buffer_ms") {
        None => Ok(30_000),
        Some(ms) => ms
            .as_u64()
            .filter(|n| (1_000..=30_000).contains(n))
            .ok_or(LOCAL),
    }
}

/// Bound the lifetime of all links to the supervisor's local task set.
pub(super) struct Router {
    home: PathBuf,
    links: RefCell<HashMap<String, Shared>>,
    buffer_ms: u64,
}

impl Router {
    /// Attach already approved profiles and defer incomplete enrollments until first use.
    pub(super) fn open(home: &Path) -> Outcome<Rc<Self>> {
        let router = Rc::new(Self {
            home: home.to_owned(),
            links: RefCell::new(HashMap::new()),
            buffer_ms: buffer_ms(home)?,
        });
        let _ = router.link(DEFAULT);
        for entry in std::fs::read_dir(home).map_err(|_| LOCAL)? {
            let entry = entry.map_err(|_| LOCAL)?;
            if let Some(name) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.strip_prefix("spoke-profile-"))
            {
                let _ = router.link(name);
            }
        }
        if router.links.borrow().is_empty() {
            return Err(HUB);
        }
        Ok(router)
    }

    fn link(&self, name: &str) -> Outcome<Shared> {
        let mut links = self.links.borrow_mut();
        if let Some(link) = links.get(name) {
            return Ok(link.clone());
        }
        if links.len() >= LIMIT {
            return Err(HUB);
        }
        let profile = profile(&self.home, name)?;
        let (_, _, hub) = crate::join::route(&profile).map_err(|_| HUB)?;
        if links.values().any(|s| s.borrow().hub == hub) {
            return Err(HUB);
        }
        let state = State::new(hub);
        state.borrow_mut().buffer_ms = self.buffer_ms;
        links.insert(name.to_owned(), state.clone());
        let home = self.home.clone();
        let link = state.clone();
        tokio::task::spawn_local(async move {
            tokio::select! {
                _=link::maintain(link.clone(), &home, &profile)=>{},
                _=link::prefetch(link.clone())=>{},
            }
            link.borrow_mut().reset(HUB);
        });
        Ok(state)
    }

    /// Release the matching output reservation after a failed local socket write.
    pub(super) fn failed(&self, secret: &str) -> bool {
        self.links
            .borrow()
            .values()
            .any(|s| s.borrow_mut().report(secret, false, Instant::now()).is_ok())
    }

    /// Select the issuing grant unless a room operation explicitly names another grant.
    pub(super) async fn dispatch(&self, mut input: Value) -> Outcome<Value> {
        let selected = match input.get("hub") {
            None => DEFAULT.to_owned(),
            Some(name) => name.as_str().filter(|s| alias(s)).ok_or(HUB)?.to_owned(),
        };
        let source = self.link(&selected)?;
        let dest = destination(&mut input, &selected)?;
        if dest == selected {
            return local::request(&source, input).await;
        }

        let peer = self.link(&dest)?;
        let body = input["body"].take();
        let seat = input["seat"].as_str().ok_or(LOCAL)?;
        let original = input["session"].as_str().ok_or(LOCAL)?;
        let target = &peer;
        let mut output = with_delegation(&source, target, seat, original, |session| async move {
            link::mcp_locked(target, seat, &session, body).await
        })
        .await?;
        // A qualified room call must never rebind the issuing shim to the other session.
        output["session"] = original.into();
        Ok(output)
    }
}

async fn with_delegation<F: Future<Output = Outcome<Value>>>(
    source: &Shared,
    peer: &Shared,
    seat: &str,
    token: &str,
    call: impl FnOnce(String) -> F,
) -> Outcome<Value> {
    let expected = delegated_session(source, peer, seat, token, Instant::now())?;
    // A->B and B->A must acquire their seat gates in the same order. Local
    // requests take a single gate and do not recursively enter the router.
    let (first, second) = match source.borrow().hub.cmp(&peer.borrow().hub) {
        std::cmp::Ordering::Less => (source, peer),
        std::cmp::Ordering::Greater => (peer, source),
        std::cmp::Ordering::Equal => return Err(HUB),
    };
    let first = first.borrow_mut().gate(seat)?;
    let second = second.borrow_mut().gate(seat)?;
    let _first = first.lock().await;
    let _second = second.lock().await;
    // A close, transfer or expiry may have happened while either gate was
    // busy. Never substitute a new destination session for the one selected.
    let current = delegated_session(source, peer, seat, token, Instant::now())?;
    if current != expected {
        return Err(HUB);
    }
    call(current).await.map_err(|_| HUB)
}

fn delegated_session(
    source: &Shared,
    peer: &Shared,
    seat: &str,
    token: &str,
    now: Instant,
) -> Outcome<String> {
    let a = source.borrow();
    let b = peer.borrow();
    let sender = a.seats.get(seat).ok_or(HUB)?;
    let remote = b.seats.get(seat).ok_or(HUB)?;
    if a.status != "ready"
        || b.status != "ready"
        || sender.session != token
        || sender.until <= now
        || remote.until <= now
        || !sender.key.same_sender(&remote.key)
    {
        return Err(HUB);
    }
    Ok(remote.session.clone())
}

fn destination(input: &mut Value, selected: &str) -> Outcome<String> {
    if input["op"] != "mcp"
        || input.pointer("/body/method").and_then(Value::as_str) != Some("tools/call")
    {
        return Ok(selected.into());
    }
    let field = match input.pointer("/body/params/name").and_then(Value::as_str) {
        Some("irc_send") => "to",
        Some("irc_who") => "prefix",
        Some("irc_name") => "rooms",
        _ => return Ok(selected.into()),
    };
    let Some(value) = input
        .pointer_mut("/body/params/arguments")
        .and_then(|args| args.get_mut(field))
    else {
        return Ok(selected.into());
    };
    let Some(text) = value.as_str() else {
        return Ok(selected.into());
    };
    if !text.trim_start().starts_with('#') || !text.contains('@') {
        // Qualified agent DMs are always resolved by the issuing hub.
        return Ok(selected.into());
    }
    let mut rooms = Vec::new();
    let mut destination = selected;
    for room in text.split(',') {
        let room = room.trim();
        if let Some((bare, name)) = room.rsplit_once('@') {
            if !alias(name)
                || !bare.starts_with('#')
                || bare.contains('@')
                || (field == "rooms" && name != selected)
            {
                return Err(HUB);
            }
            destination = name;
            rooms.push(bare);
        } else {
            rooms.push(room);
        }
    }
    if rooms.len() > 1 && field != "rooms" {
        return Err(HUB);
    }
    let dest = destination.to_owned();
    *value = rooms.join(",").into();
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(tool: &str, args: Value) -> Value {
        json!({"op":"mcp","body":{"method":"tools/call","params":{"name":tool,"arguments":args}}})
    }

    #[test]
    fn agent_destinations_stay_at_issuer_and_rooms_require_explicit_grants() {
        let mut dm = request("irc_send", json!({"to":"Bob@cat"}));
        let original = dm.clone();
        assert_eq!(destination(&mut dm, "frog").unwrap(), "frog");
        assert_eq!(dm, original);
        for (tool, field) in [("irc_send", "to"), ("irc_who", "prefix")] {
            let mut input = request(tool, json!({(field):"#work@cat"}));
            assert_eq!(destination(&mut input, "frog").unwrap(), "cat");
            assert_eq!(input["body"]["params"]["arguments"][field], "#work");
        }
        for invalid in ["#x@..", "#x@a@b", "#x@a,#y@b", "#x@/tmp"] {
            assert_eq!(
                destination(&mut request("irc_send", json!({"to":invalid})), "frog"),
                Err(HUB)
            );
        }
        let mut bind = request("irc_name", json!({"rooms":"#a@frog,#b"}));
        assert_eq!(destination(&mut bind, "frog").unwrap(), "frog");
        assert_eq!(bind["body"]["params"]["arguments"]["rooms"], "#a,#b");
        assert_eq!(
            destination(&mut request("irc_name", json!({"rooms":"#a@cat"})), "frog"),
            Err(HUB)
        );
    }

    #[test]
    fn qualified_room_rejects_forged_session_stale_seat_and_different_agent() {
        let now = Instant::now();
        let a = State::new("a".repeat(32));
        let b = State::new("b".repeat(32));
        let bind = |state: &Shared, name: &str, token: &str| {
            let key = Key::new(&state.borrow().hub, "seat", name).unwrap();
            let mut s = state.borrow_mut();
            s.status = "ready";
            s.seats.insert(
                "seat".into(),
                cache::Seat::new(key, token.into(), now + Duration::from_secs(1)),
            );
        };
        bind(&a, "Alice", "a");
        bind(&b, "Bob", "b");
        assert_eq!(delegated_session(&a, &b, "seat", "a", now), Err(HUB));
        bind(&b, "ALICE", "b");
        assert_eq!(delegated_session(&a, &b, "seat", "forged", now), Err(HUB));
        assert_eq!(delegated_session(&a, &b, "seat", "a", now).unwrap(), "b");
        assert_eq!(
            delegated_session(&a, &b, "seat", "a", now + Duration::from_secs(2)),
            Err(HUB)
        );
    }

    fn named(hub: char, session: &str) -> Shared {
        let hub = hub.to_string().repeat(32);
        let state = State::new(hub.clone());
        let key = Key::new(&hub, "seat", "Alice").unwrap();
        state.borrow_mut().status = "ready";
        state.borrow_mut().seats.insert(
            "seat".into(),
            cache::Seat::new(
                key,
                session.into(),
                Instant::now() + Duration::from_secs(30),
            ),
        );
        state
    }

    async fn assert_waiting<F: Future>(mut future: std::pin::Pin<&mut F>) {
        std::future::poll_fn(|cx| {
            assert!(future.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
    }

    #[tokio::test]
    async fn queued_room_call_rechecks_both_sessions_before_forwarding() {
        for change in ["closed", "expired", "replaced", "revoked"] {
            let source = named('b', "from");
            let peer = named('a', "to");
            let gate = peer.borrow_mut().gate("seat").unwrap();
            let guard = gate.lock().await;
            let mut queued =
                std::pin::pin!(with_delegation(&source, &peer, "seat", "from", |_| async {
                    panic!("stale call forwarded")
                },));
            assert_waiting(queued.as_mut()).await;
            match change {
                "closed" => {
                    source.borrow_mut().seats.clear();
                }
                "expired" => {
                    source.borrow_mut().seats.get_mut("seat").unwrap().until = Instant::now();
                }
                "replaced" => {
                    peer.borrow_mut().seats.get_mut("seat").unwrap().session = "replacement".into();
                }
                _ => source.borrow_mut().reset("revoked"),
            }
            drop(guard);
            assert_eq!(queued.await, Err(HUB));
        }
    }

    #[tokio::test]
    async fn opposite_room_routes_use_one_lock_order_and_release_on_cancel() {
        let a = named('a', "a");
        let b = named('b', "b");
        let gate = b.borrow_mut().gate("seat").unwrap();
        let hold = gate.lock().await;
        {
            let mut reverse = std::pin::pin!(with_delegation(&b, &a, "seat", "b", |_| async {
                panic!("cancelled call forwarded")
            },));
            assert_waiting(reverse.as_mut()).await;
            // Both directions first take a's gate, even though b is the issuer.
            assert!(a.borrow_mut().gate("seat").unwrap().try_lock().is_err());
        }
        let mut forward =
            std::pin::pin!(with_delegation(&a, &b, "seat", "a", |session| async move {
                Ok(json!(session))
            },));
        assert_waiting(forward.as_mut()).await;
        let mut reverse =
            std::pin::pin!(with_delegation(&b, &a, "seat", "b", |session| async move {
                Ok(json!(session))
            },));
        assert_waiting(reverse.as_mut()).await;
        drop(hold);
        let (one, two) = tokio::join!(forward, reverse);
        assert_eq!(one.unwrap(), "b");
        assert_eq!(two.unwrap(), "a");
    }

    #[test]
    fn local_buffer_setting_has_a_hard_ceiling() {
        let temp = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        let home = temp.path().to_path_buf();
        #[cfg(windows)]
        let home = {
            let home = temp.path().join("spoke");
            crate::windows_store::ensure_directory(&home).unwrap();
            home
        };
        assert_eq!(buffer_ms(&home), Ok(30000));
        for (n, result) in [(999, Err(LOCAL)), (1000, Ok(1000)), (30001, Err(LOCAL))] {
            let bytes = serde_json::to_vec(&json!({"spoke_buffer_ms":n})).unwrap();
            #[cfg(unix)]
            std::fs::write(home.join("config.json"), bytes).unwrap();
            #[cfg(windows)]
            crate::windows_store::replace(&home, "config.json", &bytes).unwrap();
            assert_eq!(buffer_ms(&home), result);
        }
    }
}
