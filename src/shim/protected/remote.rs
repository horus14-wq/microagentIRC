//! Protect a qualified destination using the local vault and the current pair.

use super::{INVALID, Result, Route, UNAVAILABLE, call};
use crate::{
    federation::protected::{Route as PairRoute, address},
    keys::{
        Credential,
        wire::{Purpose, canonical},
    },
};
use serde_json::{Value, json};
use std::sync::Arc;

/// Resolve one route and seal once. Neither RPC carries the plaintext.
pub(super) async fn send(
    route: &Route,
    credential: Arc<Credential>,
    target: String,
    text: String,
) -> Result<Value> {
    let (recipient, alias) = address(&target).ok_or(INVALID)?;
    let pins = std::env::var("MAIRC_PROTECTED_PAIRS").map_err(|_| UNAVAILABLE)?;
    let (expected_pair, expected_conversation) = pin(&pins, alias).ok_or(UNAVAILABLE)?;
    let result = call(route, json!({"action":"remote_route","target":target})).await?;
    if result["version"] != 2 {
        return Err(UNAVAILABLE);
    }
    let pair: PairRoute =
        serde_json::from_value(result["route"].clone()).map_err(|_| UNAVAILABLE)?;
    if pair.pair != expected_pair || pair.conversation != expected_conversation {
        return Err(UNAVAILABLE);
    }
    let conversation = pair.conversation.clone();
    let recipient = recipient.to_owned();
    let envelope = tokio::task::spawn_blocking(move || {
        credential.seal(&conversation, &recipient, Purpose::Private, &text)
    })
    .await
    .map_err(|_| UNAVAILABLE)?
    .map_err(|_| UNAVAILABLE)?;
    let result = call(
        route,
        json!({"action":"remote_send","target":target,"route":pair,"envelope":envelope}),
    )
    .await?;
    if result["outcome"] != "queued" {
        return Err(UNAVAILABLE);
    }
    Ok(result)
}

struct Pin<'a> {
    alias: &'a str,
    pair: &'a str,
    conversation: &'a str,
}

fn parse_pins(pins: &str) -> Option<Vec<Pin<'_>>> {
    if pins.len() > 32 * 91 {
        return None;
    }
    let mut entries = Vec::new();
    let mut aliases = std::collections::HashSet::new();
    for entry in pins.split(',') {
        let (label, ids) = entry.split_once('=')?;
        let (pair, conversation) = ids.split_once(':')?;
        address(&format!("Agent@{label}"))?;
        if !aliases.insert(label.to_ascii_lowercase())
            || aliases.len() > 32
            || !canonical(pair, 16)
            || !canonical(conversation, 16)
        {
            return None;
        }
        entries.push(Pin {
            alias: label,
            pair,
            conversation,
        });
    }
    Some(entries)
}

fn pin<'a>(pins: &'a str, alias: &str) -> Option<(&'a str, &'a str)> {
    let entry = parse_pins(pins)?
        .into_iter()
        .find(|p| p.alias.eq_ignore_ascii_case(alias))?;
    Some((entry.pair, entry.conversation))
}

/// Attribute an opened envelope using only its verified namespace and local pins.
/// A missing or ambiguous return route must never look like a local sender.
pub(super) fn sender_label(sender: &str, source: &str, pins: Option<&str>) -> String {
    if let Some(entries) = pins.and_then(parse_pins) {
        let mut matches = entries.iter().filter(|p| p.conversation == source);
        if let (Some(entry), None) = (matches.next(), matches.next()) {
            return format!("{sender} [pair {}]", entry.alias);
        }
    }
    format!("{sender} [remote {source}]")
}

/// Run the protected stdio adapter over the enrolled Tor machine link.
pub(in crate::shim) async fn spoke_stdio(home: &std::path::Path, installed: Option<String>) -> i32 {
    use crate::shim::{Shim, ShimOptions, shim_client};
    use std::time::Duration;

    let Ok(client) = shim_client(true) else {
        return 2;
    };
    let options = ShimOptions {
        installed,
        required: true,
        base_url: String::new(),
        token: String::new(),
        review_key: String::new(),
        seat: String::new(),
        agent_pid: 0,
        session: String::new(),
        start_daemon: None,
        read_token: None,
        startup_wait: Duration::ZERO,
    };
    let mut shim = Shim::new(options, client.clone(), client, tokio::io::stdout());
    let _ = forward(&mut shim, home, tokio::io::stdin()).await;
    0
}

async fn forward<R, W>(
    shim: &mut crate::shim::Shim<W>,
    home: &std::path::Path,
    input: R,
) -> std::io::Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    use crate::shim::{OWN_INIT, probe_line, write_bytes};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::BufReader;

    let seat = hex::encode(rand::random::<[u8; 16]>());
    let expired = Arc::new(AtomicBool::new(false));
    let mut input = BufReader::new(input);
    let route = |session: &str| {
        Route::spoke(
            home.to_owned(),
            seat.clone(),
            session.to_owned(),
            expired.clone(),
        )
    };
    let result = async {
        while let Some(line) = crate::spoke::bounded_line(&mut input, 16 * 1024).await? {
            let probe = probe_line(&line);
            if !crate::mcp::json::valid_call(&line) {
                shim.conversation_error(probe.id_bytes(), INVALID).await;
                continue;
            }
            let Ok(body) = serde_json::from_slice::<Value>(&line) else {
                shim.conversation_error(probe.id_bytes(), INVALID).await;
                continue;
            };
            let init = probe.method == "initialize";
            let live = match shim
                .managed
                .as_ref()
                .and_then(|managed| managed.credential.clone())
            {
                Some(credential) => tokio::task::spawn_blocking(move || credential.is_live())
                    .await
                    .unwrap_or(false),
                None => true,
            };
            if init || !live || expired.load(Ordering::Relaxed) || shim.session_id.is_empty() {
                if init {
                    shim.init_line = line.clone();
                }
                if !shim.session_id.is_empty() {
                    let previous = std::mem::take(&mut shim.session_id);
                    let _ = route(&previous).call(json!({"op":"detach"})).await;
                }
                if let Some(managed) = shim.managed.as_mut() {
                    managed.reset();
                }
                let raw = if shim.init_line.is_empty() {
                    OWN_INIT.as_bytes()
                } else {
                    &shim.init_line
                };
                let requested =
                    serde_json::from_slice::<Value>(raw).map_err(std::io::Error::other)?;
                let Ok(mut response) = route("")
                    .spoke_frame(json!({"op":"initialize","rpc":requested}))
                    .await
                else {
                    shim.conversation_error(probe.id_bytes(), UNAVAILABLE).await;
                    continue;
                };
                let sid = response["session"].as_str();
                let conversation = response["conversation"].as_str();
                if let (Some(sid), Some(conversation), Some(managed)) =
                    (sid, conversation, shim.managed.as_mut())
                    && canonical(sid, 16)
                    && canonical(conversation, 16)
                    && (managed.hub.is_empty() || managed.hub == conversation)
                {
                    shim.session_id = sid.into();
                    managed.hub = conversation.into();
                    expired.store(false, Ordering::Relaxed);
                }
                if init
                    && !response["body"].is_null()
                    && (!shim.session_id.is_empty() || response["body"].get("error").is_some())
                {
                    super::mark_protected(&mut response["body"]);
                    let mut wire = serde_json::to_vec(&response["body"].take())
                        .map_err(std::io::Error::other)?;
                    wire.push(b'\n');
                    write_bytes(shim.out.clone(), &wire).await;
                    continue;
                }
                if shim.session_id.is_empty() {
                    shim.conversation_error(probe.id_bytes(), UNAVAILABLE).await;
                    continue;
                }
            }
            let active = route(&shim.session_id);
            if !matches!(
                probe.method.as_str(),
                "notifications/initialized"
                    | "notifications/cancelled"
                    | "ping"
                    | "tools/list"
                    | "server/discover"
            ) {
                let Some(managed) = shim.managed.as_mut() else {
                    shim.conversation_error(probe.id_bytes(), UNAVAILABLE).await;
                    continue;
                };
                if let Err(message) = managed
                    .attach(
                        route(&shim.session_id),
                        shim.options.installed.as_deref(),
                        true,
                    )
                    .await
                {
                    shim.conversation_error(probe.id_bytes(), message).await;
                    continue;
                }
                if shim.protected_on_route(&line, &probe, &active).await {
                    continue;
                }
            }
            match active.spoke_frame(json!({"op":"mcp","rpc":body})).await {
                Ok(response) if !response["body"].is_null() => {
                    let mut bytes =
                        serde_json::to_vec(&response["body"]).map_err(std::io::Error::other)?;
                    bytes.push(b'\n');
                    write_bytes(shim.out.clone(), &bytes).await;
                }
                Ok(_) => (),
                Err(_) => shim.conversation_error(probe.id_bytes(), UNAVAILABLE).await,
            }
        }
        Ok(())
    }
    .await;
    if !shim.session_id.is_empty() {
        let _ = route(&shim.session_id).call(json!({"op":"detach"})).await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{pin, sender_label};

    #[test]
    fn a_remote_sender_never_renders_as_a_bare_local_name() {
        let mail: serde_json::Value =
            serde_json::from_str(include_str!("../../../testdata/vectors/private-v1.json"))
                .unwrap();
        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../../../testdata/vectors/federation/protected-read-v2.json"
        ))
        .unwrap();
        let source = mail["envelope"]["header"]["source_hub"].as_str().unwrap();
        let sender = mail["sender"]["binding"]["name"].as_str().unwrap();
        for case in cases["cases"].as_array().unwrap() {
            let label = sender_label(sender, source, case["pins"].as_str());
            assert_eq!(label, case["sender"].as_str().unwrap());
            assert!(!crate::names::valid(&label));
            assert!(!label.contains('@'));
        }
    }

    #[test]
    fn qualified_send_requires_one_unambiguous_local_pair_pin() {
        let pair = "ab".repeat(16);
        let conversation = "cd".repeat(16);
        let entry = format!("east={pair}:{conversation}");
        assert_eq!(
            pin(&entry, "East"),
            Some((pair.as_str(), conversation.as_str()))
        );
        assert!(pin(&entry, "west").is_none());
        assert!(pin(&format!("{entry},East={pair}:{conversation}"), "east").is_none());
        assert!(pin(&format!("east={pair}:changed"), "east").is_none());
        assert!(pin(&format!("{entry},invalid"), "east").is_none());
    }
}
