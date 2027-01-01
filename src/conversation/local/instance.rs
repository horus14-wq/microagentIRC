//! Bind one dedicated shim and its hooks to the same native owner. The small
//! rendezvous file stores only hashed hints and process lifetimes.
pub(crate) mod delegate;
mod hints;

#[cfg(unix)]
#[path = "unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows.rs"]
mod platform;

use crate::{
    config,
    core::now_ms,
    identity::process::{self, Lifetime, Process},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinHandle,
};

pub(super) use platform::Client;

const MAX_BYTES: usize = 16_384;
const MAX_HINTS: usize = 64;
const TTL_MS: i64 = 60_000;
const MAX_BODY: usize = 8192;
const IO_LIMIT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Hint {
    owner: Lifetime,
    at: i64,
    phase: Phase,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
enum Phase {
    Pending(String),
    Bound { binding: String, shim: Lifetime },
    Fenced,
}

impl Hint {
    fn unexpired(&self, now: i64) -> bool {
        !matches!(self.phase, Phase::Pending(_))
            || (0..TTL_MS).contains(&now.saturating_sub(self.at))
    }
}

#[derive(Clone, Copy)]
enum Event<'a> {
    Claim(Option<&'a str>),
    Hook(&'a str),
    Verify(&'a str),
}

/// The OS account, process start time, CLI family and mairc home scope this instance.
pub(in crate::conversation) struct Instance {
    owner: Lifetime,
    local: Lifetime,
    image: PathBuf,
    family: String,
    home: PathBuf,
    key: String,
    explicit: bool,
}

fn image_name(image: &Path) -> Option<String> {
    #[cfg(target_os = "linux")]
    if process::versioned_grok(image) {
        return Some("grok".into());
    }
    #[cfg(unix)]
    if process::versioned_claude(image) {
        return Some("claude".into());
    }
    let name = image.file_name()?.to_str()?.to_ascii_lowercase();
    Some(name.strip_suffix(".exe").unwrap_or(&name).to_owned())
}

fn owner_of(child: &Process, family: &str, explicit: bool) -> Option<Lifetime> {
    let cli_images: &[&str] = match family {
        "codex" => &[
            "codex",
            "codex-x86_64-unknown-linux-musl",
            "codex-aarch64-unknown-linux-musl",
            "codex-x86_64-apple-darwin",
            "codex-aarch64-apple-darwin",
            "codex-x86_64-pc-windows-msvc",
            "codex-aarch64-pc-windows-msvc",
        ],
        "claude" => &["claude"],
        "agy" => &["agy", "antigravity"],
        "gemini" => &["gemini"],
        "grok" => &["grok"],
        // These integrations have shared process modes without a verified
        // per-call conversation route. An explicit profile requires a separate
        // dedicated connection, and an installed plugin cannot select it.
        "devin" | "pi" | "opencode" if explicit => &[family],
        "prime" | "prime-agent" if explicit => &["prime-agent"],
        _ => return None,
    };
    let mut parent_pid = child.parent;
    let mut child_born = child.lifetime.born;
    for _ in 0..4 {
        let parent = process::process(parent_pid)?;
        if parent.lifetime.pid <= 1 || parent.lifetime.born > child_born {
            return None;
        }
        let name = image_name(&parent.image)?;
        if cli_images.contains(&name.as_str()) {
            // An explicit Grok profile also needs the dedicated route before
            // its hooks may share the connection's local authority.
            let manual = explicit && family != "grok";
            return (manual || process::allows_automatic_owner(parent.lifetime, family))
                .then_some(parent.lifetime);
        }
        // Hook runners can insert a command shell. Never walk through another
        // application, shared worker, terminal or generic interpreter.
        if !matches!(
            name.as_str(),
            "sh" | "dash" | "bash" | "zsh" | "cmd" | "powershell" | "pwsh"
        ) {
            return None;
        }
        parent_pid = parent.parent;
        child_born = parent.lifetime.born;
    }
    None
}

impl Instance {
    pub(super) fn new(family: &str, explicit: bool) -> Option<Self> {
        let home = platform::private_home(&config::resolve_paths().ok()?.home)?;
        let me = process::process(std::process::id())?;
        let owner = owner_of(&me, family, explicit)?;
        let epoch = platform::epoch()?;
        let key = hex::encode(Sha256::digest(format!(
            "{epoch}/{home:?}/{family}/{}/{}",
            owner.pid, owner.born
        )));
        Some(Self {
            owner,
            local: me.lifetime,
            image: me.image,
            family: family.to_owned(),
            home,
            key,
            explicit,
        })
    }

    fn endpoint(&self, binding: &str) -> String {
        hex::encode(Sha256::digest(format!("{}/{binding}", self.key)))
    }

    fn peer(&self, pid: u32) -> bool {
        let Some(other) = process::process(pid) else {
            return false;
        };
        other.image == self.image
            && owner_of(&other, &self.family, self.explicit) == Some(self.owner)
            && process::live(other.lifetime)
    }

    pub(super) fn claim(&self, previous: Option<&str>) -> Option<String> {
        self.select(Event::Claim(previous))
    }

    fn select(&self, event: Event<'_>) -> Option<String> {
        let shard = format!("conversation-{}", &self.key[..2]);
        platform::edit_hints(&self.home, &shard, |raw| {
            let mut hints: BTreeMap<String, Hint> = if raw.is_empty() {
                BTreeMap::new()
            } else {
                serde_json::from_slice(raw).ok()?
            };
            let now = now_ms();
            let before = hints.len();
            hints.retain(|key, hint| {
                hint.unexpired(now) && (key == &self.key || process::live(hint.owner))
            });
            let old = hints.get(&self.key);
            if old.is_some_and(|hint| hint.owner != self.owner) {
                return None;
            }
            let (choice, phase) = transition(
                old.map(|hint| &hint.phase),
                event,
                self.local,
                process::live,
            );
            let changed = if let Some(phase) = phase {
                if old.is_none() && hints.len() >= MAX_HINTS {
                    return None;
                }
                hints.insert(
                    self.key.clone(),
                    Hint {
                        owner: self.owner,
                        at: now,
                        phase,
                    },
                );
                true
            } else {
                hints.len() != before
            };
            let update = if changed {
                let bytes = serde_json::to_vec(&hints).ok()?;
                if bytes.len() > MAX_BYTES {
                    return None;
                }
                Some(bytes)
            } else {
                None
            };
            Some((choice, update))
        })?
    }

    pub(super) fn observe(&self, binding: &str) -> Option<String> {
        self.select(Event::Hook(binding))
    }

    pub(super) async fn deliver(
        &self,
        binding: &str,
        start: bool,
        required: bool,
    ) -> Option<super::Output> {
        if !self.explicit {
            self.observe(binding)?;
        }
        let mut stream = platform::connect(&self.home, &self.endpoint(binding)).await?;
        if !self.peer(platform::server_pid(&stream)?) {
            return None;
        }
        let mode = u8::from(required) << 1;
        stream.write_u8(u8::from(start) | mode).await.ok()?;
        let len = stream.read_u32().await.ok()? as usize;
        if len == 0 || len > MAX_BODY {
            return None;
        }
        let mut bytes = vec![0; len];
        stream.read_exact(&mut bytes).await.ok()?;
        Some(super::Output {
            body: String::from_utf8(bytes).ok()?,
            channel: stream,
        })
    }

    /// Keep all HTTP authority in the shim. Hooks can request only a delivery.
    pub(in crate::conversation) fn serve(
        self,
        binding: String,
        route: super::super::client::Route,
        credential: Arc<crate::keys::Credential>,
    ) -> Option<JoinHandle<()>> {
        let mut listener = platform::Listener::bind(&self.home, &self.endpoint(&binding))?;
        Some(tokio::spawn(async move {
            let hints = hints::Remote::new(&route, &credential);
            while let Some(mut stream) = listener.accept().await {
                let _ = tokio::time::timeout(IO_LIMIT, async {
                    let pid = platform::client_pid(&stream)?;
                    if !self.peer(pid) {
                        return None;
                    }
                    let flags = stream.read_u8().await.ok()?;
                    let start = flags & 1 != 0;
                    let protected = credential.required;
                    if flags > 3 || protected != (flags & 2 != 0) || !self.can_deliver(&binding) {
                        return None;
                    }
                    if hints.as_ref().is_some_and(|h| !h.take(start)) {
                        return None;
                    }
                    let active = Arc::clone(&credential);
                    if !tokio::task::spawn_blocking(move || active.is_live())
                        .await
                        .ok()?
                    {
                        return None;
                    }
                    let mut receipt = None;
                    let body = if protected {
                        let delivery = crate::shim::protected::receive(
                            &route,
                            Arc::clone(&credential),
                            serde_json::json!({"action":"hook","start":start}),
                        )
                        .await
                        .ok()?;
                        let body = delivery.lines.join("\n");
                        receipt = Some(delivery);
                        body
                    } else {
                        let result = route
                            .call(serde_json::json!({"op":"hook","start":start}))
                            .await
                            .ok()?;
                        let lines: Vec<String> =
                            serde_json::from_value(result["lines"].clone()).ok()?;
                        lines.join("\n")
                    };
                    if body.is_empty()
                        || body.len() > MAX_BODY
                        || !self.peer(pid)
                        || !self.can_deliver(&binding)
                    {
                        return None;
                    }
                    stream.write_u32(body.len() as u32).await.ok()?;
                    stream.write_all(body.as_bytes()).await.ok()?;
                    if stream.read_u8().await.ok()? != 1 {
                        return None;
                    }
                    if let Some(delivery) = receipt {
                        delivery
                            .confirm(&route, Arc::clone(&credential))
                            .await
                            .ok()?;
                    }
                    stream.write_u8(1).await.ok()?;
                    // Windows disconnects this pipe instance before accepting
                    // again. Let the hook read the receipt and close first.
                    let _ = stream.read_u8().await;
                    Some(())
                })
                .await;
            }
        }))
    }

    fn can_deliver(&self, binding: &str) -> bool {
        self.explicit || self.select(Event::Verify(binding)).is_some()
    }
}

// A live owner cannot silently change identities. Fencing lasts for its full
// lifetime. A later shim under that owner needs an actual fresh hook event.
fn transition(
    phase: Option<&Phase>,
    event: Event<'_>,
    local: Lifetime,
    live: impl FnOnce(Lifetime) -> bool,
) -> (Option<String>, Option<Phase>) {
    match (phase, event) {
        (None, Event::Hook(binding)) => (
            Some(binding.to_owned()),
            Some(Phase::Pending(binding.to_owned())),
        ),
        (Some(Phase::Pending(binding)), Event::Claim(None))
            if super::super::valid_hex(binding, 64) =>
        {
            (
                Some(binding.clone()),
                Some(Phase::Bound {
                    binding: binding.clone(),
                    shim: local,
                }),
            )
        }
        (
            Some(Phase::Bound { binding, shim }),
            Event::Claim(Some(expected)) | Event::Verify(expected),
        ) if *shim == local && binding == expected => (Some(binding.clone()), None),
        (Some(Phase::Bound { binding, .. } | Phase::Pending(binding)), Event::Hook(event))
            if binding != event =>
        {
            (None, Some(Phase::Fenced))
        }
        (Some(Phase::Bound { binding, shim }), Event::Hook(_)) if !live(*shim) => {
            (Some(binding.clone()), Some(Phase::Pending(binding.clone())))
        }
        (Some(Phase::Bound { binding, .. } | Phase::Pending(binding)), Event::Hook(_)) => {
            (Some(binding.clone()), None)
        }
        _ => (None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_hint_expires_but_a_fence_does_not() {
        let mut hint = Hint {
            owner: Lifetime { pid: 7, born: 10 },
            at: 100,
            phase: Phase::Pending("b".repeat(64)),
        };
        assert!(!hint.unexpired(99));
        assert!(hint.unexpired(100 + TTL_MS - 1));
        assert!(!hint.unexpired(100 + TTL_MS));
        hint.phase = Phase::Fenced;
        assert!(hint.unexpired(i64::MAX));
    }

    #[test]
    fn hook_claim_is_single_use_and_a_changed_event_fences_the_owner() {
        let shim = Lifetime { pid: 7, born: 10 };
        let other = Lifetime { pid: 8, born: 11 };
        let binding = "b".repeat(64);
        let (selected, pending) = transition(None, Event::Hook(&binding), other, |_| true);
        assert_eq!(selected.as_deref(), Some(binding.as_str()));
        let (_, bound) = transition(pending.as_ref(), Event::Claim(None), shim, |_| true);
        assert!(bound.is_some());
        for event in [
            Event::Claim(None),
            Event::Claim(Some(&binding)),
            Event::Verify(&binding),
        ] {
            assert_eq!(transition(bound.as_ref(), event, other, |_| true).0, None);
        }
        assert_eq!(
            transition(bound.as_ref(), Event::Verify(&binding), shim, |_| true).0,
            Some(binding)
        );
        let (selected, fenced) =
            transition(bound.as_ref(), Event::Hook(&"c".repeat(64)), other, |_| {
                true
            });
        assert!(selected.is_none() && matches!(fenced, Some(Phase::Fenced)));
        assert!(
            transition(fenced.as_ref(), Event::Claim(None), shim, |_| false)
                .0
                .is_none()
        );
    }
}
