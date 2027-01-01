//! OS-managed credentials shared by the independent local services.
//! Callers name a fixed credential and receive a bounded, zeroizing copy.
use std::{env, path::PathBuf};
#[cfg(unix)]
use std::{fs, path::Path};
use zeroize::Zeroizing;

pub(crate) struct Unavailable;
type Result<T> = std::result::Result<T, Unavailable>;
type Secret = Zeroizing<[u8; 32]>;

#[cfg(unix)]
/// Reject aliases, foreign ownership and oversized files before reading.
pub(crate) fn private(path: &Path, limit: usize) -> Result<Option<Vec<u8>>> {
    use std::{
        io::Read,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let f = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Unavailable),
    };
    let m = f.metadata().map_err(|_| Unavailable)?;
    // SAFETY: geteuid has no arguments and returns the current effective user.
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
        || m.nlink() != 1
        || m.len() > limit as u64
    {
        return Err(Unavailable);
    }
    let mut bytes = Vec::new();
    f.take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| Unavailable)?;
    if bytes.len() > limit {
        return Err(Unavailable);
    }
    Ok(Some(bytes))
}

/// Read an exact binary service credential. Paths alone may be supplied by the environment.
pub(crate) fn service(name: &str) -> Result<Secret> {
    // Keep a recovery-only mount independent of the vault provider. In
    // particular, a desktop using DPAPI or Keychain must be able to supply a
    // backup secret without selecting a service credential for its live key.
    let directory = if name == "mairc-recovery" {
        env::var_os("MAIRC_RECOVERY_DIRECTORY").or_else(|| env::var_os("CREDENTIALS_DIRECTORY"))
    } else {
        env::var_os("CREDENTIALS_DIRECTORY")
    };
    let dir = directory.map(PathBuf::from).ok_or(Unavailable)?;
    if !dir.is_absolute() {
        return Err(Unavailable);
    }
    #[cfg(unix)]
    let data = private(&dir.join(name), 32)?;
    #[cfg(windows)]
    let data = crate::windows_store::read_optional(&dir, name, 32).map_err(|_| Unavailable)?;
    let data = Zeroizing::new(data.ok_or(Unavailable)?);
    let key: [u8; 32] = data.as_slice().try_into().map_err(|_| Unavailable)?;
    if key == [0; 32] {
        return Err(Unavailable);
    }
    Ok(Zeroizing::new(key))
}
