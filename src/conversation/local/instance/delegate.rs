//! Explicit SDK delegation over a local, same-user channel. A dedicated shim
//! grants only descendants of its launching process the selected operations.
//! A freshly attached owner invalidates every previous local capability.

use super::platform;
use crate::{
    config,
    conversation::{client::Route, local},
    identity::process::{self, Lifetime, Process},
    keys::Credential,
    shim::protected,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    task::JoinHandle,
    time::timeout,
};

const MAX: usize = 65536;
const LIMIT: Duration = Duration::from_secs(18);
const UNAVAILABLE: &str = "protected SDK delegation unavailable";

#[derive(Clone, Copy)]
struct Grant {
    read: bool,
    send: bool,
}

impl Grant {
    fn parse(value: &str) -> Option<Self> {
        let (read, send) = match value {
            "read" => (true, false),
            "send" => (false, true),
            "read,send" | "send,read" => (true, true),
            _ => return None,
        };
        Some(Self { read, send })
    }
}

struct Profile {
    home: PathBuf,
    namespace: String,
    image: PathBuf,
}

impl Profile {
    fn current() -> Option<Self> {
        if !protected::required() || std::env::var_os("MAIRC_CONVERSATION_ID").is_none() {
            return None;
        }
        let selection = local::Selection::resolve_installed(None, None)?;
        let home = platform::private_home(&config::resolve_paths().ok()?.home)?;
        let epoch = platform::epoch()?;
        let namespace = format!(
            "mairc/sdk/1/{epoch}/{home:?}/{}/{}",
            selection.family, selection.binding
        );
        Some(Self {
            home,
            namespace,
            image: process::process(std::process::id())?.image,
        })
    }

    fn endpoint(&self, owner: Lifetime) -> String {
        hex::encode(Sha256::digest(format!(
            "{}/{}/{}",
            self.namespace, owner.pid, owner.born
        )))
    }

    async fn connect(&self) -> Option<platform::Client> {
        let me = process::process(std::process::id())?;
        for owner in ancestors(me) {
            let Some(client) = platform::connect(&self.home, &self.endpoint(owner)).await else {
                continue;
            };
            let pid = platform::server_pid(&client)?;
            let server = process::process(pid)?;
            if server.image == self.image
                && server.parent == owner.pid
                && server.lifetime.born >= owner.born
                && process::live(owner)
                && process::live(server.lifetime)
            {
                return Some(client);
            }
            return None;
        }
        None
    }
}

fn ancestors(mut child: Process) -> Vec<Lifetime> {
    let mut chain = Vec::new();
    for _ in 0..6 {
        if child.parent <= 1 {
            break;
        }
        let Some(parent) = process::process(child.parent) else {
            break;
        };
        if parent.lifetime.born > child.lifetime.born {
            break;
        }
        chain.push(parent.lifetime);
        child = parent;
    }
    chain
}

async fn read(stream: &mut (impl AsyncRead + Unpin)) -> Option<Value> {
    let len = stream.read_u32().await.ok()? as usize;
    if !(1..=MAX).contains(&len) {
        return None;
    }
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

async fn write(stream: &mut (impl AsyncWrite + Unpin), value: &Value) -> Option<()> {
    let raw = serde_json::to_vec(value).ok()?;
    if raw.len() > MAX {
        return None;
    }
    stream.write_u32(raw.len() as u32).await.ok()?;
    stream.write_all(&raw).await.ok()?;
    stream.flush().await.ok()
}

struct Owner {
    route: Route,
    key: Arc<Credential>,
    hub: String,
    grant: Grant,
    ticket: String,
}

impl Owner {
    async fn rpc(
        &self,
        request: &Value,
    ) -> Result<(String, Value, Option<protected::Delivery>), &'static str> {
        let name = request["name"].as_str().ok_or(UNAVAILABLE)?;
        let args = request
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let object = args.as_object().ok_or(UNAVAILABLE)?;
        match name {
            "irc_name" if object.is_empty() => {
                let options = self
                    .route
                    .call(json!({"op":"protected","request":{"action":"options"}}))
                    .await?;
                let owner = options["name"].as_str().ok_or(UNAVAILABLE)?;
                Ok((format!("you are {owner}"), json!({"name":owner}), None))
            }
            "irc_who" if self.grant.read && object.keys().all(|k| k == "prefix") => {
                let prefix = args.get("prefix").cloned().unwrap_or_else(|| json!(""));
                let result = self
                    .route
                    .call(json!({"op":"protected","request":{"action":"who","prefix":prefix}}))
                    .await?;
                Ok((
                    result["text"].as_str().ok_or(UNAVAILABLE)?.into(),
                    result["fields"].clone(),
                    None,
                ))
            }
            "irc_send" if self.grant.send => {
                let meta = request["_meta"].get("mairc/message").cloned();
                let fields =
                    protected::send(&self.route, self.key.clone(), self.hub.clone(), args, meta)
                        .await?;
                Ok(("sent".into(), fields, None))
            }
            "irc_read"
                if self.grant.read && object.keys().all(|k| matches!(k.as_str(), "n" | "skip")) =>
            {
                let req = json!({"action":"read","n":args["n"].as_i64().unwrap_or(0),"skip":args["skip"].as_i64().unwrap_or(0)});
                let delivery = protected::receive(&self.route, self.key.clone(), req).await?;
                let text = if delivery.lines.is_empty() {
                    "nothing new".into()
                } else {
                    delivery.lines.join("\n")
                };
                Ok((text, json!({"lines":delivery.lines}), Some(delivery)))
            }
            _ => Err(UNAVAILABLE),
        }
    }

    async fn handle(&self, stream: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> Option<()> {
        let request = read(stream).await?;
        let key = self.key.clone();
        if request["v"] != 1
            || !tokio::task::spawn_blocking(move || key.is_live())
                .await
                .ok()?
        {
            return None;
        }
        if request["op"] == "open" {
            write(stream, &json!({"ticket":self.ticket})).await?;
            #[cfg(windows)]
            wait_for_client_close(stream).await;
            return Some(());
        }
        if request["op"] != "call" || request["ticket"] != self.ticket {
            return None;
        }
        let (reply, delivery) = match self.rpc(&request["params"]).await {
            Ok((text, fields, delivery)) => (
                json!({"content":[{"type":"text","text":text}],"structuredContent":fields}),
                delivery,
            ),
            Err(error) => (
                json!({"content":[{"type":"text","text":error}],"isError":true}),
                None,
            ),
        };
        write(stream, &reply).await?;
        // The delegate acknowledges only after writing the full JSON result.
        if stream.read_u8().await.ok()? != 1 {
            return None;
        }
        if let Some(delivery) = delivery {
            delivery.confirm(&self.route, self.key.clone()).await.ok()?;
        }
        stream.write_u8(1).await.ok()?;
        #[cfg(windows)]
        wait_for_client_close(stream).await;
        Some(())
    }
}

#[cfg(windows)]
async fn wait_for_client_close(stream: &mut (impl AsyncRead + Unpin)) {
    // The next accept disconnects this named-pipe instance and discards
    // unread bytes. The client closes after consuming the reply or receipt.
    let _ = stream.read_u8().await;
}

/// Keep the capability local and revoke it with the managed owner task.
pub(crate) fn serve(route: Route, key: Arc<Credential>, hub: String) -> Option<JoinHandle<()>> {
    let grant = Grant::parse(&std::env::var("MAIRC_DELEGATE").ok()?)?;
    let profile = Profile::current()?;
    let me = process::process(std::process::id())?;
    let parent = *ancestors(me).first()?;
    let mut listener = platform::Listener::bind(&profile.home, &profile.endpoint(parent))?;
    let owner = Owner {
        route,
        key,
        hub,
        grant,
        ticket: hex::encode(rand::random::<[u8; 32]>()),
    };
    Some(tokio::spawn(async move {
        while let Some(mut stream) = listener.accept().await {
            if !process::live(parent) {
                break;
            }
            let Some(pid) = platform::client_pid(&stream) else {
                continue;
            };
            let Some(client) = process::process(pid) else {
                continue;
            };
            let lifetime = client.lifetime;
            if client.image != profile.image
                || !ancestors(client).contains(&parent)
                || !process::live(lifetime)
            {
                continue;
            }
            let _ = timeout(LIMIT, owner.handle(&mut stream)).await;
        }
    }))
}

async fn rpc(
    profile: &Profile,
    ticket: &mut Option<String>,
    request: &Value,
) -> Option<(Value, Option<platform::Client>)> {
    let mut stream = profile.connect().await?;
    match request["method"].as_str()? {
        "initialize" if ticket.is_none() => {
            write(&mut stream, &json!({"v":1,"op":"open"})).await?;
            *ticket = Some(read(&mut stream).await?["ticket"].as_str()?.into());
            Some((
                json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},
                "_meta":{"mairc/protected":1},
                "serverInfo":{"name":"mairc-delegate","version":crate::VERSION},
                "instructions":crate::mcp::INSTRUCTIONS}),
                None,
            ))
        }
        "tools/call" if ticket.is_some() => {
            write(
                &mut stream,
                &json!({"v":1,"op":"call","ticket":ticket,"params":request["params"]}),
            )
            .await?;
            Some((read(&mut stream).await?, Some(stream)))
        }
        _ => None,
    }
}

/// A bounded, private stdio adapter. There is no direct HTTP or legacy fallback.
pub(crate) async fn run() -> i32 {
    let Some(profile) = Profile::current() else {
        return 2;
    };
    let mut reader = BufReader::new(tokio::io::stdin());
    let mut out = tokio::io::stdout();
    let mut ticket = None;
    loop {
        let mut raw = Vec::new();
        match (&mut reader)
            .take(MAX as u64 + 1)
            .read_until(b'\n', &mut raw)
            .await
        {
            Ok(0) => return 0,
            Ok(n) if n <= MAX && crate::mcp::json::valid_call(&raw) => {}
            _ => return 2,
        }
        let Ok(req) = serde_json::from_slice::<Value>(&raw) else {
            return 2;
        };
        let Some(id) = req.get("id") else { continue };
        let (response, stream) = match timeout(LIMIT, rpc(&profile, &mut ticket, &req)).await {
            Ok(Some((result, stream))) => {
                (json!({"jsonrpc":"2.0","id":id,"result":result}), stream)
            }
            _ => (
                json!({"jsonrpc":"2.0","id":id,"error":{"code":-32001,"message":UNAVAILABLE}}),
                None,
            ),
        };
        let mut bytes = response.to_string().into_bytes();
        bytes.push(b'\n');
        if out.write_all(&bytes).await.is_err() || out.flush().await.is_err() {
            return 1;
        }
        if let Some(mut stream) = stream {
            let _ = timeout(LIMIT, async {
                stream.write_u8(1).await?;
                stream.read_u8().await
            })
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_delegation_is_narrow() {
        assert!(Grant::parse("read").unwrap().read);
        assert!(!Grant::parse("read").unwrap().send);
        assert!(!Grant::parse("send").unwrap().read);
        for invalid in ["", "all", "read,rotate", "read,read", "read, send"] {
            assert!(Grant::parse(invalid).is_none());
        }
    }
}
