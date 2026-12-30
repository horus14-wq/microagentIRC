//! Portable, two-message machine enrollment with locally held private keys.

use data_encoding::BASE32_NOPAD;
use libp2p_identity::PeerId;
use serde::{Deserialize, Serialize};
use std::path::Path;
use x25519_dalek::{PublicKey, StaticSecret};

const ERROR: &str = "invalid or inaccessible enrollment";
const LIMIT: usize = 2048;
const MAX_LIFETIME_MS: i64 = 15 * 60 * 1000;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    v: u8,
    peer: String,
    auth: String,
    label: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    v: u8,
    peer: String,
    auth: String,
    hub: String,
    onion: String,
    pin: String,
    #[serde(rename = "expiresMs")]
    expires_ms: i64,
}

fn label_ok(label: &str) -> bool {
    label.len() <= 40
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'_' | b'-'))
}

fn peer_ok(peer: &str) -> bool {
    peer.parse::<PeerId>()
        .is_ok_and(|id| id.to_string() == peer)
}

fn onion_ok(onion: &str) -> bool {
    let Some((host, port)) = onion.rsplit_once(':') else {
        return false;
    };
    let Some(label) = host.strip_suffix(".onion") else {
        return false;
    };
    label.len() == 56
        && label
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'))
        && port.parse::<u16>().is_ok_and(|p| p != 0)
        && port.bytes().all(|b| b.is_ascii_digit())
}

fn private_key(profile: &Path, create: bool) -> Result<[u8; 32], &'static str> {
    let bytes = if create {
        let mut bytes = [0u8; 32];
        rand_core::RngCore::try_fill_bytes(&mut rand_core::OsRng, &mut bytes).map_err(|_| ERROR)?;
        platform::create_or_read(profile, "tor-client.key", &bytes, 32)?
    } else {
        platform::read(profile, "tor-client.key", 32)?
    };
    bytes.try_into().map_err(|_| ERROR)
}

/// Create or reuse a machine identity and export only its two public keys.
///
/// The absolute profile must be private and exclusively owned by the current user.
/// Failure leaves any existing key unchanged and never includes secret material.
pub(crate) fn request(profile: &Path, label: &str) -> Result<String, &'static str> {
    if !label_ok(label) {
        return Err(ERROR);
    }
    #[cfg(any(unix, windows))]
    platform::check_pending(profile)?;
    let identity = crate::identity::init(profile)?;
    let secret = StaticSecret::from(private_key(profile, true)?);
    let request = Request {
        v: 1,
        peer: identity.public().to_peer_id().to_string(),
        auth: BASE32_NOPAD.encode(PublicKey::from(&secret).as_bytes()),
        label: label.into(),
    };
    let text = serde_json::to_string(&request).map_err(|_| ERROR)?;
    if text.len() + 1 > LIMIT {
        return Err(ERROR);
    }
    Ok(text)
}

/// Validate and durably bind a single approval to this machine's two public keys.
///
/// `now_ms` is Unix milliseconds. Approval must expire within fifteen minutes.
/// A previously installed different approval is refused instead of being replaced.
pub(crate) fn approve(profile: &Path, line: &[u8], now_ms: i64) -> Result<(), &'static str> {
    if line.is_empty()
        || line.len() > LIMIT
        || line.last() != Some(&b'\n')
        || line[..line.len() - 1].contains(&b'\n')
    {
        return Err(ERROR);
    }
    let approval: Approval = serde_json::from_slice(line).map_err(|_| ERROR)?;
    let identity = crate::identity::load(profile)?;
    let peer = identity.public().to_peer_id().to_string();
    let secret = StaticSecret::from(private_key(profile, false)?);
    let auth = BASE32_NOPAD.encode(PublicKey::from(&secret).as_bytes());
    if approval.v != 1
        || approval.peer != peer
        || approval.auth != auth
        || !peer_ok(&approval.pin)
        || approval.pin == peer
        || !onion_ok(&approval.onion)
        || approval.hub.len() != 32
        || !approval
            .hub
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        || approval.expires_ms <= now_ms
        || approval.expires_ms > now_ms.saturating_add(MAX_LIFETIME_MS)
    {
        return Err(ERROR);
    }
    let canonical = serde_json::to_vec(&approval).map_err(|_| ERROR)?;
    let stored = platform::create_or_read(profile, "approval.json", &canonical, LIMIT)?;
    if stored != canonical {
        return Err("different approval already installed");
    }
    Ok(())
}

/// Update a verified address while preserving the grant, bound public keys and pin.
///
/// The operator verifies the new address over the original trusted channel.
/// A retry is safe. The service picks up this change on its next connection.
#[cfg(any(unix, windows))]
pub(crate) fn move_endpoint(profile: &Path, line: &[u8]) -> Result<(), &'static str> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Move {
        v: u8,
        hub: String,
        pin: String,
        onion: String,
    }
    if line.len() > LIMIT || !line.ends_with(b"\n") || line[..line.len() - 1].contains(&b'\n') {
        return Err(ERROR);
    }
    let change: Move = serde_json::from_slice(line).map_err(|_| ERROR)?;
    let (pin, _, hub) = route(profile)?;
    if change.v != 1
        || change.hub != hub
        || change.pin != pin.to_string()
        || !onion_ok(&change.onion)
    {
        return Err(ERROR);
    }
    let bytes = platform::read(profile, "approval.json", LIMIT)?;
    let mut approval: Approval = serde_json::from_slice(&bytes).map_err(|_| ERROR)?;
    if approval.hub != hub || approval.pin != change.pin {
        return Err(ERROR);
    }
    if approval.onion == change.onion {
        return Ok(());
    }
    approval.onion = change.onion;
    let new = serde_json::to_vec(&approval).map_err(|_| ERROR)?;
    platform::replace(profile, &bytes, &new)
}

/// Refuse address changes on platforms without a protected enrollment store.
#[cfg(not(any(unix, windows)))]
pub(crate) fn move_endpoint(_profile: &Path, _line: &[u8]) -> Result<(), &'static str> {
    Err(ERROR)
}

/// Reload and verify the local binding before every connection attempt.
///
/// The hub owns the pending activation deadline. An already active machine can
/// reconnect after the portable approval's original activation window.
#[cfg(any(unix, windows))]
pub(crate) fn route(profile: &Path) -> Result<(PeerId, String, String), &'static str> {
    let bytes = platform::read(profile, "approval.json", LIMIT)?;
    let approval: Approval = serde_json::from_slice(&bytes).map_err(|_| ERROR)?;
    let peer = crate::identity::load(profile)?
        .public()
        .to_peer_id()
        .to_string();
    let key = StaticSecret::from(private_key(profile, false)?);
    if approval.v != 1
        || approval.peer != peer
        || !peer_ok(&approval.pin)
        || approval.pin == peer
        || !onion_ok(&approval.onion)
        || approval.auth != BASE32_NOPAD.encode(PublicKey::from(&key).as_bytes())
        || approval.hub.len() != 32
        || !approval
            .hub
            .bytes()
            .all(|b| matches!(b,b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(ERROR);
    }
    Ok((
        approval.pin.parse().map_err(|_| ERROR)?,
        approval.onion,
        approval.hub,
    ))
}

/// Return the approved onion hostname and private Tor client authorization key.
///
/// Only an operator-scoped Tor provisioning path may consume the second value.
/// Never log or print it. This function does not activate a grant or contact Tor.
#[cfg(any(target_os = "linux", target_os = "macos", windows, all(test, unix)))]
pub(crate) fn provisioning(profile: &Path) -> Result<(String, String), &'static str> {
    #[cfg(windows)]
    route(profile)?;
    let bytes = platform::read(profile, "approval.json", LIMIT)?;
    let approval: Approval = serde_json::from_slice(&bytes).map_err(|_| ERROR)?;
    let key = private_key(profile, false)?;
    let auth = BASE32_NOPAD.encode(PublicKey::from(&StaticSecret::from(key)).as_bytes());
    if approval.auth != auth
        || approval.peer
            != crate::identity::load(profile)?
                .public()
                .to_peer_id()
                .to_string()
        || !onion_ok(&approval.onion)
    {
        return Err(ERROR);
    }
    let host = approval.onion.rsplit_once(':').ok_or(ERROR)?.0.to_string();
    Ok((host, BASE32_NOPAD.encode(&key)))
}

#[cfg(unix)]
mod platform {
    use super::ERROR;
    use crate::identity::private_file;
    use rustix::{
        fs::{Mode, OFlags, openat},
        io::Errno,
        process::geteuid,
    };
    use std::{
        fs::File,
        io::Read,
        os::unix::fs::MetadataExt,
        path::{Component, Path},
    };

    fn optional_directory(path: &Path) -> Result<Option<File>, &'static str> {
        if !path.is_absolute() {
            return Err(ERROR);
        }
        let mut dir = File::open("/").map_err(|_| ERROR)?;
        let parts: Vec<_> = path.components().collect();
        if parts.len() < 2 {
            return Err(ERROR);
        }
        for (index, part) in parts.iter().enumerate().skip(1) {
            let Component::Normal(name) = part else {
                return Err(ERROR);
            };
            dir = match openat(
                &dir,
                *name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(fd) => File::from(fd),
                Err(Errno::NOENT) if index + 1 == parts.len() => return Ok(None),
                Err(_) => return Err(ERROR),
            };
        }
        let meta = dir.metadata().map_err(|_| ERROR)?;
        if !meta.is_dir() || meta.mode() & 0o7777 != 0o700 || meta.uid() != geteuid().as_raw() {
            return Err(ERROR);
        }
        Ok(Some(dir))
    }

    fn directory(path: &Path) -> Result<File, &'static str> {
        optional_directory(path)?.ok_or(ERROR)
    }

    // Enrollment is serialized by the caller's exclusive profile ownership.
    // A missing profile is a new enrollment; an existing malformed entry is
    // never treated as absent. Preserve both keys once an approval is bound.
    pub(super) fn check_pending(profile: &Path) -> Result<(), &'static str> {
        let Some(dir) = optional_directory(profile)? else {
            return Ok(());
        };
        let exists = |name| match openat(
            &dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        ) {
            Ok(_) => Ok(true),
            Err(Errno::NOENT) => Ok(false),
            Err(_) => Err(ERROR),
        };
        if exists("approval.json")? {
            super::route(profile)?;
        } else if exists("tor-client.key")? {
            read_at(&dir, "tor-client.key", 32)?;
            crate::identity::load(profile)?;
        }
        Ok(())
    }

    fn read_at(dir: &File, name: &str, limit: usize) -> Result<Vec<u8>, &'static str> {
        let mut file = File::from(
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
            || meta.len() > limit as u64
        {
            return Err(ERROR);
        }
        let mut bytes = Vec::new();
        (&mut file)
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ERROR)?;
        if bytes.len() > limit {
            return Err(ERROR);
        }
        Ok(bytes)
    }

    pub(super) fn replace(profile: &Path, old: &[u8], new: &[u8]) -> Result<(), &'static str> {
        use rustix::fs::{FlockOperation, flock};
        let dir = directory(profile)?;
        flock(&dir, FlockOperation::NonBlockingLockExclusive).map_err(|_| ERROR)?;
        let name = "approval.json";
        if new.len() >= super::LIMIT || read_at(&dir, name, super::LIMIT)? != old {
            return Err(ERROR);
        }
        private_file::replace_approval(&dir, new).map_err(|_| ERROR)
    }

    pub(super) fn read(profile: &Path, name: &str, limit: usize) -> Result<Vec<u8>, &'static str> {
        read_at(&directory(profile)?, name, limit)
    }

    pub(super) fn create_or_read(
        profile: &Path,
        name: &str,
        bytes: &[u8],
        limit: usize,
    ) -> Result<Vec<u8>, &'static str> {
        let dir = directory(profile)?;
        if private_file::absent(&dir, name).map_err(|_| ERROR)? {
            private_file::create(&dir, name, bytes).map_err(|_| ERROR)?;
        }
        read_at(&dir, name, limit)
    }
}

#[cfg(windows)]
mod platform {
    use super::{ERROR, LIMIT};
    use crate::windows_store;
    use std::path::Path;

    // Creation order is identity, Tor key, approval. Retry an interrupted
    // prefix, but never manufacture a replacement key for a bound profile.
    pub(super) fn check_pending(profile: &Path) -> Result<(), &'static str> {
        windows_store::ensure_directory(profile).map_err(|_| ERROR)?;
        if windows_store::read_optional(profile, "approval.json", LIMIT)
            .map_err(|_| ERROR)?
            .is_some()
        {
            super::route(profile)?;
        } else if windows_store::read_optional(profile, "tor-client.key", 32)
            .map_err(|_| ERROR)?
            .is_some()
        {
            crate::identity::load(profile)?;
        }
        Ok(())
    }

    pub(super) fn read(profile: &Path, name: &str, limit: usize) -> Result<Vec<u8>, &'static str> {
        windows_store::read(profile, name, limit).map_err(|_| ERROR)
    }

    pub(super) fn create_or_read(
        profile: &Path,
        name: &str,
        bytes: &[u8],
        limit: usize,
    ) -> Result<Vec<u8>, &'static str> {
        windows_store::create_or_read(profile, name, bytes, limit).map_err(|_| ERROR)
    }

    pub(super) fn replace(profile: &Path, old: &[u8], new: &[u8]) -> Result<(), &'static str> {
        if new.len() >= LIMIT {
            return Err(ERROR);
        }
        windows_store::replace_checked(profile, "approval.json", new, LIMIT, Some(old))
            .map_err(|_| ERROR)
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use std::path::Path;
    pub(super) fn read(_: &Path, _: &str, _: usize) -> Result<Vec<u8>, &'static str> {
        Err(super::ERROR)
    }
    pub(super) fn create_or_read(
        _: &Path,
        _: &str,
        _: &[u8],
        _: usize,
    ) -> Result<Vec<u8>, &'static str> {
        Err(super::ERROR)
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn simultaneous_enrollment_and_retry_keep_both_keys() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().canonicalize().unwrap().join("profile");
        let barrier = std::sync::Barrier::new(2);
        let enroll = || {
            barrier.wait();
            request(&profile, "desk").unwrap()
        };
        let winner = std::thread::scope(|scope| {
            let other = scope.spawn(enroll);
            let result = enroll();
            assert_eq!(other.join().unwrap(), result);
            result
        });
        assert_eq!(request(&profile, "desk").unwrap(), winner);
        assert_eq!(std::fs::read_dir(profile).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn interrupted_after_identity_reuses_it_and_refuses_damaged_tor_key() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path().canonicalize().unwrap().join("profile");
        let peer = crate::identity::init(&profile)
            .unwrap()
            .public()
            .to_peer_id();
        let pending = request(&profile, "desk").unwrap();
        assert_eq!(
            serde_json::from_str::<Request>(&pending).unwrap().peer,
            peer.to_string()
        );
        let key = profile.join("tor-client.key");
        let original = std::fs::read(&key).unwrap();
        std::fs::write(&key, b"truncated").unwrap();
        assert!(request(&profile, "desk").is_err());
        assert_eq!(std::fs::read(&key).unwrap(), b"truncated");
        assert_eq!(
            crate::identity::load(&profile)
                .unwrap()
                .public()
                .to_peer_id(),
            peer
        );
        std::fs::write(&key, original).unwrap();
        assert_eq!(request(&profile, "desk").unwrap(), pending);
    }

    #[test]
    fn approval_is_bound_to_both_keys_and_survives_retry() {
        let parent = tempfile::tempdir().unwrap();
        // macOS temporary directories often begin with /var, a symlink.
        // Resolve the disposable parent, keeping production no-follow checks.
        let root = parent.path().canonicalize().unwrap();
        let first = root.join("first");
        let second = root.join("second");
        let first_request: Request =
            serde_json::from_str(&request(&first, "desk 1").unwrap()).unwrap();
        let second_request: Request =
            serde_json::from_str(&request(&second, "desk 2").unwrap()).unwrap();
        assert_ne!(first_request.peer, second_request.peer);
        assert_ne!(first_request.auth, second_request.auth);
        let approval = Approval {
            v: 1,
            peer: first_request.peer,
            auth: first_request.auth,
            hub: "a".repeat(32),
            onion: format!("{}.onion:4278", "a".repeat(56)),
            pin: second_request.peer,
            expires_ms: 50_000,
        };
        let mut line = serde_json::to_vec(&approval).unwrap();
        line.push(b'\n');
        assert!(approve(&second, &line, 10_000).is_err());
        assert!(approve(&first, &line, 10_000).is_ok());
        assert!(approve(&first, &line, 10_000).is_ok());
        let (host, secret) = provisioning(&first).unwrap();
        assert!(host.ends_with(".onion"));
        assert_eq!(secret.len(), 52);
        assert!(!String::from_utf8(line).unwrap().contains(&secret));
        let mut change = serde_json::json!({"v":1, "hub":approval.hub, "pin":approval.pin, "onion":format!("{}.onion:80", "b".repeat(56))});
        let moved = format!("{change}\n");
        move_endpoint(&first, moved.as_bytes()).unwrap();
        move_endpoint(&first, moved.as_bytes()).unwrap();
        let expected = route(&first).unwrap();
        assert_eq!(expected.1, change["onion"]);
        assert_eq!(provisioning(&first).unwrap().1, secret);
        change["pin"] = approval.peer.into();
        assert!(move_endpoint(&first, format!("{change}\n").as_bytes()).is_err());
        assert_eq!(route(&first).unwrap(), expected);
    }

    #[test]
    fn missing_bound_keys_are_never_regenerated_by_a_request() {
        let parent = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        let root = parent.path().canonicalize().unwrap();
        #[cfg(windows)]
        let root = parent.path().to_path_buf();
        let profile = root.join("profile");
        let pending: Request = serde_json::from_str(&request(&profile, "").unwrap()).unwrap();
        let approval = Approval {
            v: 1,
            peer: pending.peer,
            auth: pending.auth,
            hub: "a".repeat(32),
            onion: format!("{}.onion:4278", "a".repeat(56)),
            pin: crate::identity::init(&root.join("second"))
                .unwrap()
                .public()
                .to_peer_id()
                .to_string(),
            expires_ms: 50_000,
        };
        let mut line = serde_json::to_vec(&approval).unwrap();
        line.push(b'\n');
        approve(&profile, &line, 10_000).unwrap();
        for name in ["identity.key", "tor-client.key"] {
            let key = profile.join(name);
            let backup = profile.join("held");
            let approval_before = std::fs::read(profile.join("approval.json")).unwrap();
            let original_key = std::fs::read(&key).unwrap();
            std::fs::rename(&key, &backup).unwrap();
            assert!(request(&profile, "").is_err());
            assert!(approve(&profile, &line, 10_000).is_err());
            assert!(route(&profile).is_err());
            assert!(!key.exists());
            assert_eq!(std::fs::read(&backup).unwrap(), original_key);
            assert_eq!(
                std::fs::read(profile.join("approval.json")).unwrap(),
                approval_before
            );
            std::fs::rename(backup, key).unwrap();
            route(&profile).unwrap();
        }
    }

    #[test]
    fn missing_identity_in_pending_request_is_not_replaced() {
        let parent = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        let root = parent.path().canonicalize().unwrap();
        #[cfg(windows)]
        let root = parent.path().to_path_buf();
        let profile = root.join("profile");
        request(&profile, "").unwrap();
        let key = profile.join("identity.key");
        let backup = profile.join("held");
        std::fs::rename(&key, &backup).unwrap();
        assert!(request(&profile, "").is_err());
        assert!(!key.exists());
        std::fs::rename(backup, key).unwrap();
        request(&profile, "").unwrap();
    }

    #[test]
    fn malformed_limits_and_labels_are_rejected() {
        let parent = tempfile::tempdir().unwrap();
        let profile = parent.path().canonicalize().unwrap().join("profile");
        assert!(request(&profile, "bad\nlabel").is_err());
        assert!(request(&profile, &"a".repeat(41)).is_err());
        request(&profile, "").unwrap();
        assert!(approve(&profile, b"{\"v\":1,\"v\":1}\n", 1).is_err());
        assert!(approve(&profile, &vec![b'x'; LIMIT + 1], 1).is_err());
        assert!(approve(&profile, b"{}", 1).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn request_rejects_a_symlinked_profile_ancestor() {
        use std::os::unix::fs::symlink;

        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().canonicalize().unwrap();
        let alias = root.join("alias");
        symlink(&root, &alias).unwrap();
        assert!(request(&alias.join("profile"), "").is_err());
        assert!(!root.join("profile").exists());
        assert!(request(&root.join("profile"), "").is_ok());
    }
}
