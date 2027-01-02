//! Optional, operator-only public listing helper. No daemon or pairing interface.

#[path = "../credentials.rs"]
mod credentials;
#[path = "discovery/listing.rs"]
mod listing;
#[path = "../../crates/mairc-net/src/directory/public_seed.rs"]
mod public_seed;
#[path = "discovery/relay.rs"]
mod relay;
#[path = "discovery/revision.rs"]
mod revision;
#[path = "discovery/state.rs"]
mod state;
#[cfg(windows)]
#[allow(
    dead_code,
    reason = "Only the private directory and reader are used by discovery"
)]
#[path = "../../crates/mairc-net/src/windows_store.rs"]
mod windows_store;
#[path = "discovery/wire.rs"]
mod wire;

use listing::{Capability, Introduction, Listing, State};
use nostr::prelude::ToBech32;
use relay::Route;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use sha2::{Digest, Sha256};
use state::{Cache, Journal, Store};
use std::{
    io::{IsTerminal, Read},
    path::Path,
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};
use wire::{Credential, Wire};

type Result<T> = std::result::Result<T, &'static str>;

const USAGE: &str = "mairc-discovery version | [--service-key] fingerprint | preview GRANT | publish DIR GRANT APPROVAL | withdraw DIR GRANT APPROVAL | status DIR | find DIR QUERY --browse | inspect DIR AUTHOR | seed DIR AUTHOR EVENT_ID NETWORK\nSee docs/federation/nostr.md. Use a dedicated credential on redirected stdin or --service-key for signing. No automatic renewal.";

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Grant {
    author: String,
    created_at: u64,
    listing: Listing,
    publish_relays: Vec<String>,
    route: Route,
    nip40: bool,
}
impl Grant {
    fn template(&self) -> Result<Wire> {
        self.route.validate(&self.publish_relays)?;
        if self.listing.state == State::Withdrawn
            && self.listing.expires_at.checked_sub(self.created_at) != Some(86400)
        {
            return Err("withdrawal must cover 24 hours");
        }
        Wire::template(&self.author, self.created_at, &self.listing, self.nip40)
    }
    fn approval(&self) -> Result<String> {
        let data = serde_json::to_vec(&("mairc-discovery-v1", "manual", self, self.template()?.id))
            .map_err(|_| "invalid grant")?;
        Ok(hex::encode(Sha256::digest(data)))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    browse_relays: Vec<String>,
    route: Route,
    author: Option<String>,
    label: Option<String>,
    capability: Option<Capability>,
}

fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|t| t.as_secs())
        .map_err(|_| "invalid system clock")
}

fn load<T: DeserializeOwned>(path: &str) -> Result<T> {
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return Err("expected regular request file");
    }
    let mut file = std::fs::File::open(path).map_err(|_| "cannot open request")?;
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= 8192)
    {
        return Err("expected small request file");
    }
    let mut data = Vec::new();
    file.by_ref()
        .take(8193)
        .read_to_end(&mut data)
        .map_err(|_| "cannot read request")?;
    if data.len() > 8192 {
        return Err("request too large");
    }
    serde_json::from_slice(&data).map_err(|_| "invalid request")
}

/// This executable has no reason to open the daemon token, agent vault or hub database.
fn service_key() -> Result<Credential> {
    let key = credentials::service("mairc-listing")
        .map_err(|_| "private mairc-listing credential unavailable")?;
    Credential::read(key.as_slice())
}

fn credential(service: bool) -> Result<Credential> {
    if service {
        return service_key();
    }
    let input = std::io::stdin();
    if input.is_terminal() {
        return Err("redirect a dedicated listing credential");
    }
    // A credential producer that never closes its pipe must not hang the CLI.
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(Credential::read(input.lock()));
        })
        .map_err(|_| "credential reader unavailable")?;
    rx.recv_timeout(std::time::Duration::from_secs(10))
        .map_err(|_| "credential timeout")?
}

fn preview(grant: Grant) -> Result<()> {
    let mut public = json!(grant.template()?);
    let warning = if matches!(
        grant.listing.introduction,
        Some(Introduction::DirectoryV3(_))
    ) {
        "This publishes your public network ID, directory Peer ID and listening address. Anyone may try to connect. Public copies may persist indefinitely."
    } else {
        "Public copies may persist indefinitely. Label, contact, route and relay metadata may identify or correlate you."
    };
    public
        .as_object_mut()
        .ok_or("invalid template")?
        .remove("sig");
    println!(
        "{}",
        json!({"event_before_signature":public,"publish_relays":grant.publish_relays,"route":grant.route,
        "renewal":"manual","approval":grant.approval()?,"warning":warning})
    );
    Ok(())
}

async fn publish(
    dir: &str,
    grant: Grant,
    approval: &str,
    withdraw: bool,
    service: bool,
) -> Result<()> {
    if (grant.listing.state == State::Withdrawn) != withdraw || grant.approval()? != approval {
        return Err("preview and approve this operation");
    }
    publish_as(dir, grant, credential(service)?).await
}

async fn publish_as(dir: &str, grant: Grant, key: Credential) -> Result<()> {
    let mut event = grant.template()?;
    if key.author() != grant.author {
        return Err("wrong listing credential");
    }
    let mut store = Store::open(Path::new(dir), true)?;
    // Commit replacement before probing relays. Retries reuse the signed bytes.
    let pending = store.update(|journal: &mut Journal| {
        if let Some(previous) = &journal.current
            && previous.event.id == event.id
        {
            event = previous.event.clone();
        } else {
            event.sign(&key)?;
        }
        let instant = now()?;
        journal.stage(&grant, event.clone(), instant)?;
        let publication = journal.live(&event.id, instant)?;
        Ok(grant
            .publish_relays
            .iter()
            .map(|relay| !publication.accepted(relay))
            .collect::<Vec<_>>())
    })?;
    drop(key);
    let probe_all = !grant.nip40 && pending.contains(&true);
    let mut support = Vec::new();
    for (relay, pending) in grant.publish_relays.iter().zip(pending) {
        let supported = if pending || probe_all {
            store.update(|j: &mut Journal| j.live(&event.id, now()?).map(|_| ()))?;
            grant.route.supports_expiry(relay).await
        } else {
            false
        };
        support.push(supported);
    }
    if probe_all && support.iter().all(|v| *v) {
        return Err("all relays support NIP-40, preview a newer tagged revision");
    }
    let mut partial = false;
    for (relay, tagged) in grant.publish_relays.iter().zip(support) {
        let accepted = store.update(|j: &mut Journal| {
            let p = j.live(&event.id, now()?)?;
            Ok(p.accepted(relay))
        })?;
        let outcome = if accepted {
            "accepted"
        } else if grant.nip40 && !tagged {
            "NIP-40 unavailable"
        } else {
            match grant.route.publish(relay, &event, &mut store).await {
                Ok(()) => "accepted",
                Err(reason) => reason,
            }
        };
        let outcome =
            store.update(|j: &mut Journal| j.record_outcome(&event.id, relay, outcome, now()?))?;
        partial |= outcome != "accepted";
        println!("{}", json!({"relay":relay,"outcome":outcome,"id":event.id}));
    }
    if partial {
        return Err("partial coverage, check status");
    }
    Ok(())
}

fn display(
    store: &mut Store,
    query: &Query,
    seen: Option<&std::collections::BTreeSet<String>>,
) -> Result<()> {
    let instant = now()?;
    let cache = store.update(|c: &mut Cache| {
        c.prune(instant)?;
        Ok(c.authors
            .iter()
            .filter(|(author, _)| query.author.as_ref().is_none_or(|a| a == *author))
            .map(|(_, l)| (l.event.clone(), l.sources.clone()))
            .collect::<Vec<_>>())
    })?;
    let mut count = 0;
    for (event, sources) in cache {
        let listing = event.verify(instant)?;
        if listing.state != State::Active
            || listing.expires_at <= now()?
            || query.label.as_ref().is_some_and(|s| {
                !listing
                    .label
                    .as_ref()
                    .is_some_and(|v| v.eq_ignore_ascii_case(s))
            })
            || query
                .capability
                .as_ref()
                .is_some_and(|c| !listing.capabilities.as_ref().is_some_and(|v| v.contains(c)))
        {
            continue;
        }
        let npub = match &listing.introduction {
            Some(Introduction::PublicKey(key)) => wire::public_key(key)?.to_bech32().ok(),
            _ => None,
        };
        println!(
            "{}",
            json!({"unverified_lead":event.pubkey,"id":event.id,"age_seconds":instant-event.created_at,"sources":sources,"listing":listing,"contact_npub":npub,
            "cached_only":seen.is_none_or(|ids|!ids.contains(&event.id))})
        );
        count += 1;
    }
    println!("{}", json!({"leads":count,"offline":seen.is_none()}));
    Ok(())
}

async fn find(dir: &str, query: Query) -> Result<()> {
    query.route.validate(&query.browse_relays)?;
    if let Some(author) = &query.author {
        wire::public_key(author)?;
    }
    let mut store = Store::open(Path::new(dir), false)?;
    let mut seen = std::collections::BTreeSet::new();
    let mut partial = false;
    for relay in &query.browse_relays {
        let mut events = Vec::new();
        let mut status = query
            .route
            .query(relay, query.author.as_deref(), &mut events)
            .await;
        store.update(|cache: &mut Cache| {
            let time = now()?;
            cache.prune(time)?;
            for event in events {
                let id = event.id.clone();
                if cache.merge(event, relay, time).is_err() {
                    status = Err("partial");
                } else {
                    seen.insert(id);
                }
            }
            Ok(())
        })?;
        partial |= status.is_err();
        println!(
            "{}",
            json!({"relay":relay,"coverage":status.err().unwrap_or("complete")})
        );
    }
    display(&mut store, &query, Some(&seen))?;
    if partial {
        return Err("incomplete relay results");
    }
    Ok(())
}

/// Export just the selected revision, never a relay-supplied substitute.
/// Rechecking the signature here protects against a changed on-disk cache.
fn seed(
    dir: &Path,
    author: &str,
    id: &str,
    network: &str,
    instant: u64,
) -> Result<public_seed::Approved> {
    wire::public_key(author)?;
    let event = Store::open(dir, false)?
        .update(|cache: &mut Cache| {
            cache.prune(instant)?;
            Ok(cache.authors.get(author).map(|lead| lead.event.clone()))
        })?
        .ok_or("no current listing for this author")?;
    if event.pubkey != author || event.id != id {
        return Err("inspect the latest listing before choosing a seed");
    }
    let listing = event.verify(instant)?;
    let Some(Introduction::DirectoryV3(seed)) = listing.introduction else {
        return Err("listing has no public directory seed");
    };
    if listing.state != State::Active || listing.expires_at <= instant || seed.network != network {
        return Err("no current seed for this network");
    }
    Ok(public_seed::Approved {
        seed,
        expires_at: listing.expires_at,
    })
}

async fn run(args: &[String]) -> Result<()> {
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    let (service, args) = match args.as_slice() {
        ["--service-key", rest @ ..]
            if matches!(
                rest.first(),
                Some(&("fingerprint" | "publish" | "withdraw"))
            ) =>
        {
            (true, rest)
        }
        other => (false, other),
    };
    match args {
        ["fingerprint"] => println!("{}", credential(service)?.author()),
        ["preview", path] => preview(load(path)?)?,
        [op @ ("publish" | "withdraw"), dir, path, approval] => {
            publish(dir, load(path)?, approval, *op == "withdraw", service).await?
        }
        ["status", dir] => {
            let report = Store::open(Path::new(dir), true)?.update(|journal: &mut Journal| {
                let p = journal.current.as_ref().ok_or("no publication")?;
                Ok(json!({
                    "id":p.event.id,
                    "author":p.grant.author,
                    "state":p.grant.listing.state,
                    "expires_at":p.grant.listing.expires_at,
                    "expired":p.grant.listing.expires_at<=now()?,
                    "outcomes":p.outcomes,
                    "previous_withdrawal":journal.last_withdrawal
                }))
            })?;
            println!("{report}");
        }
        ["find", dir, query, "--browse"] => find(dir, load(query)?).await?,
        ["seed", dir, author, id, network] => {
            let selected = seed(Path::new(dir), author, id, network, now()?)?;
            if now()? >= selected.expires_at {
                return Err("directory seed expired");
            }
            println!("{}", json!(selected));
        }
        ["inspect", dir, author] => {
            wire::public_key(author)?;
            display(
                &mut Store::open(Path::new(dir), false)?,
                &Query {
                    browse_relays: vec![],
                    route: Route::Direct,
                    author: Some(author.to_string()),
                    label: None,
                    capability: None,
                },
                None,
            )?;
        }
        ["version"] => println!("{}", env!("CARGO_PKG_VERSION")),
        ["--help"] => println!("{USAGE}"),
        _ => return Err(USAGE),
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let Some(args) = std::env::args_os()
        .skip(1)
        .take(6)
        .map(|s| s.into_string().ok())
        .collect::<Option<Vec<_>>>()
    else {
        eprintln!("mairc-discovery: expected UTF-8 arguments");
        return ExitCode::FAILURE;
    };
    match run(&args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mairc-discovery: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[path = "discovery/tests.rs"]
mod tests;
