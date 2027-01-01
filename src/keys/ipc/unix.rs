//! Verify both Unix endpoints before allowing any key operations.
use super::{Fault, Path, Result};
use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::PathBuf,
};
use tokio::net::{UnixListener, UnixStream};

pub(super) type Client = UnixStream;
pub(super) type Server = UnixStream;

fn path(home: &Path, owner: bool) -> PathBuf {
    home.join(if owner { "owner.sock" } else { "agent.sock" })
}

fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

fn lookup_fault(error: io::Error) -> Fault {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => Fault::Offline,
        _ => Fault::Denied,
    }
}

fn private_home(home: &Path) -> Result<()> {
    let dir = fs::symlink_metadata(home).map_err(lookup_fault)?;
    if !dir.is_dir() || dir.uid() != uid() || dir.mode() & 0o7777 != 0o700 {
        return Err(Fault::Denied);
    }
    Ok(())
}

/// Verify the peer UID from kernel-supplied credentials.
pub(super) fn authenticate(stream: &Server) -> Result<()> {
    let cred = stream.peer_cred().map_err(|_| Fault::Denied)?;
    if cred.uid() != uid() {
        return Err(Fault::Denied);
    }
    Ok(())
}

/// Connect only to a private socket whose peer also has the effective local UID.
pub(super) async fn connect(home: &Path, owner: bool) -> Result<Client> {
    private_home(home)?;
    let p = path(home, owner);
    let m = fs::symlink_metadata(&p).map_err(lookup_fault)?;
    if !m.file_type().is_socket() || m.uid() != uid() || m.mode() & 0o7777 != 0o600 {
        return Err(Fault::Denied);
    }
    let stream = UnixStream::connect(p).await.map_err(lookup_fault)?;
    authenticate(&stream)?;
    Ok(stream)
}

/// A private socket cleaned up on orderly service shutdown.
pub(super) struct Listener {
    socket: UnixListener,
    path: PathBuf,
}

impl Listener {
    /// The process already holds the directory lock when removing a stale socket.
    pub fn bind(home: &Path, owner: bool) -> Result<Self> {
        private_home(home)?;
        let path = path(home, owner);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_socket() && meta.uid() == uid() => {
                fs::remove_file(&path).map_err(|_| Fault::Locked)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(Fault::Denied),
        }
        let socket = UnixListener::bind(&path).map_err(|_| Fault::Locked)?;
        let listener = Self { socket, path };
        fs::set_permissions(&listener.path, fs::Permissions::from_mode(0o600))
            .map_err(|_| Fault::Locked)?;
        Ok(listener)
    }

    /// Reject a wrong UID before the service reads its first request frame.
    pub async fn accept(&mut self) -> Result<Server> {
        loop {
            let (stream, _) = self.socket.accept().await.map_err(|_| Fault::Offline)?;
            if authenticate(&stream).is_ok() {
                return Ok(stream);
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[tokio::test]
    async fn key_socket_requires_private_home_path_and_peer() {
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let home = temp.path();
        fs::set_permissions(home, fs::Permissions::from_mode(0o700)).unwrap();
        let socket = path(home, false);
        symlink(home.join("absent"), &socket).unwrap();
        assert!(matches!(Listener::bind(home, false), Err(Fault::Denied)));
        assert!(matches!(connect(home, false).await, Err(Fault::Denied)));
        fs::remove_file(&socket).unwrap();

        let mut listener = Listener::bind(home, false).unwrap();
        assert!(matches!(connect(home, true).await, Err(Fault::Offline)));
        let client = connect(home, false).await.unwrap();
        let server = listener.accept().await.unwrap();
        authenticate(&client).unwrap();
        authenticate(&server).unwrap();

        fs::set_permissions(&socket, fs::Permissions::from_mode(0o666)).unwrap();
        assert!(matches!(connect(home, false).await, Err(Fault::Denied)));
        fs::set_permissions(home, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(Listener::bind(home, true), Err(Fault::Denied)));
    }
}
