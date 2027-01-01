//! Resolve a local identity from a dedicated profile or an OS-verified hook.
//! Native identifiers and process facts stay on this machine.

use crate::identity;
use sha2::{Digest, Sha256};
use std::ffi::OsString;

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod instance;

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) use instance::delegate;

const MANUAL_FAMILY: &str = "MAIRC_MANAGED_CLI";
const PROFILE: &str = "MAIRC_CONVERSATION_ID";
const HUB: &str = "MAIRC_MANAGED_HUB";

/// Presence, including malformed configuration, disables legacy fallback.
pub(crate) fn enabled() -> bool {
    [MANUAL_FAMILY, PROFILE, HUB]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
}

/// Pin the advertised conversation hub, including across restarts of an SSH
/// forward. Invalid values, including an empty override, never enable fallback.
pub(crate) fn pinned() -> bool {
    std::env::var_os(HUB).is_some()
}

/// Check public hub identity before creating a local binding or using a card.
pub(crate) fn accepts_hub(hub: &str) -> bool {
    super::valid_hex(hub, 32) && std::env::var_os(HUB).is_none_or(|expected| expected == hub)
}

/// Validate a family emitted by the installer or a native hook.
pub(crate) fn valid_family(family: &str) -> bool {
    matches!(
        family,
        "agy"
            | "claude"
            | "codex"
            | "devin"
            | "gemini"
            | "grok"
            | "opencode"
            | "pi"
            | "prime"
            | "prime-agent"
    )
}

fn config(installed: Option<&str>) -> Option<(String, Option<OsString>)> {
    if let Some(family) = installed {
        // Installed integrations cannot be dedicated by an inherited profile.
        return valid_family(family).then(|| (family.to_owned(), None));
    }
    let family = std::env::var(MANUAL_FAMILY).ok()?;
    let profile = std::env::var_os(PROFILE);
    (valid_family(&family) || (family == "bot" && profile.is_some())).then_some((family, profile))
}

/// Preserve each client's output format without consulting inherited host hints.
pub(crate) fn hook_host(installed: Option<&str>) -> &'static str {
    match config(installed)
        .as_ref()
        .map(|(family, _)| family.as_str())
    {
        Some("devin") => "devin",
        Some("grok") => "grok",
        _ => "",
    }
}

fn hint(native: &str) -> Option<String> {
    identity::valid_session(native).then(|| hex::encode(Sha256::digest(native)))
}

/// The one binding a dedicated shim can use for its lifetime.
pub(crate) struct Selection {
    pub family: String,
    pub binding: String,
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(super) instance: Option<instance::Instance>,
}

impl Selection {
    /// Resolve an operator-selected profile or claim a verified hook event once.
    pub fn resolve_installed(previous: Option<String>, installed: Option<&str>) -> Option<Self> {
        let (family, profile) = config(installed)?;
        let explicit = profile.as_ref().map(|value| hint(value.to_str()?));
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let instance = instance::Instance::new(&family, explicit.is_some());
        let binding = match explicit {
            Some(binding) => binding?,
            None => {
                #[cfg(any(target_os = "linux", target_os = "macos", windows))]
                {
                    instance.as_ref()?.claim(previous.as_deref())?
                }
                #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
                {
                    let _ = previous;
                    return None;
                }
            }
        };
        Some(Self {
            family,
            binding,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            instance,
        })
    }
}

/// Keep the local channel until the hook has flushed its rendered output.
pub(crate) struct Output {
    pub body: String,
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    channel: instance::Client,
}

impl Output {
    pub(crate) async fn confirm(self) {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut stream = self.channel;
            if stream.write_u8(1).await.is_ok() {
                let _ = stream.read_u8().await;
            }
        }
    }
}

/// The action a validated local event can perform.
pub(crate) enum HookEvent {
    /// Record the conversation for the next MCP call without fetching mail.
    Observe,
    /// Fetch mail and any welcome content for a start event.
    Start,
    /// Fetch ordinary event delivery.
    Update,
}

/// An idle hook speaks only to the already attached local shim.
pub(crate) async fn hook(
    installed: Option<&str>,
    native: &str,
    event: HookEvent,
    required: bool,
) -> Option<Output> {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    {
        let (family, profile) = config(installed)?;
        let binding = if let Some(profile) = &profile {
            let binding = hint(profile.to_str()?)?;
            if hint(native).as_deref() != Some(&binding) {
                return None;
            }
            binding
        } else {
            hint(native)?
        };
        let instance = instance::Instance::new(&family, profile.is_some())?;
        if matches!(event, HookEvent::Observe) {
            if profile.is_none() {
                instance.observe(&binding)?;
            }
            return None;
        }
        instance
            .deliver(&binding, matches!(event, HookEvent::Start), required)
            .await
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (installed, native, event, required);
        None
    }
}
