//! Serve a private, overlapped Windows named pipe for the validated spoke home.

#[path = "../../../../../src/spoke/pipe_name.rs"]
mod pipe_name;

use super::{CALLS, LOCAL, Outcome, Path};
use crate::windows_store::{User, open_directory, read_optional};
use std::fs::File;
use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::{
    Security::{Authorization::SE_KERNEL_OBJECT, RevertToSelf, TOKEN_QUERY},
    System::{
        Pipes::ImpersonateNamedPipeClient,
        Threading::{GetCurrentThread, OpenThreadToken},
    },
};

/// Connected Windows pipe for one bounded local request.
pub(in crate::spoke_service) type Stream = NamedPipeServer;

/// Hold the verified home open and reserve one instance for the next client.
pub(in crate::spoke_service) struct Listener {
    _home: File,
    name: String,
    user: User,
    waiting: Stream,
}

impl Listener {
    /// Claim the pipe for the current user, refusing an existing listener.
    pub(in crate::spoke_service) fn bind(home: &Path) -> Outcome<Self> {
        let dir = open_directory(home).map_err(|_| LOCAL)?;
        let name = pipe_name::for_home(dir.as_handle()).map_err(|_| LOCAL)?;
        let user = User::current().map_err(|_| LOCAL)?;
        let waiting = instance(&name, &user, true).map_err(|_| LOCAL)?;
        user.verify(waiting.as_handle(), SE_KERNEL_OBJECT)
            .map_err(|_| LOCAL)?;
        Ok(Self {
            _home: dir,
            name,
            user,
            waiting,
        })
    }

    /// Accept one local connection and prepare the next listener before releasing it.
    pub(in crate::spoke_service) async fn accept(&mut self) -> Outcome<Option<Stream>> {
        self.waiting.connect().await.map_err(|_| LOCAL)?;
        let waiting = instance(&self.name, &self.user, false).map_err(|_| LOCAL)?;
        Ok(Some(std::mem::replace(&mut self.waiting, waiting)))
    }
}

fn instance(name: &str, user: &User, first: bool) -> io::Result<Stream> {
    let mut attrs = user.attributes();
    // SAFETY: The security attributes and their backing descriptor remain live
    // until the synchronous CreateNamedPipeW call returns.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .max_instances(CALLS + 2)
            .create_with_security_attributes_raw(name, (&raw mut attrs).cast())
    }
}

/// Identify the client from its connected pipe token before dispatching its frame.
///
/// Windows associates the token with the last read. No await or application
/// work can run on the temporarily impersonating thread.
pub(in crate::spoke_service) fn authenticate(stream: &Stream) -> io::Result<()> {
    let owner = User::current()?;
    // SAFETY: The pipe is live and the reversion guard is installed immediately.
    if unsafe { ImpersonateNamedPipeClient(stream.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _revert = Revert;
    let mut token = null_mut();
    // SAFETY: The output pointer is valid. Open the token under the process
    // identity so an identification-level client can be queried.
    if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The successful call transferred ownership of a fresh token handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    owner.verify_token(token.as_handle())
}

struct Revert;

impl Drop for Revert {
    fn drop(&mut self) {
        // SAFETY: This guard is scoped to the impersonating thread and does not
        // cross an await. Terminate if it is unsafe to run as the process again.
        if unsafe { RevertToSelf() } == 0 {
            std::process::abort();
        }
    }
}

/// Read the optional owner-only numeric loopback proxy setting.
pub(in crate::spoke_service) fn read_socks(home: &Path) -> Outcome<Option<Vec<u8>>> {
    read_optional(home, "spoke-socks", 128).map_err(|_| LOCAL)
}

/// Read the optional owner-only bounded JSON configuration.
pub(in crate::spoke_service) fn read_config(home: &Path) -> Outcome<Option<Vec<u8>>> {
    read_optional(home, "config.json", 64 * 1024).map_err(|_| LOCAL)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows_store::{ensure_directory, replace};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::windows::named_pipe::ClientOptions;
    use tokio::time::timeout;
    use windows_sys::Win32::Storage::FileSystem::{SECURITY_ANONYMOUS, SECURITY_IDENTIFICATION};

    #[tokio::test]
    async fn exclusive_local_pipe_requires_an_identifiable_current_user() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("spoke-home");
        ensure_directory(&home).unwrap();
        let mut listener = Listener::bind(&home).unwrap();
        assert!(Listener::bind(&home).is_err());
        timeout(std::time::Duration::from_secs(5), async {
            for (flags, allowed) in [(SECURITY_ANONYMOUS, false), (SECURITY_IDENTIFICATION, true)] {
                let mut client = ClientOptions::new()
                    .security_qos_flags(flags)
                    .open(&listener.name)
                    .unwrap();
                let mut server = listener.accept().await.unwrap().unwrap();
                client.write_all(b"status\n").await.unwrap();
                let mut frame = [0; 7];
                server.read_exact(&mut frame).await.unwrap();
                assert_eq!(&frame, b"status\n");
                assert_eq!(authenticate(&server).is_ok(), allowed);
                assert!(thread_has_no_token());
                let _ = server.disconnect();
            }
        })
        .await
        .unwrap();
    }

    fn thread_has_no_token() -> bool {
        use windows_sys::Win32::Foundation::ERROR_NO_TOKEN;
        let mut token = null_mut();
        // SAFETY: This queries the current thread using valid output storage.
        if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } == 0 {
            return io::Error::last_os_error().raw_os_error() == Some(ERROR_NO_TOKEN as i32);
        }
        // SAFETY: Opening the token succeeded and returned an owned handle.
        drop(unsafe { OwnedHandle::from_raw_handle(token) });
        false
    }

    #[test]
    fn private_socks_setting_is_bounded_and_loopback_only() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("spoke-home");
        ensure_directory(&home).unwrap();
        assert_eq!(super::super::socks(&home).unwrap().port(), 9050);
        for (input, port) in [
            ("localhost:9050", None),
            ("192.0.2.1:9050", None),
            ("127.0.0.1:0", None),
            ("127.0.0.1:1\n127.0.0.1:2", None),
            ("127.0.0.1:19050\n", Some(19050)),
        ] {
            replace(&home, "spoke-socks", input.as_bytes()).unwrap();
            assert_eq!(super::super::socks(&home).ok().map(|s| s.port()), port);
        }
        replace(&home, "spoke-socks", &[b'1'; 129]).unwrap();
        assert!(super::super::socks(&home).is_err());
    }
}
