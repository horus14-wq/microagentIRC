//! Synthetic event, lifecycle and disposable-listener tests.

use super::*;
use nostr::prelude::SecretKey;
use tempfile::{TempDir, tempdir};

const ACTIVE: &str = include_str!("../../../testdata/vectors/federation/nostr/active.json");
const WITHDRAWN: &str = include_str!("../../../testdata/vectors/federation/nostr/withdrawn.json");
const T: u64 = 1800000000;

fn home() -> TempDir {
    let dir = tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    dir
}

fn grant(secret: &SecretKey, created: u64, withdraw: bool) -> Grant {
    let sample: Wire = serde_json::from_str(if withdraw { WITHDRAWN } else { ACTIVE }).unwrap();
    let mut listing = sample.verify(T + 1).unwrap();
    listing.expires_at = created + 86400;
    Grant {
        author: credential_for(secret).author(),
        created_at: created,
        listing,
        publish_relays: vec!["wss://relay.invalid/".into()],
        route: Route::Direct,
        nip40: true,
    }
}

fn credential_for(secret: &SecretKey) -> Credential {
    Credential::read(secret.as_secret_bytes()).unwrap()
}

fn signed(grant: &Grant, secret: &SecretKey) -> Wire {
    let mut event = grant.template().unwrap();
    event.sign(&credential_for(secret)).unwrap();
    event
}

#[test]
fn independent_vectors_and_invalid_signatures() {
    for raw in [ACTIVE, WITHDRAWN] {
        let event: Wire = serde_json::from_str(raw).unwrap();
        let body = event.verify(T + 1).unwrap();
        let expected = Wire::template(&event.pubkey, event.created_at, &body, true).unwrap();
        assert_eq!(expected.id, event.id);
        assert!(event.verify(T - 1).is_err());
        assert!(event.verify(event.created_at + 86400).is_err());
        for (field, value) in [
            ("id", json!("00".repeat(32))),
            ("sig", json!("00".repeat(64))),
            ("kind", json!(30078)),
            ("tags", json!([["d", "other"]])),
            ("tags", json!([["d", "mairc-hub"], ["expiration", "1"]])),
        ] {
            let mut invalid = json!(event);
            invalid[field] = value;
            assert!(
                serde_json::from_value::<Wire>(invalid)
                    .unwrap()
                    .verify(T + 1)
                    .is_err()
            );
        }
        for extra in [r#""kind":39762,"#, r#""extra":null,"#] {
            assert!(
                serde_json::from_str::<Wire>(&raw.replacen('{', &format!("{{{extra}"), 1)).is_err()
            );
        }
    }
}

#[test]
fn newest_state_suppresses_stale_results_across_restart() {
    let dir = home();
    let secret = SecretKey::generate();
    let first = signed(&grant(&secret, T, false), &secret);
    let mut short = grant(&secret, T + 1, false);
    short.listing.expires_at = T + 2;
    let expired = signed(&short, &secret);
    let other = SecretKey::generate();
    let duplicate = signed(&grant(&other, T, false), &other);
    for latest in [expired, signed(&grant(&secret, T + 3, true), &secret)] {
        Store::open(dir.path(), false)
            .unwrap()
            .update(|c: &mut Cache| {
                c.prune(T + 4)?;
                c.merge(first.clone(), "a", T + 4)?;
                c.merge(duplicate.clone(), "a", T + 4)?;
                c.merge(latest.clone(), "a", T + 4)?;
                c.merge(latest.clone(), "b", T + 4)
            })
            .unwrap();
        Store::open(dir.path(), false)
            .unwrap()
            .update(|c: &mut Cache| {
                c.merge(first.clone(), "a", T + 4)?;
                assert_eq!(c.authors.len(), 2);
                assert_eq!(c.authors[&first.pubkey].event.id, latest.id);
                assert_eq!(c.authors[&first.pubkey].sources.len(), 2);
                assert!(c.prune(T).is_err());
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn consent_retry_removal_and_revocation() {
    let key = SecretKey::generate();
    let mut initial = grant(&key, T, false);
    initial.publish_relays.push("wss://other.invalid/".into());
    let event = signed(&initial, &key);
    let mut journal = Journal::default();
    journal.stage(&initial, event.clone(), T).unwrap();
    let mut changed = initial.clone();
    changed.route = Route::Tor("127.0.0.1:9050".parse().unwrap());
    assert_ne!(initial.approval().unwrap(), changed.approval().unwrap());
    assert!(journal.stage(&changed, event.clone(), T).is_err());
    assert!(journal.live(&event.id, T + 86400).is_err());
    assert!(
        event
            .clone()
            .sign(&credential_for(&SecretKey::generate()))
            .is_err()
    );
    assert!(Credential::read(std::io::empty()).is_err());
    let smaller = grant(&key, T + 2, false);
    assert!(
        journal
            .stage(&smaller, signed(&smaller, &key), T + 2)
            .is_err()
    );
    let mut withdrawal = grant(&key, T + 1, true);
    withdrawal.publish_relays = initial.publish_relays.clone();
    journal
        .stage(&withdrawal, signed(&withdrawal, &key), T + 1)
        .unwrap();
    assert!(journal.live(&event.id, T + 1).is_err());
    assert!(journal.stage(&initial, event, T + 1).is_err());
    assert!(
        journal
            .stage(&smaller, signed(&smaller, &key), T + 2)
            .is_err()
    );
    journal
        .current
        .as_mut()
        .unwrap()
        .outcomes
        .insert(initial.publish_relays[1].clone(), "accepted".into());
    journal
        .stage(&smaller, signed(&smaller, &key), T + 2)
        .unwrap();
}

#[test]
fn independent_allowlists_and_route_restrictions() {
    let key = SecretKey::generate();
    let initial = grant(&key, T, false);
    assert!(serde_json::from_value::<Query>(json!(initial)).is_err());
    for bad in [
        "ws://relay.invalid/",
        "wss://user@relay.invalid/",
        "wss://hidden.onion/",
        "wss://relay.invalid/?token=a",
    ] {
        assert!(Route::Direct.validate(&[bad.into()]).is_err());
    }
    assert!(
        Route::Tor("192.0.2.1:9050".parse().unwrap())
            .validate(&initial.publish_relays)
            .is_err()
    );
}

#[cfg(target_os = "linux")]
#[path = "fixture.rs"]
mod fixture;

#[test]
fn public_contact_uses_nip19_and_signed_expiry_without_tag() {
    let key = SecretKey::generate();
    let mut g = grant(&key, T, false);
    let contact = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
    g.listing.introduction = Some(Introduction::PublicKey(contact.into()));
    g.nip40 = false;
    let event = signed(&g, &key);
    assert_eq!(json!(event)["tags"], json!([["d", "mairc-hub"]]));
    assert_eq!(event.verify(T).unwrap(), g.listing);
    assert_eq!(
        wire::public_key(contact).unwrap().to_bech32().unwrap(),
        "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6"
    );
    g.listing.introduction = Some(Introduction::PublicKey("ff".repeat(32)));
    assert!(g.template().is_err());
}

#[test]
fn conflicting_revisions_converge_but_local_second_write_is_blocked() {
    let key = SecretKey::generate();
    let a = grant(&key, T, false);
    let mut b = a.clone();
    b.listing.label = Some("Other".into());
    let first = signed(&a, &key);
    let second = signed(&b, &key);
    let mut journal = Journal::default();
    journal.stage(&a, first.clone(), T).unwrap();
    assert!(journal.stage(&b, second.clone(), T).is_err());
    let winner = std::cmp::min(&first.id, &second.id);
    for (left, right) in [(&first, &second), (&second, &first)] {
        let mut cache = Cache::default();
        cache.merge(left.clone(), "a", T).unwrap();
        cache.merge(right.clone(), "b", T).unwrap();
        assert_eq!(&cache.authors[&a.author].event.id, winner);
        cache.prune(T + 86400).unwrap();
        assert!(cache.authors.is_empty());
        assert!(cache.merge(left.clone(), "a", T + 86400).is_err());
    }
}
