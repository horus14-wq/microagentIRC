//! Private staging files and durable publication on the hub volume.
use super::{Result, UNSAFE};
use std::{fs::File, io::Write, path::Path};

#[cfg(unix)]
use std::fs;

/// A content-free storage diagnostic.
pub(super) const IO: &str =
    "database maintenance I/O failed; check free space and permissions before retrying";

#[cfg(unix)]
/// Return space available to this process on the destination volume, in bytes.
pub(super) fn available(dir: &Path) -> Result<u64> {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let path = CString::new(dir.as_os_str().as_bytes()).map_err(|_| UNSAFE)?;
    let mut info = MaybeUninit::uninit();
    // SAFETY: path is terminated, statvfs fills info on success.
    let info = unsafe {
        if libc::statvfs(path.as_ptr(), info.as_mut_ptr()) != 0 {
            return Err(IO);
        }
        info.assume_init()
    };
    let bytes = u128::from(info.f_bavail) * u128::from(info.f_frsize);
    Ok(bytes.min(u128::from(u64::MAX)) as u64)
}

#[cfg(windows)]
fn wide(path: &Path) -> Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    let mut s: Vec<_> = path.as_os_str().encode_wide().collect();
    if s.contains(&0) {
        return Err(UNSAFE);
    }
    s.push(0);
    Ok(s)
}

#[cfg(windows)]
/// Return space available to this process on the destination volume, in bytes.
pub(super) fn available(dir: &Path) -> Result<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path = wide(dir)?;
    let mut bytes = 0;
    // SAFETY: path is terminated, bytes is writable, other outputs optional.
    if unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut bytes,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(IO);
    }
    Ok(bytes)
}

/// Persist directory changes where directory fsync is supported.
pub(super) fn sync_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(dir).and_then(|f| f.sync_all()).map_err(|_| IO)?;
    #[cfg(windows)]
    let _ = dir; // MoveFileExW writes through on publication.
    Ok(())
}

/// Publish a fully written file on the same volume and sync its destination.
pub(super) fn replace(from: &Path, to: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::rename(from, to).map_err(|_| IO)?;
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        let from = wide(from)?;
        let to = wide(to)?;
        // SAFETY: both paths are terminated and live through the call.
        if unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            return Err(IO);
        }
    }
    sync_dir(to.parent().ok_or(UNSAFE)?)
}

/// Create a private file exclusively inside a protected directory.
pub(super) fn create(path: &Path) -> Result<File> {
    let mut options = File::options();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(|_| IO)
}

/// Write and sync non-secret metadata before replacing the published record.
pub(super) fn publish(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    let temp = path.with_file_name(format!(".database-{:032x}", rand::random::<u128>()));
    let mut file = create(&temp)?;
    file.write_all(&serde_json::to_vec(value).map_err(|_| IO)?)
        .and_then(|()| file.sync_all())
        .map_err(|_| IO)?;
    drop(file);
    replace(&temp, path)
}

/// Create a private directory for one independently recoverable export.
pub(super) fn directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|_| IO)?;
    }
    #[cfg(windows)]
    crate::windows_store::ensure_directory(path).map_err(|_| IO)?;
    sync_dir(path.parent().ok_or(UNSAFE)?)
}
