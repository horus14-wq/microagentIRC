//! Synthetic event, lifecycle and disposable-listener tests.

use super::*;
use nostr::prelude::SecretKey;
use tempfile::{TempDir, tempdir};

const SEED: &str = include_str!("../../../testdata/vectors/federation/nostr/seed.json");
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
    for raw in [ACTIVE, WITHDRAWN, SEED] {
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
        .record_outcome(
            &withdrawal.template().unwrap().id,
            &initial.publish_relays[1],
            "accepted",
            T + 2,
        )
        .unwrap();
    journal
        .stage(&smaller, signed(&smaller, &key), T + 2)
        .unwrap();
}

#[test]
fn shorter_revisions_and_partial_withdrawals_keep_the_old_relay_fence() {
    let dir = home();
    let key = SecretKey::generate();
    let mut first = grant(&key, T, false);
    let dropped = "wss://other.invalid/".to_owned();
    first.publish_relays.push(dropped.clone());
    let first_event = signed(&first, &key);
    let mut withdrawal = grant(&key, T + 1, true);
    withdrawal.publish_relays.clone_from(&first.publish_relays);
    let withdrawal_event = signed(&withdrawal, &key);
    let mut short = grant(&key, T + 2, false);
    short.publish_relays.clone_from(&first.publish_relays);
    short.listing.expires_at = T + 3;
    let short_event = signed(&short, &key);
    Store::open(dir.path(), true)
        .unwrap()
        .update(|journal: &mut Journal| {
            journal.stage(&first, first_event.clone(), T)?;
            journal.record_outcome(&first_event.id, &dropped, "unknown", T)?;
            journal.stage(&withdrawal, withdrawal_event.clone(), T + 1)?;
            journal.record_outcome(
                &withdrawal_event.id,
                &first.publish_relays[0],
                "accepted",
                T + 1,
            )?;
            journal.record_outcome(&withdrawal_event.id, &dropped, "refused", T + 1)?;
            journal.stage(&short, short_event, T + 2)?;
            assert!(
                journal
                    .record_outcome(&withdrawal_event.id, &dropped, "accepted", T + 2)
                    .is_err()
            );
            Ok(())
        })
        .unwrap();

    let smaller = grant(&key, T + 4, false);
    let smaller_event = signed(&smaller, &key);
    Store::open(dir.path(), true)
        .unwrap()
        .update(|journal: &mut Journal| {
            assert_eq!(
                journal.last_withdrawal.as_ref().unwrap()[&dropped],
                "refused"
            );
            assert_eq!(
                journal.stage(&smaller, smaller_event.clone(), T + 4),
                Err("withdraw on previous relays first or wait for expiry")
            );
            journal.stage(&smaller, smaller_event, first.listing.expires_at)
        })
        .unwrap();
}

#[test]
fn legacy_journal_retains_conservative_relay_deadline() {
    let key = SecretKey::generate();
    let mut first = grant(&key, T, false);
    first.listing.expires_at = T + 1;
    first.publish_relays.push("wss://other.invalid/".into());
    let mut journal = Journal::default();
    journal.stage(&first, signed(&first, &key), T).unwrap();
    let mut old_snapshot = json!(journal);
    old_snapshot.as_object_mut().unwrap().remove("outstanding");
    let mut journal: Journal = serde_json::from_value(old_snapshot).unwrap();
    let smaller = grant(&key, T + 2, false);
    let smaller_event = signed(&smaller, &key);
    assert_eq!(
        journal.stage(&smaller, smaller_event.clone(), T + 2),
        Err("withdraw on previous relays first or wait for expiry")
    );
    journal.stage(&smaller, smaller_event, T + 86400).unwrap();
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

fn seed_grant(secret: &SecretKey, created: u64) -> Grant {
    let mut selected = grant(secret, created, false);
    let wire: Wire = serde_json::from_str(SEED).unwrap();
    selected.listing = wire.verify(T).unwrap();
    selected.listing.expires_at = created + 3600;
    selected
}

#[test]
fn public_seed_schema_is_separate_from_contact_listings() {
    let event: Wire = serde_json::from_str(SEED).unwrap();
    let good = json!(event.verify(T).unwrap());
    for (pointer, value) in [
        ("/version", json!(1)),
        ("/capabilities", json!(["paired_direct_messages"])),
        (
            "/capabilities",
            json!(["paired_direct_messages", "directory_v3"]),
        ),
        (
            "/introduction",
            json!({"type":"https","value":"https://example.org/"}),
        ),
        ("/introduction/value/network", json!("A7".repeat(16))),
        ("/introduction/value/address", json!("192.168.1.1:4567")),
        ("/introduction/value/address", json!("[::1]:4567")),
        ("/introduction/value/address", json!("1.1.1.1:443")),
        ("/introduction/value/address", json!("relay.invalid:4567")),
        ("/introduction/value/peer_id", json!("unverified")),
    ] {
        let mut bad = good.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(Listing::parse(&bad.to_string(), T).is_err(), "{pointer}");
    }
    let mut extra = good;
    extra["introduction"]["value"]["grant"] = json!({});
    assert!(Listing::parse(&extra.to_string(), T).is_err());
}

#[test]
fn selected_revision_must_still_be_signed_current_and_in_scope() {
    let reader = home();
    let key = SecretKey::generate();
    let offer = seed_grant(&key, T);
    let event = signed(&offer, &key);
    let author = &offer.author;
    let id = &event.id;
    let dir = reader.path();
    let network = "a7".repeat(16);
    let update = |new: &Wire| {
        Store::open(dir, false)
            .unwrap()
            .update(|cache: &mut Cache| cache.merge(new.clone(), "wss://relay.invalid/", T + 2))
            .unwrap()
    };
    update(&event);
    let selected = seed(dir, author, id, &network, T + 2).unwrap();
    assert_eq!(selected.expires_at, T + 3600);
    assert_eq!(selected.seed.network, network);
    assert!(seed(dir, author, id, &"de".repeat(16), T + 2).is_err());
    assert!(seed(dir, author, &"00".repeat(32), &network, T + 2).is_err());
    assert!(
        seed(
            dir,
            &credential_for(&SecretKey::generate()).author(),
            id,
            &network,
            T + 2
        )
        .is_err()
    );
    Store::open(dir, false)
        .unwrap()
        .update(|cache: &mut Cache| {
            let mut corrupted = json!(event);
            corrupted["sig"] = json!("00".repeat(64));
            cache.authors.get_mut(author).unwrap().event =
                serde_json::from_value(corrupted).unwrap();
            Ok(())
        })
        .unwrap();
    assert!(seed(dir, author, id, &network, T + 2).is_err());
    let newer = signed(&seed_grant(&key, T + 1), &key);
    update(&newer);
    assert!(seed(dir, author, id, &network, T + 2).is_err());
    assert!(seed(dir, author, &newer.id, &network, T + 2).is_ok());
    let withdrawn = signed(&grant(&key, T + 2, true), &key);
    update(&withdrawn);
    update(&event);
    assert!(seed(dir, author, &newer.id, &network, T + 2).is_err());
    assert!(seed(dir, author, &withdrawn.id, &network, T + 2).is_err());
}

#[test]
fn expired_seed_masks_the_previous_revision() {
    let reader = home();
    let key = SecretKey::generate();
    let prior = signed(&seed_grant(&key, T), &key);
    let mut short = seed_grant(&key, T + 1);
    short.listing.expires_at = T + 10;
    let next = signed(&short, &key);
    Store::open(reader.path(), false)
        .unwrap()
        .update(|cache: &mut Cache| {
            cache.merge(prior.clone(), "wss://relay.invalid/", T + 1)?;
            cache.merge(next.clone(), "wss://relay.invalid/", T + 1)
        })
        .unwrap();
    let selected = |id: &str, now| seed(reader.path(), &prior.pubkey, id, &"a7".repeat(16), now);
    assert!(selected(&next.id, T + 9).is_ok());
    assert!(selected(&next.id, T + 10).is_err());
    assert!(selected(&prior.id, T + 10).is_err());
    assert!(selected(&next.id, T + 9).is_err());
}
