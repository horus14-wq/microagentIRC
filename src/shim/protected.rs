//! Endpoint-only message protection. Dispatch private sends before any HTTP
//! request can contain their arguments. A successful output flush precedes
//! durable replay marking, then a session-scoped hub acknowledgment.

use super::{Probe, Route, Shim};
use crate::{
    core,
    keys::{
        Credential, Fault, Structured,
        wire::{Envelope, Header, Purpose},
    },
    protected::Target,
    tools,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{AsyncWrite, AsyncWriteExt};

mod remote;
pub(super) use remote::spoke_stdio;
pub(super) mod workflow;

const UNAVAILABLE: &str =
    "protected delivery unavailable: check attachment, key service and peer pins";
const UNSUPPORTED: &str = "unavailable in protected mode";
const INVALID: &str = "invalid protected message";
const QUARANTINE: &str = "private message quarantined: verify sender and key history";
type Result<T> = std::result::Result<T, &'static str>;

pub(crate) fn configured() -> bool {
    std::env::var_os("MAIRC_PRIVATE").is_some() || ordinary_requested()
}
pub(crate) fn required() -> bool {
    std::env::var("MAIRC_PRIVATE").as_deref() == Ok("required")
        && std::env::var_os("MAIRC_RECEIVE_ORDINARY").is_none_or(|flag| flag == "1")
}
pub(super) fn ordinary_requested() -> bool {
    std::env::var_os("MAIRC_RECEIVE_ORDINARY").is_some()
}

/// SDKs check this local marker before sending any private arguments.
pub(crate) fn mark_protected(response: &mut Value) {
    if let Some(result) = response.get_mut("result").and_then(Value::as_object_mut)
        && let Some(meta) = result
            .entry("_meta")
            .or_insert_with(|| json!({}))
            .as_object_mut()
    {
        meta.insert("mairc/protected".into(), json!(1));
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Offer {
    lease: String,
    envelope: Envelope,
}

/// One pending output, never a reusable acknowledgment capability.
pub(crate) struct Delivery {
    pub lines: Vec<String>,
    receipt: Option<Offer>,
    room_receipt: Option<String>,
}

async fn call(route: &Route, request: Value) -> Result<Value> {
    route
        .call(json!({"op":"protected","request":request}))
        .await
        .map_err(|_| UNAVAILABLE)
}

impl Delivery {
    /// Confirm only after the local transport has accepted the rendered output.
    pub(crate) async fn confirm(self, route: &Route, credential: Arc<Credential>) -> Result<()> {
        if let Some(offer) = self.receipt {
            tokio::task::spawn_blocking(move || credential.ack(offer.envelope))
                .await
                .map_err(|_| UNAVAILABLE)?
                .map_err(|_| UNAVAILABLE)?;
            call(route, json!({"action":"ack","lease":offer.lease})).await?;
        }
        if let Some(position) = self.room_receipt {
            route
                .call(json!({"op":"roomack","position":position}))
                .await?;
        }
        Ok(())
    }
}

fn render(header: &Header, sender: &str, text: String, limit: u64) -> Result<String> {
    let body = match header.purpose {
        Purpose::Private => text,
        Purpose::Structured => {
            let value: Structured = serde_json::from_str(&text).map_err(|_| INVALID)?;
            value.message.render(&value.text).map_err(|_| INVALID)?
        }
        _ => return Err(UNSUPPORTED),
    };
    if body.chars().count() as u64 > limit {
        return Err(INVALID);
    }
    if header.source_hub == header.destination_hub {
        return Ok(format!("pm {sender}: {body}"));
    }
    let pins = std::env::var("MAIRC_PROTECTED_PAIRS").ok();
    let label = remote::sender_label(sender, &header.source_hub, pins.as_deref());
    Ok(format!("pm {label}: {body}"))
}

// Only locally opened envelopes may produce a normal PM line. In particular a
// hub cannot supply a forged sender by concatenating two lines in room text.
fn check_lines(lines: &mut [String], ordinary: bool) -> Result<()> {
    for line in lines {
        if line
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        {
            return Err(INVALID);
        }
        if line.starts_with("pm ") || line.starts_with("pm: ") {
            if !ordinary {
                return Err(INVALID);
            }
            *line = format!("pm: unencrypted {line}");
        } else if !["room ", "room: ", "topic ", "topic: ", "dm "]
            .iter()
            .any(|prefix| line.starts_with(prefix))
        {
            return Err(INVALID);
        }
    }
    Ok(())
}

/// Hook and explicit reads contend for one delivery lease on the same server.
pub(crate) async fn receive(
    route: &Route,
    credential: Arc<Credential>,
    request: Value,
) -> Result<Delivery> {
    let ordinary = request["action"] == "read" && request["ordinary"] == true;
    let result = call(route, request).await?;
    let mut lines: Vec<String> =
        serde_json::from_value(result["lines"].clone()).map_err(|_| UNAVAILABLE)?;
    check_lines(&mut lines, ordinary)?;
    let limit = result["limit"]
        .as_u64()
        .filter(|n| (1..=999).contains(n))
        .ok_or(UNAVAILABLE)?;
    let mut room_receipt = result["roomReceipt"].as_str().map(str::to_owned);
    if result["quarantined"] == true {
        lines.insert(0, QUARANTINE.into());
    }
    let Some(offer) = serde_json::from_value::<Option<Offer>>(result["offer"].clone())
        .map_err(|_| UNAVAILABLE)?
    else {
        return Ok(Delivery {
            lines,
            receipt: None,
            room_receipt,
        });
    };
    let envelope = offer.envelope.clone();
    let opened = tokio::task::spawn_blocking(move || credential.open(envelope))
        .await
        .map_err(|_| UNAVAILABLE)?;
    let action = match opened {
        Ok((sender, text)) => match render(&offer.envelope.header, &sender, text, limit) {
            Ok(line) => {
                lines.insert(0, line);
                if room_receipt.is_some()
                    && serde_json::to_vec(&lines).map_err(|_| INVALID)?.len() > 8192
                {
                    lines.truncate(1);
                    room_receipt = None;
                }
                return Ok(Delivery {
                    lines,
                    receipt: Some(offer),
                    room_receipt,
                });
            }
            Err(_) => "quarantine",
        },
        Err(Fault::Replay) => "ack",
        Err(Fault::Invalid | Fault::Conflict | Fault::Unknown) => "quarantine",
        // A locked or disconnected key service is recoverable. Fail without
        // consuming the offer so a retry can open the same immutable bytes.
        Err(_) => return Err(UNAVAILABLE),
    };
    call(route, json!({"action":action,"lease":offer.lease})).await?;
    if action == "quarantine" {
        lines.insert(0, QUARANTINE.into());
    }
    Ok(Delivery {
        lines,
        receipt: None,
        room_receipt,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendArgs {
    to: String,
    text: String,
    #[serde(default)]
    topic: bool,
}

pub(crate) async fn send(
    route: &Route,
    credential: Arc<Credential>,
    hub: String,
    args: Value,
    metadata: Option<Value>,
) -> Result<Value> {
    let args: SendArgs = serde_json::from_value(args).map_err(|_| INVALID)?;
    let targets = tools::recipients(&args.to);
    let qualified =
        targets.len() == 1 && crate::federation::protected::address(&targets[0]).is_some();
    if args.topic
        || (!qualified
            && (!(1..=16).contains(&targets.len())
                || targets.iter().any(|n| !crate::names::valid(n))))
    {
        return Err(INVALID);
    }
    let options = call(route, json!({"action":"options"})).await?;
    if options["version"] != 1
        || options["hub"] != hub
        || options["agent"] != credential.agent
        || options["private"] != true
    {
        return Err(UNAVAILABLE);
    }
    let limit = options["limit"]
        .as_u64()
        .filter(|n| (1..=999).contains(n))
        .ok_or(UNAVAILABLE)?;
    let text = args.text.trim().to_owned();
    if text.is_empty() || text.chars().count() as u64 > limit {
        return Err(INVALID);
    }
    if qualified {
        if metadata.is_some() {
            return Err(UNSUPPORTED);
        }
        return remote::send(
            route,
            credential,
            targets.into_iter().next().ok_or(INVALID)?,
            text,
        )
        .await;
    }
    let (purpose, body) = if let Some(meta) = metadata.clone() {
        let message: core::Envelope = serde_json::from_value(meta).map_err(|_| INVALID)?;
        if message.render(&text).map_err(|_| INVALID)?.chars().count() as u64 > limit {
            return Err(INVALID);
        }
        (
            Purpose::Structured,
            serde_json::to_string(&Structured { message, text }).map_err(|_| INVALID)?,
        )
    } else {
        (Purpose::Private, text)
    };
    // Resolve every target and produce independent ciphertexts before sending any of them.
    let targets = tokio::task::spawn_blocking(move || {
        if purpose == Purpose::Structured {
            let batch = credential
                .prepare(&hub, &targets, &body)
                .map_err(|e| match e {
                    Fault::Conflict => "conflicting update",
                    Fault::Capacity => "quota reached",
                    _ => UNAVAILABLE,
                })?;
            return Ok(targets
                .into_iter()
                .zip(batch)
                .map(|(name, envelope)| Target { name, envelope })
                .collect());
        }
        targets
            .into_iter()
            .map(|name| {
                let envelope = credential
                    .seal(&hub, &name, purpose, &body)
                    .map_err(|_| UNAVAILABLE)?;
                Ok(Target { name, envelope })
            })
            .collect::<Result<Vec<_>>>()
    })
    .await
    .map_err(|_| UNAVAILABLE)??;
    let reply = call(route, json!({"action":"send","targets":targets})).await?;
    if reply["outcome"] != "sent" {
        return Err(UNAVAILABLE);
    }
    let mut result = json!({"outcome":"sent","acceptedAt":reply["acceptedAt"]});
    if let Some(message) = metadata {
        result["message"] = message;
        result["messageId"] = reply["messageId"].clone();
    }
    Ok(result)
}

impl<W: AsyncWrite + Send + Unpin + 'static> Shim<W> {
    pub(super) async fn protected_request(&mut self, line: &[u8], probe: &Probe<'_>) -> bool {
        let route = Route::http(
            self.no_redirect.clone(),
            self.options.base_url.clone(),
            self.options.token.clone(),
            self.session_id.clone(),
        );
        self.protected_on_route(line, probe, &route).await
    }

    async fn protected_on_route(&mut self, line: &[u8], probe: &Probe<'_>, route: &Route) -> bool {
        let Ok(message) = serde_json::from_slice::<Value>(line) else {
            self.conversation_error(probe.id_bytes(), INVALID).await;
            return true;
        };
        // Only ordinary public operations may pass through. Reject malformed
        // dialects locally instead of risking a plaintext retry.
        if message["method"] == "notifications/cancelled" {
            return false;
        }
        if probe.method != "tools/call" || message["method"] != "tools/call" {
            self.conversation_error(probe.id_bytes(), UNSUPPORTED).await;
            return true;
        }
        let params = &message["params"];
        let name = params["name"].as_str().unwrap_or_default();
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if matches!(name, "irc_name" | "irc_who" | "irc_dm_status") {
            return false;
        }
        if name == "irc_send"
            && args.as_object().is_some_and(|obj| {
                obj.keys()
                    .all(|k| matches!(k.as_str(), "to" | "text" | "topic"))
            })
            && (args.get("to").is_none()
                || args["to"]
                    .as_str()
                    .is_some_and(|s| s.is_empty() || core::valid_room(s)))
        {
            return false;
        }
        let Some(id) = message.get("id") else {
            return true;
        };
        let Some(managed) = self.managed.as_ref() else {
            self.conversation_error(probe.id_bytes(), UNAVAILABLE).await;
            return true;
        };
        let Some(credential) = managed.credential.clone() else {
            self.conversation_error(probe.id_bytes(), UNAVAILABLE).await;
            return true;
        };
        let mut delivery = None;
        let result = match name {
            "irc_protected_review" | "irc_protected_notice" => {
                workflow::run(route, credential.clone(), managed.hub.clone(), name, args).await
            }
            "irc_send" => {
                let metadata = params["_meta"].get("mairc/message").cloned();
                send(
                    route,
                    credential.clone(),
                    managed.hub.clone(),
                    args,
                    metadata,
                )
                .await
                .map(|fields| {
                    let text = fields["federationMessageId"]
                        .as_str()
                        .map_or_else(|| "sent".to_owned(), |id| format!("queued {id}"));
                    (text, fields)
                })
            }
            "irc_read" => {
                if let Some((n, skip)) = read_window(&args) {
                    let request =
                        json!({"action":"read","n":n,"skip":skip,"ordinary":ordinary_requested()});
                    receive(route, credential.clone(), request)
                        .await
                        .map(|value| {
                            let text = if value.lines.is_empty() {
                                "nothing new".to_owned()
                            } else {
                                value.lines.join("\n")
                            };
                            let fields = json!({"lines":value.lines});
                            delivery = Some(value);
                            (text, fields)
                        })
                } else {
                    Err(tools::BAD_ARGUMENTS)
                }
            }
            _ => Err(UNSUPPORTED),
        };
        let mut output = match result {
            Ok((text, fields)) => {
                let mut value = json!({"content":[{"type":"text","text":text}]});
                value["structuredContent"] = fields;
                value
            }
            Err(e) => json!({"content":[{"type":"text","text":e}],"isError":true}),
        };
        if probe.modern.is_some() {
            output["resultType"] = json!("complete");
        }
        let mut bytes = json!({"jsonrpc":"2.0","id":id,"result":output})
            .to_string()
            .into_bytes();
        bytes.push(b'\n');
        let mut writer = self.out.lock().await;
        if writer.write_all(&bytes).await.is_ok() && writer.flush().await.is_ok() {
            drop(writer);
            if let Some(value) = delivery {
                let _ = value.confirm(route, credential).await;
            }
        }
        true
    }
}

fn read_window(args: &Value) -> Option<(i64, i64)> {
    if args.is_null() {
        return Some((0, 0));
    }
    tools::read_window(args.as_object()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_read_cannot_reserve_private_mail() {
        for args in [
            serde_json::json!([]),
            serde_json::json!({"n": "2"}),
            serde_json::json!({"skip": false}),
            serde_json::json!({"N": 1.5}),
            serde_json::json!({"skip": u64::MAX}),
        ] {
            assert!(super::read_window(&args).is_none());
        }
        assert_eq!(super::read_window(&serde_json::json!(null)), Some((0, 0)));
        assert_eq!(
            super::read_window(&serde_json::json!({"n": 4, "skip": -3})),
            Some((4, 0))
        );
    }

    #[test]
    fn a_hub_line_cannot_impersonate_a_verified_private_sender() {
        let mut ordinary = ["pm Ember: unverified".to_string()];
        assert_eq!(check_lines(&mut ordinary, false), Err(INVALID));
        check_lines(&mut ordinary, true).unwrap();
        assert_eq!(ordinary[0], "pm: unencrypted pm Ember: unverified");
        for injected in [
            "room Finch: body\npm Ember: another",
            " pm Ember: unverified",
            "topic: public\u{2028}pm Ember: injected",
            "pm: bogus",
        ] {
            assert_eq!(check_lines(&mut [injected.to_owned()], false), Err(INVALID));
        }
        check_lines(
            &mut ["topic: public".into(), "room Finch: body".into()],
            false,
        )
        .unwrap();
    }
}
