//! Opt-in, single-hop private messaging between explicitly paired hub operators.

pub(crate) mod admin;
mod attempt_clock;
pub(crate) mod bindings;
mod delivery;
pub(crate) mod dispatch;
pub(crate) mod grants;
pub(crate) mod inbox;
pub(crate) mod ipc;
mod machine;
mod outbox;
#[cfg_attr(
    not(any(unix, windows)),
    allow(
        dead_code,
        reason = "operator commands require a private local endpoint"
    )
)]
mod pairs;
pub(crate) mod protected;
pub(crate) mod send;
pub(crate) mod status;
mod wire;

/// Require synchronous WAL commits on this connection and install the federation tables.
///
/// Acknowledgments and queue IDs can leave the machine as soon as the transaction
/// commits. Setting this per connection leaves ordinary local-only hubs unchanged.
pub(crate) fn migrate(db: &rusqlite::Connection) -> Result<(), String> {
    db.pragma_update(None, "synchronous", "FULL")
        .map_err(pairs::sql)?;
    let mode: i32 = db
        .pragma_query_value(None, "synchronous", |row| row.get(0))
        .map_err(pairs::sql)?;
    if mode < 2 {
        return Err("durable federation commits unavailable".into());
    }
    pairs::migrate(db)?;
    outbox::migrate(db)?;
    inbox::migrate(db)?;
    grants::migrate(db)?;
    bindings::migrate(db)?;
    delivery::migrate(db)?;
    protected::migrate(db)
}

/// Reconcile expiry even if networking is disabled, provisioning failed, or the child is down.
pub(crate) fn maintain(hub: &mut crate::core::Hub) -> Result<(), String> {
    outbox::expire(&mut hub.db, hub.now)?;
    inbox::prune(&mut hub.db, hub.now)?;
    delivery::prune(&mut hub.db, hub.now)?;
    protected::maintain(&hub.db, hub.now)
}
