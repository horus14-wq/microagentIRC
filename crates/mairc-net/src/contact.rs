//! Consensual contact introductions through an operator's private channels.

use std::io::BufRead;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use libp2p_identity::{Keypair, PeerId, PublicKey, ed25519};
use serde::{Deserialize, Serialize};

const DOMAIN: &[u8] = b"mairc/contact-card/v1\0";
const INVALID: &str = "invalid contact card";
const LIMIT: usize = 2048;
const MAX_LIFETIME_SECS: u64 = 24 * 60 * 60;
const USAGE: &str = "usage: mairc-net contact issue PROFILE | forward PROFILE HUB_ID SUBJECT_PEER RECIPIENT_PEER | verify PROFILE HUB_ID SUBJECT_PEER INTRODUCER_PEER";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Issue {
    hub_id: String,
    onion: String,
    introducer_peer: String,
    recipient_peer: String,
    lifetime_secs: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Contact {
    hub_id: String,
    onion: String,
    peer_id: String,
    issued_ms: u64,
    expires_ms: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Consent {
    version: u8,
    contact: Contact,
    introducer_peer: String,
    recipient_peer: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Card {
    consent: Consent,
    public_key: String,
    signature: String,
}

/// Parse a canonical libp2p peer pin without accepting alternate encodings.
pub(crate) fn peer(value: &str) -> Result<PeerId, &'static str> {
    value
        .parse::<PeerId>()
        .ok()
        .filter(|id| id.to_string() == value)
        .ok_or(INVALID)
}

/// Check an exact number of lowercase hexadecimal characters.
pub(crate) fn lowercase_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

/// Check the public shape of an onion endpoint and its canonical decimal port.
pub(crate) fn onion(value: &str) -> bool {
    value.rsplit_once(':').is_some_and(|(host, port)| {
        port.parse::<u16>()
            .is_ok_and(|n| n.to_string() == port && crate::transport::valid_endpoint(host, n))
    })
}

impl Consent {
    fn validate(&self, now_ms: u64) -> Result<(), &'static str> {
        let subject = peer(&self.contact.peer_id)?;
        let introducer = peer(&self.introducer_peer)?;
        let recipient = peer(&self.recipient_peer)?;
        if self.version != 1
            || !lowercase_hex(&self.contact.hub_id, 32)
            || !onion(&self.contact.onion)
            || self.contact.issued_ms > now_ms
            || now_ms >= self.contact.expires_ms
            || self.contact.expires_ms - self.contact.issued_ms > MAX_LIFETIME_SECS * 1000
            || subject == introducer
            || subject == recipient
            || introducer == recipient
        {
            return Err(INVALID);
        }
        Ok(())
    }

    fn signing_bytes(&self) -> Result<Vec<u8>, &'static str> {
        // Use the fixed struct field order so JSON whitespace and input key order
        // do not affect verification. The domain separates this from other uses
        // of the same identity key.
        let mut bytes = DOMAIN.to_vec();
        serde_json::to_writer(&mut bytes, self).map_err(|_| INVALID)?;
        Ok(bytes)
    }
}

fn issue(key: &Keypair, request: Issue, now_ms: u64) -> Result<Card, &'static str> {
    if !(1..=MAX_LIFETIME_SECS).contains(&request.lifetime_secs) {
        return Err(INVALID);
    }
    let key_public = key.public();
    let peer_id = key_public.to_peer_id().to_string();
    let key_public = key_public.try_into_ed25519().map_err(|_| INVALID)?;
    let consent = Consent {
        version: 1,
        contact: Contact {
            hub_id: request.hub_id,
            onion: request.onion,
            peer_id,
            issued_ms: now_ms,
            expires_ms: now_ms
                .checked_add(request.lifetime_secs * 1000)
                .ok_or(INVALID)?,
        },
        introducer_peer: request.introducer_peer,
        recipient_peer: request.recipient_peer,
    };
    consent.validate(now_ms)?;
    let signature = key.sign(&consent.signing_bytes()?).map_err(|_| INVALID)?;
    Ok(Card {
        consent,
        public_key: hex::encode(key_public.to_bytes()),
        signature: hex::encode(signature),
    })
}

impl Card {
    fn check(
        &self,
        now_ms: u64,
        hub: &str,
        subject: &str,
        introducer: &str,
        recipient: &str,
    ) -> Result<(), &'static str> {
        self.consent.validate(now_ms)?;
        if self.consent.contact.hub_id != hub
            || self.consent.contact.peer_id != subject
            || self.consent.introducer_peer != introducer
            || self.consent.recipient_peer != recipient
            || !lowercase_hex(&self.public_key, 64)
            || !lowercase_hex(&self.signature, 128)
        {
            return Err(INVALID);
        }
        let raw = hex::decode(&self.public_key).map_err(|_| INVALID)?;
        let public = ed25519::PublicKey::try_from_bytes(&raw).map_err(|_| INVALID)?;
        let public = PublicKey::from(public);
        let signature = hex::decode(&self.signature).map_err(|_| INVALID)?;
        if public.to_peer_id() != peer(subject)?
            || !public.verify(&self.consent.signing_bytes()?, &signature)
        {
            return Err(INVALID);
        }
        Ok(())
    }
}

fn read_one<T: serde::de::DeserializeOwned>(input: impl BufRead) -> Result<T, &'static str> {
    let mut bytes = Vec::new();
    input
        .take((LIMIT + 1) as u64)
        .read_until(b'\n', &mut bytes)
        .map_err(|_| INVALID)?;
    // Serde also decodes structs from positional arrays. Version 1 only uses
    // objects, integers and restricted ASCII strings, none of which allow '['.
    if bytes.len() > LIMIT || bytes.last() != Some(&b'\n') || bytes.contains(&b'[') {
        return Err(INVALID);
    }
    serde_json::from_slice(&bytes).map_err(|_| INVALID)
}

/// Issue, forward or inspect one bounded contact record over standard I/O.
///
/// The absolute profile supplies the current operator's existing peer identity.
/// Forwarding and inspection require independently checked public IDs. This
/// command neither opens network connections nor modifies profile state.
pub(crate) fn run(args: &[String], input: impl BufRead) -> Result<String, &'static str> {
    run_with_clock(args, input, || {
        let elapsed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "clock unavailable")?;
        u64::try_from(elapsed.as_millis()).map_err(|_| "clock unavailable")
    })
}

fn run_with_clock(
    args: &[String],
    input: impl BufRead,
    clock_ms: impl FnOnce() -> Result<u64, &'static str>,
) -> Result<String, &'static str> {
    // Either read can block past expiry. Sample the clock immediately before use.
    match args {
        [op, profile] if op == "issue" => {
            let request = read_one(input)?;
            let key = crate::identity::load(Path::new(profile))?;
            let card = issue(&key, request, clock_ms()?)?;
            serde_json::to_string(&card).map_err(|_| INVALID)
        }
        [op, profile, hub, subject, other] if matches!(op.as_str(), "forward" | "verify") => {
            let card: Card = read_one(input)?;
            let own = crate::identity::load(Path::new(profile))?
                .public()
                .to_peer_id()
                .to_string();
            let now_ms = clock_ms()?;
            if op == "forward" {
                card.check(now_ms, hub, subject, &own, other)?;
                serde_json::to_string(&card).map_err(|_| INVALID)
            } else {
                card.check(now_ms, hub, subject, other, &own)?;
                serde_json::to_string(&card.consent.contact).map_err(|_| INVALID)
            }
        }
        _ => Err(USAGE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const NOW: u64 = 100_000;
    const VECTOR: &str = include_str!("../../../testdata/vectors/federation/contact.json");

    fn fixture() -> Card {
        serde_json::from_str(VECTOR).expect("valid test card")
    }

    fn request(card: &Card, host: String) -> Issue {
        Issue {
            hub_id: card.consent.contact.hub_id.clone(),
            onion: host,
            introducer_peer: card.consent.introducer_peer.clone(),
            recipient_peer: card.consent.recipient_peer.clone(),
            lifetime_secs: 60,
        }
    }

    fn check(card: &Card, now: u64) -> Result<(), &'static str> {
        let expected = fixture().consent;
        card.check(
            now,
            &expected.contact.hub_id,
            &expected.contact.peer_id,
            &expected.introducer_peer,
            &expected.recipient_peer,
        )
    }

    #[test]
    fn external_vector_matches_issued_card() {
        let card = fixture();
        let key = Keypair::ed25519_from_bytes([1; 32]).expect("test fixture key");
        let issued = issue(
            &key,
            request(&card, card.consent.contact.onion.clone()),
            NOW,
        )
        .expect("signed card");
        assert_eq!(
            serde_json::to_value(issued).unwrap(),
            serde_json::from_str::<Value>(VECTOR).unwrap()
        );
        assert_eq!(check(&card, NOW), Ok(()));
    }

    #[test]
    fn rejects_wrong_identity_roles_tampering_and_expiry() {
        let card = fixture();
        let expected = &card.consent;
        let c = &expected.contact;
        assert_eq!(check(&card, NOW - 1), Err(INVALID));
        assert_eq!(check(&card, c.expires_ms - 1), Ok(()));
        assert_eq!(check(&card, c.expires_ms), Err(INVALID));
        assert_eq!(
            card.check(
                NOW,
                &c.hub_id,
                &c.peer_id,
                &expected.recipient_peer,
                &expected.introducer_peer
            ),
            Err(INVALID)
        );
        assert_eq!(
            card.check(
                NOW,
                &"a".repeat(32),
                &c.peer_id,
                &expected.introducer_peer,
                &expected.recipient_peer
            ),
            Err(INVALID)
        );
        let unrelated = Keypair::ed25519_from_bytes([4; 32]).unwrap().public();
        let unrelated_signature_key = unrelated.try_into_ed25519().unwrap();
        for (pointer, value) in [
            (
                "/consent/contact/onion",
                json!(format!("{}.onion:9452", "b".repeat(56))),
            ),
            ("/consent/contact/expires_ms", json!(c.expires_ms + 1)),
            ("/consent/version", json!(2)),
            ("/signature", json!("0".repeat(128))),
            (
                "/public_key",
                json!(hex::encode(unrelated_signature_key.to_bytes())),
            ),
        ] {
            let mut changed: Value = serde_json::from_str(VECTOR).unwrap();
            *changed.pointer_mut(pointer).unwrap() = value;
            let changed = serde_json::from_value(changed).unwrap();
            assert_eq!(check(&changed, NOW), Err(INVALID), "{pointer}");
        }
    }

    #[test]
    fn only_the_same_pinned_subject_can_issue_a_new_endpoint() {
        let previous = fixture();
        let key = Keypair::ed25519_from_bytes([1; 32]).unwrap();
        let alternate = Keypair::ed25519_from_bytes([4; 32]).unwrap();
        let replacement = format!("{}.onion:9452", "b".repeat(56));
        let moved = issue(&key, request(&previous, replacement.clone()), NOW + 1).unwrap();
        assert_eq!(moved.consent.contact.onion, replacement);
        assert_eq!(check(&moved, NOW + 1), Ok(()));
        let wrong = issue(&alternate, request(&previous, replacement), NOW + 1).unwrap();
        assert_eq!(check(&wrong, NOW + 1), Err(INVALID));
    }

    #[test]
    fn rejects_ambiguous_or_unbounded_input() {
        let raw = VECTOR.replace('\n', "");
        for input in [
            raw.clone(),
            format!("{}\n", " ".repeat(LIMIT) + &raw),
            raw.replacen(r#""version": 1"#, r#""version": 0, "version": 1"#, 1) + "\n",
            raw.replacen(r#""version": 1"#, r#""version": 1, "grant": true"#, 1) + "\n",
        ] {
            assert!(read_one::<Card>(input.as_bytes()).is_err());
        }
        assert!(read_one::<Card>(format!("{raw}\n").as_bytes()).is_ok());
    }

    #[test]
    fn rejects_positional_arrays_at_every_level() {
        let card = fixture();
        let grant = &card.consent;
        let contact = &grant.contact;
        let issue = json!([
            contact.hub_id,
            contact.onion,
            grant.introducer_peer,
            grant.recipient_peer,
            60
        ]);
        assert!(read_one::<Issue>(format!("{issue}\n").as_bytes()).is_err());

        let positional = json!([grant, card.public_key, card.signature]);
        let mut with_grant = serde_json::to_value(&card).unwrap();
        with_grant["consent"] = json!([
            grant.version,
            contact,
            grant.introducer_peer,
            grant.recipient_peer
        ]);
        let mut with_contact = serde_json::to_value(&card).unwrap();
        with_contact["consent"]["contact"] = json!([
            contact.hub_id,
            contact.onion,
            contact.peer_id,
            contact.issued_ms,
            contact.expires_ms
        ]);
        for value in [positional, with_grant, with_contact] {
            assert!(read_one::<Card>(format!("{value}\n").as_bytes()).is_err());
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn expiry_is_checked_after_the_card_arrives() {
        use std::cell::Cell;
        use std::io::{BufReader, Read};

        struct DelayedCard<'a> {
            bytes: &'a [u8],
            clock: &'a Cell<u64>,
        }

        impl Read for DelayedCard<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let count = self.bytes.read(buf)?;
                if self.bytes.is_empty() {
                    self.clock.set(NOW + 60_000);
                }
                Ok(count)
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let profile = tmp.path().canonicalize().unwrap().join("recipient");
        let recipient = crate::identity::init(&profile)
            .unwrap()
            .public()
            .to_peer_id();
        let subject = Keypair::ed25519_from_bytes([1; 32]).unwrap();
        let example = fixture();
        let mut consent = request(&example, example.consent.contact.onion.clone());
        consent.recipient_peer = recipient.to_string();
        let card = issue(&subject, consent, NOW).unwrap();
        let args = [
            "verify".to_string(),
            profile.to_str().unwrap().to_owned(),
            card.consent.contact.hub_id.clone(),
            card.consent.contact.peer_id.clone(),
            card.consent.introducer_peer.clone(),
        ];
        let line = serde_json::to_string(&card).unwrap() + "\n";
        assert!(run_with_clock(&args, line.as_bytes(), || Ok(NOW)).is_ok());
        let clock = Cell::new(NOW);
        let delayed = DelayedCard {
            bytes: line.as_bytes(),
            clock: &clock,
        };
        assert_eq!(
            run_with_clock(&args, BufReader::new(delayed), || Ok(clock.get())),
            Err(INVALID)
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn command_flow_requires_each_operators_own_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let profiles = ["subject", "introducer", "recipient"].map(|name| root.join(name));
        let ids = profiles.each_ref().map(|path| {
            crate::identity::init(path)
                .unwrap()
                .public()
                .to_peer_id()
                .to_string()
        });
        let [subject, introducer, recipient] = ids.each_ref().map(String::as_str);
        let paths = profiles.each_ref().map(|path| path.to_str().unwrap());
        let hub = &fixture().consent.contact.hub_id;
        let input = json!({
            "hub_id": hub,
            "onion": format!("{}.onion:9451", "a".repeat(56)),
            "introducer_peer": introducer,
            "recipient_peer": recipient,
            "lifetime_secs": 60,
        });
        // Windows also retains a write lock after initializing the identity.
        // Compare every initialized file, independent of directory entry order.
        let snapshot = |profile: &Path| {
            std::fs::read_dir(profile)
                .unwrap()
                .map(|entry| {
                    let entry = entry.unwrap();
                    (entry.file_name(), std::fs::read(entry.path()).unwrap())
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let snapshots = profiles.each_ref().map(|path| snapshot(path));
        let call = |args: &[&str], body: &str, now| {
            let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
            run_with_clock(&args, format!("{body}\n").as_bytes(), || Ok(now))
        };
        let card = call(&["issue", paths[0]], &input.to_string(), NOW).unwrap();
        let forwarded = call(&["forward", paths[1], hub, subject, recipient], &card, NOW).unwrap();
        assert_eq!(forwarded, card);
        assert_eq!(
            call(&["forward", paths[2], hub, subject, recipient], &card, NOW),
            Err(INVALID)
        );
        assert_eq!(
            call(&["verify", paths[1], hub, subject, introducer], &card, NOW),
            Err(INVALID)
        );
        assert_eq!(
            call(
                &["verify", paths[2], hub, subject, introducer],
                &card,
                NOW + 60_000
            ),
            Err(INVALID)
        );
        let result = call(
            &["verify", paths[2], hub, subject, introducer],
            &forwarded,
            NOW,
        )
        .unwrap();
        let result: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(result["peer_id"], subject);
        assert_eq!(result["onion"], input["onion"]);
        assert_eq!(result.as_object().unwrap().len(), 5);
        for (path, before) in profiles.iter().zip(snapshots) {
            assert!(
                snapshot(path) == before,
                "contact command changed a profile"
            );
        }
    }
}
