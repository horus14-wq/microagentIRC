//! Separate publisher journal and untrusted discovery cache. No daemon storage.

use super::{Grant, Result, listing::State, revision, wire::Wire};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

/// Single versioned snapshot with serialized updates across processes.
pub(super) struct Store(Connection);

impl Store {
    /// Only operate inside an explicit operator-controlled directory.
    pub(super) fn open(dir: &Path, publisher: bool) -> Result<Self> {
        let meta = dir
            .symlink_metadata()
            .map_err(|_| "missing discovery directory")?;
        if !meta.is_dir() {
            return Err("expected a private directory");
        }
        #[cfg(windows)]
        let _private = crate::windows_store::open_directory(dir)
            .map_err(|_| "expected owner-only directory")?;
        let other = if publisher {
            "browser-v1.sqlite"
        } else {
            "publisher-v1.sqlite"
        };
        for name in [other, "mairc.db", "vault.v1", "token", "mairc-listing"] {
            if !matches!(dir.join(name).symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
            {
                return Err("use a separate discovery directory");
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // SAFETY: geteuid takes no arguments and has no failure case.
            if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
                return Err("expected owner-only directory");
            }
        }
        let path = dir.join(if publisher {
            "publisher-v1.sqlite"
        } else {
            "browser-v1.sqlite"
        });
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| "cannot open discovery store")?;
        db.execute_batch(
            "PRAGMA trusted_schema=OFF;
             PRAGMA synchronous=FULL;
             PRAGMA busy_timeout=500;
             CREATE TABLE IF NOT EXISTS snapshot(
                id INTEGER PRIMARY KEY CHECK(id=1), body TEXT NOT NULL
             );
             INSERT OR IGNORE INTO snapshot VALUES(1,'{}');",
        )
        .map_err(|_| "cannot initialize discovery store")?;
        Ok(Self(db))
    }

    /// Persist before exposing a result or starting a new relay attempt.
    pub(super) fn update<T: Serialize + DeserializeOwned, R>(
        &mut self,
        change: impl FnOnce(&mut T) -> Result<R>,
    ) -> Result<R> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| "store busy")?;
        let raw: String = tx
            .query_row(
                "SELECT body FROM snapshot WHERE id=1 AND length(CAST(body AS BLOB))<=8388608",
                [],
                |r| r.get(0),
            )
            .map_err(|_| "invalid discovery store")?;
        let mut data = serde_json::from_str(&raw).map_err(|_| "invalid discovery snapshot")?;
        let result = change(&mut data)?;
        let next = serde_json::to_string(&data).map_err(|_| "snapshot failed")?;
        if next.len() > 8388608 {
            return Err("discovery store full");
        }
        if next != raw {
            tx.execute("UPDATE snapshot SET body=?1 WHERE id=1", [next])
                .map_err(|_| "snapshot failed")?;
        }
        tx.commit().map_err(|_| "snapshot failed")?;
        Ok(result)
    }
}

/// Exact grant and event. Only this revision may be retried.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Publication {
    /// Approved fields and relay route for this revision.
    pub(super) grant: Grant,
    /// Signed event retained verbatim across attempts.
    pub(super) event: Wire,
    /// Latest submission result per selected relay.
    pub(super) outcomes: BTreeMap<String, String>,
}

impl Publication {
    /// Whether this exact revision got a matching positive OK from the relay.
    pub(super) fn accepted(&self, relay: &str) -> bool {
        self.outcomes
            .get(relay)
            .is_some_and(|outcome| outcome == "accepted")
    }
}

/// One dedicated publisher per directory.
#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct Journal {
    /// Only this revision can be submitted.
    pub(super) current: Option<Publication>,
    /// Most recently superseded withdrawal outcomes.
    pub(super) last_withdrawal: Option<BTreeMap<String, String>>,
    /// Latest possible active expiry per relay across superseded revisions.
    /// A missing map indicates a journal written before this fence existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outstanding: Option<BTreeMap<String, u64>>,
}

impl Journal {
    fn outstanding(&mut self) -> &mut BTreeMap<String, u64> {
        self.outstanding.get_or_insert_with(|| {
            let Some(old) = &self.current else {
                return BTreeMap::new();
            };
            // Older snapshots know the current set but not which earlier
            // revision each relay stored. Start with its maximum replay window.
            old.grant
                .publish_relays
                .iter()
                .filter(|relay| old.grant.listing.state != State::Withdrawn || !old.accepted(relay))
                .map(|relay| (relay.clone(), old.event.created_at.saturating_add(86400)))
                .collect()
        })
    }

    /// Separate a retry from a fresh revision, enforcing the removal barrier.
    pub(super) fn stage(&mut self, grant: &Grant, event: Wire, now: u64) -> Result<()> {
        if event.verify(now)? != grant.listing
            || grant.listing.expires_at <= now
            || event.id != grant.template()?.id
        {
            return Err("expired or mismatched grant");
        }
        if let Some(old) = &self.current {
            if old.grant.author != grant.author {
                return Err("different listing identity");
            }
            if old.event.id == event.id {
                if old.grant != *grant {
                    return Err("changed retry grant");
                }
                return Ok(());
            }
            if old.event.created_at >= grant.created_at {
                return Err("need a newer revision");
            }
        }
        let outstanding = self.outstanding();
        if outstanding
            .iter()
            .any(|(relay, expiry)| *expiry > now && !grant.publish_relays.contains(relay))
        {
            return Err("withdraw on previous relays first or wait for expiry");
        }
        outstanding.retain(|_, expiry| *expiry > now);
        if grant.listing.state == State::Active {
            // Stage every approved destination before I/O. A crash or lost
            // reply must never shorten a potentially visible listing's life.
            for relay in &grant.publish_relays {
                let expiry = outstanding.entry(relay.clone()).or_default();
                *expiry = (*expiry).max(grant.listing.expires_at);
            }
        }
        if let Some(old) = &self.current
            && old.grant.listing.state == State::Withdrawn
        {
            self.last_withdrawal = Some(old.outcomes.clone());
        }
        let outcomes = grant
            .publish_relays
            .iter()
            .map(|r| (r.clone(), "pending".into()))
            .collect();
        self.current = Some(Publication {
            grant: grant.clone(),
            event,
            outcomes,
        });
        Ok(())
    }

    /// Check the persisted fence at delivery, also after network stalls.
    pub(super) fn live(&mut self, id: &str, now: u64) -> Result<&mut Publication> {
        self.current
            .as_mut()
            .filter(|p| {
                p.event.id == id && p.grant.listing.expires_at > now && p.event.created_at <= now
            })
            .ok_or("expired or superseded")
    }

    /// Record a result for the current revision without undoing an accepted OK.
    pub(super) fn record_outcome(
        &mut self,
        id: &str,
        relay: &str,
        outcome: &'static str,
        now: u64,
    ) -> Result<&'static str> {
        // Initialize older snapshots before changing the evidence used to derive the fence.
        self.outstanding();
        let publication = self.live(id, now)?;
        let previous = publication.outcomes.get_mut(relay).ok_or("invalid relay")?;
        if previous == "accepted" {
            return Ok("accepted");
        }
        *previous = outcome.into();
        if outcome == "accepted" && publication.grant.listing.state == State::Withdrawn {
            self.outstanding().remove(relay);
        }
        Ok(outcome)
    }
}

/// One newest verified event per author, including inactive records.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Lead {
    /// Signed event retained verbatim across attempts.
    pub(super) event: Wire,
    /// Reader-selected relays that supplied this event ID.
    pub(super) sources: BTreeSet<String>,
}

/// Replay window persists beyond the signed expiry when necessary.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Cache {
    #[serde(default)]
    /// Latest revision per public fingerprint.
    pub(super) authors: BTreeMap<String, Lead>,
    #[serde(default)]
    clock: u64,
}

impl Cache {
    /// Refuse clock rollback and forget only after every older listing expires.
    pub(super) fn prune(&mut self, now: u64) -> Result<()> {
        if now < self.clock {
            return Err("clock moved backwards");
        }
        self.clock = now;
        self.authors
            .retain(|_, lead| lead.event.created_at.saturating_add(86400) > now);
        Ok(())
    }
    /// Merge before display filtering. Never evict a live fence for a new author.
    pub(super) fn merge(&mut self, event: Wire, source: &str, now: u64) -> Result<()> {
        event.verify(now)?;
        let key = event.pubkey.clone();
        if let Some(old) = self.authors.get_mut(&key) {
            if old.event.id == event.id {
                if old.sources.len() < 12 {
                    old.sources.insert(source.into());
                }
                return Ok(());
            }
            if !revision::compare(order(&event)?, order(&old.event)?).is_gt() {
                return Ok(());
            }
        } else if self.authors.len() >= 512 {
            return Err("cache full");
        }
        self.authors.insert(
            key,
            Lead {
                event,
                sources: BTreeSet::from([source.into()]),
            },
        );
        Ok(())
    }
}

fn order(event: &Wire) -> Result<(u64, [u8; 32])> {
    let mut id = [0; 32];
    hex::decode_to_slice(&event.id, &mut id).map_err(|_| "invalid event id")?;
    Ok((event.created_at, id))
}
