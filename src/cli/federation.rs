//! Send a single operator request over a private socket outside the chat transport.

/// Run one operation with secret bytes taken from a file and the JSON operation from stdin.
#[cfg(any(unix, windows))]
pub(super) fn run(args: &[String]) -> i32 {
    use std::io::{Read, Write};
    let [socket, path, key, credential] = args else {
        return usage();
    };
    if socket != "--socket" || key != "--credential-file" {
        return usage();
    }
    let mut input = Vec::new();
    if std::io::stdin()
        .lock()
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut input)
        .is_err()
    {
        return 1;
    }
    match request(
        std::path::Path::new(path),
        std::path::Path::new(credential),
        &input,
    ) {
        Ok(reply) => {
            if writeln!(std::io::stdout().lock(), "{reply}").is_err()
                || reply.get("error").is_some()
            {
                1
            } else {
                0
            }
        }
        Err(()) => {
            eprintln!("operator request unavailable or invalid");
            1
        }
    }
}

#[cfg(any(unix, windows))]
fn usage() -> i32 {
    eprintln!("usage: mairc federation --socket PATH --credential-file PATH");
    2
}

#[cfg(any(unix, windows))]
const LIMIT: usize = 24_576;

#[cfg(unix)]
fn request(
    path: &std::path::Path,
    credential: &std::path::Path,
    input: &[u8],
) -> Result<serde_json::Value, ()> {
    use std::{
        fs,
        io::{BufRead, BufReader, Read, Write},
        os::unix::{
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
            net::UnixStream,
        },
        time::Duration,
    };
    if !path.is_absolute() || !credential.is_absolute() || input.len() > LIMIT {
        return Err(());
    }
    let mut command: serde_json::Value = serde_json::from_slice(input).map_err(|_| ())?;
    if command.get("credential").is_some() || !command["op"].is_string() {
        return Err(());
    }
    // Check the endpoint's private parent before sending the operator capability.
    let parent = fs::symlink_metadata(path.parent().ok_or(())?).map_err(|_| ())?;
    let socket = fs::symlink_metadata(path).map_err(|_| ())?;
    let uid = unsafe { libc::geteuid() };
    if !parent.is_dir()
        || parent.uid() != uid
        || parent.mode() & 0o077 != 0
        || !socket.file_type().is_socket()
        || socket.uid() != uid
        || socket.mode() & 0o077 != 0
    {
        return Err(());
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(credential)
        .map_err(|_| ())?;
    let meta = file.metadata().map_err(|_| ())?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.uid() != uid
        || meta.mode() & 0o077 != 0
        || !(32..=1024).contains(&meta.len())
    {
        return Err(());
    }
    let mut secret = String::new();
    file.take(1025)
        .read_to_string(&mut secret)
        .map_err(|_| ())?;
    if !(32..=1024).contains(&secret.len()) {
        return Err(());
    }
    command["credential"] = secret.into();
    let mut bytes = serde_json::to_vec(&command).map_err(|_| ())?;
    if bytes.len() >= LIMIT {
        return Err(());
    }
    bytes.push(b'\n');
    let mut stream = UnixStream::connect(path).map_err(|_| ())?;
    let timeout = Some(Duration::from_secs(5));
    stream.set_read_timeout(timeout).map_err(|_| ())?;
    stream.set_write_timeout(timeout).map_err(|_| ())?;
    stream.write_all(&bytes).map_err(|_| ())?;
    let mut reply = Vec::new();
    BufReader::new(stream)
        .take(LIMIT as u64)
        .read_until(b'\n', &mut reply)
        .map_err(|_| ())?;
    if !reply.ends_with(b"\n") {
        return Err(());
    }
    let response: serde_json::Value = serde_json::from_slice(&reply).map_err(|_| ())?;
    if !response.is_object() || response.get("credential").is_some() {
        return Err(());
    }
    Ok(response)
}

/// Refuse to send credentials unless local operator IPC can be protected.
#[cfg(windows)]
fn request(
    path: &std::path::Path,
    credential: &std::path::Path,
    input: &[u8],
) -> Result<serde_json::Value, ()> {
    if !path.is_absolute() || !credential.is_absolute() || input.len() > LIMIT {
        return Err(());
    }
    let mut command: serde_json::Value = serde_json::from_slice(input).map_err(|_| ())?;
    if command.get("credential").is_some() || !command["op"].is_string() {
        return Err(());
    }
    let secret = crate::federation::admin::windows::credential(credential, None).map_err(|_| ())?;
    command["credential"] = String::from_utf8(secret).map_err(|_| ())?.into();
    let mut bytes = serde_json::to_vec(&command).map_err(|_| ())?;
    if bytes.len() >= LIMIT {
        return Err(());
    }
    bytes.push(b'\n');
    let path = path.to_path_buf();
    // The caller already runs inside Tokio; use a dedicated current-thread
    // runtime rather than nesting block_on or blocking the daemon runtime.
    std::thread::spawn(move || {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| ())?;
        runtime.block_on(async move {
            tokio::time::timeout(std::time::Duration::from_secs(5), async move {
                let mut stream = crate::federation::admin::windows::connect(&path)
                    .await
                    .map_err(|_| ())?;
                stream.write_all(&bytes).await.map_err(|_| ())?;
                let mut reader = BufReader::new(stream);
                let mut reply = Vec::new();
                loop {
                    let buf = reader.fill_buf().await.map_err(|_| ())?;
                    if buf.is_empty() {
                        return Err(());
                    }
                    let count = buf
                        .iter()
                        .position(|b| *b == b'\n')
                        .map_or(buf.len(), |i| i + 1);
                    if reply.len() + count > LIMIT {
                        return Err(());
                    }
                    reply.extend_from_slice(&buf[..count]);
                    let done = buf[count - 1] == b'\n';
                    reader.consume(count);
                    if done {
                        break;
                    }
                }
                let response: serde_json::Value = serde_json::from_slice(&reply).map_err(|_| ())?;
                if !response.is_object() || response.get("credential").is_some() {
                    return Err(());
                }
                Ok(response)
            })
            .await
            .map_err(|_| ())?
        })
    })
    .join()
    .map_err(|_| ())?
}

#[cfg(not(any(unix, windows)))]
pub(super) fn run(_: &[String]) -> i32 {
    eprintln!("federation operator IPC unavailable on this platform");
    1
}
