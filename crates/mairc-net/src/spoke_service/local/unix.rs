//! Authenticate local connections by Unix ownership and peer credentials.

use super::{LOCAL, Outcome, Path};
use rustix::fs::{FlockOperation, Mode, OFlags, flock};
use rustix::process::geteuid;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::time::Duration;
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;

/// Connected Unix stream for bounded local requests.
pub(in crate::spoke_service) type Stream = UnixStream;

/// Read a small, non-symlink proxy setting that only the service user can change.
pub(in crate::spoke_service) fn read_socks(home: &Path) -> Outcome<Option<Vec<u8>>> {
    let file = match rustix::fs::open(
        home.join("spoke-socks"),
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(_) => return Err(LOCAL),
    };
    let m = file.metadata().map_err(|_| LOCAL)?;
    if !m.is_file() || m.uid() != geteuid().as_raw() || m.mode() & 0o022 != 0 || m.len() > 128 {
        return Err(LOCAL);
    }
    let mut bytes = Vec::new();
    file.take(129).read_to_end(&mut bytes).map_err(|_| LOCAL)?;
    Ok(Some(bytes))
}

/// Read the bounded regular configuration file without following symlinks.
pub(in crate::spoke_service) fn read_config(home: &Path) -> Outcome<Option<Vec<u8>>> {
    const LIMIT: usize = 1_048_576;
    let file = match rustix::fs::open(
        home.join("config.json"),
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => File::from(fd),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(_) => return Err(LOCAL),
    };
    if !file.metadata().map_err(|_| LOCAL)?.is_file() {
        return Err(LOCAL);
    }
    let mut bytes = Vec::new();
    file.take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| LOCAL)?;
    if bytes.len() > LIMIT {
        return Err(LOCAL);
    }
    Ok(Some(bytes))
}

/// Own the bound Unix socket and its exclusive home lock.
pub(in crate::spoke_service) struct Listener {
    listener: UnixListener,
    _socket: SocketName,
    _lock: File,
}

struct SocketName {
    path: PathBuf,
    identity: (u64, u64),
    owned: bool,
}

impl SocketName {
    fn inspect(path: PathBuf, uid: u32) -> io::Result<Self> {
        let meta = fs::symlink_metadata(&path)?;
        if !meta.file_type().is_socket() || meta.uid() != uid || meta.nlink() != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Self {
            path,
            identity: (meta.dev(), meta.ino()),
            owned: false,
        })
    }

    fn unlink(&self) -> io::Result<()> {
        let found = Self::inspect(self.path.clone(), geteuid().as_raw())?;
        if self.identity != found.identity {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        fs::remove_file(&self.path)
    }
}

impl Drop for SocketName {
    fn drop(&mut self) {
        if self.owned {
            let _ = self.unlink();
        }
    }
}

impl Listener {
    /// Bind a fresh owner-only socket while holding the home directory lock.
    pub(in crate::spoke_service) async fn bind(home: &Path) -> Outcome<Self> {
        if !home.is_absolute() || fs::canonicalize(home).map_err(|_| LOCAL)? != home {
            return Err(LOCAL);
        }
        let dir = File::open(home).map_err(|_| LOCAL)?;
        let m = dir.metadata().map_err(|_| LOCAL)?;
        if !m.is_dir() || m.uid() != geteuid().as_raw() || m.mode() & 0o7777 != 0o700 {
            return Err(LOCAL);
        }
        flock(&dir, FlockOperation::NonBlockingLockExclusive).map_err(|_| LOCAL)?;
        let socket = home.join("spoke.sock");
        let old = match SocketName::inspect(socket.clone(), m.uid()) {
            Ok(old) => Some(old),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return Err(LOCAL),
        };
        if let Some(old) = old {
            // A directory lock rules out other current mairc-net listeners.
            // Only a positive refusal authorizes cleanup of the old socket.
            if !matches!(
                timeout(Duration::from_millis(250), UnixStream::connect(&socket)).await,
                Ok(Err(error)) if error.kind() == io::ErrorKind::ConnectionRefused
            ) {
                return Err(LOCAL);
            }
            old.unlink().map_err(|_| LOCAL)?;
        }
        let listener = UnixListener::bind(&socket).map_err(|_| LOCAL)?;
        let mut name = SocketName::inspect(socket, m.uid()).map_err(|_| LOCAL)?;
        name.owned = true;
        fs::set_permissions(&name.path, fs::Permissions::from_mode(0o600)).map_err(|_| LOCAL)?;
        Ok(Self {
            listener,
            _socket: name,
            _lock: dir,
        })
    }

    /// Accept a fresh connection only from the service's effective user.
    pub(in crate::spoke_service) async fn accept(&mut self) -> Outcome<Option<Stream>> {
        let (stream, _) = self.listener.accept().await.map_err(|_| LOCAL)?;
        Ok(stream
            .peer_cred()
            .is_ok_and(|c| c.uid() == geteuid().as_raw())
            .then_some(stream))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn preserve_an_existing_live_endpoint_and_recover_an_inactive_socket() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        let socket = home.join("spoke.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        assert!(Listener::bind(&home).await.is_err());
        assert!(socket.exists());
        drop(listener);

        let owned = Listener::bind(&home).await.unwrap();
        assert!(socket.exists());
        drop(owned);
        assert!(!socket.exists());
    }

    #[tokio::test]
    async fn socket_ownership_exclusivity_and_bounded_proxy_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let held = Listener::bind(&path).await.unwrap();
        assert_eq!(
            fs::metadata(path.join("spoke.sock")).unwrap().mode() & 0o7777,
            0o600
        );
        assert!(Listener::bind(&path).await.is_err());
        assert_eq!(super::super::socks(&path).unwrap().port(), 9050);
        let file = path.join("spoke-socks");
        for bad in [
            "localhost:9050",
            "192.0.2.1:9050",
            "127.0.0.1:0",
            "127.0.0.1:1\n127.0.0.1:2",
        ] {
            fs::write(&file, bad).unwrap();
            assert!(super::super::socks(&path).is_err());
        }
        fs::write(&file, "127.0.0.1:19050\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(super::super::socks(&path).unwrap().port(), 19050);
        drop(held);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Listener::bind(&path).await.is_err());
    }
}
