//! Limit live records and persist only replay guards through the longest possible TTL.

use std::collections::BTreeMap;
use std::path::Path;

use libp2p_identity::PeerId;
use serde::{Deserialize, Serialize};

use super::super::files::{Files, STATE_ERROR};
use super::auth::{Result, Scope, encode, key};
use super::record::{MAX_TTL_MS, Record};
use super::routing::node_key;
use crate::contact::lowercase_hex;

const PARTS: usize = 16;
const PER_PART: usize = 128;
const LIMIT: usize = 32 * 1024;
const INDEX: &str = "directory-v3.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Floor {
    issued_ms: u64,
    digest: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    scope: String,
    number: usize,
    floors: BTreeMap<PeerId, Floor>,
}

fn part_number(local: PeerId, peer: PeerId) -> usize {
    // Reserve a slot for the local publisher even if untrusted storage fills.
    if peer == local {
        PARTS
    } else {
        usize::from(node_key(peer)[0]) % PARTS
    }
}

fn part_name(i: usize) -> String {
    format!("directory-v3-{i}.json")
}

fn save(files: &Files, part: &Part) -> Result<()> {
    let bytes = encode(part).map_err(|_| STATE_ERROR)?;
    if bytes.len() > LIMIT {
        return Err(STATE_ERROR);
    }
    files.write(&part_name(part.number), &bytes)
}

pub(super) struct Store {
    files: Files,
    parts: Vec<Part>,
    local: PeerId,
    records: BTreeMap<PeerId, Record>,
    failed: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Admission {
    Stored,
    Old,
    Conflict,
    Full,
}

impl Store {
    pub(super) fn open(profile: &Path, scope: &Scope, local: PeerId) -> Result<Self> {
        let files = Files::open(profile, "directory-v3.lock")?;
        // Bind a profile to one network so public activation cannot silently
        // reuse the private directory's replay state or local identity.
        let manifest = encode(&(3, &scope.id, local))?;
        let creating = match files.read(INDEX, LIMIT)? {
            Some(bytes) if bytes != manifest => return Err(STATE_ERROR),
            Some(_) => false,
            None => true,
        };
        let mut parts = Vec::with_capacity(PARTS + 1);
        for number in 0..=PARTS {
            let part = match files.read(&part_name(number), LIMIT)? {
                Some(bytes) => {
                    let part: Part = serde_json::from_slice(&bytes).map_err(|_| STATE_ERROR)?;
                    if part.scope != scope.id
                        || part.number != number
                        || (creating && !part.floors.is_empty())
                        || part.floors.len() > PER_PART
                        || part.floors.iter().any(|(id, f)| {
                            key(*id).is_err()
                                || part_number(local, *id) != number
                                || !lowercase_hex(&f.digest, 64)
                        })
                        || encode(&part)? != bytes
                    {
                        return Err(STATE_ERROR);
                    }
                    part
                }
                None if creating => {
                    let part = Part {
                        scope: scope.id.clone(),
                        number,
                        floors: BTreeMap::new(),
                    };
                    save(&files, &part)?;
                    part
                }
                None => return Err(STATE_ERROR),
            };
            parts.push(part);
        }
        if creating {
            files.write(INDEX, &manifest)?;
        }
        Ok(Self {
            files,
            parts,
            local,
            records: BTreeMap::new(),
            failed: false,
        })
    }

    pub(super) fn healthy(&self) -> Result<()> {
        if self.failed {
            Err(STATE_ERROR)
        } else {
            Ok(())
        }
    }

    pub(super) fn get(&self, id: PeerId, now: u64) -> Option<&Record> {
        self.records.get(&id).filter(|r| r.live(now))
    }

    pub(super) fn sweep(&mut self, now: u64) {
        self.records.retain(|_, r| r.live(now));
    }

    pub(super) fn len(&self) -> usize {
        self.records.len()
    }

    pub(super) fn candidates(&self) -> Vec<PeerId> {
        self.records.keys().copied().collect()
    }

    /// Admit only records authenticated by the caller at the current time.
    pub(super) fn admit(&mut self, record: Record, now: u64, retain: bool) -> Result<Admission> {
        self.healthy()?;
        if !record.live(now) {
            return Ok(Admission::Old);
        }
        let peer = record.body.owner.peer_id;
        let part = &mut self.parts[part_number(self.local, peer)];
        let issued_ms = record.body.issued_ms;
        let digest = record.digest()?;
        if let Some(floor) = part.floors.get(&peer) {
            if issued_ms < floor.issued_ms {
                return Ok(Admission::Old);
            }
            if issued_ms == floor.issued_ms {
                if digest != floor.digest {
                    return Ok(Admission::Conflict);
                }
                if retain {
                    self.records.insert(peer, record);
                }
                return Ok(Admission::Stored);
            }
        }
        // A shorter new lifetime cannot make a longer old record eligible.
        // Keep a guard until *all* older records must have expired.
        part.floors
            .retain(|_, f| f.issued_ms.saturating_add(MAX_TTL_MS) > now);
        if !part.floors.contains_key(&peer) && part.floors.len() >= PER_PART {
            return Ok(Admission::Full);
        }
        part.floors.insert(peer, Floor { issued_ms, digest });
        if save(&self.files, part).is_err() {
            self.failed = true;
            return Err(STATE_ERROR);
        }
        if retain {
            self.records.insert(peer, record);
        } else {
            self.records.remove(&peer);
        }
        Ok(Admission::Stored)
    }
}
