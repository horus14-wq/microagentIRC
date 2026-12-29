//! Opt-in, single-hop private messaging between explicitly paired hub operators.

pub(crate) mod admin;
pub(crate) mod bindings;
mod delivery;
pub(crate) mod dispatch;
mod grants;
pub(crate) mod inbox;
pub(crate) mod ipc;
mod machine;
mod outbox;
#[cfg_attr(
    not(unix),
    allow(dead_code, reason = "operator mutations require private Unix sockets")
)]
mod pairs;
pub(crate) mod send;
pub(crate) mod status;
mod wire;

/// Install idempotent federation tables after the ordinary chat schema is ready.
pub(crate) fn migrate(db: &rusqlite::Connection) -> Result<(), String> {
    pairs::migrate(db)?;
    outbox::migrate(db)?;
    inbox::migrate(db)?;
    grants::migrate(db)?;
    bindings::migrate(db)?;
    delivery::migrate(db)
}

/// Reconcile expiry even if networking is disabled, provisioning failed, or the child is down.
pub(crate) fn maintain(hub: &mut crate::core::Hub) -> Result<(), String> {
    outbox::expire(&mut hub.db, hub.now)?;
    inbox::prune(&mut hub.db, hub.now)?;
    delivery::prune(&mut hub.db, hub.now)
}
