//! Unix rendezvous files and same-UID, PID-bearing socket credentials.

use super::MAX_BYTES;
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use tokio::net::{UnixListener, UnixStream};

pub(in crate::conversation::local) type Client = UnixStream;

fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

fn directory(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_dir() && m.uid() == uid() && m.mode() & 0o7777 == 0o700)
}

pub(super) fn private_home(path: &Path) -> Option<PathBuf> {
    let path = fs::canonicalize(path).ok()?;
    directory(&path).then_some(path)
}

#[cfg(target_os = "linux")]
pub(super) fn epoch() -> Option<String> {
    fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()
}

#[cfg(target_os = "macos")]
pub(super) fn epoch() -> Option<String> {
    // macOS creation timestamps already include the wall-clock epoch.
    Some(String::new())
}

fn valid_file(file: &File) -> bool {
    file.metadata().is_ok_and(|m| {
        m.is_file()
            && m.uid() == uid()
            && m.mode() & 0o7777 == 0o600
            && m.nlink() == 1
            && m.len() <= MAX_BYTES as u64
    })
}

pub(super) fn edit_hints<T>(
    home: &Path,
    shard: &str,
    edit: impl FnOnce(&[u8]) -> Option<(T, Option<Vec<u8>>)>,
) -> Option<T> {
    let _ = DirBuilder::new()
        .mode(0o700)
        .create(home.join("conversation"));
    let dir = home.join("conversation");
    if !directory(home) || !directory(&dir) {
        return None;
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(format!("{shard}.lock")))
        .ok()?;
    if !valid_file(&lock) {
        return None;
    }
    lock.try_lock().ok()?;
    let state = dir.join(shard);
    let mut raw = Vec::new();
    match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&state)
    {
        Ok(file) if valid_file(&file) => {
            file.take(MAX_BYTES as u64 + 1).read_to_end(&mut raw).ok()?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return None,
    }
    if raw.len() > MAX_BYTES {
        return None;
    }
    let (result, update) = edit(&raw)?;
    if let Some(update) = update {
        let staging = dir.join(format!("{shard}.new"));
        // The private directory and shard lock make this a single-writer
        // staging name. A previous interrupted update can be discarded.
        match fs::remove_file(&staging) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staging)
            .ok()?;
        file.write_all(&update).ok()?;
        fs::rename(staging, state).ok()?;
    }
    Some(result)
}

#[cfg(target_os = "linux")]
fn address(_: &Path, endpoint: &str) -> PathBuf {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    OsString::from_vec(format!("\0mairc-hook-2-{endpoint}").into_bytes()).into()
}

#[cfg(target_os = "macos")]
fn address(home: &Path, endpoint: &str) -> PathBuf {
    home.join(format!(".hook-{}", &endpoint[..32]))
}

pub(super) async fn connect(home: &Path, endpoint: &str) -> Option<Client> {
    if !directory(home) {
        return None;
    }
    let path = address(home, endpoint);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::FileTypeExt;
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.file_type().is_socket() || meta.uid() != uid() || meta.mode() & 0o7777 != 0o600 {
            return None;
        }
    }
    UnixStream::connect(path).await.ok()
}

fn peer_pid(stream: &UnixStream) -> Option<u32> {
    let credential = stream.peer_cred().ok()?;
    if credential.uid() != uid() {
        return None;
    }
    u32::try_from(credential.pid()?).ok()
}

pub(super) fn server_pid(stream: &Client) -> Option<u32> {
    peer_pid(stream)
}
pub(super) fn client_pid(stream: &UnixStream) -> Option<u32> {
    peer_pid(stream)
}

pub(super) struct Listener {
    socket: UnixListener,
    active: Option<UnixStream>,
    #[cfg(target_os = "macos")]
    path: PathBuf,
    #[cfg(target_os = "macos")]
    _lease: File,
}

/// A crashed shim leaves a filesystem socket on macOS. The kernel releases
/// this lock when the last listener process exits. Hold it through cleanup so
/// concurrent retries can never unlink an active endpoint or a non-socket.
#[cfg(target_os = "macos")]
fn claim_socket(path: &Path) -> Option<File> {
    use std::os::unix::fs::FileTypeExt;
    let lock_path = path.with_extension("lease");
    let lease = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&lock_path)
        .ok()?;
    if !valid_file(&lease) {
        return None;
    }
    lease.try_lock().ok()?;
    let current = fs::symlink_metadata(&lock_path).ok()?;
    let held = lease.metadata().ok()?;
    if current.dev() != held.dev() || current.ino() != held.ino() {
        return None;
    }
    match fs::symlink_metadata(path) {
        Ok(m)
            if m.file_type().is_socket()
                && m.uid() == uid()
                && m.mode() & 0o7777 == 0o600
                && m.nlink() == 1 =>
        {
            fs::remove_file(path).ok()?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        _ => return None,
    }
    Some(lease)
}

impl Listener {
    pub(super) fn bind(home: &Path, endpoint: &str) -> Option<Self> {
        if !directory(home) {
            return None;
        }
        let path = address(home, endpoint);
        #[cfg(target_os = "macos")]
        let lease = claim_socket(&path)?;
        let listener = Self {
            socket: UnixListener::bind(&path).ok()?,
            active: None,
            #[cfg(target_os = "macos")]
            path,
            #[cfg(target_os = "macos")]
            _lease: lease,
        };
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&listener.path, fs::Permissions::from_mode(0o600)).ok()?;
        }
        Some(listener)
    }

    /// Lend a single connection until the next accept, just like a Windows pipe.
    pub(super) async fn accept(&mut self) -> Option<&mut UnixStream> {
        // The previous client must see EOF before we wait for a new one.
        self.active = None;
        let (stream, _) = self.socket.accept().await.ok()?;
        Some(self.active.insert(stream))
    }
}

#[cfg(target_os = "macos")]
impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_file(self.path.with_extension("lease"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn only_a_crashed_private_listener_can_be_replaced() {
        let home = tempfile::tempdir_in("/tmp").unwrap();
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let endpoint = "a1".repeat(32);
        let path = address(home.path(), &endpoint);
        let first = Listener::bind(home.path(), &endpoint).unwrap();
        assert!(Listener::bind(home.path(), &endpoint).is_none());
        assert!(connect(home.path(), &endpoint).await.is_some());
        drop(first);
        drop(UnixListener::bind(&path).unwrap());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        drop(Listener::bind(home.path(), &endpoint).unwrap());
        fs::write(&path, b"preserve").unwrap();
        assert!(Listener::bind(home.path(), &endpoint).is_none());
        assert_eq!(fs::read(path).unwrap(), b"preserve");
    }

    #[test]
    fn rendezvous_is_owner_only_and_refuses_untrusted_state() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        let name = "conversation-01";
        assert_eq!(
            edit_hints(path, name, |old| {
                assert!(old.is_empty());
                Some((true, Some(b"{}".to_vec())))
            }),
            Some(true)
        );
        let state = path.join("conversation").join(name);
        fs::set_permissions(&state, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            edit_hints::<()>(path, name, |_| panic!("broad file trusted")),
            None
        );
        fs::remove_file(&state).unwrap();
        symlink(path.join("never-created"), &state).unwrap();
        assert_eq!(
            edit_hints::<()>(path, name, |_| panic!("symlink trusted")),
            None
        );
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_home(path).is_none());
    }

    #[tokio::test]
    async fn hook_endpoint_carries_the_native_pid_on_both_sides() {
        #[cfg(target_os = "linux")]
        let temp = tempfile::tempdir().unwrap();
        #[cfg(target_os = "macos")]
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let endpoint = "a".repeat(64);
        let mut listener = Listener::bind(temp.path(), &endpoint).unwrap();
        let mut client = connect(temp.path(), &endpoint).await.unwrap();
        let server = listener.accept().await.unwrap();
        assert_eq!(server_pid(&client), Some(std::process::id()));
        assert_eq!(client_pid(server), Some(std::process::id()));

        // A client can wait for the first connection to close before retrying.
        let (next_server, next_client) = tokio::join!(listener.accept(), async {
            let mut byte = [0u8];
            let read = tokio::io::AsyncReadExt::read(&mut client, &mut byte);
            let count = tokio::time::timeout(std::time::Duration::from_secs(5), read)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(count, 0);
            connect(temp.path(), &endpoint).await.unwrap()
        });
        assert_eq!(server_pid(&next_client), Some(std::process::id()));
        assert_eq!(client_pid(next_server.unwrap()), Some(std::process::id()));
    }
}
