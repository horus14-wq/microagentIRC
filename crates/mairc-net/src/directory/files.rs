//! Private checkpoint IO. Callers supply internal filenames and hold the profile lock.

use std::fs::File;
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;

pub(super) const STATE_ERROR: &str = "directory replay state unavailable";

pub(super) struct Files {
    _lock: File,
    #[cfg(unix)]
    dir: File,
    #[cfg(windows)]
    dir: PathBuf,
}

impl Files {
    #[cfg(unix)]
    pub(super) fn open(profile: &Path, lock_name: &str) -> Result<Self, &'static str> {
        use rustix::fs::{FlockOperation, Mode, OFlags, flock, openat};
        use rustix::process::geteuid;
        use std::os::unix::fs::MetadataExt;

        let dir = crate::identity::open_private_profile(profile).map_err(|_| STATE_ERROR)?;
        let lock = File::from(
            openat(
                &dir,
                lock_name,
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
        Ok(Self { _lock: lock, dir })
    }

    #[cfg(windows)]
    pub(super) fn open(profile: &Path, lock_name: &str) -> Result<Self, &'static str> {
        let lock = crate::windows_store::lock_named(profile, lock_name).map_err(|_| STATE_ERROR)?;
        Ok(Self {
            _lock: lock,
            dir: profile.to_owned(),
        })
    }

    pub(super) fn read(&self, name: &str, limit: usize) -> Result<Option<Vec<u8>>, &'static str> {
        #[cfg(unix)]
        {
            use crate::identity::{private_file, read_private_at};
            if private_file::absent(&self.dir, name).map_err(|_| STATE_ERROR)? {
                return Ok(None);
            }
            read_private_at(&self.dir, name, limit)
                .map(Some)
                .map_err(|_| STATE_ERROR)
        }
        #[cfg(windows)]
        {
            crate::windows_store::read_optional(&self.dir, name, limit).map_err(|_| STATE_ERROR)
        }
    }

    pub(super) fn write(&self, name: &str, bytes: &[u8]) -> Result<(), &'static str> {
        #[cfg(unix)]
        let result = crate::identity::private_file::replace(&self.dir, name, bytes);
        #[cfg(windows)]
        let result = crate::windows_store::replace(&self.dir, name, bytes);
        result.map_err(|_| STATE_ERROR)
    }
}
