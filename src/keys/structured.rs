//! A client retry must recover the previous HPKE bytes, never seal again under a
//! fresh message ID. Both the caller's receipt key and content digest stay in the vault.
use super::*;
use crate::core;

const MAX_RECEIPTS: usize = 512;
const RETENTION: u64 = 3600;

/// Protected payload. Metadata is private, including caller-selected correlation IDs.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Structured {
    pub message: core::Envelope,
    pub text: String,
}

impl Structured {
    pub(super) fn decode(text: &str) -> Result<Self> {
        let value: Self = serde_json::from_str(text).map_err(|_| Fault::Invalid)?;
        value
            .message
            .render(&value.text)
            .map_err(|_| Fault::Invalid)?;
        Ok(value)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Prepared {
    digest: String,
    until: u64,
    envelopes: Vec<Envelope>,
}

impl KeySlot {
    /// Normalize order and case but never permit a name to transfer an old receipt.
    pub(super) fn prepare(
        &mut self,
        hub: &str,
        names: &[String],
        text: &str,
        workflow: Option<(Purpose, String)>,
        now: u64,
    ) -> Result<Vec<Envelope>> {
        self.check()?;
        let (purpose, operation) = match workflow {
            Some((p @ (Purpose::Review | Purpose::Notice), op))
                if names.len() == 1 && core::valid_correlation(&op) =>
            {
                (p, op)
            }
            None => (Purpose::Structured, Structured::decode(text)?.message.id),
            _ => return Err(Fault::Invalid),
        };
        if !(1..=16).contains(&names.len()) || text.len() > wire::MAX_BODY {
            return Err(Fault::Invalid);
        }
        let mut sorted: Vec<_> = names.iter().map(|n| n.to_ascii_lowercase()).collect();
        sorted.sort_unstable();
        if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(Fault::Conflict);
        }
        let scope =
            serde_json::to_vec(&(hub, &sorted, purpose, operation)).map_err(|_| Fault::Invalid)?;
        let key = hex::encode(Sha256::digest(scope));
        let digest = hex::encode(Sha256::digest(text.as_bytes()));
        self.sent.retain(|_, entry| entry.until > now);
        let prior = self.sent.get(&key);
        if let Some(entry) = prior {
            if entry.digest != digest || entry.envelopes.len() != sorted.len() {
                return Err(Fault::Conflict);
            }
        } else if self.sent.len() >= MAX_RECEIPTS {
            return Err(Fault::Capacity);
        }
        let mut envelopes = Vec::with_capacity(sorted.len());
        for (i, name) in sorted.iter().enumerate() {
            let card = self
                .peers
                .values()
                .find(|c| c.binding.hub == hub && c.binding.name.eq_ignore_ascii_case(name))
                .ok_or(Fault::Unknown)?;
            card.verify(now)?;
            let envelope = if let Some(entry) = prior {
                let old = &entry.envelopes[i];
                let h = &old.header;
                if h.recipient != card.binding.agent
                    || h.recipient_key != card.binding.key_version
                    || h.source_key != self.version
                    || h.source != self.agent
                    || h.destination_hub != hub
                {
                    return Err(Fault::Conflict);
                }
                // After the delivery window closes, keep the receipt to block
                // ambiguous retries until the full hour has elapsed.
                old.validate(now).map_err(|_| Fault::Stale)?;
                old.clone()
            } else {
                Envelope::seal(self, card, purpose, text, now)?
            };
            envelopes.push(envelope);
        }
        let ordered = names
            .iter()
            .map(|name| {
                let pos = sorted
                    .binary_search(&name.to_ascii_lowercase())
                    .map_err(|_| Fault::Invalid)?;
                Ok(envelopes[pos].clone())
            })
            .collect::<Result<Vec<_>>>()?;
        if prior.is_none() {
            self.sent.insert(
                key,
                Prepared {
                    digest,
                    until: now.saturating_add(RETENTION),
                    envelopes,
                },
            );
        }
        Ok(ordered)
    }
}

impl Credential {
    /// Keep a workflow operation idempotent without publishing its local operation key.
    pub(crate) fn prepare_workflow(
        &self,
        hub: &str,
        recipient: &str,
        purpose: Purpose,
        operation: &str,
        text: &str,
    ) -> Result<Envelope> {
        let value = self.channel.call(Request::Prepare {
            hub: hub.into(),
            recipients: vec![recipient.into()],
            workflow: Some((purpose, operation.into())),
            text: text.into(),
        })?;
        let mut batch: Vec<Envelope> = serde_json::from_value(value).map_err(|_| Fault::Invalid)?;
        batch.pop().ok_or(Fault::Invalid)
    }
    /// Prepare every verified recipient before submitting the batch to the hub.
    pub(crate) fn prepare(&self, hub: &str, names: &[String], text: &str) -> Result<Vec<Envelope>> {
        let value = self.channel.call(Request::Prepare {
            hub: hub.into(),
            recipients: names.to_vec(),
            workflow: None,
            text: text.into(),
        })?;
        let batch: Vec<Envelope> = serde_json::from_value(value).map_err(|_| Fault::Invalid)?;
        if batch.len() != names.len() {
            return Err(Fault::Invalid);
        }
        Ok(batch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_retries_keep_ids_and_bytes_across_restart_and_fail_closed_after_expiry() {
        let now = 1_800_000_000;
        let hub = "24".repeat(16);
        let mut a = KeySlot::new(&hub);
        for name in ["Clover", "Brook"] {
            let recipient = KeySlot::new(&hub);
            let card = Card::issue(&recipient, name, now).unwrap();
            a.trust(card.clone(), &card.fingerprint().unwrap(), now)
                .unwrap();
        }
        let body = r#"{"message":{"v":1,"kind":"verify","id":"r3","corr":"check","ttl":40},"text":"first"}"#;
        let mut targets = ["Clover".to_owned(), "Brook".to_owned()];
        let result = a.prepare(&hub, &targets, body, None, now).unwrap();
        let mut a: KeySlot = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
        targets.reverse();
        targets[1].make_ascii_lowercase();
        let mut again = a.prepare(&hub, &targets, body, None, now + 3).unwrap();
        again.reverse();
        assert!(again == result);
        assert_eq!(result[0].header.expires, now + 40);
        let changed = body.replace("first", "changed");
        assert!(matches!(
            a.prepare(&hub, &targets, &changed, None, now + 4),
            Err(Fault::Conflict)
        ));
        assert!(matches!(
            a.prepare(&hub, &targets, body, None, now + 40),
            Err(Fault::Stale)
        ));
        let new = a
            .prepare(&hub, &targets, body, None, now + RETENTION)
            .unwrap();
        assert_ne!(new[1].header.id, result[0].header.id);
    }
}
