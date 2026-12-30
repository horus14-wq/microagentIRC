//! Per-home process ownership held across listeners, SQLite and shutdown.

use std::fs::{File, TryLockError};
use std::io;
use std::path::Path;

/// Holds the writer lock and the file used to record operator socket ownership.
pub(super) struct Home {
    pub(super) record: File,
    #[cfg(unix)]
    _directory: File,
}

/// Acquire a process lock for one daemon home. The persistent file is never unlinked.
///
/// An occupied lock is distinct from unsafe storage or an operating system error.
pub(super) fn acquire(home: &Path) -> io::Result<Option<Home>> {
    #[cfg(unix)]
    let directory = {
        let home = std::fs::canonicalize(home)?;
        let directory = File::open(&home)?;
        if !directory.metadata()?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        if !try_lock(&directory)? {
            return Ok(None);
        }
        check_published(&directory, &home)?;
        // Existing homes use the directory lock. The sibling gate also protects
        // publication of a restored home that does not have a directory yet.
        check_migration(&home)?;
        directory
    };
    let path = home.join("daemon.lock");
    let record = open(&path)?;
    if !try_lock(&record)? {
        return Ok(None);
    }
    #[cfg(unix)]
    check_published(&record, &path)?;
    Ok(Some(Home {
        record,
        #[cfg(unix)]
        _directory: directory,
    }))
}

fn try_lock(file: &File) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// Probe the destination gate without creating it or modifying the profile.
#[cfg(unix)]
pub(super) fn check_migration(home: &Path) -> io::Result<()> {
    use std::ffi::OsString;
    use std::os::unix::fs::OpenOptionsExt;

    let Some(name) = home.file_name() else {
        return Ok(());
    };
    let mut sibling = OsString::from(".");
    sibling.push(name);
    sibling.push(".federation-migration.lock");
    let path = home.with_file_name(sibling);
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    check_private_file(&file)?;
    if !try_lock(&file)? {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "profile operation is active",
        ));
    }
    check_published(&file, &path)
}

#[cfg(unix)]
fn open(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    check_private_file(&file)?;
    Ok(file)
}

#[cfg(unix)]
fn check_private_file(file: &File) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let meta = file.metadata()?;
    // SAFETY: geteuid has no inputs or side effects.
    let uid = unsafe { libc::geteuid() };
    if !meta.is_file() || meta.uid() != uid || meta.nlink() != 1 || meta.mode() & 0o777 != 0o600 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

#[cfg(unix)]
fn check_published(file: &File, path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let handle = file.metadata()?;
    let name = std::fs::symlink_metadata(path)?;
    if handle.dev() != name.dev() || handle.ino() != name.ino() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

#[cfg(windows)]
fn open(path: &Path) -> io::Result<File> {
    use crate::windows_store::User;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle};
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE},
        Security::Authorization::SE_FILE_OBJECT,
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            FILE_SHARE_WRITE, GetFileInformationByHandle, OPEN_ALWAYS, SECURITY_IDENTIFICATION,
            SECURITY_SQOS_PRESENT,
        },
    };

    let path = std::path::absolute(path)?;
    let mut wide: Vec<_> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    wide.push(0);
    let user = User::current()?;
    let attrs = user.attributes();
    // SAFETY: The terminated name and security descriptor remain live until the
    // handle is returned. Omit delete sharing so the lock stays at this path.
    let raw = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &attrs,
            OPEN_ALWAYS,
            FILE_FLAG_OPEN_REPARSE_POINT | SECURITY_IDENTIFICATION | SECURITY_SQOS_PRESENT,
            null_mut(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateFileW returned a newly owned handle.
    let file = unsafe { File::from_raw_handle(raw) };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: The handle and fixed-size output buffer are valid for the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || info.nNumberOfLinks != 1
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    user.verify(file.as_handle(), SE_FILE_OBJECT)?;
    Ok(file)
}

#[cfg(not(any(unix, windows)))]
fn open(_path: &Path) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_home_has_one_owner_until_the_handle_is_dropped() {
        let temp = tempfile::tempdir().unwrap();
        let owner = acquire(temp.path()).unwrap().unwrap();
        assert!(acquire(temp.path()).unwrap().is_none());
        drop(owner);
        assert!(acquire(temp.path()).unwrap().is_some());
        assert!(temp.path().join("daemon.lock").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn directory_and_destination_gate_stop_daemon_before_lock_file_creation() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let gate_path = temp.path().join(".home.federation-migration.lock");
        check_migration(&home).unwrap();
        assert!(!gate_path.exists());
        let gate = open(&gate_path).unwrap();
        assert!(try_lock(&gate).unwrap());
        assert_eq!(
            check_migration(&home).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(!home.exists());
        drop(gate);
        std::fs::create_dir(&home).unwrap();
        let directory = File::open(&home).unwrap();
        assert!(try_lock(&directory).unwrap());
        assert!(acquire(&home).unwrap().is_none());
        assert!(!home.join("daemon.lock").exists());
        drop(directory);

        let gate = open(&gate_path).unwrap();
        assert!(try_lock(&gate).unwrap());
        assert_eq!(
            acquire(&home).err().unwrap().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(!home.join("daemon.lock").exists());
        drop(gate);
        assert!(acquire(&home).unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn lock_refuses_symlinks_hardlinks_and_shared_files() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("daemon.lock");
        let foreign = temp.path().join("other");
        std::fs::write(&foreign, "keep").unwrap();
        std::fs::set_permissions(&foreign, std::fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&foreign, &path).unwrap();
        assert!(acquire(temp.path()).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::hard_link(&foreign, &path).unwrap();
        assert!(acquire(temp.path()).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "keep").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(acquire(temp.path()).is_err());
        assert_eq!(std::fs::read_to_string(&foreign).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep");
    }
}
