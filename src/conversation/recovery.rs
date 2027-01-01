//! Stopped-hub transfer. A device replacement changes the enrolled proof key.
//! Preview hashes detect stale operator input. They are not authentication tokens.
use super::{seat, valid_hex};
use crate::{
    config,
    core::{Hub, now_ms},
    daemon::ownership,
};
use ed25519_dalek::VerifyingKey;
use rusqlite::params;
use sha2::{Digest, Sha256};

const REFUSED: &str = "device transfer unavailable: stop the local hub and check the registration, public key and machine grant";
const CHANGED: &str = "device transfer changed: review a new preview";

/// Authorize one replacement from a trusted operator's local terminal.
pub(super) fn run(args: &[String]) -> i32 {
    let (agent, public, device, approval) = match args {
        [op, agent, public, device] if op == "preview-device" => (agent, public, device, None),
        [op, agent, public, device, approval] if op == "replace-device" => {
            (agent, public, device, Some(approval.as_str()))
        }
        _ => {
            eprintln!(
                "usage: mairc conversation preview-device AGENT PUBLIC MACHINE | replace-device AGENT PUBLIC MACHINE APPROVAL"
            );
            return 2;
        }
    };
    let result = (|| {
        let paths = config::resolve_paths().map_err(|_| REFUSED)?;
        let _lock = ownership::acquire(&paths.home)
            .map_err(|_| REFUSED)?
            .ok_or(REFUSED)?;
        let settings = config::load(&paths.config).map_err(|_| REFUSED)?;
        if !settings.hub.is_empty() || !paths.db.is_file() || crate::spoke::configured(&paths.home)
        {
            return Err(REFUSED);
        }
        let machine = if device == "-" {
            ""
        } else {
            let machines =
                config::load_machines(&config::machines_path(&paths.token)).map_err(|_| REFUSED)?;
            if !config::valid_machine(device)
                || !machines.get(device).is_some_and(|m| m.live(now_ms()))
            {
                return Err(REFUSED);
            }
            device.as_str()
        };
        let mut hub = Hub::open(&paths.db, settings).map_err(|_| REFUSED)?;
        transfer(&mut hub, agent, public, machine, approval)
    })();
    match result {
        Ok(s) => {
            println!("{s}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn transfer(
    hub: &mut Hub,
    agent: &str,
    public: &str,
    machine: &str,
    approval: Option<&str>,
) -> Result<String, &'static str> {
    if !valid_hex(agent, 32) || !valid_hex(public, 64) {
        return Err(REFUSED);
    }
    let mut raw = [0; 32];
    hex::decode_to_slice(public, &mut raw).map_err(|_| REFUSED)?;
    if VerifyingKey::from_bytes(&raw)
        .map_err(|_| REFUSED)?
        .is_weak()
    {
        return Err(REFUSED);
    }
    let tx = hub.db.transaction().map_err(|_| REFUSED)?;
    let (local, old, old_device, generation, old_seat, name, ordinary): (
        String,
        String,
        String,
        i64,
        String,
        Option<String>,
        i64,
    ) = tx
        .query_row(
            "SELECT h.hub,c.public,c.machine,c.generation,c.seat,a.name,
        (SELECT count(*) FROM delivery WHERE recipient=a.name AND delivered_ms IS NULL)
        FROM conversation_v1 c CROSS JOIN conversation_hub_v1 h LEFT JOIN agent a ON c.seat=a.seat
        WHERE h.singleton=1 AND c.agent=? AND c.retired=0",
            [agent],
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
    if old == public {
        return Err(REFUSED);
    }
    let protected: i64 = if tx
        .table_exists(None, "protected_mail_v1")
        .map_err(|_| REFUSED)?
    {
        tx.query_row(
            "SELECT count(*) FROM protected_mail_v1 WHERE recipient=? AND state='pending'",
            [agent],
            |r| r.get(0),
        )
        .map_err(|_| REFUSED)?
    } else {
        0
    };
    let summary = format!(
        "hub={local} agent={agent} name={} generation={generation} previous={old} old_machine={old_device} public={public} machine={machine} unread={ordinary} protected={protected}",
        name.as_deref().unwrap_or_default()
    );
    let expected = hex::encode(Sha256::digest(format!("mairc/replace-device/1\0{summary}")));
    let Some(approval) = approval else {
        return Ok(format!("{summary} approval={expected}"));
    };
    if approval != expected {
        return Err(CHANGED);
    }
    // Update the registration first. The managed-seat trigger then permits
    // moving only the matching agent row. All related mail remains keyed by ID.
    let new = seat(agent, machine);
    let next = generation.checked_add(1).ok_or(REFUSED)?;
    let changed = tx
        .execute(
            "UPDATE conversation_v1 SET public=?,machine=?,seat=?,generation=?,attached_ms=0
          WHERE agent=? AND public=? AND generation=? AND retired=0",
            params![public, machine, new, next, agent, old, generation],
        )
        .map_err(|_| REFUSED)?;
    if changed != 1 {
        return Err(CHANGED);
    }
    if name.is_some()
        && old_seat != new
        && tx
            .execute(
                "UPDATE agent SET seat=? WHERE seat=?",
                params![new, old_seat],
            )
            .map_err(|_| REFUSED)?
            != 1
    {
        return Err(REFUSED);
    }
    if tx
        .table_exists(None, "conversation_card_v1")
        .map_err(|_| REFUSED)?
    {
        tx.execute("DELETE FROM conversation_card_v1 WHERE agent=?", [agent])
            .map_err(|_| REFUSED)?;
    }
    tx.commit().map_err(|_| REFUSED)?;
    Ok(format!("replaced {summary}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        conversation::{generation, hub_id},
        core::Settings,
    };
    use ed25519_dalek::SigningKey;

    #[test]
    fn replacement_fences_the_previous_proof_and_refuses_stale_previews() {
        let dir = tempfile::tempdir().unwrap();
        let mut hub = Hub::open(&dir.path().join("hub.db"), Settings::default()).unwrap();
        hub_id(&mut hub).unwrap();
        let agent = "55".repeat(16);
        let key = |seed| {
            hex::encode(
                SigningKey::from_bytes(&[seed; 32])
                    .verifying_key()
                    .to_bytes(),
            )
        };
        let old = key(2);
        let new = key(3);
        let before = seat(&agent, "");
        hub.db
            .execute(
                "INSERT INTO conversation_v1(agent,public,machine,generation,attached_ms,seat)
         VALUES(?,?,'',1,0,?)",
                params![agent, old, before],
            )
            .unwrap();
        hub.db_upsert_agent("Robin", &before, 0).unwrap();
        let preview = transfer(&mut hub, &agent, &new, "work", None).unwrap();
        let approval = preview.split_once("approval=").unwrap().1;
        assert_eq!(
            transfer(&mut hub, &agent, &new, "other", Some(approval)),
            Err(CHANGED)
        );
        transfer(&mut hub, &agent, &new, "work", Some(approval)).unwrap();
        assert_eq!(generation(&hub, &agent, &old, ""), Err(403));
        assert_eq!(generation(&hub, &agent, &new, ""), Err(403));
        assert_eq!(generation(&hub, &agent, &new, "work"), Ok(3));
        assert_eq!(hub.name_for_seat(&seat(&agent, "work")).unwrap(), "Robin");
        assert!(transfer(&mut hub, &agent, &new, "work", Some(approval)).is_err());
    }
}
