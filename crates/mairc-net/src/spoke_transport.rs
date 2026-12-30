//! One ordered, correlated request stream per authenticated machine connection.
//! Agent seats, grant checks and routing belong to maircd, outside this transport.

#[cfg(any(unix, windows, test))]
use std::collections::HashSet;
use std::future::poll_fn;
#[cfg(any(unix, windows, test))]
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use libp2p_core::muxing::StreamMuxerExt;
use libp2p_yamux::Stream;
use serde_json::Value;
#[cfg(any(unix, windows, test))]
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;
#[cfg(any(unix, windows, test))]
use tokio::time::{Instant, timeout_at};

use crate::transport::{Connection, Role, drive};

const VERSIONS: &[&str] = &["/mairc/spoke/1"];
const MAX: usize = 16384;
#[cfg(any(unix, windows, test))]
const CAP: usize = 16;
const LIMIT: Duration = Duration::from_secs(30);
const IDLE: Duration = Duration::from_secs(120);
const FAILED: &str = "spoke unavailable";
const BAD: &str = "invalid spoke frame";
#[cfg(any(unix, windows, test))]
const BUSY: &str = "spoke busy";
type Result<T> = std::result::Result<T, &'static str>;

fn encode(body: &Value) -> Result<Vec<u8>> {
    if !body.is_object() {
        return Err(BAD);
    }
    let bytes = serde_json::to_vec(body).map_err(|_| BAD)?;
    if bytes.len() > MAX {
        return Err(BAD);
    }
    Ok(bytes)
}

async fn write(stream: &mut (impl AsyncWrite + Unpin), id: u64, bytes: &[u8]) -> Result<()> {
    stream
        .write_all(&id.to_be_bytes())
        .await
        .map_err(|_| FAILED)?;
    stream
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .await
        .map_err(|_| FAILED)?;
    stream.write_all(bytes).await.map_err(|_| FAILED)?;
    stream.flush().await.map_err(|_| FAILED)
}

async fn read(stream: &mut (impl AsyncRead + Unpin), expected: u64) -> Result<Value> {
    let mut id = [0; 8];
    let mut len = [0; 4];
    stream.read_exact(&mut id).await.map_err(|_| FAILED)?;
    stream.read_exact(&mut len).await.map_err(|_| FAILED)?;
    let len = u32::from_be_bytes(len) as usize;
    if u64::from_be_bytes(id) != expected || !(2..=MAX).contains(&len) {
        return Err(BAD);
    }
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes).await.map_err(|_| FAILED)?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| BAD)?;
    // Compact JSON can grow on re-encoding numbers. Bound the IPC form too.
    encode(&value)?;
    Ok(value)
}

async fn open(connection: &mut Connection, role: Role) -> Result<Stream> {
    let mut stream = poll_fn(|cx| match role {
        Role::Dial => connection.poll_outbound_unpin(cx),
        Role::Accept => connection.poll_inbound_unpin(cx),
    })
    .await
    .map_err(|_| FAILED)?;
    drive(connection, crate::dm::select(&mut stream, role, VERSIONS)).await?;
    Ok(stream)
}

fn activate(body: &Value) -> bool {
    body.get("op").and_then(Value::as_str) == Some("activate")
}

/// Serve an already pinned machine. The caller drops this future on revocation.
/// Activation and every subsequent request require a new controller decision.
pub(crate) async fn serve<F, Fut>(mut connection: Connection, handler: F) -> Result<()>
where
    F: FnMut(Value) -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    let mut stream = timeout(LIMIT, open(&mut connection, Role::Accept))
        .await
        .map_err(|_| FAILED)??;
    drive(&mut connection, handle(&mut stream, handler)).await?;
    timeout(LIMIT, connection.close())
        .await
        .map_err(|_| FAILED)?
        .map_err(|_| FAILED)
}

async fn handle<S, F, Fut>(stream: &mut S, mut handler: F) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnMut(Value) -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    let mut id = 1;
    loop {
        let request = timeout(if id == 1 { LIMIT } else { IDLE }, read(stream, id))
            .await
            .map_err(|_| FAILED)??;
        if activate(&request) != (id == 1) {
            return Err(BAD);
        }
        let active = timeout(LIMIT, async {
            let response = handler(request).await?;
            write(stream, id, &encode(&response)?).await?;
            Ok::<_, &'static str>(response.get("ok") == Some(&Value::Bool(true)))
        })
        .await
        .map_err(|_| FAILED)??;
        if id == 1 && !active {
            timeout(LIMIT, stream.close())
                .await
                .map_err(|_| FAILED)?
                .map_err(|_| FAILED)?;
            return Ok(());
        }
        id = id.checked_add(1).ok_or(FAILED)?;
    }
}

#[cfg(any(unix, windows, test))]
type Sessions = Arc<Mutex<HashSet<String>>>;

#[cfg(any(unix, windows, test))]
struct Slot {
    session: String,
    sessions: Sessions,
}

#[cfg(any(unix, windows, test))]
impl Drop for Slot {
    fn drop(&mut self) {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.remove(&self.session);
        }
    }
}

#[cfg(any(unix, windows, test))]
struct Request {
    slot: Slot,
    deadline: Instant,
    bytes: Vec<u8>,
    activation: bool,
    reply: oneshot::Sender<Result<(std::time::Instant, Value)>>,
}

/// Handle for a single pinned hub. Clones share capacity and FIFO ordering.
#[cfg(any(unix, windows, test))]
#[derive(Clone)]
pub(crate) struct Client {
    sessions: Sessions,
    queue: mpsc::Sender<Request>,
}

#[cfg(any(unix, windows, test))]
impl Client {
    /// Submit one bounded operation. The local session key enforces fair admission
    /// only. The authenticated application session still belongs in the body.
    pub(crate) async fn call(&self, session: &str, body: Value) -> Result<Value> {
        self.call_with_start(session, body)
            .await
            .map(|(_, reply)| reply)
    }

    /// Return the instant before network I/O with the response. Waiting behind
    /// other seats counts against the call deadline but cannot age a new offer.
    pub(crate) async fn call_with_start(
        &self,
        session: &str,
        body: Value,
    ) -> Result<(std::time::Instant, Value)> {
        if session.is_empty() || session.len() > 256 {
            return Err(BAD);
        }
        let deadline = Instant::now() + LIMIT;
        let bytes = encode(&body)?;
        {
            let mut sessions = self.sessions.lock().map_err(|_| FAILED)?;
            if sessions.len() >= CAP || !sessions.insert(session.to_owned()) {
                return Err(BUSY);
            }
        }
        let (reply, rx) = oneshot::channel();
        let request = Request {
            slot: Slot {
                sessions: self.sessions.clone(),
                session: session.into(),
            },
            deadline,
            bytes,
            activation: activate(&body),
            reply,
        };
        self.queue.try_send(request).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => BUSY,
            mpsc::error::TrySendError::Closed(_) => FAILED,
        })?;
        timeout_at(deadline, rx)
            .await
            .map_err(|_| FAILED)?
            .map_err(|_| FAILED)?
    }
}

/// Bind a queue to one authenticated connection. Run the returned worker while
/// the client is in use. The first call must activate this machine. On failure
/// discard the handle and explicitly reconnect without replaying queued calls.
#[cfg(any(unix, windows, test))]
pub(crate) fn connect(
    mut connection: Connection,
) -> (Client, impl Future<Output = Result<()>> + 'static) {
    let (queue, mut rx) = mpsc::channel::<Request>(CAP);
    let client = Client {
        sessions: Sessions::default(),
        queue,
    };
    let worker = async move {
        let Some(first) = timeout(LIMIT, rx.recv()).await.map_err(|_| FAILED)? else {
            return Ok(());
        };
        let mut stream = match timeout_at(first.deadline, open(&mut connection, Role::Dial))
            .await
            .map_err(|_| FAILED)?
        {
            Ok(stream) => stream,
            Err(error) => {
                let _ = first.reply.send(Err(error));
                return Err(error);
            }
        };
        drive(&mut connection, dispatch(&mut stream, first, &mut rx)).await
    };
    (client, worker)
}

#[cfg(any(unix, windows, test))]
async fn dispatch<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    mut request: Request,
    rx: &mut mpsc::Receiver<Request>,
) -> Result<()> {
    let mut id = 1;
    loop {
        if request.activation != (id == 1) {
            drop(request.slot);
            let _ = request.reply.send(Err(BAD));
            if id == 1 {
                return Err(BAD);
            }
        } else if !request.reply.is_closed() && Instant::now() < request.deadline {
            let started = Instant::now().into_std();
            let result = timeout_at(request.deadline, async {
                write(stream, id, &request.bytes).await?;
                read(stream, id).await
            })
            .await
            .map_err(|_| FAILED)??;
            let rejected = id == 1 && result.get("ok") != Some(&Value::Bool(true));
            drop(request.slot);
            let _ = request.reply.send(Ok((started, result)));
            if rejected {
                return Err(FAILED);
            }
            id = id.checked_add(1).ok_or(FAILED)?;
        } else {
            drop(request.slot);
            if id == 1 {
                return Err(FAILED);
            }
        }
        let Some(next) = timeout(IDLE, rx.recv()).await.map_err(|_| FAILED)? else {
            return Ok(());
        };
        request = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio_util::compat::TokioAsyncReadCompatExt;

    #[tokio::test(start_paused = true)]
    async fn partial_frame_deadline_never_activates() {
        let (mut peer, server) = tokio::io::duplex(128);
        tokio::io::AsyncWriteExt::write_all(&mut peer, &[0; 5])
            .await
            .unwrap();
        let start = Instant::now();
        let result = handle(&mut server.compat(), |_| async {
            panic!("premature activation")
        })
        .await;
        assert_eq!(result, Err(FAILED));
        assert_eq!(start.elapsed(), LIMIT);
    }

    #[tokio::test]
    async fn wrong_correlation_non_objects_and_oversized_frames_fail_closed() {
        let mut bytes = Vec::new();
        write(&mut bytes, 2, b"{}").await.unwrap();
        assert_eq!(read(&mut bytes.as_slice(), 1).await, Err(BAD));
        bytes.clear();
        write(&mut bytes, 1, b"[]").await.unwrap();
        assert_eq!(read(&mut bytes.as_slice(), 1).await, Err(BAD));
        bytes.truncate(8);
        bytes.extend_from_slice(&((MAX + 1) as u32).to_be_bytes());
        assert_eq!(read(&mut bytes.as_slice(), 1).await, Err(BAD));
        assert_eq!(encode(&json!({"x":"x".repeat(MAX)})), Err(BAD));
    }

    #[tokio::test]
    async fn activation_must_be_first_and_successful() {
        for op in ["read", "activate"] {
            let (client, server) = tokio::io::duplex(512);
            let mut client = client.compat();
            write(&mut client, 1, &encode(&json!({"op":op})).unwrap())
                .await
                .unwrap();
            let result = handle(&mut server.compat(), |body| async move {
                assert!(activate(&body));
                Ok(json!({"ok":false}))
            })
            .await;
            if op == "read" {
                assert_eq!(result, Err(BAD));
            } else {
                result.unwrap();
                assert_eq!(read(&mut client, 1).await.unwrap(), json!({"ok":false}));
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn offer_age_excludes_queue_wait_but_includes_network_delay() {
        let (queue, mut rx) = mpsc::channel(CAP);
        let client = Client {
            queue,
            sessions: Sessions::default(),
        };
        let (stream, remote) = tokio::io::duplex(512);
        let start = Instant::now();
        let activation = client.call("grant", json!({"op":"activate"}));
        let mut activation = std::pin::pin!(activation);
        // Enqueue activation first. Advance the test clock while the next
        // seat waits for its turn and again after its request is on the wire.
        poll_fn(|cx| {
            assert!(activation.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        let first = rx.recv().await.unwrap();
        let mut stream = stream.compat();
        let mut remote = remote.compat();
        let mut worker = std::pin::pin!(dispatch(&mut stream, first, &mut rx));
        let calls = async {
            let pending = client.call_with_start("seat", json!({"op":"prefetch"}));
            let (active, reply) = tokio::join!(activation, pending);
            active.unwrap();
            reply.unwrap()
        };
        let server = async {
            assert_eq!(read(&mut remote, 1).await.unwrap()["op"], "activate");
            tokio::time::advance(Duration::from_secs(3)).await;
            write(&mut remote, 1, br#"{"ok":true}"#).await.unwrap();
            assert_eq!(read(&mut remote, 2).await.unwrap()["op"], "prefetch");
            tokio::time::advance(Duration::from_millis(250)).await;
            write(&mut remote, 2, br#"{"ok":true}"#).await.unwrap();
        };
        let ((sent, reply), ()) = tokio::select! {
            result = &mut worker => panic!("unexpected worker exit: {result:?}"),
            result = async { tokio::join!(biased; calls, server) } => result,
        };
        assert_eq!(reply["ok"], true);
        assert_eq!(
            sent.duration_since(start.into_std()),
            Duration::from_secs(3)
        );
        assert_eq!(
            Instant::now().into_std().duration_since(sent),
            Duration::from_millis(250)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn per_session_admission_and_total_queue_are_bounded() {
        let (queue, _rx) = mpsc::channel(CAP);
        let client = Client {
            queue,
            sessions: Sessions::default(),
        };
        let mut pending = Vec::new();
        for i in 0..CAP {
            let name = i.to_string();
            let handle = client.clone();
            let mut call = Box::pin(async move { handle.call(&name, json!({})).await });
            poll_fn(|cx| {
                assert!(call.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            pending.push(call);
            assert_eq!(client.call(&i.to_string(), json!({})).await, Err(BUSY));
        }
        assert_eq!(client.call("overflow", json!({})).await, Err(BUSY));
        for task in pending {
            assert_eq!(task.await, Err(FAILED));
        }
    }
}
