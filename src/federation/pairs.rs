//! Durable local hub identity, approved peer pins, and recipient grants.

use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

pub(crate) type DbResult<T> = Result<T, String>;

const SCHEMA: &str = include_str!("../../assets/sql/federation-pairs.sql");
const PAIR_COLUMNS: &str = "hub_id, alias, handle, peer_id, onion, auth_public_key,
    generation, active, incompatible, ingress_per_minute, ingress_burst";
const MAX_ACTIVE_PAIRS: i64 = 32;
const MAX_GRANTS: usize = 256;

pub(crate) const DEFAULT_INGRESS_PER_MINUTE: i64 = 30;
pub(crate) const DEFAULT_INGRESS_BURST: i64 = 10;

/// Local hub identity. Only the full ID is used for authorization.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LocalHub {
    pub hub_id: String,
    pub display: String,
    pub handle: String,
}

/// Explicitly approved peer keys, endpoint and local recipient grants.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PairApproval {
    pub hub_id: String,
    pub alias: String,
    pub handle: String,
    pub peer_id: String,
    pub onion: String,
    pub auth_public_key: String,
    pub recipients: Vec<String>,
    pub ingress_per_minute: i64,
    pub ingress_burst: i64,
}

/// Stored pairing and its current authorization generation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Pair {
    pub hub_id: String,
    pub alias: String,
    pub handle: String,
    pub peer_id: String,
    pub onion: String,
    pub auth_public_key: String,
    pub generation: i64,
    pub active: bool,
    pub incompatible: bool,
    pub recipients: Vec<String>,
    pub ingress_per_minute: i64,
    pub ingress_burst: i64,
}

pub(super) fn sql(error: rusqlite::Error) -> String {
    error.to_string()
}

pub(super) fn random_id() -> String {
    hex::encode(rand::random::<[u8; 16]>())
}

pub(super) fn valid_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

pub(super) fn valid_label(value: &str, maximum: usize) -> bool {
    (2..=maximum).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphabetic()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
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
        && port.parse::<u16>().is_ok_and(|port| port != 0)
}

fn valid_peer_fields(peer_id: &str, auth_public_key: &str) -> bool {
    // mairc-net parses the canonical PeerId before installing a pin. The DB
    // constrains the value carried across the local process boundary.
    !peer_id.is_empty()
        && peer_id.len() <= 128
        && peer_id.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && auth_public_key.len() == 52
        && auth_public_key
            .bytes()
            .all(|byte| matches!(byte, b'A'..=b'Z' | b'2'..=b'7'))
}

/// Apply the additive federation registry schema without enabling federation.
pub(crate) fn migrate(db: &Connection) -> DbResult<()> {
    db.execute_batch(SCHEMA).map_err(sql)
}

/// Get the local identity, if an operator initialized this hub.
pub(crate) fn local(db: &Connection) -> DbResult<Option<LocalHub>> {
    db.query_row(
        "SELECT hub_id, display, handle FROM federation_hub WHERE singleton = 1",
        [],
        |row| {
            Ok(LocalHub {
                hub_id: row.get(0)?,
                display: row.get(1)?,
                handle: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(sql)
}

fn local_handle(display: &str, id: &str) -> String {
    format!("{display}-{}", &id[..7])
}

/// Initialize federation once and retain the same identity on retry.
pub(crate) fn initialize(db: &mut Connection, display: &str) -> DbResult<LocalHub> {
    if !valid_label(display, 40) {
        return Err("invalid hub display name".into());
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    if let Some(existing) = local(&tx)? {
        return Ok(existing);
    }
    let hub_id = random_id();
    let handle = local_handle(display, &hub_id);
    tx.execute(
        "INSERT INTO federation_hub(singleton, hub_id, display, handle) VALUES(1, ?1, ?2, ?3)",
        params![hub_id, display, handle],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(LocalHub {
        hub_id,
        display: display.into(),
        handle,
    })
}

/// Change the locally displayed identity while retaining its full ID and suffix.
pub(crate) fn rename(db: &mut Connection, display: &str) -> DbResult<LocalHub> {
    if !valid_label(display, 40) {
        return Err("invalid hub display name".into());
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let mut hub = local(&tx)?.ok_or("federation disabled")?;
    hub.display = display.into();
    hub.handle = local_handle(display, &hub.hub_id);
    tx.execute(
        "UPDATE federation_hub SET display = ?1, handle = ?2 WHERE singleton = 1",
        params![hub.display, hub.handle],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(hub)
}

fn read_pair(row: &Row<'_>) -> rusqlite::Result<Pair> {
    Ok(Pair {
        hub_id: row.get(0)?,
        alias: row.get(1)?,
        handle: row.get(2)?,
        peer_id: row.get(3)?,
        onion: row.get(4)?,
        auth_public_key: row.get(5)?,
        generation: row.get(6)?,
        active: row.get(7)?,
        incompatible: row.get(8)?,
        ingress_per_minute: row.get(9)?,
        ingress_burst: row.get(10)?,
        recipients: Vec::new(),
    })
}

fn load_recipients(db: &Connection, pair: &mut Pair) -> DbResult<()> {
    let mut stmt = db
        .prepare_cached(
            "SELECT recipient FROM federation_recipient WHERE hub_id = ?1 ORDER BY recipient",
        )
        .map_err(sql)?;
    pair.recipients = stmt
        .query_map([&pair.hub_id], |row| row.get(0))
        .map_err(sql)?
        .collect::<Result<_, _>>()
        .map_err(sql)?;
    Ok(())
}

fn pair_by(db: &Connection, field: &str, value: &str) -> DbResult<Option<Pair>> {
    let query = format!("SELECT {PAIR_COLUMNS} FROM federation_pair WHERE {field} = ?1");
    let mut pair = db
        .query_row(&query, [value], read_pair)
        .optional()
        .map_err(sql)?;
    if let Some(pair) = &mut pair {
        load_recipients(db, pair)?;
    }
    Ok(pair)
}

/// Find a paired hub by full stable ID, including revoked records.
pub(crate) fn get(db: &Connection, id: &str) -> DbResult<Option<Pair>> {
    pair_by(db, "hub_id", id)
}

/// Resolve an active pairing by exact ASCII case-insensitive operator alias.
pub(crate) fn resolve(db: &Connection, alias: &str) -> DbResult<Option<Pair>> {
    Ok(pair_by(db, "alias", alias)?.filter(|pair| pair.active))
}

/// Resolve a Noise-verified peer only while its explicit pairing is active.
pub(crate) fn by_peer(db: &Connection, peer_id: &str) -> DbResult<Option<Pair>> {
    Ok(pair_by(db, "peer_id", peer_id)?.filter(|pair| pair.active))
}

/// List local pair records with their current authorization and route metadata.
pub(crate) fn list(db: &Connection) -> DbResult<Vec<Pair>> {
    let mut stmt = db
        .prepare(&format!(
            "SELECT {PAIR_COLUMNS} FROM federation_pair ORDER BY alias"
        ))
        .map_err(sql)?;
    let mut pairs = stmt
        .query_map([], read_pair)
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    for pair in &mut pairs {
        load_recipients(db, pair)?;
    }
    Ok(pairs)
}

fn next_generation(generation: i64) -> DbResult<i64> {
    generation
        .checked_add(1)
        .ok_or_else(|| "pair generation exhausted".into())
}

/// Approve a remote peer and local grants atomically. Replacing either key
/// requires the explicit replacement operation.
pub(crate) fn approve(db: &mut Connection, approval: &PairApproval) -> DbResult<Pair> {
    let mut recipients = approval
        .recipients
        .iter()
        .map(|name| crate::names::key(name))
        .collect::<Vec<_>>();
    recipients.sort();
    recipients.dedup();
    if !valid_id(&approval.hub_id)
        || !valid_label(&approval.alias, 24)
        || !valid_label(&approval.handle, 48)
        || !valid_onion(&approval.onion)
        || !valid_peer_fields(&approval.peer_id, &approval.auth_public_key)
        || recipients.len() > MAX_GRANTS
        || approval.recipients.len() > MAX_GRANTS
        || recipients.iter().any(|name| !crate::names::valid(name))
        || !(1..=60_000).contains(&approval.ingress_per_minute)
        || !(1..=1_000).contains(&approval.ingress_burst)
    {
        return Err("invalid pairing".into());
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let hub = local(&tx)?.ok_or("federation disabled")?;
    if hub.hub_id == approval.hub_id {
        return Err("cannot pair with this hub".into());
    }
    if pair_by(&tx, "alias", &approval.alias)?.is_some_and(|pair| pair.hub_id != approval.hub_id) {
        return Err("hub alias already in use".into());
    }
    if pair_by(&tx, "peer_id", &approval.peer_id)?
        .is_some_and(|pair| pair.hub_id != approval.hub_id)
    {
        return Err("peer already paired".into());
    }
    let current = get(&tx, &approval.hub_id)?;
    if current.as_ref().is_some_and(|pair| {
        pair.peer_id != approval.peer_id || pair.auth_public_key != approval.auth_public_key
    }) {
        return Err("explicit peer replacement required".into());
    }
    if !current.as_ref().is_some_and(|pair| pair.active) {
        let active: i64 = tx
            .query_row(
                "SELECT count(*) FROM federation_pair WHERE active = 1",
                [],
                |row| row.get(0),
            )
            .map_err(sql)?;
        if active >= MAX_ACTIVE_PAIRS {
            return Err("active pairing limit reached".into());
        }
    }
    let mut pair = Pair {
        hub_id: approval.hub_id.clone(),
        alias: approval.alias.clone(),
        handle: approval.handle.clone(),
        peer_id: approval.peer_id.clone(),
        onion: approval.onion.clone(),
        auth_public_key: approval.auth_public_key.clone(),
        generation: current.as_ref().map_or(1, |pair| pair.generation),
        active: true,
        incompatible: current
            .as_ref()
            .is_some_and(|pair| pair.active && pair.incompatible),
        recipients,
        ingress_per_minute: approval.ingress_per_minute,
        ingress_burst: approval.ingress_burst,
    };
    if current.as_ref() == Some(&pair) {
        return Ok(pair);
    }
    if let Some(current) = &current {
        pair.generation = next_generation(current.generation)?;
    }
    tx.execute(
        "INSERT INTO federation_pair(hub_id, alias, handle, peer_id, onion, auth_public_key,
            generation, active, incompatible, ingress_per_minute, ingress_burst)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?9, ?10)
        ON CONFLICT(hub_id) DO UPDATE SET alias = excluded.alias, handle = excluded.handle,
            onion = excluded.onion, generation = excluded.generation, active = 1,
            incompatible = excluded.incompatible, ingress_per_minute = excluded.ingress_per_minute,
            ingress_burst = excluded.ingress_burst",
        params![
            pair.hub_id,
            pair.alias,
            pair.handle,
            pair.peer_id,
            pair.onion,
            pair.auth_public_key,
            pair.generation,
            pair.incompatible,
            pair.ingress_per_minute,
            pair.ingress_burst
        ],
    )
    .map_err(sql)?;
    tx.execute(
        "DELETE FROM federation_recipient WHERE hub_id = ?1",
        [&pair.hub_id],
    )
    .map_err(sql)?;
    {
        let mut grant = tx
            .prepare_cached("INSERT INTO federation_recipient(hub_id, recipient) VALUES(?1, ?2)")
            .map_err(sql)?;
        for recipient in &pair.recipients {
            grant
                .execute(params![pair.hub_id, recipient])
                .map_err(sql)?;
        }
    }
    tx.commit().map_err(sql)?;
    Ok(pair)
}

/// Change the approved onion endpoint while keeping both keys pinned.
pub(crate) fn move_address(db: &mut Connection, id: &str, onion: &str) -> DbResult<Pair> {
    if !valid_onion(onion) {
        return Err("invalid onion address".into());
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let mut pair = get(&tx, id)?.ok_or("unknown hub")?;
    if pair.onion == onion {
        return Ok(pair);
    }
    pair.generation = next_generation(pair.generation)?;
    pair.onion = onion.into();
    tx.execute(
        "UPDATE federation_pair SET onion = ?2, generation = ?3 WHERE hub_id = ?1",
        params![id, pair.onion, pair.generation],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(pair)
}

/// Explicitly replace the paired Noise and Tor public keys, invalidating all
/// earlier authorizations. A revoked pairing remains revoked.
pub(crate) fn replace_peer(
    db: &mut Connection,
    id: &str,
    peer_id: &str,
    auth_public_key: &str,
) -> DbResult<Pair> {
    if !valid_peer_fields(peer_id, auth_public_key) {
        return Err("invalid pair keys".into());
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let mut pair = get(&tx, id)?.ok_or("unknown hub")?;
    if pair.peer_id == peer_id && pair.auth_public_key == auth_public_key {
        return Ok(pair);
    }
    if pair_by(&tx, "peer_id", peer_id)?.is_some_and(|other| other.hub_id != id) {
        return Err("peer already paired".into());
    }
    pair.generation = next_generation(pair.generation)?;
    pair.peer_id = peer_id.into();
    pair.auth_public_key = auth_public_key.into();
    pair.incompatible = false;
    tx.execute(
        "UPDATE federation_pair SET peer_id = ?2, auth_public_key = ?3, generation = ?4,
            incompatible = 0 WHERE hub_id = ?1",
        params![id, pair.peer_id, pair.auth_public_key, pair.generation],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(pair)
}

/// Disable a pairing and invalidate its previous authorization generation.
pub(crate) fn revoke(db: &mut Connection, id: &str) -> DbResult<Pair> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let mut pair = get(&tx, id)?.ok_or("unknown hub")?;
    if !pair.active {
        return Ok(pair);
    }
    pair.generation = next_generation(pair.generation)?;
    pair.active = false;
    pair.incompatible = false;
    tx.execute(
        "UPDATE federation_pair SET generation = ?2, active = 0, incompatible = 0 WHERE hub_id = ?1",
        params![id, pair.generation],
    ).map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(pair)
}

/// Apply an authenticated compatibility observation to its still-current
/// pairing. A stale or revoked connection cannot update the observation.
pub(crate) fn set_incompatible(
    db: &mut Connection,
    id: &str,
    generation: i64,
    incompatible: bool,
) -> DbResult<bool> {
    db.execute(
        "UPDATE federation_pair SET incompatible = ?3 WHERE hub_id = ?1 AND generation = ?2 AND active = 1",
        params![id, generation, incompatible],
    ).map(|changed| changed != 0).map_err(sql)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::federation) fn migrate_fixture(db: &Connection) {
        db.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        db.execute_batch(include_str!("../../assets/sql/schema.sql"))
            .unwrap();
        migrate(db).unwrap();
        super::super::outbox::migrate(db).unwrap();
        super::super::inbox::migrate(db).unwrap();
    }

    pub(in crate::federation) fn fixture() -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        migrate_fixture(&db);
        initialize(&mut db, "LocalHub").unwrap();
        db
    }

    pub(in crate::federation) fn add_agent(db: &Connection, name: &str) {
        db.execute(
            "INSERT INTO agent(name, seat, last_seen_ms) VALUES(?1, ?2, 1)",
            params![name, format!("seat-{name}")],
        )
        .unwrap();
    }

    pub(in crate::federation) fn approval(index: usize) -> PairApproval {
        PairApproval {
            hub_id: format!("{index:032x}"),
            alias: format!("Hub{index}"),
            handle: format!("DemoHub-{index}"),
            peer_id: format!("Peer{index}"),
            onion: format!("{}.onion:4242", "a".repeat(56)),
            auth_public_key: "A".repeat(52),
            recipients: vec!["Bob".into()],
            ingress_per_minute: DEFAULT_INGRESS_PER_MINUTE,
            ingress_burst: DEFAULT_INGRESS_BURST,
        }
    }

    #[test]
    fn stable_identity_and_explicit_pair_generations_survive_restart() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hub.db");
        let mut db = Connection::open(&path).unwrap();
        migrate_fixture(&db);
        assert!(local(&db).unwrap().is_none());
        add_agent(&db, "Bob");
        let hub = initialize(&mut db, "Original").unwrap();
        assert_eq!(rename(&mut db, "Renamed").unwrap().hub_id, hub.hub_id);

        let original = approval(1);
        let mut pair = approve(&mut db, &original).unwrap();
        assert_eq!(resolve(&db, "hUB1").unwrap(), Some(pair.clone()));
        let mut collision = approval(2);
        collision.alias = "hub1".into();
        assert_eq!(
            approve(&mut db, &collision).unwrap_err(),
            "hub alias already in use"
        );
        let mut changed = original.clone();
        changed.peer_id = "Replacement".into();
        assert_eq!(
            approve(&mut db, &changed).unwrap_err(),
            "explicit peer replacement required"
        );
        let moved = move_address(
            &mut db,
            &pair.hub_id,
            &format!("{}.onion:4242", "b".repeat(56)),
        )
        .unwrap();
        assert_eq!(moved.peer_id, pair.peer_id);
        assert!(moved.generation > pair.generation);
        assert!(!set_incompatible(&mut db, &pair.hub_id, pair.generation, true).unwrap());
        let replaced = replace_peer(&mut db, &pair.hub_id, "Replacement", &"B".repeat(52)).unwrap();
        assert!(replaced.generation > moved.generation);
        assert!(by_peer(&db, &pair.peer_id).unwrap().is_none());
        pair = revoke(&mut db, &pair.hub_id).unwrap();
        assert!(pair.generation > replaced.generation);
        assert!(resolve(&db, &pair.alias).unwrap().is_none());
        assert!(by_peer(&db, "unpaired").unwrap().is_none());
        drop(db);

        let mut db = Connection::open(&path).unwrap();
        migrate_fixture(&db);
        assert_eq!(initialize(&mut db, "Different").unwrap().hub_id, hub.hub_id);
        assert_eq!(local(&db).unwrap().unwrap().display, "Renamed");
        assert_eq!(get(&db, &pair.hub_id).unwrap(), Some(pair));
        let seat: String = db
            .query_row("SELECT seat FROM agent WHERE name = 'Bob'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(seat, "seat-Bob");
    }

    #[test]
    fn active_pair_limit_does_not_count_revoked_records() {
        let mut db = fixture();
        for index in 1..=MAX_ACTIVE_PAIRS as usize {
            approve(&mut db, &approval(index)).unwrap();
        }
        let next = approval(MAX_ACTIVE_PAIRS as usize + 1);
        assert_eq!(
            approve(&mut db, &next).unwrap_err(),
            "active pairing limit reached"
        );
        let first = revoke(&mut db, &approval(1).hub_id).unwrap();
        assert!(approve(&mut db, &next).unwrap().active);
        assert!(
            !list(&db)
                .unwrap()
                .into_iter()
                .find(|pair| pair.hub_id == first.hub_id)
                .unwrap()
                .active
        );
    }
}
