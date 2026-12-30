//! Synchronous private pipe handles for admitting Windows network events.
//!
//! A complete line can wait for the hub after the child closes either
//! stream. Query the local state of both endpoints without draining bytes.
//! [FilePipeLocalInformation](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_pipe_local_information)
//! distinguishes a connected pipe from a closing pipe with unread bytes.

use super::{BufReader, Channel, Command};
use std::io::pipe;
use std::os::windows::io::{AsHandle, AsRawHandle, OwnedHandle};
use tokio::fs::File;
use windows_sys::{
    Wdk::Storage::FileSystem::{
        FILE_PIPE_CONNECTED_STATE, FILE_PIPE_LOCAL_INFORMATION, FilePipeLocalInformation,
        NtQueryInformationFile,
    },
    Win32::System::IO::IO_STATUS_BLOCK,
};

/// Parent writer with writes dispatched through Tokio's blocking pool.
pub(super) type ChildStdin = File;
/// Parent reader with reads dispatched through Tokio's blocking pool.
pub(super) type ChildStdout = File;

/// Give the child only its reader and writer and drop our copies on return.
pub(super) fn spawn(mut command: Command) -> Result<Channel, ()> {
    // std::io::pipe uses synchronous CreatePipe handles. The parent ends
    // of Stdio::piped on Windows can instead be opened for overlapped I/O.
    let (reader, output) = pipe().map_err(|_| ())?;
    let (input, writer) = pipe().map_err(|_| ())?;
    let child = command
        .stdin(reader)
        .stdout(writer)
        .spawn()
        .map_err(|_| ())?;
    Ok(Channel {
        child,
        input: BufReader::new(File::from_std(OwnedHandle::from(input).into())),
        output: File::from_std(OwnedHandle::from(output).into()),
    })
}

/// Check a queued frame while its child and both synchronous pipes are idle.
pub(super) fn connected_pipes(
    status: std::io::Result<Option<std::process::ExitStatus>>,
    input: &impl AsHandle,
    output: &impl AsHandle,
) -> bool {
    matches!(status, Ok(None))
        && [input.as_handle(), output.as_handle()]
            .into_iter()
            .all(|handle| {
                let mut info = FILE_PIPE_LOCAL_INFORMATION::default();
                let mut io = IO_STATUS_BLOCK::default();
                let len = size_of_val(&info);
                // SAFETY: Only the synchronous pipe handles created above
                // (or in the equivalent pipe test) reach here. The local
                // query completes before return. Both buffers remain writable
                // for that call and the handle stays borrowed throughout.
                let result = unsafe {
                    NtQueryInformationFile(
                        handle.as_raw_handle(),
                        &mut io,
                        (&raw mut info).cast(),
                        len as u32,
                        FilePipeLocalInformation,
                    )
                };
                result == 0
                    && io.Information == len
                    && info.NamedPipeState == FILE_PIPE_CONNECTED_STATE
            })
}
