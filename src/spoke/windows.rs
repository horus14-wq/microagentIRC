//! Connect to and authenticate the service on the home-specific Windows pipe.

use super::pipe_name;
use crate::windows_store::{User, open_directory};
use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;
use std::time::Duration;
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use windows_sys::Win32::{
    Foundation::{ERROR_PIPE_BUSY, WAIT_TIMEOUT},
    Security::{Authorization::SE_KERNEL_OBJECT, TOKEN_QUERY},
    Storage::FileSystem::SECURITY_IDENTIFICATION,
    System::{
        Pipes::GetNamedPipeServerProcessId,
        Threading::{
            OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            WaitForSingleObject,
        },
    },
};

/// Open a verified local pipe before sending any application data.
///
/// Only a busy pipe is retried. The caller sets the overall connection deadline.
pub(super) async fn connect(home: &Path) -> io::Result<NamedPipeClient> {
    let dir = open_directory(&std::path::absolute(home)?)?;
    let name = pipe_name::for_home(dir.as_handle())?;
    loop {
        match ClientOptions::new()
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(&name)
        {
            Ok(stream) => {
                authenticate(&stream)?;
                return Ok(stream);
            }
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Check both the pipe ACL and the current server process token.
pub(crate) fn authenticate(pipe: &NamedPipeClient) -> io::Result<()> {
    let owner = User::current()?;
    owner.verify(pipe.as_handle(), SE_KERNEL_OBJECT)?;
    let mut pid = 0;
    // SAFETY: The connected pipe is live and the PID output is writable.
    if unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut pid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Request only token-query and liveness-check access to this PID.
    let process = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcess returned an owned handle for the lifetime of the check.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    let mut token = null_mut();
    // SAFETY: The process handle is live and the token output pointer is writable.
    if unsafe { OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The successful call transferred ownership of a fresh token handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    owner.verify_token(token.as_handle())?;
    let mut confirmed_pid = 0;
    // SAFETY: Both handles are open and the PID output is writable. The
    // wait only queries liveness and cannot block.
    if unsafe {
        GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut confirmed_pid) == 0
            || confirmed_pid != pid
            || WaitForSingleObject(process.as_raw_handle(), 0) != WAIT_TIMEOUT
    } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "named pipe server changed during authentication",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spoke::{UNAVAILABLE, bounded_line, request};
    use crate::windows_store::ensure_directory;
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
    use tokio::time::timeout;

    fn private_instance(name: &str) -> io::Result<NamedPipeServer> {
        let owner = User::current()?;
        let mut attrs = owner.attributes();
        // SAFETY: The attributes and their descriptor live through creation.
        unsafe {
            ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .create_with_security_attributes_raw(name, (&raw mut attrs).cast())
        }
    }

    #[tokio::test]
    async fn windows_client_rejects_broad_pipe_then_reconnects_to_private_service() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("spoke-home");
        let other = temp.path().join("other-home");
        ensure_directory(&home).unwrap();
        ensure_directory(&other).unwrap();
        let dir = open_directory(&home).unwrap();
        let name = pipe_name::for_home(dir.as_handle()).unwrap();
        let other_dir = open_directory(&other).unwrap();
        let vectors: Value =
            serde_json::from_str(include_str!("../../testdata/vectors/federation/spoke.json"))
                .unwrap();
        assert!(name.starts_with(vectors["windows_pipe_prefix"].as_str().unwrap()));
        assert_ne!(name, pipe_name::for_home(other_dir.as_handle()).unwrap());
        let status = json!({"op":"status"});
        assert_eq!(request(&home, &status).await, Err(UNAVAILABLE));

        let mut broad = ServerOptions::new().create(&name).unwrap();
        assert_eq!(request(&home, &status).await, Err(UNAVAILABLE));
        timeout(Duration::from_secs(5), broad.connect())
            .await
            .unwrap()
            .unwrap();
        let mut bytes = Vec::new();
        let result = timeout(Duration::from_secs(5), broad.read_to_end(&mut bytes))
            .await
            .unwrap();
        assert!(result.is_ok() || result.unwrap_err().kind() == io::ErrorKind::BrokenPipe);
        assert!(bytes.is_empty());
        drop(broad);

        // Dropping an overlapped pipe cancels its reads. The I/O driver
        // still owns the old handle until it consumes those completions.
        // Wait for exclusive ownership without allowing a second instance
        // of a pipe that was created with a different security descriptor.
        let mut protected = timeout(Duration::from_secs(5), async {
            loop {
                match private_instance(&name) {
                    Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                        tokio::task::yield_now().await;
                    }
                    result => break result.unwrap(),
                }
            }
        })
        .await
        .expect("the broad pipe must release its last handle");
        let response = json!({"ok":true,"service":"ready","tor":"unavailable","hub":"unavailable"});
        let exchange = async {
            protected.connect().await.unwrap();
            let mut reader = BufReader::new(&mut protected);
            let line = bounded_line(&mut reader, 16 * 1024).await.unwrap().unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&line).unwrap()["op"],
                "status"
            );
            protected
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
            // Keep the server handle alive until the response has reached the client.
            let _ = protected.read(&mut [0]).await;
        };
        let (reply, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(request(&home, &status), exchange)
        })
        .await
        .unwrap();
        assert_eq!(reply, Ok(response));
    }
}
