//! Bounded DM/1 payloads. The authenticated child owns framing and protocol negotiation.

use super::{outbox, pairs};
use crate::{core::FederatedDm, names};
use serde::{Deserialize, Serialize};

const MAX_FRAME: usize = 8192;
const LEASE_MS: u64 = 30_000;

/// Receipt for the same message on the reverse direction of its one-use stream.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Ack {
    id: String,
    origin: String,
    destination: String,
    status: Outcome,
}

/// A durable refusal is stronger than an unrecorded error after a lost response.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Outcome {
    Accepted,
    Rejected,
    Retry,
    Conflict,
}

fn decode<T: serde::de::DeserializeOwned>(wire: &str) -> Option<T> {
    if !(2..=MAX_FRAME * 2).contains(&wire.len())
        || wire
            .bytes()
            .any(|c| !matches!(c, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    serde_json::from_slice(&hex::decode(wire).ok()?).ok()
}

fn encode(value: &impl Serialize) -> Option<String> {
    let bytes = serde_json::to_vec(value).ok()?;
    (bytes.len() <= MAX_FRAME).then(|| hex::encode(bytes))
}

fn valid(dm: &FederatedDm) -> bool {
    pairs::valid_id(&dm.id)
        && pairs::valid_id(&dm.origin)
        && pairs::valid_id(&dm.destination)
        && dm.origin != dm.destination
        && names::valid(&dm.sender)
        && names::valid(&dm.recipient)
        && !dm.recipient.bytes().any(|c| c.is_ascii_uppercase())
        && outbox::valid_text(&dm.text)
        && (1..=outbox::HORIZON_MS as u64).contains(&dm.remaining_ms)
}

/// Encode only a validated DM, with the current attempt's relative lifetime.
pub(super) fn request(dm: &FederatedDm) -> Option<String> {
    valid(dm).then(|| encode(dm))?
}

/// Check the externally authenticated route, final hub and monotonic lease before storage.
pub(super) fn receive(wire: &str, origin: &str, local: &str, age_ms: u64) -> Option<FederatedDm> {
    if age_ms >= LEASE_MS || origin.is_empty() || local.is_empty() {
        return None;
    }
    let dm: FederatedDm = decode(wire)?;
    (valid(&dm) && dm.origin == origin && dm.destination == local).then_some(dm)
}

/// Reverse the validated endpoints and bind the response to the original identifier.
pub(super) fn acknowledge(dm: &FederatedDm, status: Outcome) -> Option<String> {
    encode(&Ack {
        id: dm.id.clone(),
        origin: dm.destination.clone(),
        destination: dm.origin.clone(),
        status,
    })
}

/// Accept replies only on the authenticated stream and for this specific pending attempt.
pub(super) fn response(wire: &str, dm: &FederatedDm) -> Option<Outcome> {
    let ack: Ack = decode(wire)?;
    (ack.id == dm.id && ack.origin == dm.destination && ack.destination == dm.origin)
        .then_some(ack.status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn fixture() -> (Value, FederatedDm) {
        let values: Value = serde_json::from_str(include_str!(
            "../../testdata/vectors/federation/frames.json"
        ))
        .unwrap();
        let dm = serde_json::from_value(values["request"].clone()).unwrap();
        (values, dm)
    }

    fn framed(data: &str) -> String {
        format!("{:08x}{data}", data.len() / 2)
    }

    #[test]
    fn frames_and_digest_match_independent_byte_vectors() {
        let (v, mut dm) = fixture();
        let payload = request(&dm).unwrap();
        assert_eq!(framed(&payload), v["frame"]);
        assert_eq!(hex::encode(dm.immutable_bytes()), v["immutable"]);
        let original = dm.digest();
        assert_eq!(hex::encode(original), v["digest"]);
        for result in [
            Outcome::Accepted,
            Outcome::Rejected,
            Outcome::Retry,
            Outcome::Conflict,
        ] {
            let bytes = acknowledge(&dm, result).unwrap();
            let name = serde_json::to_value(result).unwrap();
            assert_eq!(framed(&bytes), v["replies"][name.as_str().unwrap()]);
            assert_eq!(response(&bytes, &dm), Some(result));
            let mut unrelated = dm.clone();
            unrelated.id = "0".repeat(32);
            assert_eq!(response(&bytes, &unrelated), None);
            unrelated = dm.clone();
            std::mem::swap(&mut unrelated.origin, &mut unrelated.destination);
            assert_eq!(response(&bytes, &unrelated), None);
        }
        assert_eq!(
            receive(&payload, &dm.origin, &dm.destination, 29_999),
            Some(dm.clone())
        );
        assert_eq!(receive(&payload, &dm.origin, &dm.destination, 30_000), None);
        assert_eq!(receive(&payload, "", &dm.destination, 0), None);
        assert_eq!(receive(&payload, &dm.destination, &dm.origin, 0), None);
        dm.remaining_ms = 1;
        assert_eq!(dm.digest(), original);
        assert_ne!(request(&dm).unwrap(), payload);
        for key in ["origin", "destination", "id", "sender", "recipient", "text"] {
            let mut value = v["request"].clone();
            value[key] = "changed".into();
            let altered: FederatedDm = serde_json::from_value(value).unwrap();
            assert_ne!(altered.digest(), original);
        }
    }

    #[test]
    fn invalid_requests_never_enter_delivery() {
        let (v, dm) = fixture();
        let payload = request(&dm).unwrap();
        let invalid = |s: &str| assert!(receive(s, &dm.origin, &dm.destination, 0).is_none());
        for bytes in [
            "",
            "00",
            "ff",
            "0",
            "ZZ",
            "7B7D",
            &"00".repeat(MAX_FRAME + 1),
            &payload[2..],
        ] {
            invalid(bytes);
        }
        let text = v["request"].to_string();
        for extra in [r#""id":"abc","#, r#""version":2,"#, r#""peer":"invented","#] {
            invalid(&hex::encode(format!("{{{extra}{}", &text[1..])));
        }
        for (field, bad) in [
            ("remainingMs", Value::from(0)),
            ("remainingMs", Value::from(300001)),
            ("remainingMs", Value::from(-1)),
            ("recipient", "Bob".into()),
            ("recipient", "bob@relay".into()),
            ("sender", "irc".into()),
            ("id", "A".repeat(32).into()),
            ("text", "line\nbreak".into()),
            ("text", "\u{2028}".into()),
            ("text", "a".repeat(4097).into()),
            ("text", "\"".repeat(4096).into()),
        ] {
            let mut object = v["request"].clone();
            object[field] = bad;
            invalid(&hex::encode(object.to_string()));
        }
    }
}
