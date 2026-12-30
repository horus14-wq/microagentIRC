//! Operator-approved machine grants and the bounded two-document enrollment exchange.

use super::pairs::{self, DbResult, sql};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

const SCHEMA: &str = include_str!("../../assets/sql/federation-grants.sql");
const MAX_DOCUMENT_BYTES: usize = 2048;
const PENDING_MS: i64 = 15 * 60 * 1000;
const MAX_MACHINES: i64 = 32;
const GRANT_COLUMNS: &str =
    "peer_id, auth_public_key, label, hub_id, generation, state, expires_ms, activated_ms";

/// Public keys and optional local label submitted by one machine.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct JoinRequest {
    pub v: u8,
    pub peer: String,
    pub auth: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
}

/// Portable operator approval, bound to both public keys from the request
/// and the hub's stable identity and verified endpoint.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct JoinApproval {
    pub v: u8,
    pub peer: String,
    pub auth: String,
    pub hub: String,
    pub onion: String,
    pub pin: String,
    pub expires_ms: i64,
}

/// Operator-approved network address and local Noise pin for enrolling spokes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Endpoint {
    pub hub: String,
    pub onion: String,
    pub pin: String,
}

/// Durable lifecycle of a machine grant. Expired is derived from the clock
/// until the operator reapproves or revokes the pending record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GrantState {
    Pending,
    Active,
    Expired,
    Revoked,
}

impl GrantState {
    /// Stable state name for local administrative status.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Active => "active",
            Self::Expired => "expired",
            Self::Revoked => "revoked",
        }
    }
}

/// A machine's scoped hub access. Agent identity remains subject to the named
/// session and seat rules independently of this record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Grant {
    pub peer: String,
    pub auth: String,
    pub label: String,
    pub hub: String,
    pub state: GrantState,
    pub generation: i64,
    pub expires_ms: i64,
    pub activated_ms: Option<i64>,
}

fn valid_peer(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| {
            b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz".contains(&byte)
        })
}

fn valid_auth(value: &str) -> bool {
    value.len() == 52
        && value
            .bytes()
            .all(|byte| matches!(byte, b'A'..=b'Z' | b'2'..=b'7'))
}

fn valid_onion(value: &str) -> bool {
    let Some((hostname, port)) = value.rsplit_once(':') else {
        return false;
    };
    let Some(label) = hostname.strip_suffix(".onion") else {
        return false;
    };
    label.len() == 56
        && label
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'2'..=b'7'))
        && !port.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|value| value != 0)
}

fn valid_request(request: &JoinRequest) -> bool {
    request.v == 1
        && valid_peer(&request.peer)
        && valid_auth(&request.auth)
        && request.label.len() <= 40
        && request
            .label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b' ' | b'_' | b'-'))
}

fn valid_approval(approval: &JoinApproval) -> bool {
    approval.v == 1
        && valid_peer(&approval.peer)
        && valid_auth(&approval.auth)
        && pairs::valid_id(&approval.hub)
        && valid_onion(&approval.onion)
        && valid_peer(&approval.pin)
        && approval.peer != approval.pin
        && approval.expires_ms > 0
}

/// Decode one bounded public request. Unknown and duplicate fields fail closed.
pub(crate) fn parse_request(document: &[u8]) -> DbResult<JoinRequest> {
    if document.len() > MAX_DOCUMENT_BYTES {
        return Err("invalid enrollment request".into());
    }
    let request: JoinRequest =
        serde_json::from_slice(document).map_err(|_| "invalid enrollment request".to_owned())?;
    if !valid_request(&request) {
        return Err("invalid enrollment request".into());
    }
    Ok(request)
}

fn encode(document: &impl Serialize, error: &str) -> DbResult<String> {
    let mut output = serde_json::to_string(document).map_err(|_| error.to_owned())?;
    output.push('\n');
    if output.len() > MAX_DOCUMENT_BYTES {
        return Err(error.into());
    }
    Ok(output)
}

/// Produce a single compact approval, ending in one newline.
pub(crate) fn encode_approval(approval: &JoinApproval) -> DbResult<String> {
    if !valid_approval(approval) {
        return Err("invalid enrollment approval".into());
    }
    encode(approval, "invalid enrollment approval")
}

/// Parse the approval syntax for contract tests. The importing client also
/// checks its own pending request and the clock before storing a route.
#[cfg(test)]
pub(crate) fn parse_approval(document: &[u8]) -> DbResult<JoinApproval> {
    if document.len() > MAX_DOCUMENT_BYTES {
        return Err("invalid enrollment approval".into());
    }
    let approval: JoinApproval =
        serde_json::from_slice(document).map_err(|_| "invalid enrollment approval".to_owned())?;
    if !valid_approval(&approval) {
        return Err("invalid enrollment approval".into());
    }
    Ok(approval)
}

/// Produce a canonical compact request for contract tests.
#[cfg(test)]
pub(crate) fn encode_request(request: &JoinRequest) -> DbResult<String> {
    if !valid_request(request) {
        return Err("invalid enrollment request".into());
    }
    encode(request, "invalid enrollment request")
}

/// Apply the additive grants schema after the existing hub and pair migrations.
pub(crate) fn migrate(db: &Connection) -> DbResult<()> {
    db.execute_batch(SCHEMA).map_err(sql)
}

/// Read the approved enrollment endpoint without exposing any private key.
pub(crate) fn endpoint(db: &Connection) -> DbResult<Option<Endpoint>> {
    db.query_row(
        "SELECT hub_id, onion, pin FROM federation_spoke_endpoint WHERE singleton = 1",
        [],
        |row| {
            Ok(Endpoint {
                hub: row.get(0)?,
                onion: row.get(1)?,
                pin: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(sql)
}

/// Configure the initial verified endpoint. Repeating the same configuration
/// is harmless. An existing identity requires the explicit address move API.
pub(crate) fn configure_endpoint(
    db: &mut Connection,
    onion: &str,
    pin: &str,
) -> DbResult<Endpoint> {
    if !valid_onion(onion) || !valid_peer(pin) {
        return Err("invalid enrollment endpoint".into());
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let local = pairs::local(&tx)?.ok_or("federation disabled")?;
    if let Some(existing) = endpoint(&tx)? {
        if existing.onion == onion && existing.pin == pin {
            return Ok(existing);
        }
        return Err("explicit enrollment address move required".into());
    }
    tx.execute(
        "INSERT INTO federation_spoke_endpoint(singleton, hub_id, onion, pin) VALUES(1, ?1, ?2, ?3)",
        params![local.hub_id, onion, pin],
    ).map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(Endpoint {
        hub: local.hub_id,
        onion: onion.into(),
        pin: pin.into(),
    })
}

/// Change the verified onion endpoint while keeping the approved hub pin and
/// full stable ID. The administrator must supply the previously pinned key.
pub(crate) fn move_address(
    db: &mut Connection,
    onion: &str,
    expected_pin: &str,
) -> DbResult<Endpoint> {
    if !valid_onion(onion) || !valid_peer(expected_pin) {
        return Err("invalid enrollment endpoint".into());
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let mut endpoint = endpoint(&tx)?.ok_or("enrollment endpoint unavailable")?;
    if endpoint.pin != expected_pin {
        return Err("unexpected enrollment peer".into());
    }
    tx.execute(
        "UPDATE federation_spoke_endpoint SET onion = ?1 WHERE singleton = 1",
        [onion],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)?;
    endpoint.onion = onion.into();
    Ok(endpoint)
}

fn read_grant(row: &Row<'_>, now: i64) -> rusqlite::Result<Grant> {
    let raw: String = row.get(5)?;
    let expires_ms: i64 = row.get(6)?;
    let state = match raw.as_str() {
        "pending" if expires_ms <= now => GrantState::Expired,
        "pending" => GrantState::Pending,
        "active" => GrantState::Active,
        "revoked" => GrantState::Revoked,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    Ok(Grant {
        peer: row.get(0)?,
        auth: row.get(1)?,
        label: row.get(2)?,
        hub: row.get(3)?,
        state,
        generation: row.get(4)?,
        expires_ms,
        activated_ms: row.get(7)?,
    })
}

/// Read the grant lifecycle, applying the pending expiration boundary.
pub(crate) fn get(db: &Connection, now: i64, peer: &str) -> DbResult<Option<Grant>> {
    db.query_row(
        &format!("SELECT {GRANT_COLUMNS} FROM federation_machine_grant WHERE peer_id = ?1"),
        [peer],
        |row| read_grant(row, now),
    )
    .optional()
    .map_err(sql)
}

/// Supply bounded transport pins, including recent denials for authenticated status.
///
/// Admission at the Noise layer only permits an activation request. A revoked
/// generation tears down its prior stream, then receives a refusal at activation.
pub(crate) fn pins(db: &Connection, now: i64) -> DbResult<std::collections::BTreeMap<String, i64>> {
    let mut stmt = db
        .prepare_cached(
            "SELECT peer_id, generation FROM federation_machine_grant
         WHERE state = 'active' OR (state = 'pending' AND expires_ms > ?1)
         UNION ALL SELECT peer_id, generation FROM (
            SELECT peer_id, generation FROM federation_machine_grant
            WHERE state = 'revoked' OR (state = 'pending' AND expires_ms <= ?1)
            ORDER BY expires_ms DESC, peer_id LIMIT ?2
         )",
        )
        .map_err(sql)?;
    let rows = stmt
        .query_map(rusqlite::params![now, MAX_MACHINES], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .map_err(sql)?;
    rows.collect::<Result<_, _>>().map_err(sql)
}

/// List grants locally, including expired and revoked records.
pub(crate) fn list(db: &Connection, now: i64) -> DbResult<Vec<Grant>> {
    let mut stmt = db
        .prepare_cached(&format!(
            "SELECT {GRANT_COLUMNS} FROM federation_machine_grant ORDER BY peer_id",
        ))
        .map_err(sql)?;
    let rows = stmt
        .query_map([], |row| read_grant(row, now))
        .map_err(sql)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(sql)
}

fn approval(endpoint: Endpoint, request: &JoinRequest, expires_ms: i64) -> JoinApproval {
    JoinApproval {
        v: 1,
        peer: request.peer.clone(),
        auth: request.auth.clone(),
        hub: endpoint.hub,
        onion: endpoint.onion,
        pin: endpoint.pin,
        expires_ms,
    }
}

/// Store a pending grant for both approved public keys in one transaction.
/// Retrying a live approval does not extend its lifetime or change its epoch.
pub(crate) fn approve(
    db: &mut Connection,
    now: i64,
    request: &JoinRequest,
) -> DbResult<JoinApproval> {
    if !valid_request(request) {
        return Err("invalid enrollment request".into());
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let endpoint = endpoint(&tx)?.ok_or("enrollment endpoint unavailable")?;
    if endpoint.pin == request.peer {
        return Err("cannot enroll this hub as its own machine".into());
    }
    let current = get(&tx, now, &request.peer)?;
    if let Some(grant) = &current {
        if request.auth != grant.auth {
            return Err("machine enrollment keys changed".into());
        }
        if matches!(grant.state, GrantState::Pending | GrantState::Active) {
            return Ok(approval(endpoint, request, grant.expires_ms));
        }
    }
    let occupied: i64 = tx
        .query_row(
            "SELECT count(*) FROM federation_machine_grant
        WHERE state = 'active' OR (state = 'pending' AND expires_ms > ?1)",
            [now],
            |row| row.get(0),
        )
        .map_err(sql)?;
    if occupied >= MAX_MACHINES {
        return Err("machine grant limit reached".into());
    }
    let in_use: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM federation_machine_grant
            WHERE auth_public_key = ?1 AND peer_id <> ?2)",
            params![request.auth, request.peer],
            |row| row.get(0),
        )
        .map_err(sql)?;
    if in_use {
        return Err("machine Tor credential already in use".into());
    }
    let generation = current
        .map_or(Some(1), |grant| grant.generation.checked_add(1))
        .ok_or("machine grant generation exhausted")?;
    let expires_ms = now
        .checked_add(PENDING_MS)
        .filter(|expires| *expires > 0)
        .ok_or("invalid enrollment clock")?;
    tx.execute(
        "INSERT INTO federation_machine_grant(peer_id, auth_public_key, label, hub_id, generation,
            state, expires_ms, activated_ms)
        VALUES(?1, ?2, ?3, ?4, ?5, 'pending', ?6, NULL)
        ON CONFLICT(peer_id) DO UPDATE SET label = excluded.label, generation = excluded.generation,
            state = 'pending', expires_ms = excluded.expires_ms, activated_ms = NULL",
        params![
            request.peer,
            request.auth,
            request.label,
            endpoint.hub,
            generation,
            expires_ms
        ],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(approval(endpoint, request, expires_ms))
}

/// Start the grant on its first verified Noise connection. A lost response
/// and subsequent connection recover the same already-active generation.
pub(crate) fn activate(
    db: &mut Connection,
    now: i64,
    verified_peer: &str,
) -> DbResult<Option<Grant>> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let Some(mut grant) = get(&tx, now, verified_peer)? else {
        return Ok(None);
    };
    match grant.state {
        GrantState::Active => return Ok(Some(grant)),
        GrantState::Pending => {}
        GrantState::Expired | GrantState::Revoked => return Ok(None),
    }
    tx.execute(
        "UPDATE federation_machine_grant SET state = 'active', activated_ms = ?2 WHERE peer_id = ?1",
        params![verified_peer, now],
    ).map_err(sql)?;
    tx.commit().map_err(sql)?;
    grant.state = GrantState::Active;
    grant.activated_ms = Some(now);
    Ok(Some(grant))
}

/// Authorize one operation on a live scoped stream against current grant state.
pub(crate) fn authorize(db: &Connection, verified_peer: &str, generation: i64) -> DbResult<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM federation_machine_grant WHERE peer_id = ?1
            AND generation = ?2 AND state = 'active')",
        params![verified_peer, generation],
        |row| row.get(0),
    )
    .map_err(sql)
}

/// Deauthorize one machine and all of its current stream generations.
/// The hub must signal the network process after the transaction commits.
pub(crate) fn revoke(db: &mut Connection, peer: &str) -> DbResult<Option<Grant>> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let Some(mut grant) = get(&tx, i64::MIN, peer)? else {
        return Ok(None);
    };
    if grant.state == GrantState::Revoked {
        return Ok(Some(grant));
    }
    grant.state = GrantState::Revoked;
    grant.generation = grant
        .generation
        .checked_add(1)
        .ok_or("machine grant generation exhausted")?;
    tx.execute(
        "UPDATE federation_machine_grant SET state = 'revoked', generation = ?2 WHERE peer_id = ?1",
        params![peer, grant.generation],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(Some(grant))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::pairs::tests::{
        add_agent, approval as pair_approval, fixture, migrate_fixture,
    };

    const NOW: i64 = 1_700_000_000_000;
    const PIN: &str = "HubPin99";

    fn onion(letter: char) -> String {
        format!("{}.onion:4242", letter.to_string().repeat(56))
    }

    fn request(index: usize) -> JoinRequest {
        JoinRequest {
            v: 1,
            peer: format!("Machine{}{}", index / 8 + 1, index % 8 + 1),
            auth: format!(
                "{}{}{}",
                char::from(b'A' + (index % 26) as u8),
                char::from(b'A' + (index / 26) as u8),
                "A".repeat(50)
            ),
            label: "Desk 1".into(),
        }
    }

    fn setup(db: &mut Connection) {
        migrate(db).unwrap();
        configure_endpoint(db, &onion('b'), PIN).unwrap();
    }

    #[test]
    fn join_vectors_bind_activation_to_the_correct_peer_and_clock() {
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("../../testdata/vectors/federation/join.json"))
                .unwrap();
        let line = vectors["request_line"].as_str().unwrap();
        let req = parse_request(line.as_bytes()).unwrap();
        assert_eq!(req, request(1));
        assert_eq!(encode_request(&req).unwrap(), line);
        for invalid in vectors["invalid_request_lines"].as_array().unwrap() {
            assert!(parse_request(invalid.as_str().unwrap().as_bytes()).is_err());
        }
        for case in vectors["activation"].as_array().unwrap() {
            let mut db = fixture();
            setup(&mut db);
            let approval = approve(&mut db, NOW, &req).unwrap();
            assert_eq!(approval.expires_ms - NOW, vectors["max_expiry_ms"]);
            let now = NOW + case["after_ms"].as_i64().unwrap();
            let peer = case["peer"].as_str().unwrap();
            let result = activate(&mut db, now, peer).unwrap();
            assert_eq!(result.is_some(), case["activated"], "{case}");
            let grant = get(&db, now, &req.peer).unwrap().unwrap();
            assert_eq!(grant.state.as_str(), case["result"], "{case}");
            if let Some(first) = result {
                // A lost reply must not strand an active peer when the request expires.
                let retry = activate(&mut db, approval.expires_ms + 1, peer).unwrap();
                assert_eq!(retry, Some(first));
                assert_eq!(list(&db, approval.expires_ms + 1).unwrap(), vec![grant]);
            }
        }
    }

    #[test]
    fn compact_portable_documents_bind_two_keys_and_reject_ambiguous_input() {
        let mut db = fixture();
        setup(&mut db);
        let req = request(1);
        let encoded = encode_request(&req).unwrap();
        assert_eq!(
            encoded,
            format!(
                "{{\"v\":1,\"peer\":\"{}\",\"auth\":\"{}\",\"label\":\"Desk 1\"}}\n",
                req.peer, req.auth
            ),
        );
        assert_eq!(parse_request(encoded.as_bytes()).unwrap(), req);
        let without_label = encoded.replace(",\"label\":\"Desk 1\"", "");
        assert_eq!(parse_request(without_label.as_bytes()).unwrap().label, "");
        assert!(parse_request(encoded.replace("\"v\":1", "\"v\":1,\"v\":1").as_bytes()).is_err());
        assert!(parse_request(encoded.replace("\"label\"", "\"privateKey\"").as_bytes()).is_err());
        let oversized = format!("{encoded}{}", " ".repeat(MAX_DOCUMENT_BYTES));
        assert!(parse_request(oversized.as_bytes()).is_err());

        let approved = approve(&mut db, NOW, &req).unwrap();
        let document = encode_approval(&approved).unwrap();
        assert_eq!(
            document,
            format!(
                "{{\"v\":1,\"peer\":\"{}\",\"auth\":\"{}\",\"hub\":\"{}\",\"onion\":\"{}\",\"pin\":\"{PIN}\",\"expiresMs\":{}}}\n",
                req.peer,
                req.auth,
                approved.hub,
                onion('b'),
                NOW + PENDING_MS
            ),
        );
        assert_eq!(parse_approval(document.as_bytes()).unwrap(), approved);
        assert!(parse_approval(document.replace("\"pin\"", "\"unknown\"").as_bytes()).is_err());
        assert!(parse_approval(document.replace("\"v\":1", "\"v\":1,\"v\":1").as_bytes()).is_err());
        assert_eq!(approve(&mut db, NOW + 1, &req).unwrap(), approved);
    }

    #[test]
    fn activation_and_revocation_preserve_existing_seats_and_pending_inbox() {
        let mut db = fixture();
        setup(&mut db);
        add_agent(&db, "Alice");
        db.execute_batch(
            "INSERT INTO message(at_ms, sender, kind, body) VALUES(1,'Bob','pm','pending');
             INSERT INTO delivery(message_id, recipient) VALUES(1,'Alice');",
        )
        .unwrap();
        let expired = request(1);
        approve(&mut db, NOW, &expired).unwrap();
        assert!(activate(&mut db, NOW, "WrongPeer").unwrap().is_none());
        assert!(
            activate(&mut db, NOW + PENDING_MS, &expired.peer)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            get(&db, NOW + PENDING_MS, &expired.peer)
                .unwrap()
                .unwrap()
                .state,
            GrantState::Expired
        );

        let pending = request(2);
        approve(&mut db, NOW, &pending).unwrap();
        let revoked = revoke(&mut db, &pending.peer).unwrap().unwrap();
        assert_eq!(revoked.state, GrantState::Revoked);
        assert_eq!(revoke(&mut db, &pending.peer).unwrap(), Some(revoked));
        assert!(activate(&mut db, NOW, &pending.peer).unwrap().is_none());

        let active = request(3);
        let different = request(4);
        approve(&mut db, NOW, &active).unwrap();
        approve(&mut db, NOW, &different).unwrap();
        let first = activate(&mut db, NOW + 10, &active.peer).unwrap().unwrap();
        let other = activate(&mut db, NOW + 20, &different.peer)
            .unwrap()
            .unwrap();
        assert_eq!(first.state, GrantState::Active);
        assert_eq!(
            activate(&mut db, NOW + PENDING_MS, &active.peer).unwrap(),
            Some(first.clone())
        );
        assert!(authorize(&db, &active.peer, first.generation).unwrap());
        let revoked = revoke(&mut db, &active.peer).unwrap().unwrap();
        assert!(revoked.generation > first.generation);
        assert!(!authorize(&db, &active.peer, first.generation).unwrap());
        assert!(authorize(&db, &different.peer, other.generation).unwrap());
        let seat: String = db
            .query_row("SELECT seat FROM agent WHERE name = 'Alice'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(seat, "seat-Alice");
        let deliveries: i64 = db
            .query_row(
                "SELECT count(*) FROM delivery WHERE delivered_ms IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(deliveries, 1);
    }

    #[test]
    fn simultaneous_activation_and_restart_keep_one_active_generation() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hub.db");
        let mut db = Connection::open(&path).unwrap();
        migrate_fixture(&db);
        pairs::initialize(&mut db, "LocalHub").unwrap();
        setup(&mut db);
        let req = request(1);
        approve(&mut db, NOW, &req).unwrap();
        drop(db);

        let barrier = std::sync::Barrier::new(2);
        let (left, right) = std::thread::scope(|scope| {
            let activate_at = |time| {
                let mut db = Connection::open(&path).unwrap();
                db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
                barrier.wait();
                activate(&mut db, time, &req.peer).unwrap().unwrap()
            };
            let first = scope.spawn(move || activate_at(NOW + 1));
            let second = scope.spawn(move || activate_at(NOW + 2));
            (first.join().unwrap(), second.join().unwrap())
        });
        assert_eq!(left, right);
        let mut db = Connection::open(&path).unwrap();
        migrate_fixture(&db);
        migrate(&db).unwrap();
        assert_eq!(list(&db, NOW + PENDING_MS).unwrap(), vec![left.clone()]);
        assert_eq!(
            activate(&mut db, NOW + PENDING_MS, &req.peer).unwrap(),
            Some(left)
        );
    }

    #[test]
    fn roles_remain_separate_and_address_move_preserves_pins() {
        let mut db = fixture();
        setup(&mut db);
        let pair = pairs::approve(&mut db, &pair_approval(1)).unwrap();
        let mut machine = request(0);
        assert_eq!(machine.auth, pair.auth_public_key);
        assert!(
            approve(&mut db, NOW, &machine)
                .unwrap_err()
                .contains("pairing credentials")
        );
        machine.auth = "B".repeat(52);
        let good = approve(&mut db, NOW, &machine).unwrap();
        let mut candidate = pair_approval(2);
        candidate.peer_id.clone_from(&machine.peer);
        assert!(
            pairs::approve(&mut db, &candidate)
                .unwrap_err()
                .contains("machine grant credentials")
        );
        assert!(pairs::by_peer(&db, &machine.peer).unwrap().is_none());
        assert!(activate(&mut db, NOW, &pair.peer_id).unwrap().is_none());
        assert!(move_address(&mut db, &onion('c'), "WrongPeer").is_err());
        let moved = move_address(&mut db, &onion('c'), PIN).unwrap();
        assert_eq!(moved.hub, good.hub);
        assert_eq!(moved.pin, PIN);
        let repeated = approve(&mut db, NOW + 1, &machine).unwrap();
        assert_eq!(repeated.onion, moved.onion);
        assert_eq!(repeated.expires_ms, good.expires_ms);
        assert_eq!(pairs::get(&db, &pair.hub_id).unwrap(), Some(pair));
    }

    #[test]
    fn paired_peer_cannot_be_enrolled_even_after_pair_revocation() {
        let mut db = fixture();
        setup(&mut db);
        let machine = request(1);
        let mut candidate = pair_approval(1);
        candidate.peer_id.clone_from(&machine.peer);
        assert_ne!(candidate.auth_public_key, machine.auth);
        let pair = pairs::approve(&mut db, &candidate).unwrap();

        assert!(
            approve(&mut db, NOW, &machine)
                .unwrap_err()
                .contains("pairing credentials cannot authorize a machine grant")
        );
        assert_eq!(pairs::approve(&mut db, &candidate).unwrap(), pair);
        assert!(get(&db, NOW, &machine.peer).unwrap().is_none());

        let revoked = pairs::revoke(&mut db, &pair.hub_id).unwrap();
        assert!(
            approve(&mut db, NOW, &machine)
                .unwrap_err()
                .contains("pairing credentials cannot authorize a machine grant")
        );
        assert_eq!(pairs::get(&db, &pair.hub_id).unwrap(), Some(revoked));
    }

    #[test]
    fn machine_peer_cannot_become_a_pair_or_replacement_after_revocation() {
        let mut db = fixture();
        setup(&mut db);
        let machine = request(1);
        let original_approval = approve(&mut db, NOW, &machine).unwrap();
        let mut collision = pair_approval(1);
        collision.peer_id.clone_from(&machine.peer);
        assert_ne!(collision.auth_public_key, machine.auth);
        assert!(
            pairs::approve(&mut db, &collision)
                .unwrap_err()
                .contains("machine grant credentials cannot authorize a hub pairing")
        );
        let other = pairs::approve(&mut db, &pair_approval(2)).unwrap();
        assert!(
            pairs::replace_peer(&mut db, &other.hub_id, &machine.peer, &"C".repeat(52))
                .unwrap_err()
                .contains("machine grant credentials cannot authorize a hub pairing")
        );
        assert_eq!(pairs::get(&db, &other.hub_id).unwrap(), Some(other));
        assert_eq!(
            approve(&mut db, NOW + 1, &machine).unwrap(),
            original_approval
        );
        let active = activate(&mut db, NOW + 2, &machine.peer).unwrap().unwrap();
        assert!(
            pairs::approve(&mut db, &collision)
                .unwrap_err()
                .contains("machine grant credentials cannot authorize a hub pairing")
        );
        assert_eq!(get(&db, NOW + 2, &machine.peer).unwrap(), Some(active));

        let revoked = revoke(&mut db, &machine.peer).unwrap().unwrap();
        assert!(
            pairs::approve(&mut db, &collision)
                .unwrap_err()
                .contains("machine grant credentials cannot authorize a hub pairing")
        );
        assert_eq!(get(&db, NOW, &machine.peer).unwrap(), Some(revoked));
    }

    #[test]
    fn expired_machine_peer_remains_reserved_against_pairing() {
        let mut db = fixture();
        setup(&mut db);
        let machine = request(1);
        approve(&mut db, NOW, &machine).unwrap();
        let expired = get(&db, NOW + PENDING_MS, &machine.peer).unwrap().unwrap();
        assert_eq!(expired.state, GrantState::Expired);
        let mut collision = pair_approval(1);
        collision.peer_id.clone_from(&machine.peer);
        assert!(
            pairs::approve(&mut db, &collision)
                .unwrap_err()
                .contains("machine grant credentials cannot authorize a hub pairing")
        );
        assert_eq!(
            get(&db, NOW + PENDING_MS, &machine.peer).unwrap(),
            Some(expired)
        );
    }

    #[test]
    fn pair_replacement_invalidates_the_old_generation_and_frees_the_old_peer() {
        let mut db = fixture();
        setup(&mut db);
        let original = pairs::approve(&mut db, &pair_approval(1)).unwrap();
        let replaced = pairs::replace_peer(
            &mut db,
            &original.hub_id,
            "ReplacementPeer",
            &"C".repeat(52),
        )
        .unwrap();
        assert!(replaced.generation > original.generation);
        assert!(pairs::by_peer(&db, &original.peer_id).unwrap().is_none());
        assert!(
            !pairs::set_incompatible(&mut db, &original.hub_id, original.generation, true).unwrap()
        );
        assert_eq!(
            pairs::by_peer(&db, &replaced.peer_id).unwrap(),
            Some(replaced)
        );

        let mut machine = request(1);
        machine.peer = original.peer_id;
        assert_ne!(machine.auth, original.auth_public_key);
        assert!(approve(&mut db, NOW, &machine).is_ok());
    }

    #[test]
    fn pending_and_active_grants_share_a_bounded_capacity() {
        let mut db = fixture();
        setup(&mut db);
        for index in 0..MAX_MACHINES as usize {
            let grant = request(index);
            approve(&mut db, NOW, &grant).unwrap();
            if index == 0 {
                activate(&mut db, NOW, &grant.peer).unwrap().unwrap();
            }
        }
        let next = request(MAX_MACHINES as usize);
        assert_eq!(
            approve(&mut db, NOW + PENDING_MS - 1, &next).unwrap_err(),
            "machine grant limit reached",
        );
        assert!(approve(&mut db, NOW + PENDING_MS, &next).is_ok());
        let kept = get(&db, NOW + PENDING_MS, &request(0).peer)
            .unwrap()
            .unwrap();
        assert_eq!(kept.state, GrantState::Active);
    }
}
