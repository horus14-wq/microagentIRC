//! Optional, operator-only public listing helper. No daemon or pairing interface.

#[path = "discovery/listing.rs"]
mod listing;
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

const USAGE: &str = "mairc-discovery [--service-key] fingerprint | preview GRANT | publish DIR GRANT APPROVAL | withdraw DIR GRANT APPROVAL | status DIR | find DIR QUERY --browse | inspect DIR AUTHOR\nSee docs/federation/nostr.md. Use a dedicated credential on redirected stdin or --service-key for signing. No automatic renewal.";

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
    const NAME: &str = "mairc-listing";
    const MISSING: &str = "private mairc-listing credential unavailable";
    let path = std::env::var_os("CREDENTIALS_DIRECTORY")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(MISSING)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let input = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path.join(NAME))
            .map_err(|_| MISSING)?;
        let info = input.metadata().map_err(|_| MISSING)?;
        // SAFETY: geteuid has no preconditions.
        if !info.is_file()
            || info.uid() != unsafe { libc::geteuid() }
            || info.nlink() != 1
            || info.mode() & 0o077 != 0
        {
            return Err(MISSING);
        }
        Credential::read(input)
    }
    #[cfg(windows)]
    {
        let key =
            zeroize::Zeroizing::new(windows_store::read(&path, NAME, 32).map_err(|_| MISSING)?);
        Credential::read(key.as_slice())
    }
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
    public
        .as_object_mut()
        .ok_or("invalid template")?
        .remove("sig");
    println!(
        "{}",
        json!({"event_before_signature":public,"publish_relays":grant.publish_relays,"route":grant.route,
        "renewal":"manual","approval":grant.approval()?,"warning":"Public copies may persist indefinitely. Label, contact, route and relay metadata may identify or correlate you."})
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
    store.update(|journal: &mut Journal| {
        if let Some(previous) = &journal.current
            && previous.event.id == event.id
        {
            event = previous.event.clone();
        } else {
            event.sign(&key)?;
        }
        journal.stage(&grant, event.clone(), now()?)
    })?;
    drop(key);
    let mut support = Vec::new();
    for relay in &grant.publish_relays {
        store.update(|j: &mut Journal| j.live(&event.id, now()?).map(|_| ()))?;
        support.push(grant.route.supports_expiry(relay).await);
    }
    if !grant.nip40 && support.iter().all(|v| *v) {
        return Err("all relays support NIP-40, preview a newer tagged revision");
    }
    let mut partial = false;
    for (relay, tagged) in grant.publish_relays.iter().zip(support) {
        let accepted = store.update(|j: &mut Journal| {
            let p = j.live(&event.id, now()?)?;
            Ok(p.outcomes.get(relay).is_some_and(|s| s == "accepted"))
        })?;
        let outcome = if accepted {
            "accepted"
        } else if grant.nip40 && !tagged {
            "NIP-40 unavailable"
        } else {
            match grant
                .route
                .publish(relay, &event, || {
                    store.update(|j: &mut Journal| {
                        let publication = j.live(&event.id, now()?)?;
                        publication.outcomes.insert(relay.clone(), "unknown".into());
                        Ok(())
                    })
                })
                .await
            {
                Ok(()) => "accepted",
                Err(reason) => reason,
            }
        };
        store.update(|j: &mut Journal| {
            let p = j.live(&event.id, now()?)?;
            if p.outcomes.get(relay).is_none_or(|v| v != "accepted") {
                p.outcomes.insert(relay.clone(), outcome.into());
            }
            Ok(())
        })?;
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
