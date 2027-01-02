//! Persist the latest verified revision per subject. Never persist contact bodies.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::record::Floor;
use super::roster::Roster;
use crate::contact::lowercase_hex;
use crate::directory::files::Files;
pub(super) use crate::directory::files::STATE_ERROR;

// Even 128 maximal u64 revisions fit in one rc13 checkpoint. Keep its exact
// format for existing groups so an older binary can still resume safely.
const PER_PART: usize = 128;
const LIMIT: usize = 32 * 1024;
const LOCK: &str = "directory-v2.lock";

pub(super) struct Replay {
    files: Files,
    parts: Vec<Part>,
    hubs: std::rc::Rc<[String]>,
}

struct Part {
    name: String,
    state: State,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    scope: String,
    floors: BTreeMap<String, Floor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    part: Option<usize>,
}

fn partition(hubs: &[String], hub: &str) -> Option<usize> {
    hubs.binary_search_by(|id| id.as_str().cmp(hub))
        .ok()
        .map(|index| index / PER_PART)
}

impl Replay {
    pub(super) fn open(profile: &Path, roster: &Roster) -> Result<Self, &'static str> {
        let files = Files::open(profile, LOCK)?;
        let base = format!("directory-v2-{}", roster.group);
        let root = format!("{base}.json");
        let count = roster.members.len().div_ceil(PER_PART);
        let hubs = roster.ordered_hubs();
        let mut parts = Vec::with_capacity(count);
        let manifest = serde_json::to_vec(&(&roster.scope, count)).map_err(|_| STATE_ERROR)?;
        let creating = if count > 1 {
            match files.read(&root, LIMIT)? {
                Some(data) if data != manifest => return Err(STATE_ERROR),
                Some(_) => false,
                None => true,
            }
        } else {
            false
        };

        for index in 0..count {
            let part = (count > 1).then_some(index);
            let name = if part.is_some() {
                format!("{base}-{index}.json")
            } else {
                root.clone()
            };
            let state = if let Some(bytes) = files.read(&name, LIMIT)? {
                let state: State = serde_json::from_slice(&bytes).map_err(|_| STATE_ERROR)?;
                if state.scope != roster.scope
                    || state.part != part
                    || (creating && !state.floors.is_empty())
                    || state.floors.iter().any(|(hub, floor)| {
                        partition(&hubs, hub) != Some(index)
                            || floor.revision == 0
                            || !lowercase_hex(&floor.digest, 64)
                    })
                    || serde_json::to_vec(&state).map_err(|_| STATE_ERROR)? != bytes
                {
                    return Err(STATE_ERROR);
                }
                state
            } else {
                if count > 1 && !creating {
                    return Err(STATE_ERROR);
                }
                let state = State {
                    scope: roster.scope.clone(),
                    floors: BTreeMap::new(),
                    part,
                };
                state.write(&files, &name)?;
                state
            };
            parts.push(Part { name, state });
        }
        // Publish the index last. Interrupted first creation may leave only
        // empty parts. Once committed, a missing part must stop the directory.
        if creating {
            files.write(&root, &manifest)?;
        }
        Ok(Self { files, parts, hubs })
    }

    pub(super) fn floor(&self, hub: &str) -> Option<&Floor> {
        self.parts[partition(&self.hubs, hub)?]
            .state
            .floors
            .get(hub)
    }

    pub(super) fn advance(&mut self, hub: &str, floor: Floor) -> Result<(), &'static str> {
        // The caller stops the service on write failure. Once rename starts,
        // a failed sync leaves the durable state uncertain until restart.
        let part = &mut self.parts[partition(&self.hubs, hub).ok_or(STATE_ERROR)?];
        part.state.floors.insert(hub.to_owned(), floor);
        part.state.write(&self.files, &part.name)
    }
}

impl State {
    fn write(&self, files: &Files, name: &str) -> Result<(), &'static str> {
        let bytes = serde_json::to_vec(self).map_err(|_| STATE_ERROR)?;
        if bytes.len() > LIMIT {
            return Err(STATE_ERROR);
        }
        files.write(name, &bytes)
    }
}
