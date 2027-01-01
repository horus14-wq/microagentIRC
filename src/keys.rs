//! Local, per-home conversation credentials. A process receives a connection,
//! public identifiers and typed operations, never a signing or decryption key.
//! The owner interface and the per-attachment interface use different endpoints.

pub(crate) mod cards;
mod ipc;
mod structured;
pub(crate) use structured::Structured;
pub(crate) mod storage;
#[cfg(test)]
mod tests;
pub(crate) mod wire;

use ed25519_dalek::{Signer, SigningKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Read,
    time::{SystemTime, UNIX_EPOCH},
};
use wire::{Card, Envelope, Purpose, canonical};
use zeroize::{Zeroize, ZeroizeOnDrop};

type Result<T> = std::result::Result<T, Fault>;

/// Fixed wire errors. Never return peer strings, secrets, protocol buffers or file contents.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Fault {
    Locked,
    Denied,
    Invalid,
    Conflict,
    Capacity,
    Unknown,
    Stale,
    Policy,
    Replay,
    Offline,
}

impl Fault {
    fn text(self) -> String {
        match self {
            Self::Locked => "key vault locked or unavailable",
            Self::Denied => "key operation denied",
            Self::Invalid => "invalid protected data",
            Self::Conflict => "identity or key revision conflict",
            Self::Capacity => "key service limit reached",
            Self::Unknown => "unverified identity",
            Self::Stale => "stale attachment",
            Self::Policy => "conversation requires MAIRC_PRIVATE=required",
            Self::Replay => "already delivered",
            Self::Offline => "key service unavailable",
        }
        .into()
    }
}

fn clock() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|t| t.as_secs())
        .map_err(|_| Fault::Locked)
}

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
struct Previous {
    version: u32,
    until: u64,
    secret: [u8; 32],
}

#[derive(Clone, Serialize, Deserialize)]
struct Seen {
    digest: String,
    until: u64,
    delivered: bool,
}

/// The previous authenticated sender key is receive-only. A normal rotation
/// can race mail that was sealed before the owner accepted the newer card.
#[derive(Clone, Serialize, Deserialize)]
struct RetiredPeer {
    card: Card,
    rotated: u64,
    until: u64,
}

/// One owner is scoped to an immutable local conversation lookup and hub.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
struct KeySlot {
    hub: String,
    agent: String,
    sign: [u8; 32],
    secret: [u8; 32],
    generation: u64,
    version: u32,
    revoked: bool,
    pending: bool,
    #[serde(default)]
    required: bool,
    previous: Option<Previous>,
    #[zeroize(skip)]
    peers: BTreeMap<String, Card>,
    #[serde(default)]
    #[zeroize(skip)]
    retired: BTreeMap<String, RetiredPeer>,
    #[zeroize(skip)]
    seen: BTreeMap<String, Seen>,
    #[serde(default)]
    #[zeroize(skip)]
    sent: BTreeMap<String, structured::Prepared>,
}

impl KeySlot {
    fn new(hub: &str) -> Self {
        Self {
            hub: hub.into(),
            agent: hex::encode(rand::random::<[u8; 16]>()),
            sign: rand::random(),
            secret: rand::random(),
            generation: 1,
            version: 1,
            revoked: false,
            pending: false,
            required: false,
            previous: None,
            peers: BTreeMap::new(),
            retired: BTreeMap::new(),
            seen: BTreeMap::new(),
            sent: BTreeMap::new(),
        }
    }
    fn public(&self) -> String {
        hex::encode(
            SigningKey::from_bytes(&self.sign)
                .verifying_key()
                .to_bytes(),
        )
    }
    fn check(&self) -> Result<()> {
        if self.revoked || self.pending {
            Err(Fault::Denied)
        } else {
            Ok(())
        }
    }
    fn message_key(&self, version: u32, now: u64) -> Result<&[u8; 32]> {
        self.check()?;
        if version == self.version {
            return Ok(&self.secret);
        }
        self.previous
            .as_ref()
            .filter(|p| p.version == version && now < p.until)
            .map(|p| &p.secret)
            .ok_or(Fault::Denied)
    }
    fn rotate(&mut self, now: u64) -> Result<()> {
        self.check()?;
        if self.previous.as_ref().is_some_and(|p| now < p.until) {
            return Err(Fault::Conflict);
        }
        let version = self.version.checked_add(1).ok_or(Fault::Conflict)?;
        self.previous = Some(Previous {
            version: self.version,
            until: now.saturating_add(wire::MAX_AGE + wire::SKEW),
            secret: self.secret,
        });
        self.secret = rand::random();
        self.version = version;
        self.bump()
    }
    fn bump(&mut self) -> Result<()> {
        self.generation = self.generation.checked_add(1).ok_or(Fault::Conflict)?;
        Ok(())
    }
    fn trust(&mut self, card: Card, expected: &str, now: u64) -> Result<()> {
        self.check()?;
        card.verify(now)?;
        if card.fingerprint()? != expected {
            return Err(Fault::Denied);
        }
        let b = &card.binding;
        let key = format!("{}/{}", b.hub, b.agent);
        if let Some(old) = self.peers.get(&key) {
            let ob = &old.binding;
            if b.proof != ob.proof
                || b.key_version < ob.key_version
                || b.generation < ob.generation
                || (b.key_version == ob.key_version && b.encryption != ob.encryption)
                || (b.generation == ob.generation && b.issued < ob.issued)
            {
                return Err(Fault::Conflict);
            }
        } else if self.peers.len() >= 1024 {
            return Err(Fault::Capacity);
        }
        if self.peers.iter().any(|(k, c)| {
            k != &key && c.binding.hub == b.hub && c.binding.name.eq_ignore_ascii_case(&b.name)
        }) {
            return Err(Fault::Conflict);
        }
        if let Some(old) = self.peers.get(&key)
            && b.key_version > old.binding.key_version
        {
            self.retired.remove(&key);
            let until = b
                .issued
                .saturating_add(wire::MAX_AGE + wire::SKEW)
                .min(old.binding.expires);
            if until > now {
                self.retired.insert(
                    key.clone(),
                    RetiredPeer {
                        card: old.clone(),
                        rotated: b.issued,
                        until,
                    },
                );
            }
        }
        self.peers.insert(key, card);
        Ok(())
    }
    fn forget(&mut self, hub: &str, peer: &str) -> Result<()> {
        let key = format!("{hub}/{peer}");
        self.peers.remove(&key).ok_or(Fault::Unknown)?;
        self.retired.remove(&key);
        Ok(())
    }
    /// Refuse credential failures before classifying any bad envelope. Once
    /// attached, an unrelated recipient or obsolete key must not stall later mail.
    fn open_mail(&self, envelope: &Envelope, now: u64) -> Result<Value> {
        self.check()?;
        envelope.validate(now)?;
        let h = &envelope.header;
        let key = format!("{}/{}", h.source_hub, h.source);
        let current = self.peers.get(&key).ok_or(Fault::Unknown)?;
        let card = if current.binding.key_version == h.source_key {
            current
        } else {
            &self
                .retired
                .get(&key)
                .filter(|old| {
                    old.card.binding.key_version == h.source_key
                        && now < old.until
                        && h.created <= old.rotated.saturating_add(wire::SKEW)
                })
                .ok_or(Fault::Unknown)?
                .card
        };
        let text = envelope.open(self, card, now).map_err(|err| match err {
            Fault::Denied => Fault::Invalid,
            other => other,
        })?;
        // A retired key must never render an old name that may have been reassigned.
        Ok(json!({"text":text,"sender":current.binding.name}))
    }
    fn challenge(&self, bytes: &str, takeover: bool) -> Result<(u64, String)> {
        self.check()?;
        let fields = bytes.split('\n').collect::<Vec<_>>();
        let [
            domain,
            hub,
            agent,
            public,
            scope,
            session,
            gen_str,
            nonce,
            operation,
        ] = fields.as_slice()
        else {
            return Err(Fault::Invalid);
        };
        let generation = gen_str.parse::<i64>().map_err(|_| Fault::Invalid)?;
        if *domain != "mairc/conversation/v1"
            || *hub != self.hub
            || *agent != self.agent
            || *public != self.public()
            || !canonical(scope, 32)
            || !canonical(session, 16)
            || !canonical(nonce, 32)
            || generation < 1
            || generation.to_string() != *gen_str
            || *operation != if takeover { "takeover" } else { "attach" }
        {
            return Err(Fault::Denied);
        }
        let signature = SigningKey::from_bytes(&self.sign).sign(bytes.as_bytes());
        Ok((generation as u64, hex::encode(signature.to_bytes())))
    }
    fn note(&mut self, env: &Envelope, now: u64, delivered: bool) -> Result<()> {
        env.validate(now)?;
        let h = &env.header;
        let key = format!("{}/{}/{}", h.source_hub, h.source, h.id);
        let digest = env.digest()?;
        self.seen.retain(|_, s| s.until > now);
        if let Some(previous) = self.seen.get_mut(&key) {
            if previous.digest != digest {
                return Err(Fault::Conflict);
            }
            if previous.delivered && !delivered {
                return Err(Fault::Replay);
            }
            previous.delivered |= delivered;
        } else {
            if delivered {
                return Err(Fault::Denied);
            }
            if self.seen.len() >= 4096 {
                return Err(Fault::Capacity);
            }
            self.seen.insert(
                key,
                Seen {
                    digest,
                    until: h.expires.saturating_add(wire::SKEW),
                    delivered: false,
                },
            );
        }
        Ok(())
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Vault {
    slots: BTreeMap<String, KeySlot>,
}

fn status(vault: &Vault) -> Value {
    let agents: Vec<_> = vault
        .slots
        .values()
        .map(|s| {
            json!({
                "agent":s.agent,"hub":s.hub,"version":s.version,"generation":s.generation,
                "public":if s.revoked {None} else {Some(s.public())},
                "revoked":s.revoked,"pending":s.pending,"verified_peers":s.peers.len(),
                "private":if s.required { "required" } else { "ordinary" }
            })
        })
        .collect();
    json!({"agents": agents})
}

/// A local process cannot use a name as a key handle. The authenticated stream
/// itself is the permission, expiring on disconnect or service restart.
#[derive(Default)]
struct Lease {
    id: String,
    epoch: u64,
    proved: Option<u64>,
    attached: bool,
    takeover_until: Option<u64>,
    required: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Select {
        hub: String,
        binding: String,
        takeover: bool,
        required: bool,
    },
    Live,
    Prepare {
        hub: String,
        recipients: Vec<String>,
        workflow: Option<(Purpose, String)>,
        text: String,
    },
    Prove {
        challenge: String,
    },
    Activate {
        generation: u64,
    },
    Seal {
        hub: String,
        recipient: String,
        purpose: Purpose,
        text: String,
    },
    Open {
        envelope: Envelope,
    },
    Ack {
        envelope: Envelope,
    },
    Status,
    Policy {
        agent: String,
        required: bool,
    },
    Stop,
    Backup,
    Restore,
    Rebind {
        agent: String,
        binding: String,
    },
    Takeover {
        agent: String,
    },
    ApproveRestore {
        agent: String,
    },
    Public {
        agent: String,
        name: String,
    },
    Trust {
        agent: String,
        fingerprint: String,
        card: Box<Card>,
    },
    Forget {
        agent: String,
        hub: String,
        peer: String,
    },
    Rotate {
        agent: String,
    },
    Revoke {
        agent: String,
    },
}

struct Service {
    vault: Vault,
    store: storage::Store,
    live: BTreeMap<String, u64>,
    // Never persist an unconsumed approval or carry it through a service restart.
    takeover: BTreeMap<String, (u64, u64)>,
}

impl Service {
    /// Delete retired key material once the longest permitted message expires.
    fn expire(&mut self, now: u64) -> Result<()> {
        if !self.vault.slots.values().any(|s| {
            s.previous.as_ref().is_some_and(|p| p.until <= now)
                || s.retired.values().any(|p| p.until <= now)
        }) {
            return Ok(());
        }
        let mut next = self.vault.clone();
        for slot in next.slots.values_mut() {
            if slot.previous.as_ref().is_some_and(|p| p.until <= now) {
                slot.previous = None;
            }
            slot.seen.retain(|_, receipt| receipt.until > now);
            slot.retired.retain(|_, card| card.until > now);
        }
        self.persist(next)
    }

    /// Commit a change to the private vault before exposing its result.
    fn persist(&mut self, next: Vault) -> Result<()> {
        self.store.save(&next)?;
        self.vault = next;
        Ok(())
    }

    fn owner(&mut self, request: Request, now: u64) -> Result<Value> {
        match request {
            Request::Rebind { agent, binding } => {
                if !canonical(&binding, 32) {
                    return Err(Fault::Invalid);
                }
                let old = self
                    .vault
                    .slots
                    .iter()
                    .find(|(_, s)| s.agent == agent)
                    .map(|(k, _)| k.clone())
                    .ok_or(Fault::Unknown)?;
                let mut next = self.vault.clone();
                let mut slot = next.slots.remove(&old).ok_or(Fault::Unknown)?;
                slot.check()?;
                let new = format!("{}/{binding}", slot.hub);
                if old == new || next.slots.contains_key(&new) {
                    return Err(Fault::Conflict);
                }
                slot.bump()?;
                next.slots.insert(new, slot);
                self.persist(next)?;
                self.live.remove(&old);
                self.takeover.remove(&agent);
            }
            Request::Status => {
                return Ok(status(&self.vault));
            }
            Request::Public { agent, name } => {
                let s = self
                    .vault
                    .slots
                    .values()
                    .find(|s| s.agent == agent)
                    .ok_or(Fault::Unknown)?;
                s.check()?;
                let card = Card::issue(s, &name, now)?;
                return Ok(json!({"card":card,"fingerprint":card.fingerprint()?}));
            }
            Request::Backup => self.store.backup(&self.vault)?,
            Request::Restore => {
                self.vault = self.store.restore(&self.vault)?;
                self.live.clear();
                self.takeover.clear();
            }
            Request::Takeover { agent } => {
                let slot = self
                    .vault
                    .slots
                    .values()
                    .find(|s| s.agent == agent)
                    .ok_or(Fault::Unknown)?;
                slot.check()?;
                self.takeover.retain(|_, (_, until)| *until > now);
                self.takeover
                    .insert(agent, (slot.generation, now.saturating_add(30)));
            }
            Request::Stop => (),
            other => {
                let agent = match &other {
                    Request::Trust { agent, .. }
                    | Request::Policy { agent, .. }
                    | Request::Forget { agent, .. }
                    | Request::Rotate { agent }
                    | Request::Revoke { agent }
                    | Request::ApproveRestore { agent } => agent,
                    _ => return Err(Fault::Denied),
                };
                let mut next = self.vault.clone();
                let slot = next
                    .slots
                    .values_mut()
                    .find(|s| &s.agent == agent)
                    .ok_or(Fault::Unknown)?;
                match other {
                    Request::Trust {
                        card, fingerprint, ..
                    } => slot.trust(*card, &fingerprint, now)?,
                    Request::Forget { hub, peer, .. } => {
                        slot.forget(&hub, &peer)?;
                    }
                    Request::Policy { required, .. } => {
                        slot.check()?;
                        if required != slot.required {
                            slot.required = required;
                            slot.bump()?;
                        }
                    }
                    Request::Rotate { .. } => slot.rotate(now)?,
                    Request::Revoke { .. } => {
                        slot.revoked = true;
                        slot.sign.zeroize();
                        slot.secret.zeroize();
                        slot.previous = None;
                        slot.peers.clear();
                        slot.retired.clear();
                        slot.bump()?;
                    }
                    Request::ApproveRestore { .. } if slot.pending && !slot.revoked => {
                        slot.pending = false;
                        // A backup never silently resumes a live device. The stopped
                        // hub must authorize the replacement public proof key.
                        slot.sign = rand::random();
                        slot.rotate(now)?;
                    }
                    _ => return Err(Fault::Denied),
                }
                self.persist(next)?;
            }
        }
        Ok(json!({"ok":true}))
    }

    fn client(&mut self, lease: &mut Lease, request: Request, now: u64) -> Result<Value> {
        if let Request::Select {
            hub,
            binding,
            takeover,
            required,
        } = request
        {
            if !lease.id.is_empty() || !canonical(&hub, 16) || !canonical(&binding, 32) {
                return Err(Fault::Denied);
            }
            let key = format!("{hub}/{binding}");
            if !self.vault.slots.contains_key(&key) {
                if takeover {
                    return Err(Fault::Unknown);
                }
                if self.vault.slots.len() >= 4096 {
                    return Err(Fault::Capacity);
                }
                let mut next = self.vault.clone();
                next.slots.insert(key.clone(), KeySlot::new(&hub));
                self.persist(next)?;
            }
            let slot = self.vault.slots.get(&key).ok_or(Fault::Unknown)?;
            slot.check()?;
            if slot.required && !required {
                return Err(Fault::Policy);
            }
            lease.required = required;
            if takeover {
                let (epoch, until) = self.takeover.remove(&slot.agent).ok_or(Fault::Denied)?;
                if epoch != slot.generation || until <= now {
                    return Err(Fault::Denied);
                }
                lease.takeover_until = Some(until);
            }
            lease.id = key;
            lease.epoch = slot.generation;
            return Ok(json!({"agent":slot.agent,"public":slot.public()}));
        }
        let slot = self.vault.slots.get(&lease.id).ok_or(Fault::Denied)?;
        slot.check()?;
        if slot.generation != lease.epoch {
            return Err(Fault::Stale);
        }
        if slot.required && !lease.required {
            return Err(Fault::Policy);
        }
        match request {
            Request::Prove { challenge } if lease.proved.is_none() => {
                if lease.takeover_until.is_some_and(|until| until <= now) {
                    return Err(Fault::Stale);
                }
                let (generation, signature) =
                    slot.challenge(&challenge, lease.takeover_until.is_some())?;
                lease.proved = Some(generation);
                return Ok(json!(signature));
            }
            Request::Activate { generation }
                if !lease.attached && lease.proved == Some(generation) =>
            {
                if self
                    .live
                    .get(&lease.id)
                    .is_some_and(|old| generation <= *old)
                {
                    return Err(Fault::Stale);
                }
                // Remember the stronger local policy only after proof. A later
                // launcher losing its environment must never send ordinary mail
                // as a previously protected identity.
                if lease.required && !slot.required {
                    let mut next = self.vault.clone();
                    next.slots
                        .get_mut(&lease.id)
                        .ok_or(Fault::Unknown)?
                        .required = true;
                    self.persist(next)?;
                }
                self.live.insert(lease.id.clone(), generation);
                lease.attached = true;
                return Ok(json!(true));
            }
            _ => (),
        }
        if !lease.attached || self.live.get(&lease.id).copied() != lease.proved {
            return Err(Fault::Denied);
        }
        match request {
            Request::Live => Ok(json!(true)),
            _ if !lease.required => Err(Fault::Policy),
            Request::Prepare {
                hub,
                recipients,
                workflow,
                text,
            } => {
                let mut next = self.vault.clone();
                let batch = next
                    .slots
                    .get_mut(&lease.id)
                    .ok_or(Fault::Unknown)?
                    .prepare(&hub, &recipients, &text, workflow, now)?;
                self.persist(next)?;
                Ok(json!(batch))
            }
            Request::Seal {
                hub,
                recipient,
                purpose,
                text,
            } => {
                if purpose == Purpose::Structured {
                    return Err(Fault::Invalid);
                }
                let card = slot
                    .peers
                    .values()
                    .find(|c| {
                        c.binding.name.eq_ignore_ascii_case(&recipient) && c.binding.hub == hub
                    })
                    .ok_or(Fault::Unknown)?;
                let env = Envelope::seal(slot, card, purpose, &text, now)?;
                Ok(json!(env))
            }
            Request::Open { envelope } => {
                let value = slot.open_mail(&envelope, now)?;
                let mut next = self.vault.clone();
                next.slots
                    .get_mut(&lease.id)
                    .ok_or(Fault::Unknown)?
                    .note(&envelope, now, false)?;
                self.persist(next)?;
                Ok(value)
            }
            Request::Ack { envelope } => {
                let mut next = self.vault.clone();
                next.slots
                    .get_mut(&lease.id)
                    .ok_or(Fault::Unknown)?
                    .note(&envelope, now, true)?;
                self.persist(next)?;
                Ok(json!(true))
            }
            _ => Err(Fault::Denied),
        }
    }
}

/// Holds an authenticated connection to one vault entry for the active shim.
pub(crate) struct Credential {
    pub agent: String,
    pub public: String,
    channel: ipc::Channel,
}

fn binding_id(family: &str, native: &str) -> String {
    hex::encode(Sha256::digest(
        format!("mairc/binding/1\0{family}\0{native}").as_bytes(),
    ))
}

/// Look up the local binding without persisting or forwarding a raw native ID.
pub(crate) fn credential(
    hub: &str,
    family: &str,
    native: &str,
    takeover: bool,
) -> Result<Credential> {
    fn select(hub: &str, family: &str, native: &str, takeover: bool) -> Result<Credential> {
        if !canonical(hub, 16)
            || family.is_empty()
            || family.len() > 48
            || family.contains('\0')
            || native.is_empty()
            || native.len() > 1024
        {
            return Err(Fault::Invalid);
        }
        let binding = binding_id(family, native);
        let channel = ipc::Channel::open(false, true)?;
        let v = channel.call(Request::Select {
            hub: hub.into(),
            binding,
            takeover,
            required: crate::shim::protected::required(),
        })?;
        Ok(Credential {
            agent: v["agent"].as_str().ok_or(Fault::Invalid)?.into(),
            public: v["public"].as_str().ok_or(Fault::Invalid)?.into(),
            channel,
        })
    }
    select(hub, family, native, takeover)
}

impl Credential {
    /// Check this stream's active generation without starting or unlocking anything.
    pub(crate) fn is_live(&self) -> bool {
        self.channel.call(Request::Live) == Ok(Value::Bool(true))
    }
    /// Sign exactly one validated conversation challenge on this connection.
    pub fn prove(&self, bytes: &[u8]) -> std::result::Result<String, String> {
        let challenge = std::str::from_utf8(bytes)
            .map_err(|_| Fault::Invalid.text())?
            .to_owned();
        self.channel
            .call(Request::Prove { challenge })
            .map_err(Fault::text)?
            .as_str()
            .map(String::from)
            .ok_or_else(|| Fault::Invalid.text())
    }
    /// Allow message operations only after the shim verifies the successful attachment.
    pub fn activate(&self, generation: u64) -> std::result::Result<(), String> {
        self.channel
            .call(Request::Activate { generation })
            .map(|_| ())
            .map_err(Fault::text)
    }
    pub(crate) fn seal(
        &self,
        hub: &str,
        recipient: &str,
        purpose: Purpose,
        text: &str,
    ) -> Result<Envelope> {
        if purpose == Purpose::Structured {
            return self
                .prepare(hub, &[recipient.into()], text)?
                .pop()
                .ok_or(Fault::Invalid);
        }
        let value = self.channel.call(Request::Seal {
            hub: hub.into(),
            recipient: recipient.into(),
            purpose,
            text: text.into(),
        })?;
        serde_json::from_value(value).map_err(|_| Fault::Invalid)
    }
    pub(crate) fn open(&self, envelope: Envelope) -> Result<(String, String)> {
        let value = self.channel.call(Request::Open { envelope })?;
        Ok((
            value["sender"].as_str().ok_or(Fault::Invalid)?.into(),
            value["text"].as_str().ok_or(Fault::Invalid)?.into(),
        ))
    }
    pub(crate) fn ack(&self, envelope: Envelope) -> Result<()> {
        self.channel.call(Request::Ack { envelope }).map(|_| ())
    }
}

/// Inspect the running service without autostart, network probes, transcripts,
/// public identifiers or owner-side changes. Counts respect the local hub pin.
pub(crate) fn doctor() -> i32 {
    if crate::shim::protected::configured() && !crate::shim::protected::required() {
        eprintln!("managed check failed: invalid private policy");
        return 1;
    }
    if crate::conversation::local::pinned()
        && !std::env::var("MAIRC_MANAGED_HUB").is_ok_and(|id| canonical(&id, 16))
    {
        eprintln!("managed check failed: invalid hub ID");
        return 1;
    }
    let Ok(status) =
        ipc::Channel::open(true, false).and_then(|channel| channel.call(Request::Status))
    else {
        eprintln!(
            "managed check failed: key service unavailable, check credentials and run mairc keys init"
        );
        return 1;
    };
    let Some(agents) = status["agents"].as_array() else {
        eprintln!("managed check failed: unreadable key service status");
        return 1;
    };
    let mut active = 0;
    let mut required = 0;
    let mut pending = 0;
    let mut revoked = 0;
    for agent in agents {
        if !agent["hub"]
            .as_str()
            .is_some_and(crate::conversation::local::accepts_hub)
        {
            continue;
        }
        if agent["revoked"] == true {
            revoked += 1;
        } else if agent["pending"] == true {
            pending += 1;
        } else {
            active += 1;
            if agent["private"] == "required" {
                required += 1;
            }
        }
    }
    println!(
        "managed key service ready: {active} usable, {required} private required, {pending} pending, {revoked} revoked"
    );
    0
}

/// Keep owner commands out of the daemon, the chat API and the model tool catalogue.
pub(crate) fn command(args: &[String]) -> i32 {
    let result = (|| {
        let words: Vec<_> = args.iter().map(String::as_str).collect();
        let request = match words.as_slice() {
            ["status"] | ["init"] => Request::Status,
            ["stop"] => Request::Stop,
            ["policy", agent, mode @ ("required" | "ordinary")] => Request::Policy {
                agent: agent.to_string(),
                required: *mode == "required",
            },
            ["backup"] => Request::Backup,
            ["restore"] => Request::Restore,
            ["rebind", agent, family] => {
                if !crate::conversation::local::valid_family(family) && *family != "bot" {
                    return Err(Fault::Invalid);
                }
                let mut line = zeroize::Zeroizing::new(String::new());
                std::io::stdin()
                    .take(1025)
                    .read_to_string(&mut line)
                    .map_err(|_| Fault::Invalid)?;
                let native = line.trim_end_matches(['\n', '\r']);
                if line.len() > 1024 || !crate::identity::valid_session(native) {
                    return Err(Fault::Invalid);
                }
                let binding = binding_id(family, &hex::encode(Sha256::digest(native.as_bytes())));
                Request::Rebind {
                    agent: agent.to_string(),
                    binding,
                }
            }
            ["takeover", agent] => Request::Takeover {
                agent: agent.to_string(),
            },
            ["approve-restore", agent] => Request::ApproveRestore {
                agent: agent.to_string(),
            },
            ["rotate", agent] => Request::Rotate {
                agent: agent.to_string(),
            },
            ["revoke", agent] => Request::Revoke {
                agent: agent.to_string(),
            },
            ["fetch", name] => return cards::exchange(name, None),
            ["public" | "publish", agent, name] => Request::Public {
                agent: agent.to_string(),
                name: name.to_string(),
            },
            ["forget", agent, hub, peer] => Request::Forget {
                agent: agent.to_string(),
                hub: hub.to_string(),
                peer: peer.to_string(),
            },
            ["trust", agent, fingerprint] => {
                let mut buf = Vec::new();
                std::io::stdin()
                    .take(8193)
                    .read_to_end(&mut buf)
                    .map_err(|_| Fault::Invalid)?;
                if buf.len() > 8192 {
                    return Err(Fault::Invalid);
                }
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input {
                    card: Card,
                    fingerprint: String,
                }
                let input: Input = serde_json::from_slice(&buf).map_err(|_| Fault::Invalid)?;
                if input.fingerprint != *fingerprint {
                    return Err(Fault::Denied);
                }
                Request::Trust {
                    agent: agent.to_string(),
                    fingerprint: fingerprint.to_string(),
                    card: Box::new(input.card),
                }
            }
            _ => return Err(Fault::Invalid),
        };
        let channel = ipc::Channel::open(true, !matches!(words.as_slice(), ["stop"] | ["status"]))?;
        let result = channel.call(request)?;
        match words.as_slice() {
            ["publish", _, name] => cards::exchange(name, Some(&result)),
            _ => Ok(result),
        }
    })();
    match result {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(e) => {
            eprintln!("{}", e.text());
            1
        }
    }
}

pub(crate) fn run() -> i32 {
    match ipc::serve() {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{}", e.text());
            1
        }
    }
}
