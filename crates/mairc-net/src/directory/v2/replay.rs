//! Private, crash-safe high-water marks. Contact bodies never enter this file.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::record::Floor;
use super::roster::Roster;
use crate::contact::lowercase_hex;

pub(super) const STATE_ERROR: &str = "directory replay state unavailable";
const LIMIT: usize = 32 * 1024;
const LOCK: &str = "directory-v2.lock";

pub(super) struct Replay {
    file: Checkpoint,
    state: State,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    scope: String,
    floors: BTreeMap<String, Floor>,
}

struct Checkpoint {
    _lock: File,
    #[cfg(unix)]
    dir: File,
    #[cfg(windows)]
    dir: PathBuf,
    name: String,
}

impl Replay {
    pub(super) fn open(profile: &Path, roster: &Roster) -> Result<Self, &'static str> {
        let file = Checkpoint::open(profile, format!("directory-v2-{}.json", roster.group))?;
        let state = if let Some(bytes) = file.read()? {
            let state: State = serde_json::from_slice(&bytes).map_err(|_| STATE_ERROR)?;
            if state.scope != roster.scope
                || state.floors.iter().any(|(hub, floor)| {
                    !roster.members.contains_key(hub)
                        || floor.revision == 0
                        || !lowercase_hex(&floor.digest, 64)
                })
                || serde_json::to_vec(&state).map_err(|_| STATE_ERROR)? != bytes
            {
                return Err(STATE_ERROR);
            }
            state
        } else {
            let state = State {
                scope: roster.scope.clone(),
                floors: BTreeMap::new(),
            };
            file.write(&state)?;
            state
        };
        Ok(Self { file, state })
    }

    pub(super) fn floor(&self, hub: &str) -> Option<&Floor> {
        self.state.floors.get(hub)
    }

    pub(super) fn advance(&mut self, hub: &str, floor: Floor) -> Result<(), &'static str> {
        // The caller stops the service on any write failure. Once rename starts,
        // a failed sync leaves the durable state uncertain until restart.
        self.state.floors.insert(hub.to_owned(), floor);
        self.file.write(&self.state)
    }
}

impl Checkpoint {
    #[cfg(unix)]
    fn open(profile: &Path, name: String) -> Result<Self, &'static str> {
        use rustix::fs::{FlockOperation, Mode, OFlags, flock, openat};
        use rustix::process::geteuid;
        use std::os::unix::fs::MetadataExt;

        let dir = crate::identity::open_private_profile(profile).map_err(|_| STATE_ERROR)?;
        let lock = File::from(
            openat(
                &dir,
                LOCK,
                OFlags::CREATE
                    | OFlags::RDWR
                    | OFlags::NOFOLLOW
                    | OFlags::CLOEXEC
                    | OFlags::NONBLOCK,
                Mode::from_raw_mode(0o600),
            )
            .map_err(|_| STATE_ERROR)?,
        );
        let metadata = lock.metadata().map_err(|_| STATE_ERROR)?;
        if !metadata.is_file()
            || metadata.mode() & 0o7777 != 0o600
            || metadata.uid() != geteuid().as_raw()
            || metadata.nlink() != 1
        {
            return Err(STATE_ERROR);
        }
        flock(&lock, FlockOperation::NonBlockingLockExclusive).map_err(|_| STATE_ERROR)?;
        Ok(Self {
            _lock: lock,
            dir,
            name,
        })
    }

    #[cfg(windows)]
    fn open(profile: &Path, name: String) -> Result<Self, &'static str> {
        let lock = crate::windows_store::lock_named(profile, LOCK).map_err(|_| STATE_ERROR)?;
        Ok(Self {
            _lock: lock,
            dir: profile.to_owned(),
            name,
        })
    }

    fn read(&self) -> Result<Option<Vec<u8>>, &'static str> {
        #[cfg(unix)]
        {
            use crate::identity::{private_file, read_private_at};
            if private_file::absent(&self.dir, &self.name).map_err(|_| STATE_ERROR)? {
                return Ok(None);
            }
            read_private_at(&self.dir, &self.name, LIMIT)
                .map(Some)
                .map_err(|_| STATE_ERROR)
        }
        #[cfg(windows)]
        {
            crate::windows_store::read_optional(&self.dir, &self.name, LIMIT)
                .map_err(|_| STATE_ERROR)
        }
    }

    fn write(&self, state: &State) -> Result<(), &'static str> {
        let bytes = serde_json::to_vec(state).map_err(|_| STATE_ERROR)?;
        if bytes.len() > LIMIT {
            return Err(STATE_ERROR);
        }
        #[cfg(unix)]
        let result = crate::identity::private_file::replace(&self.dir, &self.name, &bytes);
        #[cfg(windows)]
        let result = crate::windows_store::replace(&self.dir, &self.name, &bytes);
        result.map_err(|_| STATE_ERROR)
    }
}
