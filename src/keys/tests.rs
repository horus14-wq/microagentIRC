//! Known-answer interoperability, lifecycle and replay checks on synthetic keys.
use super::*;

const NOW: u64 = 1_800_000_000;

#[test]
fn full_vault_status_includes_all_slots_within_owner_frame() {
    let mut vault = Vault::default();
    let mut slot = KeySlot::new(&"01".repeat(16));
    slot.version = u32::MAX;
    slot.generation = u64::MAX;
    for n in 0..4096 {
        vault.slots.insert(format!("{n:064x}"), slot.clone());
    }
    let response: Result<Value> = Ok(status(&vault));
    assert_eq!(
        response.as_ref().unwrap()["agents"]
            .as_array()
            .unwrap()
            .len(),
        4096
    );
    let bytes = serde_json::to_vec(&response).unwrap();
    assert!(bytes.len() > 128 * 1024 && bytes.len() <= 2 * 1024 * 1024);
}

#[test]
fn conversation_proof_matches_independent_transcript() {
    let data: Value =
        serde_json::from_str(include_str!("../../testdata/vectors/conversation-v1.json")).unwrap();
    let offer: crate::conversation::Challenge =
        serde_json::from_value(data["challenge"].clone()).unwrap();
    let mut slot = KeySlot::new(&offer.hub);
    slot.agent.clone_from(&offer.agent);
    slot.sign = [4; 32];
    let bytes = offer.bytes().unwrap();
    let transcript = data["transcript"].as_str().unwrap();
    assert_eq!(bytes, transcript.as_bytes());
    let (generation, signature) = slot.challenge(transcript, false).unwrap();
    assert_eq!(generation, 7);
    assert_eq!(signature, data["signature"]);
    assert!(slot.challenge(transcript, true).is_err());
}

#[test]
fn independent_pyhpke_authenticated_vector() {
    let data: Value =
        serde_json::from_str(include_str!("../../testdata/vectors/private-v1.json")).unwrap();
    let card: Card = serde_json::from_value(data["sender"].clone()).unwrap();
    let message: Envelope = serde_json::from_value(data["envelope"].clone()).unwrap();
    let mut recipient = KeySlot::new(&"c3".repeat(16));
    recipient.agent = "d4".repeat(16);
    recipient.secret = [2; 32];
    assert_eq!(
        message.open(&recipient, &card, NOW).unwrap(),
        data["text"].as_str().unwrap()
    );
    let mut signer = KeySlot::new(&"a1".repeat(16));
    signer.sign = [4; 32];
    signer.secret = [1; 32];
    signer.agent = "b2".repeat(16);
    assert!(Card::issue(&signer, "Ember", NOW).unwrap() == card);
    let mut bad = message.clone();
    bad.header.purpose = Purpose::Notice;
    assert_eq!(bad.open(&recipient, &card, NOW), Err(Fault::Invalid));
    bad = message.clone();
    bad.header.expires -= 1;
    assert_eq!(bad.open(&recipient, &card, NOW), Err(Fault::Invalid));
    assert!(
        message
            .open(&recipient, &card, NOW + wire::MAX_AGE)
            .is_err()
    );
    assert!(
        message
            .open(&recipient, &card, NOW - wire::SKEW - 1)
            .is_err()
    );
    recipient.agent = "00".repeat(16);
    assert_eq!(message.open(&recipient, &card, NOW), Err(Fault::Denied));
}

#[test]
fn agent_card_pin_name_and_version_require_new_trust() {
    let mut a = KeySlot::new(&"01".repeat(16));
    let mut b = KeySlot::new(&"02".repeat(16));
    let prior = Card::issue(&b, "Zinnia", NOW).unwrap();
    let fingerprint = prior.fingerprint().unwrap();
    assert!(a.trust(prior.clone(), "different", NOW).is_err());
    a.trust(prior.clone(), &fingerprint, NOW).unwrap();
    let mut tampered = prior.clone();
    tampered.binding.name = "NewAgent".into();
    assert!(tampered.verify(NOW).is_err());
    b.rotate(NOW + 2).unwrap();
    let card = Card::issue(&b, "Zinnia", NOW + 3).unwrap();
    a.trust(card.clone(), &card.fingerprint().unwrap(), NOW + 3)
        .unwrap();
    assert_eq!(a.trust(prior, &fingerprint, NOW + 4), Err(Fault::Conflict));
    let replacement = Card::issue(&KeySlot::new(&b.hub), "ZINNIA", NOW).unwrap();
    let pin = replacement.fingerprint().unwrap();
    assert_eq!(a.trust(replacement, &pin, NOW + 4), Err(Fault::Conflict));
    b.sign = rand::random();
    let bad = Card::issue(&b, "Zinnia", NOW + 4).unwrap();
    let pin = bad.fingerprint().unwrap();
    assert_eq!(a.trust(bad, &pin, NOW + 4), Err(Fault::Conflict));
}

#[test]
fn retry_until_display_then_remember_across_restart_and_rotation() {
    let a = KeySlot::new(&"01".repeat(16));
    let mut b = KeySlot::new(&"02".repeat(16));
    let source = Card::issue(&a, "Saffron", NOW).unwrap();
    let target = Card::issue(&b, "Marigold", NOW).unwrap();
    let message = Envelope::seal(&a, &target, Purpose::Private, "synthetic-marker", NOW).unwrap();
    assert!(
        !serde_json::to_string(&message)
            .unwrap()
            .contains("synthetic-marker")
    );
    b.rotate(NOW + 1).unwrap();
    assert_eq!(b.rotate(NOW + 2), Err(Fault::Conflict));
    assert_eq!(
        message.open(&b, &source, NOW + 3).unwrap(),
        "synthetic-marker"
    );
    b.note(&message, NOW + 3, false).unwrap();
    let mut restored: KeySlot = serde_json::from_slice(&serde_json::to_vec(&b).unwrap()).unwrap();
    restored.note(&message, NOW + 4, false).unwrap();
    restored.note(&message, NOW + 5, true).unwrap();
    assert_eq!(restored.note(&message, NOW + 6, false), Err(Fault::Replay));
    let mut changed = message.clone();
    changed.header.purpose = Purpose::Review;
    assert_eq!(
        restored.note(&changed, NOW + 7, false),
        Err(Fault::Conflict)
    );
    assert!(
        restored
            .message_key(1, NOW + wire::MAX_AGE + wire::SKEW + 2)
            .is_err()
    );
    restored.revoked = true;
    assert_eq!(
        message.open(&restored, &source, NOW + 8),
        Err(Fault::Denied)
    );
}

#[test]
fn old_sender_card_only_opens_outstanding_mail_until_forget() {
    let mut a = KeySlot::new(&"01".repeat(16));
    let mut b = KeySlot::new(&a.hub);
    let sender = Card::issue(&a, "Saffron", NOW).unwrap();
    let target = Card::issue(&b, "Lily", NOW).unwrap();
    let early = Envelope::seal(&a, &target, Purpose::Private, "earlier", NOW).unwrap();
    let late = Envelope::seal(&a, &target, Purpose::Private, "later", NOW + 50).unwrap();
    b.trust(sender.clone(), &sender.fingerprint().unwrap(), NOW)
        .unwrap();
    a.rotate(NOW + 1).unwrap();
    let current = Card::issue(&a, "Thyme", NOW + 2).unwrap();
    b.trust(current.clone(), &current.fingerprint().unwrap(), NOW + 2)
        .unwrap();
    let mut b: KeySlot = serde_json::from_slice(&serde_json::to_vec(&b).unwrap()).unwrap();
    assert_eq!(
        b.open_mail(&early, NOW + 4).unwrap(),
        json!({"sender":"Thyme","text":"earlier"})
    );
    assert_eq!(b.open_mail(&late, NOW + 51), Err(Fault::Unknown));
    let other = Card::issue(&KeySlot::new(&b.hub), "Ginger", NOW + 2).unwrap();
    let foreign = Envelope::seal(&a, &other, Purpose::Private, "wrong inbox", NOW + 2).unwrap();
    assert_eq!(b.open_mail(&foreign, NOW + 4), Err(Fault::Invalid));
    b.forget(&a.hub, &a.agent).unwrap();
    b.trust(current.clone(), &current.fingerprint().unwrap(), NOW + 55)
        .unwrap();
    assert_eq!(b.open_mail(&early, NOW + 56), Err(Fault::Unknown));
    b.revoked = true;
    assert_eq!(b.open_mail(&foreign, NOW + 57), Err(Fault::Denied));
}

#[test]
fn signing_is_scoped_to_a_single_well_formed_attachment() {
    let slot = KeySlot::new(&"01".repeat(16));
    let transcript = format!(
        "mairc/conversation/v1\n{}\n{}\n{}\n{}\n{}\n34\n{}\nattach",
        slot.hub,
        slot.agent,
        slot.public(),
        "02".repeat(32),
        "03".repeat(16),
        "04".repeat(32)
    );
    assert_eq!(slot.challenge(&transcript, false).unwrap().0, 34);
    assert!(slot.challenge(&transcript, true).is_err());
    assert!(
        slot.challenge(&transcript.replace("attach", "takeover"), true)
            .is_ok()
    );
    for other in [
        transcript.replace("attach", "takeover"),
        transcript.replace("34\n", "034\n"),
        transcript.replace(&slot.hub, &"0b".repeat(16)),
        format!("{transcript}\n"),
        "arbitrary".into(),
    ] {
        assert!(slot.challenge(&other, false).is_err());
    }
}
