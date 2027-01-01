//! Derive the local Windows IPC name from an already validated home handle.

use std::io;
use std::os::windows::io::{AsRawHandle, BorrowedHandle};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
};

/// Identify one home by its volume and file ID, independent of path spelling.
///
/// The caller must validate the directory's ownership and keep its handle alive.
pub(crate) fn for_home(home: BorrowedHandle<'_>) -> io::Result<String> {
    let mut id = FILE_ID_INFO::default();
    // SAFETY: The directory handle stays open and the buffer is a FILE_ID_INFO.
    if unsafe {
        GetFileInformationByHandleEx(
            home.as_raw_handle(),
            FileIdInfo,
            (&raw mut id).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(format!(
        r"\\.\pipe\mairc-spoke-1-{:016x}-{}",
        id.VolumeSerialNumber,
        hex::encode(id.FileId.Identifier)
    ))
}
