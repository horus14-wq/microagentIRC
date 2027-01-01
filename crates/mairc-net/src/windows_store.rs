//! Handle-relative Windows storage shared by the spoke installer and transport.
//!
//! Only local fixed NTFS drives with persistent ACLs are supported. The account,
//! administrators, and operating system are trusted. Other users must be unable
//! to redirect an ancestor, open a private file, or change the private directory.
//! This cannot defend against the account itself changing ACLs or restoring an
//! old profile. Never repair an existing untrusted object in place.
//!
//! [NtCreateFile](https://learn.microsoft.com/windows/win32/api/winternl/nf-winternl-ntcreatefile)
//! resolves one component per open. [FileRenameInformation](https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information)
//! publishes one flushed file within the same directory. A successful flush is
//! not a guarantee of namespace durability across a volume or power failure.

#[path = "windows_store/security.rs"]
mod security;
pub(crate) use security::User;

use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    mem::{offset_of, size_of_val},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsHandle, AsRawHandle, FromRawHandle},
    },
    path::{Component, Path, Prefix},
    ptr::{null, null_mut},
};

use windows_sys::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF,
            FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION, FILE_SYNCHRONOUS_IO_NONALERT,
            FILE_WRITE_THROUGH, FileRenameInformation, NtCreateFile, NtSetInformationFile,
        },
    },
    Win32::{
        Foundation::{
            OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, STATUS_OBJECT_NAME_NOT_FOUND,
            STATUS_SUCCESS, UNICODE_STRING,
        },
        Security::Authorization::SE_FILE_OBJECT,
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
            FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, FILE_TYPE_DISK,
            FileDispositionInfo, GetDriveTypeW, GetFileInformationByHandle, GetFileType,
            GetFinalPathNameByHandleW, GetVolumeInformationByHandleW, READ_CONTROL, SYNCHRONIZE,
            SetFileInformationByHandle, VOLUME_NAME_NONE,
        },
        System::{
            IO::IO_STATUS_BLOCK, SystemServices::FILE_PERSISTENT_ACLS,
            WindowsProgramming::DRIVE_FIXED,
        },
    },
};

const ERROR: &str = "unsafe or inaccessible private storage";
const DIRECTORY_ACCESS: u32 = FILE_TRAVERSE | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE;
const LOCK: &str = ".mairc-write.lock";
const STAGING: &str = ".mairc-write.tmp";
const MAX_BYTES: usize = 64 * 1024;

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

fn component(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name.contains(['/', '\\', ':', '"', '<', '>', '|', '*', '?'])
        || name.chars().any(char::is_control)
        || name.encode_utf16().count() > 255
    {
        return Err(denied());
    }
    Ok(())
}

fn information(file: &File, directory: bool) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: Both calls borrow the same open file and use a fixed-size output.
    unsafe {
        if GetFileType(file.as_raw_handle()) != FILE_TYPE_DISK
            || GetFileInformationByHandle(file.as_raw_handle(), &mut info) == 0
            || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
            || (!directory && info.nNumberOfLinks != 1)
        {
            return Err(denied());
        }
    }
    Ok(info)
}

fn drive(letter: u8) -> io::Result<File> {
    let root = format!("{}:\\", char::from(letter));
    let wide: Vec<_> = root.encode_utf16().chain([0]).collect();
    // SAFETY: A terminated drive root is supplied, never a UNC or device path.
    if unsafe { GetDriveTypeW(wide.as_ptr()) } != DRIVE_FIXED {
        return Err(denied());
    }
    let file = OpenOptions::new()
        .access_mode(DIRECTORY_ACCESS)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(root)?;
    information(&file, true)?;
    let mut filesystem = [0u16; 32];
    let mut flags = 0;
    let mut relative = [0u16; 2];
    // SAFETY: The handle and output buffers live until both calls finish.
    // A substituted drive pointing into a subdirectory is not a volume root.
    unsafe {
        if GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            filesystem.as_mut_ptr(),
            filesystem.len() as u32,
        ) == 0
            || flags & FILE_PERSISTENT_ACLS == 0
            || !filesystem[..5].iter().copied().eq("NTFS\0".encode_utf16())
            || GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                relative.as_mut_ptr(),
                relative.len() as u32,
                VOLUME_NAME_NONE,
            ) != 1
            || relative[0] != u16::from(b'\\')
        {
            return Err(denied());
        }
    }
    Ok(file)
}

#[derive(Clone, Copy)]
enum Open {
    Directory { create: bool },
    Read,
    Lock,
    Stale,
    Stage,
}

fn child(dir: &File, name: &str, user: &User, mode: Open) -> io::Result<Option<File>> {
    component(name)?;
    let (access, share, disposition, options) = match mode {
        Open::Directory { create } => (
            DIRECTORY_ACCESS,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            if create { FILE_OPEN_IF } else { FILE_OPEN },
            FILE_DIRECTORY_FILE,
        ),
        Open::Read => (
            FILE_GENERIC_READ,
            FILE_SHARE_READ,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE,
        ),
        Open::Lock => (FILE_GENERIC_READ, 0, FILE_OPEN_IF, FILE_NON_DIRECTORY_FILE),
        Open::Stale => (
            FILE_GENERIC_READ | DELETE,
            0,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE,
        ),
        Open::Stage => (
            FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE,
            0,
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE | FILE_WRITE_THROUGH,
        ),
    };
    let mut wide: Vec<_> = name.encode_utf16().collect();
    let length = (wide.len() * 2) as u16;
    let unicode = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: wide.as_mut_ptr(),
    };
    let attrs = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: dir.as_raw_handle(),
        ObjectName: &unicode,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: user.attributes().lpSecurityDescriptor.cast(),
        SecurityQualityOfService: null(),
    };
    let mut handle = null_mut();
    // SAFETY: The parent, descriptor and length-delimited name remain live until
    // synchronous completion. No call follows the final reparse point or truncates.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access,
            &attrs,
            &mut IO_STATUS_BLOCK::default(),
            null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            disposition,
            options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    };
    if status == STATUS_OBJECT_NAME_NOT_FOUND && matches!(mode, Open::Read | Open::Stale) {
        return Ok(None);
    }
    if status != STATUS_SUCCESS {
        // SAFETY: Convert a native status code without touching the failed output.
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    // SAFETY: NtCreateFile succeeded and transferred one synchronous file handle.
    let file = unsafe { File::from_raw_handle(handle) };
    let directory = matches!(mode, Open::Directory { .. });
    information(&file, directory)?;
    if !directory {
        user.verify(file.as_handle(), SE_FILE_OBJECT)?;
    }
    Ok(Some(file))
}

fn walk(path: &Path, user: &User, create: bool) -> io::Result<File> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(denied());
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return Err(denied());
    };
    if parts.next() != Some(Component::RootDir) {
        return Err(denied());
    }
    let names = parts
        .map(|part| {
            let Component::Normal(raw) = part else {
                return Err(denied());
            };
            let name = raw.to_str().ok_or_else(denied)?;
            component(name)?;
            Ok(name)
        })
        .collect::<io::Result<Vec<_>>>()?;
    if names.is_empty() {
        return Err(denied());
    }
    let mut dir = drive(letter)?;
    for name in names {
        user.ancestor(dir.as_handle())?;
        dir = child(&dir, name, user, Open::Directory { create })?.ok_or_else(denied)?;
    }
    user.verify(dir.as_handle(), SE_FILE_OBJECT)?;
    Ok(dir)
}

/// Open a protected directory without permitting deletion while this handle is live.
pub(crate) fn open_directory(path: &Path) -> io::Result<File> {
    walk(path, &User::current()?, false)
}

/// Hold an exclusive private child handle for a service's lifetime.
pub(crate) fn lock_named(dir: &Path, name: &str) -> io::Result<File> {
    if [LOCK, STAGING]
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
    {
        return Err(denied());
    }
    let user = User::current()?;
    child(&walk(dir, &user, false)?, name, &user, Open::Lock)?.ok_or_else(denied)
}

/// Create missing path components with a protected DACL and verify the final directory.
pub(crate) fn ensure_directory(path: &Path) -> Result<(), &'static str> {
    User::current()
        .and_then(|user| walk(path, &user, true))
        .map(drop)
        .map_err(|_| ERROR)
}

fn read_at(dir: &File, name: &str, limit: usize, user: &User) -> io::Result<Option<Vec<u8>>> {
    // Only keyd's two encrypted containers may request a larger bound. Keep
    // the lower bound for all existing configuration and credential readers.
    let max = match name {
        "vault.v1" | "backup.v1" => 8 * 1024 * 1024,
        _ => MAX_BYTES,
    };
    if limit > max || name.eq_ignore_ascii_case(LOCK) || name.eq_ignore_ascii_case(STAGING) {
        return Err(denied());
    }
    let Some(mut file) = child(dir, name, user, Open::Read)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    (&mut file).take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(denied());
    }
    information(&file, false)?;
    Ok(Some(bytes))
}

/// Read up to 64 KiB (8 MiB for keyd containers), distinguishing only an absent child.
pub(crate) fn read_optional(dir: &Path, name: &str, limit: usize) -> io::Result<Option<Vec<u8>>> {
    let user = User::current()?;
    read_at(&walk(dir, &user, false)?, name, limit, &user)
}

/// Require a private regular file and return at most limit bytes.
pub(crate) fn read(dir: &Path, name: &str, limit: usize) -> Result<Vec<u8>, &'static str> {
    read_optional(dir, name, limit)
        .map_err(|_| ERROR)?
        .ok_or(ERROR)
}

fn new_stage(dir: &File, user: &User) -> io::Result<File> {
    if let Some(stale) = child(dir, STAGING, user, Open::Stale)? {
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: Delete only the verified staging handle. This reserved name is
        // never a valid destination, and no link or shared handle is accepted.
        if unsafe {
            SetFileInformationByHandle(
                stale.as_raw_handle(),
                FileDispositionInfo,
                (&raw const disposition).cast(),
                size_of_val(&disposition) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    child(dir, STAGING, user, Open::Stage)?.ok_or_else(denied)
}

fn file_id(file: &File) -> io::Result<(u32, u32, u32)> {
    let info = information(file, false)?;
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

fn publish(file: &File, name: &str, replace: bool) -> io::Result<()> {
    component(name)?;
    let wide: Vec<_> = name.encode_utf16().collect();
    let offset = offset_of!(FILE_RENAME_INFORMATION, FileName);
    // Aligned backing storage for the native structure and its trailing WCHAR array.
    let mut storage = [0usize; 144];
    let size = (offset + wide.len() * 2).max(size_of::<FILE_RENAME_INFORMATION>());
    if size > size_of_val(&storage) {
        return Err(denied());
    }
    let base = storage.as_mut_ptr().cast::<u8>();
    let rename = base.cast::<FILE_RENAME_INFORMATION>();
    // SAFETY: The checked length fits the aligned storage. A null RootDirectory
    // and simple name mean a rename in the file's own directory.
    unsafe {
        (*rename).Anonymous.ReplaceIfExists = replace;
        (*rename).FileNameLength = (wide.len() * 2) as u32;
        base.add(offset)
            .cast::<u16>()
            .copy_from_nonoverlapping(wide.as_ptr(), wide.len());
        let status = NtSetInformationFile(
            file.as_raw_handle(),
            &mut IO_STATUS_BLOCK::default(),
            base.cast(),
            size as u32,
            FileRenameInformation,
        );
        if status != STATUS_SUCCESS {
            return Err(io::Error::from_raw_os_error(
                RtlNtStatusToDosError(status) as i32
            ));
        }
    }
    Ok(())
}

enum WriteMode<'a> {
    Create,
    Replace,
    Compare(&'a [u8]),
}

fn write(
    dir: &Path,
    name: &str,
    bytes: &[u8],
    limit: usize,
    mode: WriteMode<'_>,
) -> io::Result<Vec<u8>> {
    if bytes.len() > limit {
        return Err(denied());
    }
    let user = User::current()?;
    let dir = walk(dir, &user, false)?;
    // Exclusive sharing serializes writers across processes. Busy callers can
    // retry. A crash closes the lock handle and leaves only private staging data.
    let _lock = child(&dir, LOCK, &user, Open::Lock)?.ok_or_else(denied)?;
    let old = read_at(&dir, name, limit, &user)?;
    match (&mode, &old) {
        (WriteMode::Create, Some(_)) => return old.ok_or_else(denied),
        (WriteMode::Compare(expected), _) if old.as_deref() != Some(*expected) => {
            return Err(denied());
        }
        _ => {}
    }
    if old.as_deref() == Some(bytes) {
        return Ok(bytes.to_vec());
    }
    let mut stage = new_stage(&dir, &user)?;
    stage.write_all(bytes)?;
    stage.sync_all()?;
    let expected_id = file_id(&stage)?;
    publish(&stage, name, old.is_some())?;
    stage.sync_all()?;
    drop(stage);
    let published = child(&dir, name, &user, Open::Read)?.ok_or_else(denied)?;
    if file_id(&published)? != expected_id {
        return Err(denied());
    }
    Ok(bytes.to_vec())
}

/// Publish once without replacing a conflicting or malformed existing object.
pub(crate) fn create_or_read(
    dir: &Path,
    name: &str,
    bytes: &[u8],
    limit: usize,
) -> Result<Vec<u8>, &'static str> {
    write(dir, name, bytes, limit, WriteMode::Create).map_err(|_| ERROR)
}

/// Publish a private configuration file up to 64 KiB, validating any old file first.
pub(crate) fn replace(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), &'static str> {
    replace_checked(dir, name, bytes, MAX_BYTES, None)
}

/// Replace a private file, requiring any supplied prior bytes to match under the lock.
pub(crate) fn replace_checked(
    dir: &Path,
    name: &str,
    bytes: &[u8],
    limit: usize,
    expected: Option<&[u8]>,
) -> Result<(), &'static str> {
    let mode = expected.map_or(WriteMode::Replace, WriteMode::Compare);
    write(dir, name, bytes, limit, mode)
        .map(drop)
        .map_err(|_| ERROR)
}

#[cfg(test)]
#[path = "windows_store/tests.rs"]
mod tests;
