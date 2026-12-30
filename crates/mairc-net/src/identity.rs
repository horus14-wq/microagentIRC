//! Operator-only persistent identities for isolated transport profiles.
//!
//! Unix directory handles and no-follow opens keep profile operations anchored.
//! Windows uses handle-relative opens and protected per-user security descriptors.

use std::path::Path;

use libp2p_identity::Keypair;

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

#[cfg(unix)]
mod platform {
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::unix::fs::MetadataExt;
    use std::path::{Component, Path};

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

    fn check_key_file(file: &File) -> Result<(), &'static str> {
        let meta = file.metadata().map_err(|_| ERROR)?;
        if !meta.is_file()
            || meta.mode() & 0o7777 != 0o600
            || meta.uid() != geteuid().as_raw()
            || meta.nlink() != 1
            || meta.len() > KEY_LIMIT
        {
            return Err(ERROR);
        }
        Ok(())
    }

    fn read_key(dir: &File) -> Result<Keypair, &'static str> {
        let file = File::from(
            openat(
                dir,
                KEY_NAME,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .map_err(|_| ERROR)?,
        );
        check_key_file(&file)?;
        let mut bytes = Vec::new();
        file.take(KEY_LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ERROR)?;
        if bytes.len() as u64 > KEY_LIMIT {
            return Err(ERROR);
        }
        let key = Keypair::from_protobuf_encoding(&bytes).map_err(|_| ERROR)?;
        if key.key_type() != KeyType::Ed25519 {
            return Err(ERROR);
        }
        Ok(key)
    }

    pub(super) fn init(profile: &Path) -> Result<Keypair, &'static str> {
        let dir = open_profile(profile, true)?;
        let mut file = match openat(
            &dir,
            KEY_NAME,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        ) {
            Ok(file) => File::from(file),
            Err(Errno::EXIST) => return read_key(&dir),
            Err(_) => return Err(ERROR),
        };
        check_key_file(&file)?;
        let key = Keypair::generate_ed25519();
        let encoded = key.to_protobuf_encoding().map_err(|_| ERROR)?;
        file.write_all(&encoded).map_err(|_| ERROR)?;
        file.sync_all().map_err(|_| ERROR)?;
        dir.sync_all().map_err(|_| ERROR)?;
        Ok(key)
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
