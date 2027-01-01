//! Explicit offline local owner approval. The bearer API cannot request migration.
use crate::{config, core::Hub, daemon::ownership, names};
use rusqlite::params;
use sha2::{Digest, Sha256};

const REFUSED: &str =
    "adoption unavailable: check the stopped local hub, legacy name and unused registered agent";
const USAGE: &str = "usage: mairc conversation preview NAME AGENT | adopt NAME AGENT APPROVAL";

/// Run an offline preview or commit exactly the transfer previously reviewed.
pub(crate) fn admin(args: &[String]) -> i32 {
    if args
        .first()
        .is_some_and(|s| matches!(s.as_str(), "preview-device" | "replace-device"))
    {
        return super::recovery::run(args);
    }
    let (name, agent, approve) = match args {
        [op, name, agent] if op == "preview" => (name, agent, None),
        [op, name, agent, approval] if op == "adopt" => (name, agent, Some(approval.as_str())),
        _ => {
            eprintln!("{USAGE}");
            return 2;
        }
    };
    match run(name, agent, approve) {
        Ok(output) => {
            println!("{output}");
            0
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

fn run(name: &str, agent: &str, approval: Option<&str>) -> Result<String, &'static str> {
    let paths = config::resolve_paths().map_err(|_| REFUSED)?;
    let _lock = ownership::acquire(&paths.home)
        .map_err(|_| REFUSED)?
        .ok_or(REFUSED)?;
    let settings = config::load(&paths.config).map_err(|_| REFUSED)?;
    if !settings.hub.is_empty()
        || !paths.db.is_file()
        || crate::spoke::configured(&paths.home)
        || config::load_policy(&paths.token)
            .map_err(|_| REFUSED)?
            .is_some()
    {
        return Err(REFUSED);
    }
    let mut hub = Hub::open(&paths.db, settings).map_err(|_| REFUSED)?;
    transfer(&mut hub, name, agent, approval)
}

fn transfer(
    hub: &mut Hub,
    name: &str,
    agent: &str,
    approval: Option<&str>,
) -> Result<String, &'static str> {
    if !names::valid(name)
        || !super::valid_hex(agent, 32)
        || hub.federation_enabled
        || hub.legacy_restricted
        || hub
            .db
            .table_exists(None, "federation_owner")
            .map_err(|_| REFUSED)?
    {
        return Err(REFUSED);
    }
    let tx = hub.db.transaction().map_err(|_| REFUSED)?;
    // Reject active task routes instead of moving a grant to a new identity.
    let (old, seat, legacy, public, generation, pending, hub_id): (
        String,
        String,
        String,
        String,
        i64,
        i64,
        String,
    ) = tx
        .query_row(
            "SELECT a.name,coalesce(a.seat,''),i.id,c.public,c.generation,
             (SELECT count(*) FROM delivery WHERE recipient=a.name AND delivered_ms IS NULL),h.hub
           FROM agent a JOIN conversation_identity_v1 i ON a.name=i.name
           JOIN conversation_v1 c ON c.agent=?2 CROSS JOIN conversation_hub_v1 h
          WHERE a.name=?1 AND c.machine='' AND c.retired=0
            AND NOT EXISTS(SELECT 1 FROM agent WHERE seat=c.seat)
            AND NOT EXISTS(SELECT 1 FROM conversation_v1 WHERE seat=a.seat)
            AND NOT EXISTS(SELECT 1 FROM review_binding WHERE name=a.name)
            AND NOT EXISTS(SELECT 1 FROM notice_route WHERE name=a.name)",
            params![name, agent],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .map_err(|_| REFUSED)?;
    if crate::federation::bindings::is_scoped_seat(&seat) {
        return Err(REFUSED);
    }
    let summary = format!("name={old} hub={hub_id} agent={agent} public={public} unread={pending}");
    let expected = hex::encode(Sha256::digest(format!(
        "{summary}\0{legacy}\0{generation}\0{seat}"
    )));
    let Some(confirm) = approval else {
        return Ok(format!("{summary} approval={expected}"));
    };
    if confirm != expected {
        return Err("adoption changed: review a new preview");
    }
    let target = super::seat(agent, "");
    tx.execute(
        "DELETE FROM hook_session WHERE name=?1 COLLATE NOCASE",
        [&old],
    )
    .map_err(|_| REFUSED)?;
    let moved = tx
        .execute(
            "UPDATE agent SET seat=?1 WHERE name=?2",
            params![target, old],
        )
        .map_err(|_| REFUSED)?;
    let owned = tx
        .execute(
            "UPDATE conversation_identity_v1 SET id=?1 WHERE id=?2",
            params![agent, legacy],
        )
        .map_err(|_| REFUSED)?;
    if moved != 1 || owned != 1 {
        return Err(REFUSED);
    }
    tx.commit().map_err(|_| REFUSED)?;
    Ok(format!("adopted {summary}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{Challenge, hub_id};
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn conversation_adoption_requires_matching_preview_and_moves_unread_ownership() {
        let mut hub = Hub::open_memory(Default::default()).unwrap();
        hub.now = 1_800_000_000_000;
        hub.set_name("Alex", "old", None).unwrap();
        hub.set_name("Bee", "desk", None).unwrap();
        hub.bind_hook_session("old-hook", "Alex").unwrap();
        let send = |hub: &mut Hub| hub.send("Bee", &["Alex".into()], "mail").unwrap();
        send(&mut hub);
        let id = hub_id(&mut hub).unwrap();
        assert_eq!(hub_id(&mut hub).unwrap(), id);
        let key = SigningKey::from_bytes(&[29; 32]);
        let challenge = Challenge {
            hub: id,
            agent: "ab".repeat(16),
            public: hex::encode(key.verifying_key().to_bytes()),
            scope: "bc".repeat(32),
            session: "cd".repeat(16),
            generation: 1,
            nonce: "da".repeat(32),
            operation: "attach".into(),
        };
        let signature = hex::encode(key.sign(&challenge.bytes().unwrap()).to_bytes());
        let (seat, _) = challenge.register(&mut hub, "", &signature, false).unwrap();
        let agent = &challenge.agent;
        assert!(hub.set_name("Alex", &seat, None).is_err());
        assert!(hub.set_name("Bee", &seat, None).is_err());
        let preview = transfer(&mut hub, "Alex", agent, None).unwrap();
        assert!(preview.contains("unread=1"));
        let stale = preview.split_once("approval=").unwrap().1;
        hub.now += 60_000;
        send(&mut hub);
        assert!(transfer(&mut hub, "alex", agent, Some(stale)).is_err());
        assert_eq!(hub.seat_of("Alex").unwrap(), "old");
        let preview = transfer(&mut hub, "Alex", agent, None).unwrap();
        let approved = preview.split_once("approval=").unwrap().1;
        assert!(
            transfer(&mut hub, "Alex", agent, Some(approved))
                .unwrap()
                .contains("unread=2")
        );
        assert_eq!(hub.seat_of("Alex").unwrap(), seat);
        assert!(hub.hook_sessions().unwrap().is_empty());
        assert_eq!(
            hub.db
                .query_row(
                    "SELECT count(*) FROM conversation_mail_v1 WHERE owner=?",
                    [agent],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            2
        );
        assert!(transfer(&mut hub, "Alex", agent, Some(approved)).is_err());
        assert_eq!(hub.hook_event("Alex", false).unwrap().len(), 2);
    }
}
