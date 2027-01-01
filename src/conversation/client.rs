//! Client side of the managed handshake. Never forward proof errors or key service
//! diagnostics to the model.
use super::{Challenge, local::Selection};
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::task::JoinHandle;

pub(crate) const PENDING: &str =
    "conversation pending: run a session hook or select a dedicated conversation and retry";
pub(crate) const UNSUPPORTED: &str =
    "hub lacks conversation v1: upgrade the hub or choose a separate legacy profile";
const UNAVAILABLE: &str = "conversation proof unavailable: check the local key service and hub";
const CONFLICT: &str = "conversation conflict: close the other owner and reconnect";

/// Authenticated session route. Never print or serialize the route itself.
#[derive(Clone)]
pub(crate) struct Route {
    path: Transport,
    pub session: String,
}

#[derive(Clone)]
enum Transport {
    Http {
        client: Client,
        base: String,
        token: String,
    },
    Spoke {
        home: PathBuf,
        seat: String,
        expired: Arc<AtomicBool>,
    },
}

impl Route {
    /// An enrolled spoke, HTTPS client or pinned SSH tunnel cannot be probed
    /// synchronously by an idle hook. Its attached shim maintains local hints.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(super) fn uses_remote_hints(&self) -> bool {
        match &self.path {
            Transport::Http { base, .. } => base.starts_with("https://") || super::local::pinned(),
            Transport::Spoke { .. } => true,
        }
    }

    /// Bind to the bearer and session of a single managed HTTP attachment.
    pub(crate) fn http(client: Client, base: String, token: String, session: String) -> Self {
        Self {
            path: Transport::Http {
                client,
                base,
                token,
            },
            session,
        }
    }

    /// Use the selected, enrolled hub on the local spoke service.
    pub(crate) fn spoke(
        home: PathBuf,
        seat: String,
        session: String,
        expired: Arc<AtomicBool>,
    ) -> Self {
        Self {
            path: Transport::Spoke {
                home,
                seat,
                expired,
            },
            session,
        }
    }

    /// Exchange one managed request through the authenticated local spoke service.
    pub(crate) async fn spoke_frame(&self, value: Value) -> Result<Value, &'static str> {
        let Transport::Spoke {
            home,
            seat,
            expired,
        } = &self.path
        else {
            return Err(UNAVAILABLE);
        };
        let request = json!({"op":"managed","seat":seat,"session":self.session,"body":value});
        let response = tokio::time::timeout(
            Duration::from_secs(15),
            crate::spoke::request(home, &request),
        )
        .await
        .map_err(|_| UNAVAILABLE)?;
        match response {
            Err("session expired" | "revoked") => {
                expired.store(true, Ordering::Relaxed);
                Err(UNAVAILABLE)
            }
            Ok(value) if value["status"] == 200 => Ok(value),
            Ok(value) if value["status"] == 409 => Err(CONFLICT),
            _ => Err(UNAVAILABLE),
        }
    }

    /// Perform a scoped operation without following redirects.
    pub(crate) async fn call(&self, value: Value) -> Result<Value, &'static str> {
        let Transport::Http {
            client,
            base,
            token,
        } = &self.path
        else {
            return self
                .spoke_frame(value)
                .await
                .map(|mut result| result["body"].take());
        };
        let mut response = client
            .post(format!("{base}/v1/conversation"))
            .bearer_auth(token)
            .header("mcp-session-id", &self.session)
            .timeout(Duration::from_secs(5))
            .json(&value)
            .send()
            .await
            .map_err(|_| UNAVAILABLE)?;
        match response.status().as_u16() {
            409 => Err(CONFLICT),
            200 => {
                // Bound even chunked responses from a remote router. The ceiling
                // leaves room for the maximum room and topic batches.
                let mut bytes = Vec::new();
                while let Some(chunk) = response.chunk().await.map_err(|_| UNAVAILABLE)? {
                    if bytes.len().saturating_add(chunk.len()) > 2 * 1024 * 1024 {
                        return Err(UNAVAILABLE);
                    }
                    bytes.extend_from_slice(&chunk);
                }
                serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)
            }
            _ => Err(UNAVAILABLE),
        }
    }
}

/// One local selection for the lifetime of the stdio process.
#[derive(Default)]
pub(crate) struct Managed {
    pub hub: String,
    selected: Option<(String, String)>,
    /// Live service connection available to protected delivery only after activation.
    pub credential: Option<Arc<crate::keys::Credential>>,
    previous: Option<(String, String, i64)>,
    listener: Option<JoinHandle<()>>,
    delegate: Option<JoinHandle<()>>,
}

impl Managed {
    pub fn reset(&mut self) {
        if let Some(task) = self.delegate.take() {
            task.abort()
        }
        if let Some(task) = self.listener.take() {
            task.abort()
        }
        self.credential = None;
    }

    /// Use the hub and session advertised by initialization, never a value chosen
    /// by the challenge in isolation. Only explicit operator clients sign a takeover.
    pub async fn attach(
        &mut self,
        route: Route,
        installed: Option<&str>,
        required: bool,
    ) -> Result<(), &'static str> {
        if !super::valid_hex(&self.hub, 32) || route.session.is_empty() {
            return Err(UNSUPPORTED);
        }
        if !super::local::accepts_hub(&self.hub)
            || self
                .previous
                .as_ref()
                .is_some_and(|(hub, _, _)| hub != &self.hub)
        {
            return Err("conversation hub changed: check the configured endpoint and hub ID");
        }
        let selection = Selection::resolve_installed(
            self.selected.as_ref().map(|(_, binding)| binding.clone()),
            installed,
        )
        .ok_or(PENDING)?;
        let selected = (selection.family.clone(), selection.binding.clone());
        if self.selected.as_ref().is_some_and(|s| s != &selected) {
            return Err(CONFLICT);
        }
        self.selected = Some(selected.clone());
        if self.credential.is_some() {
            return Ok(());
        }
        let hub = self.hub.clone();
        let takeover =
            self.previous.is_none() && std::env::var("MAIRC_TAKEOVER").as_deref() == Ok("1");
        let operation = if takeover { "takeover" } else { "attach" };
        let credential = tokio::task::spawn_blocking(move || {
            crate::keys::credential(&hub, &selected.0, &selected.1, takeover, required)
        })
        .await
        .map_err(|_| UNAVAILABLE)?
        .map_err(|fault| match fault {
            crate::keys::Fault::Policy => "conversation requires MAIRC_PRIVATE=required",
            _ => UNAVAILABLE,
        })?;
        let credential = Arc::new(credential);
        let challenge: Challenge = serde_json::from_value(
            route
                .call(json!({"op":operation,"agent":credential.agent,"public":credential.public}))
                .await?,
        )
        .map_err(|_| UNAVAILABLE)?;
        if challenge.operation != operation
            || challenge.hub != self.hub
            || challenge.session != route.session
            || challenge.agent != credential.agent
            || challenge.public != credential.public
        {
            return Err(UNAVAILABLE);
        }
        if self
            .previous
            .as_ref()
            .is_some_and(|(hub, agent, generation)| {
                hub != &challenge.hub
                    || agent != &challenge.agent
                    || generation.checked_add(1) != Some(challenge.generation)
            })
        {
            return Err(CONFLICT);
        }
        let signer = Arc::clone(&credential);
        let bytes = challenge.bytes().map_err(|_| UNAVAILABLE)?;
        let signature = tokio::task::spawn_blocking(move || signer.prove(&bytes))
            .await
            .map_err(|_| UNAVAILABLE)?
            .map_err(|_| UNAVAILABLE)?;
        let reply = route
            .call(json!({"op":"prove","signature":signature}))
            .await?;
        if reply["generation"] != challenge.generation {
            return Err(UNAVAILABLE);
        }
        let active = Arc::clone(&credential);
        if !matches!(
            tokio::task::spawn_blocking(move || active.activate(challenge.generation as u64)).await,
            Ok(Ok(()))
        ) {
            let _ = route.call(json!({"op":"detach"})).await;
            return Err(UNAVAILABLE);
        }
        self.previous = Some((challenge.hub, challenge.agent, challenge.generation));
        self.credential = Some(Arc::clone(&credential));
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        if installed.is_none() {
            self.delegate =
                super::local::delegate::serve(route.clone(), credential.clone(), self.hub.clone());
        }
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        if let Some(instance) = selection.instance {
            self.listener = instance.serve(selection.binding, route, credential);
        }
        Ok(())
    }
}
impl Drop for Managed {
    fn drop(&mut self) {
        self.reset()
    }
}
