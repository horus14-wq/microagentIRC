//! Private Windows operator pipe and credential checks.

use crate::windows_store::{User, open_directory, read};
use std::{
    fs::File,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null_mut,
};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::{
    Foundation::ERROR_PIPE_BUSY,
    Globalization::{CSTR_EQUAL, CompareStringOrdinal},
    Security::{Authorization::SE_KERNEL_OBJECT, RevertToSelf, TOKEN_QUERY},
    Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx, SECURITY_IDENTIFICATION,
    },
    System::{
        Pipes::{GetNamedPipeServerProcessId, ImpersonateNamedPipeClient},
        Threading::{
            GetCurrentThread, OpenProcess, OpenProcessToken, OpenThreadToken,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
};

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

fn pipe(path: &Path) -> io::Result<(File, String)> {
    if !path.is_absolute() {
        return Err(denied());
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(denied)?;
    if name.is_empty()
        || name.len() > 64
        || name.ends_with('.')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(denied());
    }
    let dir = open_directory(path.parent().ok_or_else(denied)?)?;
    let mut id = FILE_ID_INFO::default();
    // SAFETY: A validated, open directory and correctly sized output are provided.
    if unsafe {
        GetFileInformationByHandleEx(
            dir.as_raw_handle(),
            FileIdInfo,
            (&raw mut id).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let pipe = format!(
        r"\\.\pipe\mairc-admin-1-{:016x}-{}-{}",
        id.VolumeSerialNumber,
        hex::encode(id.FileId.Identifier),
        name.to_ascii_lowercase()
    );
    Ok((dir, pipe))
}

fn equal_component(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> io::Result<bool> {
    let a: Vec<u16> = a.encode_wide().collect();
    let b: Vec<u16> = b.encode_wide().collect();
    let na = i32::try_from(a.len()).map_err(|_| denied())?;
    let nb = i32::try_from(b.len()).map_err(|_| denied())?;
    // SAFETY: Both UTF-16 slices remain valid for the given explicit lengths.
    let result = unsafe { CompareStringOrdinal(a.as_ptr(), na, b.as_ptr(), nb, 1) };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(result == CSTR_EQUAL)
}

fn inside_home(parent: &Path, home: &Path) -> io::Result<bool> {
    let parent = std::fs::canonicalize(parent)?;
    let home = std::fs::canonicalize(home)?;
    let mut parts = parent.components();
    for expected in home.components() {
        let Some(actual) = parts.next() else {
            return Ok(false);
        };
        if !equal_component(actual.as_os_str(), expected.as_os_str())? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Read a bounded private operator credential; optionally require it outside the daemon home.
pub(crate) fn credential(path: &Path, home: Option<&Path>) -> Result<Vec<u8>, String> {
    if !path.is_absolute() {
        return Err("operator credential unavailable".into());
    }
    let parent = path.parent().ok_or("operator credential unavailable")?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("operator credential unavailable")?;
    let _dir = open_directory(parent).map_err(|_| "operator credential unavailable")?;
    if let Some(home) = home
        && inside_home(parent, home).map_err(|_| "operator credential unavailable")?
    {
        return Err("operator credential must be outside daemon home".into());
    }
    let bytes = read(parent, name, 1024).map_err(|_| "operator credential unavailable")?;
    if !(32..=1024).contains(&bytes.len()) {
        return Err("invalid operator credential permissions or length".into());
    }
    if std::str::from_utf8(&bytes).is_err() {
        return Err("operator credential must be UTF-8".into());
    }
    Ok(bytes)
}

/// Hold the private directory and an exclusive first pipe instance.
pub(super) struct Listener {
    _dir: File,
    name: String,
    waiting: NamedPipeServer,
}

fn instance(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    let user = User::current()?;
    let mut attrs = user.attributes();
    // SAFETY: The security descriptor and attributes live through pipe creation.
    let pipe = unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .max_instances(34)
            .create_with_security_attributes_raw(name, (&raw mut attrs).cast())?
    };
    user.verify(pipe.as_handle(), SE_KERNEL_OBJECT)?;
    Ok(pipe)
}

impl Listener {
    /// Reserve the first local instance and retain the validated directory.
    pub(super) fn bind(path: &Path) -> io::Result<Self> {
        let (dir, name) = pipe(path)?;
        let waiting = instance(&name, true)?;
        Ok(Self {
            _dir: dir,
            name,
            waiting,
        })
    }
    /// Accept one client after reserving the next instance.
    pub(super) async fn accept(&mut self) -> io::Result<NamedPipeServer> {
        self.waiting.connect().await?;
        let next = instance(&self.name, false)?;
        Ok(std::mem::replace(&mut self.waiting, next))
    }
}

struct Revert;
impl Drop for Revert {
    fn drop(&mut self) {
        // SAFETY: This guard is synchronous and never crosses an await.
        if unsafe { RevertToSelf() } == 0 {
            std::process::abort();
        }
    }
}

/// Verify the token attached to the last read before dispatch.
pub(super) fn authenticate_client(pipe: &NamedPipeServer) -> io::Result<()> {
    let owner = User::current()?;
    // SAFETY: The connected pipe is live; a guard is installed immediately.
    if unsafe { ImpersonateNamedPipeClient(pipe.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _revert = Revert;
    let mut token = null_mut();
    // SAFETY: Valid thread and writable token pointer; query as process identity.
    if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Success returned a new owned token handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    owner.verify_token(token.as_handle())
}

/// Connect and authenticate the pipe owner before writing any secret.
pub(crate) async fn connect(path: &Path) -> io::Result<NamedPipeClient> {
    let (_dir, name) = pipe(path)?;
    loop {
        match ClientOptions::new()
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(&name)
        {
            Ok(stream) => {
                authenticate_server(&stream)?;
                return Ok(stream);
            }
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await
            }
            Err(error) => return Err(error),
        }
    }
}

fn authenticate_server(pipe: &NamedPipeClient) -> io::Result<()> {
    let user = User::current()?;
    user.verify(pipe.as_handle(), SE_KERNEL_OBJECT)?;
    let mut pid = 0;
    // SAFETY: Pipe is live and the PID output is writable.
    if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Request only the right needed to query the server process token.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcess returned an owned handle.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let mut token = null_mut();
    // SAFETY: The handle and output pointer are valid.
    if unsafe { OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The API returned an owned token handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    user.verify_token(token.as_handle())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_store::{ensure_directory, replace};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        time::timeout,
    };
    use windows_sys::Win32::Storage::FileSystem::SECURITY_ANONYMOUS;

    #[tokio::test]
    async fn protected_pipe_authenticates_and_anonymous_client_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("operator");
        ensure_directory(&dir).unwrap();
        let logical = dir.join("admin.sock");
        let mut listener = Listener::bind(&logical).unwrap();
        assert!(Listener::bind(&dir.join("ADMIN.SOCK")).is_err());
        assert_ne!(
            pipe(&logical).unwrap().1,
            pipe(&dir.join("other.sock")).unwrap().1
        );
        assert!(pipe(&dir.join("bad:name")).is_err());
        timeout(std::time::Duration::from_secs(5), async {
            let (client, server) = tokio::join!(connect(&logical), listener.accept());
            let mut client = client.unwrap();
            let mut server = server.unwrap();
            client.write_all(b"request\n").await.unwrap();
            let mut frame = [0; 8];
            server.read_exact(&mut frame).await.unwrap();
            assert_eq!(&frame, b"request\n");
            assert!(authenticate_client(&server).is_ok());
            drop(server);
            let mut anonymous = ClientOptions::new()
                .security_qos_flags(SECURITY_ANONYMOUS)
                .open(&listener.name)
                .unwrap();
            let mut server = listener.accept().await.unwrap();
            anonymous.write_all(b"request\n").await.unwrap();
            server.read_exact(&mut frame).await.unwrap();
            assert!(authenticate_client(&server).is_err());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn broad_fake_server_receives_no_credential() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("operator");
        ensure_directory(&dir).unwrap();
        let logical = dir.join("admin.sock");
        let name = pipe(&logical).unwrap().1;
        let mut broad = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&name)
            .unwrap();
        timeout(std::time::Duration::from_secs(5), async {
            let (result, ()) = tokio::join!(connect(&logical), async {
                broad.connect().await.unwrap();
                let mut received = Vec::new();
                let result = broad.read_to_end(&mut received).await;
                assert!(result.is_ok() || result.unwrap_err().kind() == io::ErrorKind::BrokenPipe);
                assert!(received.is_empty());
            });
            assert!(result.is_err());
        })
        .await
        .unwrap();
    }

    #[test]
    fn private_credential_is_bounded_and_outside_home() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let other = temp.path().join("operator");
        ensure_directory(&home).unwrap();
        ensure_directory(&other).unwrap();
        replace(&other, "secret", &[b'a'; 32]).unwrap();
        replace(&home, "secret", &[b'a'; 32]).unwrap();
        assert_eq!(
            credential(&other.join("secret"), Some(&home)).unwrap(),
            vec![b'a'; 32]
        );
        assert!(credential(&home.join("secret"), Some(&home)).is_err());
        replace(&other, "secret", b"short").unwrap();
        assert!(credential(&other.join("secret"), Some(&home)).is_err());
        replace(&other, "secret", &[0xff; 32]).unwrap();
        assert!(credential(&other.join("secret"), Some(&home)).is_err());
    }
}
