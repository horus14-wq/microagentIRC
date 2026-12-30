//! Local spoke supervisor. The socket server and hook path stay available while
//! the dedicated connection to the selected hub reconnects through Tor.

use std::path::Path;

#[cfg(any(unix, windows))]
mod cache;
#[cfg(any(unix, windows))]
mod link;
#[cfg(any(unix, windows))]
mod local;
#[cfg(any(unix, windows))]
mod routing;

/// Serve one private home on the current thread. All jobs belong to the
/// supervisor's local task set and are cancelled when the supervisor exits.
#[cfg(any(unix, windows))]
pub(crate) fn run(home: &Path) -> Result<(), &'static str> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime unavailable")?;
    tokio::task::LocalSet::new().block_on(&runtime, local::serve(home))
}

/// Refuse startup without a reviewed private IPC backend.
#[cfg(not(any(unix, windows)))]
pub(crate) fn run(_home: &Path) -> Result<(), &'static str> {
    Err("spoke service requires Unix")
}

#[cfg(any(unix, windows))]
use {
    crate::{
        buffer::{Buffer, Key},
        spoke_transport::Client,
    },
    serde_json::{Value, json},
    std::{
        cell::RefCell,
        collections::HashMap,
        rc::Rc,
        time::{Duration, Instant},
    },
    tokio::sync::{Mutex, Notify},
};

#[cfg(any(unix, windows))]
const HUB: &str = "hub unavailable";
#[cfg(any(unix, windows))]
const LOCAL: &str = "spoke service unavailable";
#[cfg(any(unix, windows))]
const FRAME: usize = 16384;

#[cfg(any(unix, windows))]
type Shared = Rc<RefCell<State>>;
#[cfg(any(unix, windows))]
type Outcome<T> = Result<T, &'static str>;

#[cfg(any(unix, windows))]
struct State {
    hub: String,
    tor: bool,
    status: &'static str,
    client: Option<Client>,
    epoch: u64,
    lease: Duration,
    buffer_ms: u64,
    stop: Rc<Notify>,
    refresh: Rc<Notify>,
    buffer: Buffer,
    seats: HashMap<String, cache::Seat>,
    gates: HashMap<String, Rc<Mutex<()>>>,
}

#[cfg(any(unix, windows))]
impl State {
    fn new(hub: String) -> Shared {
        Rc::new(RefCell::new(Self {
            hub,
            tor: false,
            status: HUB,
            client: None,
            epoch: 0,
            lease: Duration::ZERO,
            buffer_ms: 30000,
            stop: Rc::new(Notify::new()),
            refresh: Rc::new(Notify::new()),
            buffer: Buffer::default(),
            seats: HashMap::new(),
            gates: HashMap::new(),
        }))
    }

    fn reset(&mut self, error: &'static str) {
        self.status = error;
        self.client = None;
        self.epoch = self.epoch.wrapping_add(1);
        if matches!(error, "revoked" | "incompatible") {
            self.buffer.invalidate_hub(&self.hub);
            self.seats.clear();
            self.stop.notify_one();
        }
    }

    fn gate(&mut self, seat: &str) -> Outcome<Rc<Mutex<()>>> {
        self.gates
            .retain(|k, g| self.seats.contains_key(k) || Rc::strong_count(g) > 1);
        if !self.gates.contains_key(seat) && self.gates.len() >= 64 {
            return Err(LOCAL);
        }
        Ok(self.gates.entry(seat.into()).or_default().clone())
    }
}
