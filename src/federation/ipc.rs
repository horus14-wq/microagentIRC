//! Supervision and bounded framing for the private networking child.

use crate::daemon::Dispatch;
use serde_json::Value;
use std::{path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    time,
};

#[cfg(windows)]
mod windows;
#[cfg(not(windows))]
use tokio::process::{ChildStdin, ChildStdout};
#[cfg(windows)]
use windows::{ChildStdin, ChildStdout, connected_pipes, spawn};

const MAX_LINE: usize = 24_576;

/// Explicit operator endpoint and optional child networking configuration.
#[derive(Clone)]
#[cfg_attr(
    not(any(unix, windows)),
    allow(dead_code, reason = "no operator socket on this platform")
)]
pub(crate) struct Options {
    pub admin_socket: PathBuf,
    pub admin_credential: PathBuf,
    pub network: Option<Network>,
}

/// Fixed startup arguments passed to the supervised networking process.
#[derive(Clone)]
pub(crate) struct Network {
    executable: PathBuf,
    profile: PathBuf,
    listen: String,
    socks: String,
    paths: Option<PathBuf>,
}

impl Options {
    /// Parse explicit pairs without accepting unknown, repeated, or partial options.
    pub(crate) fn parse(args: &[String]) -> Result<Self, String> {
        let mut values = std::collections::BTreeMap::new();
        for chunk in args.chunks(2) {
            if chunk.len() != 2
                || !matches!(
                    chunk[0].as_str(),
                    "--admin-socket"
                        | "--admin-credential-file"
                        | "--net-executable"
                        | "--net-profile"
                        | "--net-listen"
                        | "--net-socks"
                        | "--net-paths"
                )
                || chunk[1].is_empty()
                || values
                    .insert(chunk[0].as_str(), chunk[1].as_str())
                    .is_some()
            {
                return Err("invalid maircd options".into());
            }
        }
        let get = |name| {
            values
                .get(name)
                .copied()
                .ok_or_else(|| "incomplete maircd options".to_string())
        };
        let admin_socket = PathBuf::from(get("--admin-socket")?);
        let admin_credential = PathBuf::from(get("--admin-credential-file")?);
        if !admin_socket.is_absolute() || !admin_credential.is_absolute() {
            return Err("maircd paths must be absolute".into());
        }
        let network = if values.keys().any(|key| key.starts_with("--net-")) {
            let executable = PathBuf::from(get("--net-executable")?);
            let profile = PathBuf::from(get("--net-profile")?);
            let paths = values.get("--net-paths").map(PathBuf::from);
            if !executable.is_absolute()
                || !profile.is_absolute()
                || paths.as_ref().is_some_and(|path| !path.is_absolute())
            {
                return Err("maircd paths must be absolute".into());
            }
            Some(Network {
                executable,
                profile,
                listen: get("--net-listen")?.into(),
                socks: get("--net-socks")?.into(),
                paths,
            })
        } else {
            None
        };
        Ok(Self {
            admin_socket,
            admin_credential,
            network,
        })
    }
}

/// Restart a failed child with capped backoff until daemon shutdown.
pub(crate) async fn supervise(config: Network, dispatch: Dispatch) {
    let mut delay = Duration::from_secs(1);
    loop {
        if dispatch.stop.is_cancelled() {
            break;
        }
        let _ = session(&config, &dispatch).await;
        tokio::select! { _ = dispatch.stop.cancelled() => break, _ = time::sleep(delay) => {} }
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

// Transfer the private endpoints with the child into each queued job.
// A frame already read into memory may outlive the process that sent it.
struct Channel {
    child: Child,
    input: BufReader<ChildStdout>,
    output: ChildStdin,
}

impl Channel {
    fn connected(&mut self, _has_event: bool) -> bool {
        let status = self.child.try_wait();
        #[cfg(windows)]
        if !_has_event {
            // An idle timer may interrupt a pending blocking read. There
            // is no inbound frame to authorize on these ticks. Querying
            // that same synchronous handle would stall the hub owner.
            return matches!(status, Ok(None));
        }
        #[cfg(any(unix, windows))]
        {
            connected_pipes(status, self.input.get_ref(), &self.output)
        }
        #[cfg(not(any(unix, windows)))]
        {
            matches!(status, Ok(None))
        }
    }
}

#[cfg(unix)]
fn connected_pipes(
    status: std::io::Result<Option<std::process::ExitStatus>>,
    input: &impl std::os::fd::AsFd,
    output: &impl std::os::fd::AsFd,
) -> bool {
    use std::os::fd::AsRawFd;
    if !matches!(status, Ok(None)) {
        return false;
    }
    // Darwin registers no pipe filter for an empty event mask. Request the
    // direction we use on each end, then ignore ordinary readiness. A pipe
    // can be readable and hung up at the same time when a frame is queued.
    let mut fds = [
        (input.as_fd(), libc::POLLIN),
        (output.as_fd(), libc::POLLOUT),
    ]
    .map(|(fd, events)| libc::pollfd {
        fd: fd.as_raw_fd(),
        events,
        revents: 0,
    });
    // SAFETY: both descriptors remain borrowed during this zero-timeout
    // poll, and the array has exactly two writable pollfd entries.
    let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, 0) };
    ready >= 0
        && fds
            .iter()
            .all(|fd| fd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) == 0)
}

#[cfg(not(windows))]
fn spawn(mut command: Command) -> Result<Channel, ()> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| ())?;
    let input = child.stdout.take().ok_or(())?;
    let output = child.stdin.take().ok_or(())?;
    Ok(Channel {
        child,
        input: BufReader::new(input),
        output,
    })
}

async fn session(config: &Network, dispatch: &Dispatch) -> Result<(), ()> {
    let mut command = Command::new(&config.executable);
    command
        .arg("hub")
        .arg(&config.profile)
        .arg(&config.listen)
        .arg(&config.socks)
        .env_clear()
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(file) = &config.paths {
        command.arg("--paths").arg(file);
    }
    let mut channel = spawn(command)?;
    let mut tick = time::interval(Duration::from_secs(1));
    let mut pending = Vec::new();
    let mut partial_since = None;
    dispatch
        .call(|server| server.federation.reset())
        .await
        .ok_or(())?;
    loop {
        let event = tokio::select! {
            _ = dispatch.stop.cancelled() => break,
            _ = tick.tick() => None,
            _ = dispatch.federation_changed.notified() => None,
            line = bounded_line(&mut channel.input, &mut pending) => Some(line?),
        };
        let queued = time::Instant::now();
        let first_byte = partial_since.unwrap_or(queued);
        if queued.saturating_duration_since(first_byte) >= Duration::from_secs(5) {
            return Err(());
        }
        partial_since = (!pending.is_empty()).then_some(first_byte);
        let (live, messages) = dispatch
            .call(move |server| {
                if !channel.connected(event.is_some()) {
                    return Err(());
                }
                // Compute the age inside the serialized owner. This includes
                // time blocked in the child, the pipe and the dispatch queue.
                let event =
                    event.and_then(|value| at_admission(value, super::attempt_clock::now_ms));
                let managed = event
                    .as_ref()
                    .and_then(|event| server.spoke_managed_event(event));
                let result = if let Some(reply) = managed {
                    server
                        .federation
                        .poll(&mut server.hub, None)
                        .map(|mut messages| {
                            messages.insert(0, reply);
                            messages
                        })
                } else {
                    server.federation.poll(&mut server.hub, event)
                };
                if server.federation.committed() && result.is_ok() {
                    server.wake();
                }
                result.map(|messages| (channel, messages)).map_err(|_| ())
            })
            .await
            .ok_or(())??;
        channel = live;
        for message in messages {
            let mut bytes = serde_json::to_vec(&message).map_err(|_| ())?;
            if bytes.len() + 1 > MAX_LINE {
                return Err(());
            }
            bytes.push(b'\n');
            time::timeout(Duration::from_secs(5), async {
                channel.output.write_all(&bytes).await?;
                // Finish any background write within the same deadline
                // before querying the Windows pipe on the next frame.
                channel.output.flush().await
            })
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        }
    }
    let _ = channel.child.kill().await;
    let _ = channel.child.wait().await;
    Ok(())
}

fn at_admission(mut event: Value, now_ms: impl FnOnce() -> Option<u64>) -> Option<Value> {
    if event["op"] == "incoming" {
        let age = now_ms()?.checked_sub(event["started_ms"].as_u64()?)?;
        // Ignore any age supplied by a helper. The owner derives it from the
        // same-boot clock sampled before negotiation, never the peer payload.
        event["age_ms"] = Value::from(age);
    }
    Some(event)
}

async fn bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    bytes: &mut Vec<u8>,
) -> Result<Value, ()> {
    loop {
        let available = reader.fill_buf().await.map_err(|_| ())?;
        if available.is_empty() {
            return Err(());
        }
        let take = available
            .iter()
            .position(|b| *b == b'\n')
            .map_or(available.len(), |i| i + 1);
        if bytes.len() + take > MAX_LINE {
            return Err(());
        }
        bytes.extend_from_slice(&available[..take]);
        let end = available[take - 1] == b'\n';
        reader.consume(take);
        if end {
            let result = serde_json::from_slice(bytes).map_err(|_| ());
            bytes.clear();
            return result;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncWriteExt, BufReader};

    #[cfg(any(unix, windows))]
    #[test]
    fn queued_frame_loses_authority_after_child_exit_or_either_pipe_closes() {
        use std::io::{Read, Write, pipe};
        for (close_sender, buffered) in [(true, true), (false, true), (true, false), (false, false)]
        {
            let (mut input, mut sender) = pipe().unwrap();
            let (receiver, output) = pipe().unwrap();
            const FRAME: &[u8] = b"{\"op\":\"ready\"}\n";
            sender.write_all(FRAME).unwrap();
            let mut queued = [0; FRAME.len()];
            input.read_exact(&mut queued).unwrap();
            assert_eq!(&queued, FRAME);
            // Additional buffered bytes must not disguise a hangup.
            if buffered {
                sender.write_all(FRAME).unwrap();
            }
            assert!(
                connected_pipes(Ok(None), &input, &output),
                "live pipes, buffered={buffered}"
            );
            // An inherited pipe can remain connected after child exit.
            assert!(!connected_pipes(
                Ok(Some(std::process::ExitStatus::default())),
                &input,
                &output
            ));
            assert!(!connected_pipes(
                Err(std::io::Error::other("unknown status")),
                &input,
                &output
            ));
            if close_sender {
                drop(sender);
            } else {
                drop(receiver);
            }
            assert!(
                !connected_pipes(Ok(None), &input, &output),
                "close_sender={close_sender}, buffered={buffered}"
            );
        }
    }

    #[test]
    fn lease_charges_pipe_and_dispatch_wait_and_rejects_missing_or_future_starts() {
        use serde_json::json;
        let fixture: Value =
            serde_json::from_str(include_str!("../../testdata/vectors/federation/ipc.json"))
                .unwrap();
        let mut incoming = fixture["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["op"] == "incoming")
            .unwrap()
            .clone();
        assert_eq!(incoming["started_ms"], 700);
        incoming["age_ms"] = json!(0);
        for elapsed in [0, 29_999, 30_000, 45_000] {
            let admitted = at_admission(incoming.clone(), || Some(700 + elapsed)).unwrap();
            assert_eq!(admitted["age_ms"], elapsed);
        }
        assert!(at_admission(incoming.clone(), || Some(699)).is_none());
        assert!(at_admission(incoming, || None).is_none());
        assert!(at_admission(json!({"op":"incoming","age_ms":0}), || Some(700)).is_none());
        let unrelated = json!({"op":"ready"});
        assert_eq!(at_admission(unrelated.clone(), || None), Some(unrelated));
    }

    #[cfg(unix)]
    #[test]
    fn options_reject_partial_network_and_duplicate_or_relative_paths() {
        let strings = |v: &[&str]| v.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        let base = [
            "--admin-socket",
            "/tmp/a",
            "--admin-credential-file",
            "/tmp/b",
        ];
        assert!(Options::parse(&strings(&base)).is_ok());
        let mut network = strings(&base);
        network.extend(strings(&[
            "--net-executable",
            "/tmp/net",
            "--net-profile",
            "/tmp/profile",
            "--net-listen",
            "127.0.0.1:0",
            "--net-socks",
            "127.0.0.1:9050",
        ]));
        assert!(
            Options::parse(&network)
                .unwrap()
                .network
                .unwrap()
                .paths
                .is_none()
        );
        network.extend(strings(&["--net-paths", "relative"]));
        assert!(Options::parse(&network).is_err());
        *network.last_mut().unwrap() = "/tmp/profile/paths.json".into();
        assert_eq!(
            Options::parse(&network).unwrap().network.unwrap().paths,
            Some(PathBuf::from("/tmp/profile/paths.json"))
        );
        network.extend(strings(&["--net-paths", "/tmp/other"]));
        assert!(Options::parse(&network).is_err());
        assert!(
            Options::parse(&strings(&[
                "--admin-socket",
                "a",
                "--admin-credential-file",
                "/tmp/b"
            ]))
            .is_err()
        );
        assert!(
            Options::parse(&strings(&[
                "--admin-socket",
                "/tmp/a",
                "--admin-credential-file",
                "/tmp/b",
                "--net-executable",
                "/tmp/net"
            ]))
            .is_err()
        );
        assert!(
            Options::parse(&strings(&[
                "--admin-socket",
                "/tmp/a",
                "--admin-socket",
                "/tmp/b",
                "--admin-credential-file",
                "/tmp/c"
            ]))
            .is_err()
        );
    }

    #[tokio::test]
    async fn private_framing_accepts_shared_event_vectors_and_rejects_truncated_eof() {
        let fixture: Value =
            serde_json::from_str(include_str!("../../testdata/vectors/federation/ipc.json"))
                .unwrap();
        assert_eq!(fixture["maxLine"], MAX_LINE);
        for event in fixture["events"].as_array().unwrap() {
            let frame = format!("{event}\n");
            let mut bytes = frame.as_bytes();
            assert_eq!(
                bounded_line(&mut bytes, &mut Vec::new()).await.unwrap(),
                *event
            );
            let mut truncated = frame.trim_end().as_bytes();
            assert!(bounded_line(&mut truncated, &mut Vec::new()).await.is_err());
        }
    }

    #[tokio::test]
    async fn partial_frame_survives_cancel_and_oversize_is_rejected() {
        let (mut writer, reader) = tokio::io::duplex(MAX_LINE + 32);
        let mut reader = BufReader::new(reader);
        let mut pending = Vec::new();
        writer.write_all(b"{\"op\":").await.unwrap();
        tokio::select! {
            _ = bounded_line(&mut reader, &mut pending) => panic!("partial frame accepted"),
            _ = tokio::task::yield_now() => {},
        }
        writer.write_all(b"\"ready\"}\n").await.unwrap();
        assert_eq!(
            bounded_line(&mut reader, &mut pending).await.unwrap()["op"],
            "ready"
        );
        writer.write_all(&vec![b'x'; MAX_LINE + 1]).await.unwrap();
        assert!(bounded_line(&mut reader, &mut pending).await.is_err());
    }
}
