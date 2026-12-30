//! File-based client authorization for one dedicated, same-user Tor instance.
//! This module never starts Tor or discovers a system-wide control endpoint.

use std::path::Path;

/// Process one bounded operator request. A successful control command does
/// not prove descriptor publication or revocation. Report restart requirements.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn run(root: &Path) -> Result<(), &'static str> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime unavailable")?;
    let result = runtime.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(15), platform::execute(root))
            .await
            .map_err(|_| "Tor authorization deadline expired; retry")?
    });
    runtime.shutdown_background();
    crate::output(format_args!("{}", result?))
}

#[cfg(windows)]
mod windows;

/// Write the client authorization while the dedicated Tor instance is stopped.
#[cfg(windows)]
pub(crate) fn run(root: &Path) -> Result<(), &'static str> {
    windows::run(root)
}

/// Fail closed on systems without a protected authorization backend.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) fn run(_root: &Path) -> Result<(), &'static str> {
    Err("Tor authorization requires Linux or macOS")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod platform {
    use std::fs::File;
    use std::io::{Read, Write};
    #[cfg(target_os = "linux")]
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Component, Path, PathBuf};

    use data_encoding::BASE32_NOPAD;
    use rand_core::{OsRng, RngCore};
    use rustix::fs::{
        AtFlags, FileType, FlockOperation, Mode, OFlags, flock, mkdirat, openat, renameat, statat,
        unlinkat,
    };
    use rustix::io::Errno;
    use rustix::process::geteuid;
    use serde::Deserialize;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;
    use x25519_dalek::{PublicKey, StaticSecret};

    const PRIVATE: &str = "unsafe or inaccessible Tor authorization path";
    const INVALID: &str = "invalid Tor authorization request";
    const APPLY: &str = "Tor control failed; check dedicated instance and retry";
    const GUARD: &str = "mairc-guard.auth";
    const TEMP: &str = ".mairc-auth-write";
    const PREFIX: &str = "descriptor:x25519:";
    type Result<T> = std::result::Result<T, &'static str>;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields, tag = "op", rename_all = "lowercase")]
    enum Request {
        Guard,
        Approve { machine: String, public: String },
        Revoke { machine: String },
        Provision { profile: PathBuf },
    }

    fn directory(parent: &File, name: &str, create: bool) -> Result<File> {
        if create {
            match mkdirat(parent, name, Mode::from_raw_mode(0o700)) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(_) => return Err(PRIVATE),
            }
        }
        let dir = File::from(
            openat(
                parent,
                name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|_| PRIVATE)?,
        );
        if create {
            parent.sync_all().map_err(|_| PRIVATE)?;
        }
        Ok(dir)
    }

    fn private(dir: File) -> Result<File> {
        let m = dir.metadata().map_err(|_| PRIVATE)?;
        if m.uid() != geteuid().as_raw() || m.mode() & 0o7777 != 0o700 {
            return Err(PRIVATE);
        }
        Ok(dir)
    }

    fn trusted_parent(uid: u32, mode: u32, user: u32) -> bool {
        // A sticky system temporary directory protects the caller's existing
        // entry. Every child must independently pass the owner check.
        (uid == user || uid == 0) && (mode & 0o022 == 0 || (uid == 0 && mode & 0o1000 != 0))
    }

    fn walk(root: &Path, check_parents: bool) -> Result<File> {
        let mut parts = root.components();
        if parts.next() != Some(Component::RootDir) || root.parent().is_none() {
            return Err(PRIVATE);
        }
        let mut dir = File::open("/").map_err(|_| PRIVATE)?;
        for part in parts {
            let Component::Normal(name) = part else {
                return Err(PRIVATE);
            };
            if check_parents {
                let m = dir.metadata().map_err(|_| PRIVATE)?;
                if !trusted_parent(m.uid(), m.mode(), geteuid().as_raw()) {
                    return Err(PRIVATE);
                }
            }
            dir = directory(&dir, name.to_str().ok_or(PRIVATE)?, false)?;
        }
        private(dir)
    }

    fn instance(root: &Path) -> Result<File> {
        let dir = walk(root, cfg!(target_os = "macos"))?;
        flock(&dir, FlockOperation::NonBlockingLockExclusive)
            .map_err(|_| "Tor authorization busy")?;
        Ok(dir)
    }

    // A case-insensitive lookup can match an entry with a different suffix.
    // Only count a guard, or modify an entry, under its exact reserved name.
    #[cfg(any(target_os = "macos", test))]
    fn exact_entry(dir: &File, name: &str) -> Result<()> {
        for entry in rustix::fs::Dir::read_from(dir).map_err(|_| PRIVATE)? {
            if entry.map_err(|_| PRIVATE)?.file_name().to_bytes() == name.as_bytes() {
                return Ok(());
            }
        }
        Err(PRIVATE)
    }

    fn read(dir: &File, name: &str) -> Result<Option<Vec<u8>>> {
        let file = match openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        ) {
            Ok(file) => File::from(file),
            Err(Errno::NOENT) => return Ok(None),
            Err(_) => return Err(PRIVATE),
        };
        #[cfg(target_os = "macos")]
        exact_entry(dir, name)?;
        let m = file.metadata().map_err(|_| PRIVATE)?;
        if !m.is_file()
            || m.nlink() != 1
            || m.uid() != geteuid().as_raw()
            || m.mode() & 0o7777 != 0o600
        {
            return Err(PRIVATE);
        }
        let mut bytes = Vec::new();
        file.take(257)
            .read_to_end(&mut bytes)
            .map_err(|_| PRIVATE)?;
        if bytes.len() > 256 {
            return Err(PRIVATE);
        }
        Ok(Some(bytes))
    }

    // Only the reserved staging name can contain a partial write. It has no
    // Tor-recognized suffix. The root lock serializes cleanup and publication.
    fn publish(dir: &File, name: &str, bytes: &[u8]) -> Result<()> {
        if read(dir, TEMP)?.is_some() {
            unlinkat(dir, TEMP, AtFlags::empty()).map_err(|_| PRIVATE)?;
        }
        let mut file = File::from(
            openat(
                dir,
                TEMP,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o600),
            )
            .map_err(|_| PRIVATE)?,
        );
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|_| PRIVATE)?;
        if read(dir, TEMP)?.as_deref() != Some(bytes) {
            return Err(PRIVATE);
        }
        renameat(dir, TEMP, dir, name).map_err(|_| PRIVATE)?;
        dir.sync_all().map_err(|_| PRIVATE)
    }

    fn key(text: &str) -> Result<[u8; 32]> {
        BASE32_NOPAD
            .decode(text.as_bytes())
            .map_err(|_| INVALID)?
            .try_into()
            .map_err(|_| INVALID)
    }

    fn public_key(text: &str) -> Result<()> {
        let pk = PublicKey::from(key(text)?);
        let secret = StaticSecret::from([1u8; 32]);
        if !secret.diffie_hellman(&pk).was_contributory() {
            return Err(INVALID);
        }
        Ok(())
    }

    fn guard(dir: &File) -> Result<()> {
        if let Some(bytes) = read(dir, GUARD)? {
            let text = std::str::from_utf8(&bytes).map_err(|_| PRIVATE)?;
            let encoded = text
                .strip_prefix(PREFIX)
                .and_then(|s| s.strip_suffix('\n'))
                .ok_or(PRIVATE)?;
            public_key(encoded)?;
            return dir.sync_all().map_err(|_| PRIVATE);
        }
        // Tor treats an empty set of valid public entries as public access.
        // Keep a valid independent public key whose secret is never persisted.
        let mut random = [0u8; 32];
        OsRng
            .try_fill_bytes(&mut random)
            .map_err(|_| "Tor key generation failed")?;
        let pk = PublicKey::from(&StaticSecret::from(random));
        let encoded = BASE32_NOPAD.encode(pk.as_bytes());
        publish(dir, GUARD, format!("{PREFIX}{encoded}\n").as_bytes())
    }

    fn update(dir: &File, machine: &str, public: Option<&str>) -> Result<()> {
        if machine.len() != 32 || !machine.bytes().all(|c| matches!(c,b'0'..=b'9'|b'a'..=b'f')) {
            return Err(INVALID);
        }
        let name = format!("mairc-{machine}.auth");
        let existing = read(dir, &name)?;
        if let Some(value) = public {
            public_key(value)?;
            let entry = format!("{PREFIX}{value}\n");
            if let Some(old) = existing {
                if old != entry.as_bytes() {
                    return Err("machine authorization differs; revoke before replacement");
                }
            } else {
                publish(dir, &name, entry.as_bytes())?;
            }
        } else if existing.is_some() {
            unlinkat(dir, &name, AtFlags::empty()).map_err(|_| PRIVATE)?;
        }
        dir.sync_all().map_err(|_| PRIVATE)
    }

    fn install_spoke(dir: &File, profile: &Path) -> Result<()> {
        let (host, secret) = crate::join::provisioning(profile)?;
        if !crate::transport::valid_endpoint(&host, 1) {
            return Err(INVALID);
        }
        let stem = host.strip_suffix(".onion").ok_or(INVALID)?;
        key(&secret)?;
        let name = format!("mairc-{stem}.auth_private");
        let entry = format!("{stem}:{PREFIX}{secret}\n");
        if read(dir, &name)?.as_deref() != Some(entry.as_bytes()) {
            publish(dir, &name, entry.as_bytes())?;
        }
        dir.sync_all().map_err(|_| PRIVATE)
    }

    type Control = BufReader<UnixStream>;

    async fn send(control: &mut Control, command: &str) -> Result<()> {
        control
            .get_mut()
            .write_all(command.as_bytes())
            .await
            .map_err(|_| APPLY)?;
        control
            .get_mut()
            .write_all(b"\r\n")
            .await
            .map_err(|_| APPLY)
    }

    async fn line(control: &mut Control) -> Result<String> {
        let mut text = String::new();
        control
            .take(4096)
            .read_line(&mut text)
            .await
            .map_err(|_| APPLY)?;
        if !text.ends_with("\r\n") {
            return Err(APPLY);
        }
        text.truncate(text.len() - 2);
        Ok(text)
    }

    async fn acknowledged(control: &mut Control, command: &str) -> Result<()> {
        send(control, command).await?;
        if line(control).await? != "250 OK" {
            return Err(APPLY);
        }
        Ok(())
    }

    #[cfg(any(target_os = "macos", test))]
    fn check_endpoint(dir: &File, root: &Path, expected: (u64, u64)) -> Result<()> {
        // macOS connects by pathname. Rewalk without following symlinks on
        // either side of connect, before disclosing the control credential.
        use std::os::unix::fs::FileTypeExt;
        let current = walk(root, true)?;
        let a = current.metadata().map_err(|_| PRIVATE)?;
        let b = dir.metadata().map_err(|_| PRIVATE)?;
        if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
            return Err(PRIVATE);
        }
        let m = std::fs::symlink_metadata(root.join("control")).map_err(|_| PRIVATE)?;
        if !m.file_type().is_socket()
            || m.uid() != geteuid().as_raw()
            || m.mode() & 0o077 != 0
            || (m.dev(), m.ino()) != expected
        {
            return Err(PRIVATE);
        }
        Ok(())
    }

    async fn connect(dir: &File, root: &Path, client: bool) -> Result<Control> {
        let stat = statat(dir, "control", AtFlags::SYMLINK_NOFOLLOW).map_err(|_| APPLY)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::Socket
            || stat.st_uid != geteuid().as_raw()
            || stat.st_mode & 0o077 != 0
        {
            return Err(PRIVATE);
        }
        let cookie = read(dir, "cookie")?
            .filter(|c| c.len() == 32)
            .ok_or(PRIVATE)?;
        #[cfg(target_os = "linux")]
        let socket = UnixStream::connect(format!("/proc/self/fd/{}/control", dir.as_raw_fd()))
            .await
            .map_err(|_| APPLY)?;
        #[cfg(target_os = "macos")]
        let socket = {
            let expected = (stat.st_dev as u64, stat.st_ino);
            check_endpoint(dir, root, expected)?;
            let socket = UnixStream::connect(root.join("control"))
                .await
                .map_err(|_| APPLY)?;
            check_endpoint(dir, root, expected)?;
            socket
        };
        if socket.peer_cred().map_err(|_| APPLY)?.uid() != geteuid().as_raw() {
            return Err(PRIVATE);
        }
        let mut control = BufReader::new(socket);
        acknowledged(
            &mut control,
            &format!("AUTHENTICATE {}", hex::encode(cookie)),
        )
        .await?;

        // Tor exposes service directories only via the virtual group. Reject
        // multiple services even when the first service is the intended one.
        send(
            &mut control,
            "GETCONF DataDirectory ClientOnionAuthDir HiddenServiceOptions",
        )
        .await?;
        let mut data = false;
        let mut auth = false;
        let mut service = false;
        for _ in 0..64 {
            let reply = line(&mut control).await?;
            let last = reply.starts_with("250 ");
            if !last && !reply.starts_with("250-") {
                return Err(APPLY);
            }
            if let Some((key, value)) = reply[4..].split_once('=') {
                let field = match key {
                    "DataDirectory" => Some((&mut data, "data")),
                    "ClientOnionAuthDir" => Some((&mut auth, "auth")),
                    "HiddenServiceDir" => Some((&mut service, "service")),
                    _ => None,
                };
                if let Some((seen, subdir)) = field {
                    if *seen || Path::new(value) != root.join(subdir) {
                        return Err(APPLY);
                    }
                    *seen = true;
                }
            }
            if last {
                if data && (if client { auth } else { service }) {
                    return Ok(control);
                }
                return Err(APPLY);
            }
        }
        Err(APPLY)
    }

    pub(super) async fn execute(root: &Path) -> Result<&'static str> {
        let mut input = Vec::new();
        BufReader::new(tokio::io::stdin())
            .take(4096)
            .read_until(b'\n', &mut input)
            .await
            .map_err(|_| INVALID)?;
        if !input.ends_with(b"\n") {
            return Err(INVALID);
        }
        let request: Request = serde_json::from_slice(&input).map_err(|_| INVALID)?;
        let dir = instance(root)?;
        if matches!(request, Request::Guard) {
            let service = private(directory(&dir, "service", true)?)?;
            let clients = private(directory(&service, "authorized_clients", true)?)?;
            guard(&clients)?;
            return Ok("guard installed; start only with client authorization");
        }
        let mut control = connect(&dir, root, matches!(request, Request::Provision { .. })).await?;
        match request {
            Request::Provision { profile } => {
                let clients = private(directory(&dir, "auth", false)?)?;
                install_spoke(&clients, &profile)?;
            }
            Request::Approve { .. } | Request::Revoke { .. } => {
                let service = private(directory(&dir, "service", false)?)?;
                let clients = private(directory(&service, "authorized_clients", false)?)?;
                guard(&clients)?;
                match request {
                    Request::Approve { machine, public } => {
                        update(&clients, &machine, Some(&public))?
                    }
                    Request::Revoke { machine } => {
                        update(&clients, &machine, None)?;
                        acknowledged(&mut control, "SIGNAL SHUTDOWN").await?;
                        return Ok("shutdown requested; restart required");
                    }
                    _ => unreachable!(),
                }
            }
            Request::Guard => unreachable!(),
        }
        acknowledged(&mut control, "SIGNAL RELOAD").await?;
        Ok("reload requested; restart required")
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::{
            fs::{PermissionsExt, symlink},
            net::UnixListener,
        };

        #[test]
        fn guard_name_requires_an_exact_directory_entry() {
            let tmp = tempfile::tempdir().unwrap();
            let dir = File::open(tmp.path()).unwrap();
            std::fs::write(tmp.path().join("mairc-guard.AUTH"), b"").unwrap();
            exact_entry(&dir, "mairc-guard.AUTH").unwrap();
            assert!(exact_entry(&dir, GUARD).is_err());
        }

        #[test]
        fn only_trusted_ancestors() {
            assert!(trusted_parent(0, 0o755, 501));
            assert!(trusted_parent(0, 0o1777, 501));
            assert!(trusted_parent(501, 0o700, 501));
            assert!(!trusted_parent(502, 0o700, 501));
            assert!(!trusted_parent(501, 0o770, 501));
            assert!(!trusted_parent(0, 0o777, 501));
        }

        #[test]
        fn pathname_connection_rejects_changed_directory_socket_or_link() {
            let tmp = tempfile::tempdir_in(if cfg!(target_os = "macos") {
                "/private/tmp"
            } else {
                "/tmp"
            })
            .unwrap();
            std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            let root = tmp.path().canonicalize().unwrap().join("a");
            let make_root = || {
                std::fs::create_dir(&root).unwrap();
                std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
            };
            make_root();
            let dir = walk(&root, true).unwrap();
            let path = root.join("control");
            let _listener = UnixListener::bind(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            let m = path.metadata().unwrap();
            let id = (m.dev(), m.ino());
            check_endpoint(&dir, &root, id).unwrap();
            assert!(check_endpoint(&dir, &root, (id.0, id.1 ^ 1)).is_err());
            let old = root.with_file_name("b");
            std::fs::rename(&root, &old).unwrap();
            symlink(&old, &root).unwrap();
            assert!(check_endpoint(&dir, &root, id).is_err());
            std::fs::remove_file(&root).unwrap();
            make_root();
            std::fs::rename(old.join("control"), &path).unwrap();
            assert!(check_endpoint(&dir, &root, id).is_err());
            let new_dir = walk(&root, true).unwrap();
            std::fs::rename(&path, root.join("other")).unwrap();
            symlink("other", &path).unwrap();
            assert!(check_endpoint(&new_dir, &root, id).is_err());
        }
    }
}
