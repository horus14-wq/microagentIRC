//! Non-consuming remote readiness hints. No message, receipt, contact or
//! ciphertext ever crosses this boundary. A hook with no hint stays local.

use crate::{conversation::client::Route, keys::Credential, shim::protected};
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};
use std::time::Duration;
use tokio::task::JoinHandle;

const PENDING: u8 = 1;
const START: u8 = 2;

/// Own one background probe for exactly the lifetime of this hook listener.
pub(super) struct Remote {
    bits: Arc<AtomicU8>,
    task: JoinHandle<()>,
}

impl Remote {
    /// Only use an already authenticated session. A failed probe cannot launch
    /// services, lease mail, reattach the conversation or change its policy.
    pub(super) fn new(route: &Route, credential: &Arc<Credential>) -> Option<Self> {
        if !route.uses_remote_hints() {
            return None;
        }
        let route = route.clone();
        let key = credential.clone();
        let bits = Arc::new(AtomicU8::new(0));
        let hint = bits.clone();
        let task = tokio::spawn(async move {
            let request = serde_json::json!({"op":"pending","protected":protected::required()});
            loop {
                let check = key.clone();
                if !matches!(
                    tokio::task::spawn_blocking(move || check.is_live()).await,
                    Ok(true)
                ) {
                    hint.store(0, Ordering::Release);
                    break;
                }
                let value = route.call(request.clone()).await.map_or(0, |reply| {
                    let pending = if reply["pending"] == true { PENDING } else { 0 };
                    let start = if reply["start"] == true { START } else { 0 };
                    pending | start
                });
                hint.store(value, Ordering::Release);
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
        Some(Self { bits, task })
    }

    /// Permit at most one fetch per positive hint, even with concurrent hooks.
    pub(super) fn take(&self, start: bool) -> bool {
        let mask = if start { START } else { PENDING };
        self.bits
            .try_update(Ordering::AcqRel, Ordering::Acquire, |old| {
                (old & mask != 0).then_some(0)
            })
            .is_ok()
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn start_only_hints_never_trigger_an_idle_fetch_and_are_consumed_once() {
        let gate = Remote {
            bits: Arc::new(AtomicU8::new(START)),
            task: tokio::spawn(std::future::pending()),
        };
        assert!(!gate.take(false));
        assert!(gate.take(true));
        assert!(!gate.take(true));
        gate.bits.store(PENDING | START, Ordering::Release);
        assert!(gate.take(false));
        assert!(!gate.take(true));
    }
}
