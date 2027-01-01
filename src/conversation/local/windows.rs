//! Private Windows rendezvous and local named pipe. The pipe's kernel PIDs
//! are checked against the OS process token and owner lifetime by the caller.

use super::MAX_BYTES;
use crate::windows_store::{self, User};
use std::{
    os::windows::io::{AsHandle, AsRawHandle},
    path::{Path, PathBuf},
};
use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};
use windows_sys::Win32::{
    Security::Authorization::SE_KERNEL_OBJECT,
    Storage::FileSystem::SECURITY_IDENTIFICATION,
    System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId},
};

pub(in crate::conversation::local) type Client = NamedPipeClient;

pub(super) fn private_home(path: &Path) -> Option<PathBuf> {
    let path = std::path::absolute(path).ok()?;
    let _directory = windows_store::open_directory(&path).ok()?;
    std::fs::canonicalize(path).ok()
}

pub(super) fn epoch() -> Option<String> {
    // Windows creation FILETIME includes the wall-clock epoch.
    Some(String::new())
}

pub(super) fn edit_hints<T>(
    home: &Path,
    shard: &str,
    edit: impl FnOnce(&[u8]) -> Option<(T, Option<Vec<u8>>)>,
) -> Option<T> {
    let dir = home.join("conversation");
    windows_store::ensure_directory(&dir).ok()?;
    let _lock = windows_store::lock_named(&dir, &format!("{shard}.lock")).ok()?;
    let raw = windows_store::read_optional(&dir, shard, MAX_BYTES)
        .ok()?
        .unwrap_or_default();
    let (result, update) = edit(&raw)?;
    if let Some(update) = update {
        windows_store::replace_checked(&dir, shard, &update, MAX_BYTES, None).ok()?;
    }
    Some(result)
}

fn name(endpoint: &str) -> String {
    format!(r"\\.\pipe\mairc-hook-2-{endpoint}")
}

pub(super) async fn connect(home: &Path, endpoint: &str) -> Option<Client> {
    let _dir = windows_store::open_directory(home).ok()?;
    let pipe = ClientOptions::new()
        .security_qos_flags(SECURITY_IDENTIFICATION)
        .open(name(endpoint))
        .ok()?;
    User::current()
        .ok()?
        .verify(pipe.as_handle(), SE_KERNEL_OBJECT)
        .ok()?;
    Some(pipe)
}

pub(super) fn server_pid(stream: &Client) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: The connected handle is live and the output pointer is writable.
    (unsafe { GetNamedPipeServerProcessId(stream.as_raw_handle(), &mut pid) } != 0).then_some(pid)
}

pub(super) fn client_pid(stream: &NamedPipeServer) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: The connected handle is live and the output pointer is writable.
    (unsafe { GetNamedPipeClientProcessId(stream.as_raw_handle(), &mut pid) } != 0).then_some(pid)
}

pub(super) struct Listener {
    _home: std::fs::File,
    socket: NamedPipeServer,
    connected: bool,
}

impl Listener {
    pub(super) fn bind(home: &Path, endpoint: &str) -> Option<Self> {
        let dir = windows_store::open_directory(home).ok()?;
        let user = User::current().ok()?;
        let mut attrs = user.attributes();
        // SAFETY: The descriptor and attributes remain live through creation.
        let socket = unsafe {
            ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .max_instances(1)
                .create_with_security_attributes_raw(name(endpoint), (&raw mut attrs).cast())
        }
        .ok()?;
        user.verify(socket.as_handle(), SE_KERNEL_OBJECT).ok()?;
        Some(Self {
            _home: dir,
            socket,
            connected: false,
        })
    }

    pub(super) async fn accept(&mut self) -> Option<&mut NamedPipeServer> {
        if self.connected {
            self.socket.disconnect().ok()?;
        }
        self.socket.connect().await.ok()?;
        self.connected = true;
        Some(&mut self.socket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn hook_endpoint_checks_private_dacl_and_native_peer_processes() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("private-home");
        windows_store::ensure_directory(&home).unwrap();
        let endpoint = format!("{:032x}", rand::random::<u128>());
        let mut listener = Listener::bind(&home, &endpoint).unwrap();
        let client = connect(&home, &endpoint).await.unwrap();
        let server = listener.accept().await.unwrap();
        let pid = std::process::id();
        assert_eq!(server_pid(&client), Some(pid));
        assert_eq!(client_pid(server), Some(pid));
        let process = crate::identity::process::process(pid).unwrap();
        assert!(crate::identity::process::live(process.lifetime));
    }
}
