//! Publish and recover the operator Unix socket under the daemon home lock.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, Metadata, Permissions};
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;

const RECORD_LIMIT: u64 = 512;

#[derive(Clone, Copy, Deserialize, Serialize)]
struct Identity {
    device: u64,
    inode: u64,
}

impl Identity {
    fn socket(meta: &Metadata) -> io::Result<Self> {
        // SAFETY: geteuid takes no arguments and has no side effects.
        let uid = unsafe { libc::geteuid() };
        if !meta.file_type().is_socket() || meta.uid() != uid {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Self {
            device: meta.dev(),
            inode: meta.ino(),
        })
    }

    fn matches(self, path: &Path) -> bool {
        fs::symlink_metadata(path)
            .and_then(|meta| Self::socket(&meta))
            .is_ok_and(|found| found.device == self.device && found.inode == self.inode)
    }

    fn remove(self, path: &Path) -> io::Result<()> {
        if self.matches(path) {
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
struct Record {
    endpoint: String,
    staging: String,
    identity: Identity,
}

/// Keep both owned names for one socket, removing only the recorded inode on drop.
pub(super) struct Names {
    endpoint: PathBuf,
    staging: PathBuf,
    identity: Identity,
    published: bool,
}

impl Drop for Names {
    fn drop(&mut self) {
        if self.published {
            let _ = self.identity.remove(&self.endpoint);
        }
        let _ = self.identity.remove(&self.staging);
    }
}

/// Bind a socket and publish its verified name without replacing a file or socket.
///
/// The supplied file must hold the exclusive daemon home lock. The second link
/// retains the recorded inode after a crash so inode reuse cannot authorize deletion.
pub(super) async fn bind(path: &Path, home_lock: &mut File) -> io::Result<(UnixListener, Names)> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let canonical = fs::canonicalize(parent)?.join(name);
    std::os::unix::net::SocketAddr::from_pathname(path)?;
    let key = hex::encode(Sha256::digest(canonical.as_os_str().as_encoded_bytes()));
    let staged = format!(".m{}", hex::encode(rand::random::<[u8; 4]>()));
    let staging = parent.join(&staged);
    if path == staging {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    reclaim(path, parent, &key, home_lock).await?;

    let listener = UnixListener::bind(&staging)?;
    let identity = Identity::socket(&fs::symlink_metadata(&staging)?)?;
    let mut names = Names {
        endpoint: path.to_path_buf(),
        staging,
        identity,
        published: false,
    };
    fs::set_permissions(&names.staging, Permissions::from_mode(0o600))?;
    let record = Record {
        endpoint: key,
        staging: staged,
        identity,
    };
    let record = serde_json::to_vec(&record).map_err(io::Error::other)?;
    home_lock.rewind()?;
    home_lock.set_len(0)?;
    home_lock.write_all(&record)?;
    home_lock.sync_all()?;
    // Publish only after recording ownership. Unlike rename, link cannot overwrite
    // a concurrent occupant. Both names refer to the same kernel socket.
    fs::hard_link(&names.staging, &names.endpoint)?;
    names.published = true;
    Ok((listener, names))
}

async fn reclaim(
    endpoint: &Path,
    parent: &Path,
    key: &str,
    home_lock: &mut File,
) -> io::Result<()> {
    let occupied = match fs::symlink_metadata(endpoint) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    home_lock.rewind()?;
    let mut bytes = Vec::new();
    home_lock.take(RECORD_LIMIT + 1).read_to_end(&mut bytes)?;
    let record = if bytes.is_empty() {
        None
    } else {
        let record = serde_json::from_slice::<Record>(&bytes)
            .ok()
            .filter(|record| {
                bytes.len() as u64 <= RECORD_LIMIT
                    && record.staging.len() == 10
                    && record.staging.starts_with(".m")
                    && record.staging[2..].bytes().all(|c| c.is_ascii_hexdigit())
            })
            .ok_or(io::ErrorKind::InvalidData)?;
        Some(record)
    };
    let Some(record) = record.filter(|record| record.endpoint == key) else {
        return if occupied {
            Err(io::ErrorKind::AlreadyExists.into())
        } else {
            Ok(())
        };
    };
    let staging = parent.join(record.staging);
    let path = if occupied { endpoint } else { &staging };
    if !record.identity.matches(&staging) || !record.identity.matches(path) {
        return if occupied {
            Err(io::ErrorKind::AlreadyExists.into())
        } else {
            Ok(())
        };
    }
    // Only a positive refusal is evidence that the recorded listener has gone.
    if !matches!(
        timeout(Duration::from_millis(250), UnixStream::connect(path)).await,
        Ok(Err(error)) if error.kind() == io::ErrorKind::ConnectionRefused
    ) {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    record.identity.remove(endpoint)?;
    record.identity.remove(&staging)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn owned_socket_recovers_after_server_exit_and_refuses_a_live_listener() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("admin.sock");
        let mut lock = tempfile::tempfile().unwrap();
        let (listener, names) = bind(&path, &mut lock).await.unwrap();
        assert!(UnixStream::connect(&path).await.is_ok());
        assert_eq!(
            bind(&path, &mut lock).await.err().unwrap().kind(),
            io::ErrorKind::AlreadyExists
        );
        drop(listener);
        let stale = names.staging.clone();
        std::mem::forget(names);
        let (replacement, names) = bind(&path, &mut lock).await.unwrap();
        assert!(!stale.exists());
        assert!(UnixStream::connect(&path).await.is_ok());
        drop(replacement);
        let staging = names.staging.clone();
        drop(names);
        assert!(!path.exists());
        assert!(!staging.exists());
    }

    #[tokio::test]
    async fn unrecognized_ownership_records_are_preserved() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("admin.sock");
        let mut lock = tempfile::tempfile().unwrap();
        lock.write_all(b"keep").unwrap();
        assert_eq!(
            bind(&path, &mut lock).await.err().unwrap().kind(),
            io::ErrorKind::InvalidData
        );
        lock.rewind().unwrap();
        let mut contents = String::new();
        lock.read_to_string(&mut contents).unwrap();
        assert_eq!(contents, "keep");
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn an_unrelated_replacement_is_never_unlinked() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("admin.sock");
        let mut lock = tempfile::tempfile().unwrap();
        let (listener, names) = bind(&path, &mut lock).await.unwrap();
        drop(listener);
        fs::remove_file(&path).unwrap();
        let unrelated = UnixListener::bind(&path).unwrap();
        assert_eq!(
            bind(&path, &mut lock).await.err().unwrap().kind(),
            io::ErrorKind::AlreadyExists
        );
        drop(names);
        assert!(UnixStream::connect(&path).await.is_ok());
        drop(unrelated);
        assert!(path.exists());
    }
}
