//! Operator-only persistent identities for isolated transport profiles.
//!
//! Unix directory handles and no-follow opens keep profile operations anchored.
//! Windows uses handle-relative opens and protected per-user security descriptors.

use std::path::Path;

use libp2p_identity::Keypair;

#[cfg(unix)]
pub(crate) use platform::{open_private_profile, read_private_at};

/// Create or load a private Ed25519 identity in an absolute profile directory.
///
/// An existing key is never overwritten, including if it is invalid. Profile
/// operations require exclusive control of the profile directory.
pub(crate) fn init(profile: &Path) -> Result<Keypair, &'static str> {
    platform::init(profile)
}

/// Load a previously initialized private Ed25519 identity.
///
/// Rejects missing, malformed, non-private, or unsupported profiles without
/// including paths or key material in the returned error.
pub(crate) fn load(profile: &Path) -> Result<Keypair, &'static str> {
    platform::load(profile)
}

/// Maximum operator path configuration in bytes, including JSON whitespace.
pub(crate) const PATHS_LIMIT: usize = 64 * 1024;
const PATHS_NAME: &str = "paths.json";
const BAD_PATHS: &str = "invalid or inaccessible path configuration";

/// Read a bounded private file with the same ownership and link checks as a key.
pub(crate) fn load_paths(path: &Path) -> Result<Vec<u8>, &'static str> {
    if !path.is_absolute() {
        return Err(BAD_PATHS);
    }
    let parent = path.parent().ok_or(BAD_PATHS)?;
    let name = path.file_name().and_then(|s| s.to_str()).ok_or(BAD_PATHS)?;
    #[cfg(unix)]
    let result = platform::read_private(parent, name, PATHS_LIMIT);
    #[cfg(windows)]
    let result = crate::windows_store::read(parent, name, PATHS_LIMIT);
    #[cfg(not(any(unix, windows)))]
    let result = Err(BAD_PATHS);
    result.map_err(|_| BAD_PATHS)
}

/// Atomically publish validated routes in an existing private identity profile.
pub(crate) fn store_paths(profile: &Path, bytes: &[u8]) -> Result<(), &'static str> {
    if bytes.len() > PATHS_LIMIT {
        return Err(BAD_PATHS);
    }
    #[cfg(unix)]
    let result = platform::store_paths(profile, bytes);
    #[cfg(windows)]
    let result = crate::windows_store::replace(profile, PATHS_NAME, bytes);
    #[cfg(not(any(unix, windows)))]
    let result = Err(BAD_PATHS);
    result.map_err(|_| BAD_PATHS)
}

/// Publish complete files inside a verified, exclusively controlled Unix profile.
#[cfg(unix)]
pub(crate) mod private_file {
    use std::fs::File;
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;

    use rustix::fs::{AtFlags, Mode, OFlags, fstat, openat, renameat, statat, unlinkat};
    use rustix::io::Errno;
    use rustix::process::geteuid;

    const ERROR: &str = "invalid or inaccessible identity profile";

    /// Only an absent directory entry permits creation. Readers validate existing files.
    pub(crate) fn absent(dir: &File, name: &str) -> Result<bool, &'static str> {
        match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(false),
            Err(Errno::NOENT) => Ok(true),
            Err(_) => Err(ERROR),
        }
    }

    struct Stage<'a> {
        dir: &'a File,
        name: String,
        file: File,
    }

    impl<'a> Stage<'a> {
        fn open(dir: &'a File) -> Result<Self, &'static str> {
            let mut random = [0u8; 16];
            rand_core::RngCore::try_fill_bytes(&mut rand_core::OsRng, &mut random)
                .map_err(|_| ERROR)?;
            let name = format!(".join-{}", hex::encode(random));
            let file = File::from(
                openat(
                    dir,
                    name.as_str(),
                    OFlags::WRONLY
                        | OFlags::CREATE
                        | OFlags::EXCL
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC,
                    Mode::from_raw_mode(0o600),
                )
                .map_err(|_| ERROR)?,
            );
            Ok(Self { dir, name, file })
        }

        fn check_name(&self) -> Result<(), &'static str> {
            let held = fstat(&self.file).map_err(|_| ERROR)?;
            let entry = statat(self.dir, self.name.as_str(), AtFlags::SYMLINK_NOFOLLOW)
                .map_err(|_| ERROR)?;
            if held.st_uid != geteuid().as_raw()
                || (held.st_dev, held.st_ino) != (entry.st_dev, entry.st_ino)
            {
                return Err(ERROR);
            }
            Ok(())
        }

        fn check_private(&self) -> Result<(), &'static str> {
            self.check_name()?;
            let meta = self.file.metadata().map_err(|_| ERROR)?;
            if !meta.is_file()
                || meta.mode() & 0o7777 != 0o600
                || meta.uid() != geteuid().as_raw()
                || meta.nlink() != 1
            {
                return Err(ERROR);
            }
            Ok(())
        }

        fn prepare(dir: &'a File, bytes: &[u8]) -> Result<Self, &'static str> {
            let mut stage = Self::open(dir)?;
            stage.check_private()?;
            stage.file.write_all(bytes).map_err(|_| ERROR)?;
            stage.file.sync_all().map_err(|_| ERROR)?;
            Ok(stage)
        }

        fn discard(&mut self) -> Result<(), &'static str> {
            if !self.name.is_empty() {
                self.check_name()?;
                unlinkat(self.dir, self.name.as_str(), AtFlags::empty()).map_err(|_| ERROR)?;
                self.name.clear();
            }
            Ok(())
        }

        fn publish(mut self, name: &str) -> Result<(), &'static str> {
            self.check_private()?;
            // One rename cannot strand a two-link key after interruption. Never
            // downgrade to a replacing rename when the filesystem lacks support.
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            let result = rustix::fs::renameat_with(
                self.dir,
                self.name.as_str(),
                self.dir,
                name,
                rustix::fs::RenameFlags::NOREPLACE,
            );
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            let result = rustix::fs::linkat(
                self.dir,
                self.name.as_str(),
                self.dir,
                name,
                AtFlags::empty(),
            );
            match result {
                Ok(()) => {
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    self.name.clear();
                    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                    self.discard()?;
                }
                // A concurrent winner must pass the same read checks as an old file.
                Err(Errno::EXIST) => self.discard()?,
                Err(_) => return Err(ERROR),
            }
            self.dir.sync_all().map_err(|_| ERROR)
        }
    }

    impl Drop for Stage<'_> {
        fn drop(&mut self) {
            let _ = self.discard();
        }
    }

    /// Install a new key or approval without replacing any existing entry.
    ///
    /// The caller must read and validate the winning file even on success.
    pub(crate) fn create(dir: &File, name: &str, bytes: &[u8]) -> Result<(), &'static str> {
        Stage::prepare(dir, bytes)?.publish(name)
    }

    /// Replace only an approval after the caller locks and verifies its previous contents.
    pub(crate) fn replace_approval(dir: &File, bytes: &[u8]) -> Result<(), &'static str> {
        replace(dir, "approval.json", bytes)
    }

    /// Atomically replace a private file after the caller verifies and locks its directory.
    pub(crate) fn replace(dir: &File, name: &str, bytes: &[u8]) -> Result<(), &'static str> {
        let mut stage = Stage::prepare(dir, bytes)?;
        stage.check_private()?;
        renameat(dir, stage.name.as_str(), dir, name).map_err(|_| ERROR)?;
        stage.name.clear();
        dir.sync_all().map_err(|_| ERROR)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        #[test]
        fn interruption_before_publication_leaves_only_an_ignored_stage() {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().canonicalize().unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            let dir = File::open(&path).unwrap();
            let mut stage = Stage::open(&dir).unwrap();
            stage.file.write_all(b"partial").unwrap();
            stage.file.sync_all().unwrap();
            // Simulate process exit before rename without leaking the descriptor.
            let orphan = path.join(std::mem::take(&mut stage.name));
            drop(stage);
            assert!(absent(&dir, "identity.key").unwrap());
            let key = crate::identity::init(&path).unwrap().public();
            assert_eq!(key, crate::identity::init(&path).unwrap().public());
            assert_eq!(fs::metadata(path.join("identity.key")).unwrap().nlink(), 1);
            assert_eq!(fs::read(orphan).unwrap(), b"partial");
        }

        #[test]
        fn two_prepared_writers_preserve_the_first_publication() {
            let temp = tempfile::tempdir().unwrap();
            let dir = File::open(temp.path()).unwrap();
            let first = Stage::prepare(&dir, b"first").unwrap();
            let second = Stage::prepare(&dir, b"other").unwrap();
            assert!(absent(&dir, "approval.json").unwrap());
            first.publish("approval.json").unwrap();
            let path = temp.path().join("approval.json");
            let original = fs::metadata(&path).unwrap();
            second.publish("approval.json").unwrap();
            assert_eq!(fs::metadata(&path).unwrap().ino(), original.ino());
            assert_eq!(original.nlink(), 1);
            assert_eq!(fs::read(path).unwrap(), b"first");
            assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
        }

        #[test]
        fn substituted_stage_is_never_published_or_unlinked() {
            let temp = tempfile::tempdir().unwrap();
            let dir = File::open(temp.path()).unwrap();
            let stage = Stage::prepare(&dir, b"original").unwrap();
            let path = temp.path().join(&stage.name);
            fs::rename(&path, temp.path().join("saved")).unwrap();
            fs::write(&path, b"other").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            assert!(stage.publish("identity.key").is_err());
            assert!(absent(&dir, "identity.key").unwrap());
            assert_eq!(fs::read(path).unwrap(), b"other");
        }
    }
}

#[cfg(unix)]
mod platform {
    use std::fs::File;
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Component, Path};

    use super::private_file;
    use libp2p_identity::{KeyType, Keypair};
    use rustix::fs::{Mode, OFlags, mkdirat, openat};
    use rustix::io::Errno;
    use rustix::process::geteuid;

    const ERROR: &str = "invalid or inaccessible identity profile";
    const KEY_NAME: &str = "identity.key";
    const KEY_LIMIT: u64 = 4096;

    fn open_profile(path: &Path, create: bool) -> Result<File, &'static str> {
        if !path.is_absolute() {
            return Err(ERROR);
        }
        let parts: Vec<_> = path.components().collect();
        if parts.len() < 2 || parts[0] != Component::RootDir {
            return Err(ERROR);
        }
        let mut dir = File::open("/").map_err(|_| ERROR)?;
        for (index, component) in parts.iter().enumerate().skip(1) {
            let Component::Normal(name) = component else {
                return Err(ERROR);
            };
            if create && index + 1 == parts.len() {
                match mkdirat(&dir, *name, Mode::from_raw_mode(0o700)) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(_) => return Err(ERROR),
                }
            }
            dir = File::from(
                openat(
                    &dir,
                    *name,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|_| ERROR)?,
            );
        }
        let meta = dir.metadata().map_err(|_| ERROR)?;
        if !meta.is_dir() || meta.mode() & 0o7777 != 0o700 || meta.uid() != geteuid().as_raw() {
            return Err(ERROR);
        }
        Ok(dir)
    }

    fn read_file(dir: &File, name: &str, limit: u64) -> Result<Vec<u8>, &'static str> {
        let file = File::from(
            openat(
                dir,
                name,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .map_err(|_| ERROR)?,
        );
        let meta = file.metadata().map_err(|_| ERROR)?;
        if !meta.is_file()
            || meta.mode() & 0o7777 != 0o600
            || meta.uid() != geteuid().as_raw()
            || meta.nlink() != 1
            || meta.len() > limit
        {
            return Err(ERROR);
        }
        let mut bytes = Vec::new();
        file.take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ERROR)?;
        if bytes.len() as u64 > limit {
            return Err(ERROR);
        }
        Ok(bytes)
    }

    /// Open an initialized Unix profile without following symlinks.
    pub(crate) fn open_private_profile(path: &Path) -> Result<File, &'static str> {
        open_profile(path, false)
    }

    /// Read a bounded private child of an anchored Unix profile.
    pub(crate) fn read_private_at(
        dir: &File,
        name: &str,
        limit: usize,
    ) -> Result<Vec<u8>, &'static str> {
        read_file(dir, name, limit as u64)
    }

    pub(super) fn read_private(
        profile: &Path,
        name: &str,
        limit: usize,
    ) -> Result<Vec<u8>, &'static str> {
        read_file(&open_profile(profile, false)?, name, limit as u64)
    }

    pub(super) fn store_paths(profile: &Path, bytes: &[u8]) -> Result<(), &'static str> {
        use rustix::fs::{FlockOperation, flock};
        let dir = open_profile(profile, false)?;
        flock(&dir, FlockOperation::NonBlockingLockExclusive).map_err(|_| ERROR)?;
        if !private_file::absent(&dir, super::PATHS_NAME)? {
            read_file(&dir, super::PATHS_NAME, super::PATHS_LIMIT as u64)?;
        }
        private_file::replace(&dir, super::PATHS_NAME, bytes)
    }

    fn read_key(dir: &File) -> Result<Keypair, &'static str> {
        let bytes = read_file(dir, KEY_NAME, KEY_LIMIT)?;
        let key = Keypair::from_protobuf_encoding(&bytes).map_err(|_| ERROR)?;
        if key.key_type() != KeyType::Ed25519 {
            return Err(ERROR);
        }
        Ok(key)
    }

    pub(super) fn init(profile: &Path) -> Result<Keypair, &'static str> {
        let dir = open_profile(profile, true)?;
        if private_file::absent(&dir, KEY_NAME)? {
            let encoded = Keypair::generate_ed25519()
                .to_protobuf_encoding()
                .map_err(|_| ERROR)?;
            private_file::create(&dir, KEY_NAME, &encoded)?;
        }
        read_key(&dir)
    }

    pub(super) fn load(profile: &Path) -> Result<Keypair, &'static str> {
        read_key(&open_profile(profile, false)?)
    }
}

#[cfg(windows)]
mod platform {
    use std::path::Path;

    use libp2p_identity::{KeyType, Keypair};

    use crate::windows_store;

    const ERROR: &str = "invalid or inaccessible identity profile";
    const KEY_NAME: &str = "identity.key";
    const KEY_LIMIT: usize = 4096;

    fn decode(bytes: &[u8]) -> Result<Keypair, &'static str> {
        let key = Keypair::from_protobuf_encoding(bytes).map_err(|_| ERROR)?;
        if key.key_type() != KeyType::Ed25519
            || key.to_protobuf_encoding().map_err(|_| ERROR)? != bytes
        {
            return Err(ERROR);
        }
        Ok(key)
    }

    pub(super) fn init(profile: &Path) -> Result<Keypair, &'static str> {
        windows_store::ensure_directory(profile).map_err(|_| ERROR)?;
        if let Some(existing) =
            windows_store::read_optional(profile, KEY_NAME, KEY_LIMIT).map_err(|_| ERROR)?
        {
            return decode(&existing);
        }
        let proposed = Keypair::generate_ed25519()
            .to_protobuf_encoding()
            .map_err(|_| ERROR)?;
        let bytes = windows_store::create_or_read(profile, KEY_NAME, &proposed, KEY_LIMIT)
            .map_err(|_| ERROR)?;
        decode(&bytes)
    }

    pub(super) fn load(profile: &Path) -> Result<Keypair, &'static str> {
        let bytes = windows_store::read(profile, KEY_NAME, KEY_LIMIT).map_err(|_| ERROR)?;
        decode(&bytes)
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use std::path::Path;

    use libp2p_identity::Keypair;

    pub(super) fn init(_profile: &Path) -> Result<Keypair, &'static str> {
        Err("identity profiles are unsupported on this platform")
    }

    pub(super) fn load(_profile: &Path) -> Result<Keypair, &'static str> {
        Err("identity profiles are unsupported on this platform")
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::{init, load};

    #[test]
    fn initialization_is_idempotent_and_persistent() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap().join("profile");
        let first = init(&path).unwrap().public().to_peer_id();
        assert_eq!(first, init(&path).unwrap().public().to_peer_id());
        assert_eq!(first, load(&path).unwrap().public().to_peer_id());
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(path.join("identity.key"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn rejects_invalid_key_without_overwriting() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap().join("profile");
        init(&path).unwrap();
        let key = path.join("identity.key");
        for bytes in [vec![], vec![1, 2, 3], vec![0; 4097]] {
            fs::write(&key, &bytes).unwrap();
            assert!(load(&path).is_err());
            assert!(init(&path).is_err());
            assert_eq!(fs::read(&key).unwrap(), bytes);
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_nonprivate_modes_and_links() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap().join("profile");
        init(&path).unwrap();
        let key = path.join("identity.key");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(load(&path).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load(&path).is_err());
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
        let extra = path.join("extra");
        fs::hard_link(&key, &extra).unwrap();
        assert!(load(&path).is_err());
        fs::remove_file(extra).unwrap();
        let profile_link = temp.path().canonicalize().unwrap().join("profile-link");
        symlink(&path, &profile_link).unwrap();
        assert!(load(&profile_link).is_err());
        fs::rename(&key, path.join("original")).unwrap();
        symlink("original", &key).unwrap();
        assert!(init(&path).is_err());
    }

    #[test]
    fn rejects_relative_paths_and_missing_keys() {
        assert!(init(std::path::Path::new("relative")).is_err());
        let temp = tempfile::tempdir().unwrap();
        assert!(load(&temp.path().canonicalize().unwrap()).is_err());
    }
}
