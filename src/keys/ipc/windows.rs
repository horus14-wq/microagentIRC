//! Local named pipes with separate namespaces for vault owners and attached agents.
//!
//! Verify the server token on connect and the client token after each frame.
//! Identification-level impersonation never crosses an asynchronous boundary.

#[path = "../../spoke/pipe_name.rs"]
mod pipe_name;

use super::{Fault, Path, Result};
use crate::windows_store::{User, open_directory};
use std::{
    fs::File,
    io,
    os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::null_mut,
    time::Duration,
};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::{
    Foundation::ERROR_PIPE_BUSY,
    Security::{Authorization::SE_KERNEL_OBJECT, RevertToSelf, TOKEN_QUERY},
    Storage::FileSystem::SECURITY_IDENTIFICATION,
    System::{
        Pipes::ImpersonateNamedPipeClient,
        Threading::{GetCurrentThread, OpenThreadToken},
    },
};

pub(super) type Client = NamedPipeClient;
pub(super) type Server = NamedPipeServer;

fn name(dir: &File, owner: bool) -> Result<String> {
    let pipe = pipe_name::for_home(dir.as_handle()).map_err(|_| Fault::Denied)?;
    Ok(pipe.replace(
        "mairc-spoke-1-",
        if owner {
            "mairc-key-owner-1-"
        } else {
            "mairc-key-agent-1-"
        },
    ))
}

/// Authenticate the server before sending a frame, allowing brief pipe contention.
pub(super) async fn connect(home: &Path, owner: bool) -> Result<Client> {
    let dir = open_directory(home).map_err(|_| Fault::Denied)?;
    let name = name(&dir, owner)?;
    let mut options = ClientOptions::new();
    options.security_qos_flags(SECURITY_IDENTIFICATION);
    let mut delays = [5, 10, 20].into_iter();
    loop {
        match options.open(&name) {
            Ok(stream) => {
                crate::spoke::windows::authenticate(&stream).map_err(|_| Fault::Denied)?;
                return Ok(stream);
            }
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                let delay = delays.next().ok_or(Fault::Offline)?;
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                return Err(Fault::Denied);
            }
            Err(_) => return Err(Fault::Offline),
        }
    }
}

/// A private local pipe with a standing instance for the next client.
pub(super) struct Listener {
    _home: File,
    name: String,
    user: User,
    next: Server,
}

fn instance(name: &str, user: &User, first: bool) -> io::Result<Server> {
    let mut attrs = user.attributes();
    // SAFETY: The private descriptor outlives this synchronous create call.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .max_instances(130)
            .create_with_security_attributes_raw(name, (&raw mut attrs).cast())
    }
}

impl Listener {
    /// Create the appropriate owner or agent endpoint as the first pipe instance.
    pub fn bind(home: &Path, owner: bool) -> Result<Self> {
        let dir = open_directory(home).map_err(|_| Fault::Denied)?;
        let name = name(&dir, owner)?;
        let user = User::current().map_err(|_| Fault::Denied)?;
        let next = instance(&name, &user, true).map_err(|_| Fault::Locked)?;
        user.verify(next.as_handle(), SE_KERNEL_OBJECT)
            .map_err(|_| Fault::Denied)?;
        Ok(Self {
            _home: dir,
            name,
            user,
            next,
        })
    }

    /// Accept a connection and immediately queue the next listening instance.
    pub async fn accept(&mut self) -> Result<Server> {
        self.next.connect().await.map_err(|_| Fault::Offline)?;
        let next = instance(&self.name, &self.user, false).map_err(|_| Fault::Offline)?;
        Ok(std::mem::replace(&mut self.next, next))
    }
}

struct Revert;
impl Drop for Revert {
    fn drop(&mut self) {
        // SAFETY: Entered immediately after impersonating on this thread.
        if unsafe { RevertToSelf() } == 0 {
            std::process::abort();
        }
    }
}

/// Check the token associated with the client's last frame before acting on it.
pub(super) fn authenticate(stream: &Server) -> Result<()> {
    let owner = User::current().map_err(|_| Fault::Denied)?;
    // SAFETY: This handle refers to a connected local pipe whose request we just read.
    if unsafe { ImpersonateNamedPipeClient(stream.as_raw_handle()) } == 0 {
        return Err(Fault::Denied);
    }
    let _guard = Revert;
    let mut token = null_mut();
    // SAFETY: The output pointer is writable. Query the token under the process identity.
    if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } == 0 {
        return Err(Fault::Denied);
    }
    // SAFETY: OpenThreadToken succeeded and transferred ownership of the handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    owner
        .verify_token(token.as_handle())
        .map_err(|_| Fault::Denied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn key_pipe_authenticates_frames_and_keeps_owner_endpoint_separate() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("private-key-profile");
        crate::windows_store::ensure_directory(&home).unwrap();
        let mut listener = Listener::bind(&home, false).unwrap();
        assert!(matches!(Listener::bind(&home, false), Err(Fault::Locked)));
        assert!(matches!(connect(&home, true).await, Err(Fault::Offline)));

        for byte in [3, 4] {
            let mut client = connect(&home, false).await.unwrap();
            let mut server = listener.accept().await.unwrap();
            client.write_u8(byte).await.unwrap();
            assert_eq!(server.read_u8().await.unwrap(), byte);
            authenticate(&server).unwrap();
        }
    }
}
