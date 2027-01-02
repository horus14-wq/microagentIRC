//! Opt-in dynamic Kademlia directory. Only a separate operator process can join.

mod auth;
mod config;
mod endpoint;
mod maintenance;
mod record;
mod routing;
mod rpc;
mod search;
mod store;
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::io::BufRead;
use std::path::Path;
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};
use libp2p_identity::{Keypair, PeerId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio::time::{Instant, MissedTickBehavior, timeout};

use super::{INVALID, UNAVAILABLE, store::now_ms};
use auth::{Advert, Issue, Result, check};
use config::Config;
use maintenance::{Maintenance, Trigger};
use record::{Contact, Record};
use routing::Table;
use store::Store;

const CONFIG_LIMIT: usize = 32 * 1024;
const LINE_LIMIT: usize = 2048;
const INBOUND: usize = 16;
const MAX_ID: u64 = (1 << 53) - 1;

/// Issue one time-bounded private grant from an offline authority profile.
pub(crate) fn grant(profile: &Path, input: impl BufRead) -> Result<String> {
    let mut frame = Vec::new();
    std::io::Read::take(input, LINE_LIMIT as u64 + 1)
        .read_until(b'\n', &mut frame)
        .map_err(|_| INVALID)?;
    check(frame.len() <= LINE_LIMIT && frame.last() == Some(&b'\n'))?;
    let request: Issue = config::parse(&frame)?;
    let member = request.issue(&crate::identity::load(profile)?, now_ms()?)?;
    serde_json::to_string(&member).map_err(|_| INVALID)
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Status {
        id: u64,
    },
    Refresh {
        id: u64,
    },
    Publish {
        id: u64,
        contact: Contact,
        lifetime_secs: u64,
    },
    Lookup {
        id: u64,
        peer_id: PeerId,
    },
}

struct Node {
    key: Keypair,
    config: Config,
    routes: RefCell<Table>,
    store: RefCell<Store>,
    clock: Cell<(u64, Instant)>,
    maintenance: Mutex<Maintenance>,
}

impl Node {
    fn new(profile: &Path, key: Keypair, config: Config) -> Result<Self> {
        let local = config.local.peer_id;
        let routes = Table::new(local, config.scope.access);
        let store = Store::open(profile, &config.scope, local)?;
        Ok(Self {
            key,
            config,
            routes: RefCell::new(routes),
            store: RefCell::new(store),
            clock: Cell::new((now_ms()?, Instant::now())),
            maintenance: Mutex::default(),
        })
    }

    fn local(&self) -> PeerId {
        self.config.local.peer_id
    }

    // Clock rollback cannot extend a grant or a record during this process.
    fn now(&self) -> Result<u64> {
        let (base, start) = self.clock.get();
        let estimate =
            base.saturating_add(start.elapsed().as_millis().try_into().unwrap_or(u64::MAX));
        let wall = now_ms()?;
        if wall > estimate {
            self.clock.set((wall, Instant::now()));
        }
        let now = wall.max(estimate);
        if now >= self.config.local.deadline() {
            return Err("directory membership expired");
        }
        Ok(now)
    }

    fn advert(&self, now: u64) -> Result<Advert> {
        self.config
            .scope
            .advertise(&self.key, &self.config.local, now)
    }

    async fn command(&self, cmd: Command) -> Result<Value> {
        let id = match &cmd {
            Command::Status { id }
            | Command::Refresh { id }
            | Command::Publish { id, .. }
            | Command::Lookup { id, .. } => *id,
        };
        check((1..=MAX_ID).contains(&id))?;
        let now = self.now()?;
        let mut reply = match cmd {
            Command::Status { .. } => {
                self.store.borrow_mut().sweep(now);
                self.routes.borrow_mut().prune(now);
                json!({"status":"ok","routes":self.routes.borrow().len(),
                    "records":self.store.borrow().len(),"listening":self.config.bind.is_some()})
            }
            Command::Refresh { .. } => self.refresh(Trigger::Operator).await?,
            Command::Lookup { peer_id, .. } => self.lookup(peer_id).await?,
            Command::Publish {
                contact,
                lifetime_secs,
                ..
            } => {
                let record = Record::issue(
                    &self.config.scope,
                    &self.config.local,
                    &self.key,
                    contact,
                    lifetime_secs,
                    now,
                )?;
                self.publish(record).await?
            }
        };
        reply["id"] = json!(id);
        Ok(reply)
    }

    async fn serve_io(
        &self,
        input: &mut (impl AsyncBufRead + Unpin),
        output: &mut (impl AsyncWrite + Unpin),
        listener: Option<TcpListener>,
    ) -> Result<()> {
        let mut inbound = FuturesUnordered::new();
        let mut pending = FuturesUnordered::new();
        let mut background = FuturesUnordered::new();
        let mut interval = tokio::time::interval(maintenance::PERIOD);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut sweep = tokio::time::interval(Duration::from_secs(1));
        sweep.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut budget = 64;
        write(
            output,
            json!({"status":"ready","scope":self.config.scope.id,"peer_id":self.local()}),
        )
        .await?;
        let incoming = async || match &listener {
            Some(l) => l.accept().await,
            None => std::future::pending().await,
        };
        loop {
            let next = line(input, LINE_LIMIT);
            tokio::pin!(next);
            loop {
                self.store.borrow().healthy()?;
                self.now()?;
                tokio::select! {
                    frame=&mut next,if pending.is_empty()=>{
                        let Some(frame)=frame? else {return Ok(())};
                        pending.push(self.command(config::parse(&frame)?));
                        break;
                    }
                    result=pending.select_next_some(), if !pending.is_empty()=>{
                        let value=result?;
                        self.now()?;
                        write(output,value).await?;
                    }
                    result=incoming(), if inbound.len()<INBOUND && budget>0=>{
                        match result {
                            Ok((socket,address))=>{budget-=1;inbound.push(self.serve(socket,address));}
                            Err(error) if error.kind()==std::io::ErrorKind::ConnectionAborted=>{}
                            Err(_)=>return Err(UNAVAILABLE),
                        }
                    }
                    _=inbound.select_next_some(),if !inbound.is_empty()=>{}
                    _=interval.tick(), if background.is_empty()=>background.push(self.refresh(Trigger::Timer)),
                    result=background.select_next_some(),if !background.is_empty()=>{result?;}
                    _=sweep.tick()=>{
                        budget=64;
                        let now=self.now()?;
                        self.routes.borrow_mut().prune(now);
                        self.store.borrow_mut().sweep(now);
                    }
                }
            }
        }
    }
}

async fn write(output: &mut (impl AsyncWrite + Unpin), value: Value) -> Result<()> {
    let mut bytes = auth::encode(&value)?;
    bytes.push(b'\n');
    timeout(Duration::from_secs(5), async {
        output.write_all(&bytes).await?;
        output.flush().await
    })
    .await
    .map_err(|_| UNAVAILABLE)?
    .map_err(|_| UNAVAILABLE)
}

async fn line(input: &mut (impl AsyncBufRead + Unpin), limit: usize) -> Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    input
        .take(limit as u64 + 1)
        .read_until(b'\n', &mut bytes)
        .await
        .map_err(|_| INVALID)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    check(bytes.len() <= limit && bytes.last() == Some(&b'\n'))?;
    Ok(Some(bytes))
}

/// Run a separately configured server or outbound-only client until EOF.
pub(crate) async fn run(profile: &Path) -> Result<()> {
    let mut input = BufReader::new(tokio::io::stdin());
    let frame = line(&mut input, CONFIG_LIMIT).await?.ok_or(INVALID)?;
    let key = crate::identity::load(profile)?;
    let config = Config::parse(&frame, key.public().to_peer_id(), now_ms()?)?;
    let node = Node::new(profile, key, config)?;
    let listener = match node.config.bind {
        Some(address) => Some(TcpListener::bind(address).await.map_err(|_| UNAVAILABLE)?),
        None => None,
    };
    node.serve_io(&mut input, &mut tokio::io::stdout(), listener)
        .await
}
