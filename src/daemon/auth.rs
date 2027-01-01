//! Credential snapshots, per-machine send limits and bounded audit records.
use super::{Server, digest};
use crate::{
    config,
    core::{MachinePolicy, SendLimit},
};
use std::collections::{BTreeMap, HashMap};
use subtle::ConstantTimeEq;

#[derive(Default)]
pub(super) struct Auth {
    token: String,
    machines: HashMap<String, String>,
    roles: Option<HashMap<String, MachinePolicy>>,
    counts: HashMap<String, i64>,
    minute: i64,
}

#[derive(Clone)]
pub(super) struct Caller {
    pub machine: String,
    pub issuer: String,
    pub limit: SendLimit,
}
impl Auth {
    pub fn restricted(&self) -> bool {
        self.roles.is_some()
    }
    pub fn role(&self, machine: &str) -> Option<MachinePolicy> {
        self.roles.as_ref()?.get(machine).cloned()
    }
}
impl Audit {
    pub fn new(from: i64, last: BTreeMap<String, config::Use>) -> Self {
        Self {
            from,
            last,
            ..Self::default()
        }
    }
}
impl Caller {
    pub fn kind(&self) -> String {
        if self.machine.is_empty() {
            "hub".into()
        } else {
            format!("machine:{}", self.machine)
        }
    }
}

impl Server {
    /// A malformed policy must neither widen access nor prevent revocation.
    pub fn refresh(&mut self) -> Result<(), String> {
        let path = &self.paths.token;
        let token = config::read_token(path)?;
        if token.is_empty() {
            return Err(format!("{} is empty", path.display()));
        }
        let machine_path = config::machines_path(path);
        let entries = config::load_machines(&machine_path)?;
        let mut limits = HashMap::new();
        let mut machines = HashMap::new();
        for (name, m) in entries {
            if !config::valid_machine(&name) || m.sha256.len() != 64 || !m.live(self.hub.now) {
                continue;
            }
            let limit = m
                .limit()
                .map_err(|e| format!("{}: machine {name}: {e}", machine_path.display()))?;
            machines.insert(m.sha256, name.clone());
            limits.insert(name, limit);
        }
        let result = match config::load_policy(path) {
            Ok(None) if self.auth.roles.is_some() => {
                Err("policy.json missing, keeping the last valid policy".to_owned())
            }
            Ok(roles) => {
                self.auth.roles = roles.map(|r| r.into_iter().collect());
                Ok(())
            }
            Err(e) => Err(e),
        };
        self.hub.legacy_restricted = self.auth.restricted();
        if let Some(roles) = &self.auth.roles {
            machines.retain(|_, name| roles.contains_key(name));
            for (name, limit) in &mut limits {
                limit.policy = roles.get(name).cloned();
            }
        }
        self.auth.token = token;
        self.hub.issuers.clear();
        self.hub.issuers.insert(
            format!("{}:", digest(&self.auth.token)),
            SendLimit::default(),
        );
        for (hash, name) in &machines {
            self.hub
                .issuers
                .insert(format!("{hash}:{name}"), limits[name].clone());
        }
        let scopes = self
            .hub
            .issuers
            .keys()
            .map(|issuer| digest(issuer))
            .collect();
        let hub = &self.hub;
        self.seats.connections.retain(|_, c| {
            c.spoke_scope(hub).unwrap_or_else(|| {
                c.valid_scope(&scopes)
                    && (c.machine.is_empty() || machines.values().any(|m| m == &c.machine))
            })
        });
        self.auth.machines = machines;
        self.wake();
        result
    }

    pub(super) fn authorize(&self, auth: &str) -> Option<Caller> {
        let token = auth.strip_prefix("Bearer ")?;
        if token.is_empty() {
            return None;
        }
        let hash = digest(token);
        let machine = if bool::from(token.as_bytes().ct_eq(self.auth.token.as_bytes())) {
            String::new()
        } else {
            self.auth.machines.get(&hash)?.clone()
        };
        let issuer = format!("{hash}:{machine}");
        let limit = self.hub.issuers.get(&issuer)?.clone();
        Some(Caller {
            machine,
            issuer,
            limit,
        })
    }

    pub(super) fn scope(&mut self, c: &Caller) {
        let minute = self.hub.now / 60_000;
        if self.auth.minute != minute {
            self.auth.counts.clear();
            self.auth.minute = minute;
        }
        self.hub.policy = c.limit.policy.clone();
        let max = self.hub.policy.as_ref().map_or(0, |p| p.sends_per_minute);
        self.hub.budget_exhausted = max > 0
            && self
                .auth
                .counts
                .get(&c.machine)
                .copied()
                .unwrap_or_default()
                >= max;
        self.hub.charged = false;
        self.hub.denied = false;
        self.hub.budget_denied = false;
    }

    pub(super) fn finish(&mut self, c: &Caller, path: &str, status: u16) {
        if self.hub.charged
            && c.limit
                .policy
                .as_ref()
                .is_some_and(|p| p.sends_per_minute > 0)
        {
            *self.auth.counts.entry(c.machine.clone()).or_default() += 1;
        }
        if self.hub.budget_denied {
            self.refused(path, 429, &c.kind());
        } else if self.hub.denied || status == 403 {
            self.refused(path, 403, &c.kind());
        } else if status == 401 {
            self.refused(path, 401, &c.kind());
        }
        self.hub.policy = None;
    }

    pub fn refused(&mut self, path: &str, status: u16, kind: &str) {
        self.audit.refusals += 1;
        if self.audit.refusals <= 60 {
            let endpoint = match path {
                "/mcp" | "/v1/hook" | "/v1/reload" | "/v1/release" | "/v1/status" | "/v1/watch"
                | "/v1/tail" | "/v1/notices" | "/v1/reviews" => path,
                _ => "other",
            };
            self.log(&format!("audit refused {endpoint} {status} token={kind}"));
        }
    }

    pub(super) fn record_use(&mut self, c: &Caller) {
        if c.machine.is_empty() {
            return;
        }
        *self.audit.used.entry(c.machine.clone()).or_default() += 1;
        let hash = c.issuer.split_once(':').map(|x| x.0).unwrap_or_default();
        if let Some(last) = self.audit.last.get(&c.machine)
            && last.sha256 == hash
            && let Some(t) = crate::core::parse_rfc3339(&last.at)
            && self.hub.now - t < 3_600_000
        {
            return;
        }
        self.audit.last.insert(
            c.machine.clone(),
            config::Use {
                sha256: hash.into(),
                at: crate::core::rfc3339(self.hub.now),
            },
        );
        if config::save_used(&config::used_path(&self.paths.token), &self.audit.last).is_err() {
            self.log("error: save token last use");
        }
    }

    pub fn flush_audit(&mut self, force: bool) {
        if !force && self.hub.now - self.audit.from < 3_600_000 {
            return;
        }
        self.audit.from = self.hub.now;
        let used = std::mem::take(&mut self.audit.used);
        for (machine, count) in used {
            self.log(&format!("audit used machine:{machine} {count} requests"))
        }
        if self.audit.refusals > 60 {
            self.log(&format!(
                "audit refused {} more requests, not logged one by one",
                self.audit.refusals - 60
            ));
        }
        self.audit.refusals = 0;
    }
}

#[derive(Default)]
pub(super) struct Audit {
    pub from: i64,
    used: BTreeMap<String, usize>,
    refusals: usize,
    pub last: BTreeMap<String, config::Use>,
}
