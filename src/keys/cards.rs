//! Optional, operator-initiated distribution of public cards on a single hub.
//! The directory is untrusted. Fetching a document never creates or updates a pin.
use super::{Card, Fault, Result, clock};
use crate::{
    config,
    core::{Hub, SendLimit},
    tools,
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{io::Read, time::Duration};

const MAX: usize = 8192;
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS conversation_card_v1(
    agent TEXT PRIMARY KEY REFERENCES conversation_v1(agent),document BLOB NOT NULL
) WITHOUT ROWID";

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Publish { card: Box<Card> },
    Fetch { name: String },
}

fn read(hub: &Hub, agent: &str) -> std::result::Result<Option<Card>, u16> {
    let bytes: Option<Vec<u8>> = hub
        .db
        .query_row(
            "SELECT document FROM conversation_card_v1 WHERE agent=?",
            [agent],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| 500u16)?;
    bytes
        .map(|data| serde_json::from_slice(&data).map_err(|_| 500u16))
        .transpose()
}

/// Only return a card still bound to that exact registered name and proof key.
pub(crate) fn dispatch(
    hub: &mut Hub,
    machine: &str,
    limit: &SendLimit,
    body: &[u8],
) -> std::result::Result<Value, u16> {
    if body.len() > MAX {
        return Err(413);
    }
    let action: Action = serde_json::from_slice(body).map_err(|_| 400u16)?;
    let name = match &action {
        Action::Publish { card } => &card.binding.name,
        Action::Fetch { name } => name,
    };
    if !crate::names::valid(name) {
        return Err(400);
    }
    if matches!(action, Action::Fetch { .. })
        && (tools::limited(limit, std::slice::from_ref(name), false).is_some()
            || tools::policy_limited(limit.policy.as_ref(), std::slice::from_ref(name), false)
                .is_some())
    {
        return Err(403);
    }
    if !hub
        .db
        .table_exists(None, "conversation_v1")
        .map_err(|_| 500u16)?
    {
        return Err(404);
    }
    let (hub_id, agent, public, owner, registered): (String, String, String, String, String) = hub
        .db
        .query_row(
            "SELECT h.hub,c.agent,c.public,c.machine,a.name FROM conversation_v1 c
        JOIN agent a ON a.seat=c.seat CROSS JOIN conversation_hub_v1 h
        WHERE a.name=?1 AND c.retired=0 AND h.singleton=1",
            [name],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(|_| 500u16)?
        .ok_or(404u16)?;
    hub.db.execute_batch(SCHEMA).map_err(|_| 500u16)?;
    let prior = read(hub, &agent)?;
    let now = u64::try_from(hub.now / 1000).map_err(|_| 500u16)?;
    let publish = matches!(action, Action::Publish { .. });
    let card = match action {
        Action::Publish { card } if owner == machine && !limit.read_only => *card,
        Action::Publish { .. } => return Err(403),
        Action::Fetch { .. } => prior.as_ref().cloned().ok_or(404u16)?,
    };
    let b = &card.binding;
    if b.hub != hub_id || b.agent != agent || b.proof != public || b.name != registered {
        return Err(409);
    }
    card.verify(now).map_err(|_| 403u16)?;
    if publish {
        if let Some(old) = prior {
            let o = &old.binding;
            if b.generation < o.generation
                || b.key_version < o.key_version
                || (b.key_version == o.key_version && b.encryption != o.encryption)
                || (b.generation == o.generation && b.issued < o.issued)
            {
                return Err(409);
            }
        }
        let bytes = serde_json::to_vec(&card).map_err(|_| 400u16)?;
        hub.db
            .execute(
                "INSERT INTO conversation_card_v1 VALUES(?,?)
        ON CONFLICT(agent) DO UPDATE SET document=excluded.document",
                params![agent, bytes],
            )
            .map_err(|_| 500u16)?;
    }
    Ok(json!({"card":card,"fingerprint":card.fingerprint().map_err(|_|500u16)?}))
}

/// Send only a signed public card or a validated display name over the configured route.
pub(super) fn exchange(name: &str, publish: Option<&Value>) -> Result<Value> {
    if !crate::names::valid(name) {
        return Err(Fault::Invalid);
    }
    let paths = config::resolve_paths().map_err(|_| Fault::Offline)?;
    if crate::spoke::configured(&paths.home) {
        return Err(Fault::Denied);
    }
    let settings = config::load(&paths.config).map_err(|_| Fault::Offline)?;
    let token = config::read_token(&paths.token).map_err(|_| Fault::Offline)?;
    let action = match publish {
        Some(value) => {
            let card: Box<Card> =
                serde_json::from_value(value["card"].clone()).map_err(|_| Fault::Invalid)?;
            if !crate::conversation::local::accepts_hub(&card.binding.hub) {
                return Err(Fault::Conflict);
            }
            Action::Publish { card }
        }
        None => Action::Fetch { name: name.into() },
    };
    crate::prepare_tls();
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| Fault::Offline)?;
    let response = client
        .post(format!("{}/v1/cards", config::base_url(&settings)))
        .bearer_auth(token)
        .json(&action)
        .send()
        .map_err(|_| Fault::Offline)?;
    if response.status() != 200 {
        return Err(Fault::Denied);
    }
    let mut data = Vec::new();
    response
        .take(MAX as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| Fault::Offline)?;
    if data.len() > MAX {
        return Err(Fault::Invalid);
    }
    let value: Value = serde_json::from_slice(&data).map_err(|_| Fault::Invalid)?;
    let card: Card = serde_json::from_value(value["card"].clone()).map_err(|_| Fault::Invalid)?;
    card.verify(clock()?)?;
    let fingerprint = card.fingerprint()?;
    if !crate::conversation::local::accepts_hub(&card.binding.hub)
        || !card.binding.name.eq_ignore_ascii_case(name)
        || value["fingerprint"] != fingerprint
        || publish.is_some_and(|local| local["fingerprint"] != fingerprint)
    {
        return Err(Fault::Conflict);
    }
    Ok(json!({"card":card,"fingerprint":fingerprint}))
}
