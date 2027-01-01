//! Managed-session admission for protected messages addressed to a paired hub.

use crate::{
    core::{Hub, SendLimit},
    federation::protected::{self, Admission, Route, address},
    keys::wire::Envelope,
    tools,
};
use serde_json::{Value, json};

/// Resolve aliases under the active pair without accessing any key or envelope.
pub(super) fn resolve(hub: &mut Hub, limit: &SendLimit, target: &str) -> Result<Value, u16> {
    let alias = permitted(hub, limit, target)?;
    let route = protected::resolve(&hub.db, alias)
        .map_err(|_| 500u16)?
        .ok_or(409u16)?;
    Ok(json!({"version":2,"route":route}))
}

/// Fence a stale resolution and all current sender restrictions before writing.
pub(super) fn send(
    hub: &mut Hub,
    limit: &SendLimit,
    agent: &str,
    local: &str,
    target: &str,
    route: Route,
    envelope: Envelope,
) -> Result<Value, u16> {
    let alias = permitted(hub, limit, target)?;
    protected::enqueue(
        hub,
        Admission {
            source: agent,
            local,
            alias,
            route,
            envelope,
        },
    )
}

fn permitted<'a>(hub: &mut Hub, limit: &SendLimit, target: &'a str) -> Result<&'a str, u16> {
    let (_, alias) = address(target).ok_or(400u16)?;
    if !hub.federation_enabled || !hub.settings.private_enabled {
        return Err(403);
    }
    let recipients = [target.to_owned()];
    // A bearer restricted by display name cannot prove a remote name-to-ID
    // association to this hub. The destination grant uses immutable IDs.
    if !limit.to.is_empty()
        || limit
            .policy
            .as_ref()
            .is_some_and(|policy| policy.recipients.is_some())
        || tools::limited(limit, &recipients, false).is_some()
        || tools::policy_limited(limit.policy.as_ref(), &recipients, false).is_some()
    {
        hub.denied = true;
        return Err(403);
    }
    Ok(alias)
}
