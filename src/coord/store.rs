//! Persist notices, grants and reviews through the hub's SQLite connection.
//! Release the reserved send charge when a transaction fails.

use super::types::{
    CoordError, JobNotice, NoticeCommand, NoticePage, Review, ReviewCommand, ReviewPage, go_quote,
    review_json,
};
use crate::core::Hub;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::panic::{AssertUnwindSafe, catch_unwind};

const REPLAY_MS: i64 = 86_400_000;
const RETENTION_MS: i64 = 86_400_000;
const RETRY_WINDOW_MS: i64 = 3_600_000;
const MAX_REVIEWS: i64 = 4096;
const MAX_ACTIVE_REVIEWS: i64 = 100;
const MAX_REVIEW_PROGRESS: i64 = 20;

/// Schema installed after the agent tables, replacing the retired seat trigger (`noticeSchema`).
const NOTICE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS notice_route (
 grant_hash TEXT PRIMARY KEY, owner_hash TEXT NOT NULL, issuer TEXT NOT NULL,
 origin TEXT NOT NULL DEFAULT '',
 name TEXT COLLATE NOCASE NOT NULL, job TEXT NOT NULL, deadline INTEGER NOT NULL,
 retain_until INTEGER NOT NULL, ttl_ms INTEGER NOT NULL, UNIQUE(owner_hash,job)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS notice_expiry ON notice_route(retain_until);
CREATE TABLE IF NOT EXISTS notice_update (
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 route TEXT NOT NULL REFERENCES notice_route(grant_hash) ON DELETE CASCADE,
 update_key TEXT NOT NULL, state TEXT NOT NULL, summary TEXT NOT NULL, at_ms INTEGER NOT NULL,
 offered INTEGER NOT NULL DEFAULT 0, acknowledged INTEGER NOT NULL DEFAULT 0,
 UNIQUE(route,update_key)
);
DROP TRIGGER IF EXISTS drop_notices_on_release;
CREATE TRIGGER IF NOT EXISTS drop_notices_on_forget
AFTER DELETE ON agent BEGIN DELETE FROM notice_route WHERE name = OLD.name; END;";

/// Review tables and the revocation trigger (`reviewSchema`).
const REVIEW_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS review_binding (
 owner TEXT PRIMARY KEY, issuer TEXT NOT NULL,
 name TEXT COLLATE NOCASE NOT NULL UNIQUE REFERENCES agent(name) ON DELETE CASCADE,
 seat TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS review_request (
 id TEXT PRIMARY KEY,
 requester TEXT REFERENCES review_binding(owner) ON DELETE SET NULL,
 reviewer TEXT REFERENCES review_binding(owner) ON DELETE SET NULL,
 text TEXT NOT NULL, reply TEXT NOT NULL, state TEXT NOT NULL, revision INTEGER NOT NULL,
 created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL, deadline_ms INTEGER NOT NULL,
 retain_until INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS review_expiry ON review_request(retain_until);
CREATE INDEX IF NOT EXISTS review_from ON review_request(requester, state);
CREATE INDEX IF NOT EXISTS review_to ON review_request(reviewer, state);
CREATE TABLE IF NOT EXISTS review_operation (
 op_hash BLOB PRIMARY KEY, fingerprint BLOB NOT NULL,
 review_id TEXT NOT NULL REFERENCES review_request(id) ON DELETE CASCADE,
 result BLOB
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS review_history ON review_operation(review_id);
CREATE TRIGGER IF NOT EXISTS revoke_review
AFTER UPDATE OF requester, reviewer ON review_request
WHEN OLD.requester IS NOT NULL AND OLD.reviewer IS NOT NULL AND
     (NEW.requester IS NULL OR NEW.reviewer IS NULL)
BEGIN
 UPDATE review_request SET requester=NULL, reviewer=NULL, text='', reply='', state='revoked' WHERE id=NEW.id;
 UPDATE review_operation SET result=NULL WHERE review_id=NEW.id;
END;";

fn db_err(e: rusqlite::Error) -> CoordError {
    CoordError::Db(e.to_string())
}

pub(crate) fn has_column(
    db: &Connection,
    table: &str,
    column: &str,
) -> Result<bool, rusqlite::Error> {
    db.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?) WHERE name = ?)",
        params![table, column],
        |r| r.get::<_, i64>(0),
    )
    .map(|v| v != 0)
}

/// Installs the coordination schema on an open database (`store.Open`'s notice/review step).
///
/// Applies `noticeSchema`, adds `notice_route.origin` to databases created before it existed,
/// then applies `reviewSchema`. Call once after the base schema, inside `Hub::open`.
pub fn migrate(db: &Connection) -> Result<(), rusqlite::Error> {
    db.execute_batch(NOTICE_SCHEMA)?;
    if !has_column(db, "notice_route", "origin")? {
        db.execute(
            "ALTER TABLE notice_route ADD COLUMN origin TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    db.execute_batch(REVIEW_SCHEMA)?;
    db.execute_batch(include_str!("../../assets/sql/protected-workflow-v1.sql"))
}

/// Removes expired routes, reviews and send receipts (`Store.PruneCoordination`).
pub fn prune(db: &mut Connection, now: i64) -> Result<(), rusqlite::Error> {
    let tx = db.transaction()?;
    tx.execute(
        "DELETE FROM notice_route WHERE retain_until<=?",
        params![now],
    )?;
    tx.execute(
        "DELETE FROM review_request WHERE retain_until<=?",
        params![now],
    )?;
    tx.execute(
        "DELETE FROM send_receipt WHERE accepted_ms<=?",
        params![now - RETRY_WINDOW_MS],
    )?;
    tx.execute(
        "DELETE FROM protected_workflow_spent_v1 WHERE expires_ms<=?",
        [now],
    )?;
    tx.commit()
}

/// Runs one operation and rolls it back on error, including a failed commit.
fn in_tx<T>(
    hub: &mut Hub,
    write: bool,
    f: impl FnOnce(&mut Hub) -> Result<T, CoordError>,
) -> Result<T, CoordError> {
    // Take the writer lock before reading a revision. A deferred reader may
    // otherwise fail to upgrade immediately when another writer is pending.
    let begin = if write { "BEGIN IMMEDIATE" } else { "BEGIN" };
    hub.db.execute_batch(begin).map_err(db_err)?;
    match catch_unwind(AssertUnwindSafe(|| f(hub))) {
        Ok(Ok(v)) => {
            if let Err(error) = hub.db.execute_batch("COMMIT") {
                let _ = hub.db.execute_batch("ROLLBACK");
                return Err(db_err(error));
            }
            Ok(v)
        }
        Ok(Err(e)) => {
            let _ = hub.db.execute_batch("ROLLBACK");
            Err(e)
        }
        Err(panic) => {
            let _ = hub.db.execute_batch("ROLLBACK");
            std::panic::resume_unwind(panic);
        }
    }
}

/// How review operations check live peer permission (`ReviewCommand.Allow`).
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub enum Allow<'a> {
    /// Go's nil `Allow`: only `bound`, `task_status` and `task_cancel` reach the store,
    /// and `readReview` still refuses them.
    Denied,
    /// The daemon's `reviewAllowed`: current `hub.issuers` limits and `private_enabled`.
    Policy,
    /// A caller-supplied check, used by tests.
    Custom(&'a dyn Fn(&str, &str) -> bool),
}

impl Allow<'_> {
    pub(crate) fn permits(&self, hub: &Hub, issuer: &str, peer: &str) -> bool {
        match self {
            Self::Denied => false,
            Self::Policy => hub.review_allowed(issuer, peer),
            Self::Custom(f) => f(issuer, peer),
        }
    }
}

impl Hub {
    /// Looks up the token verifier stored for a grant digest (`Store.NoticeIssuer`).
    pub(crate) fn notice_issuer(&self, grant: &str) -> Result<String, CoordError> {
        self.db
            .query_row(
                "SELECT issuer FROM notice_route WHERE grant_hash=?",
                params![grant],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?
            .ok_or(CoordError::NoRoute)
    }

    /// Whether the issuer's current token limits allow notice producer updates
    /// (`server.noticeIssuerAllowed`). `hub.issuers` must map the full issuer string.
    pub(crate) fn notice_issuer_allowed(&self, issuer: &str) -> bool {
        let Some(limit) = self.issuers.get(issuer) else {
            return false;
        };
        !limit.read_only && limit.to.is_empty() && limit.policy.as_ref().is_none_or(|p| p.notices)
    }

    /// Whether the issuer may currently see or invite `peer` (`server.reviewAllowed`).
    /// An empty peer checks only the token's own review permission.
    pub(crate) fn review_allowed(&self, issuer: &str, peer: &str) -> bool {
        if !self.settings.private_enabled {
            return false;
        }
        let Some(limit) = self.issuers.get(issuer) else {
            return false;
        };
        if limit.read_only {
            return false;
        }
        if let Some(policy) = &limit.policy
            && (!policy.reviews || !policy.can_send_private())
        {
            return false;
        }
        if peer.is_empty() {
            return true;
        }
        let matches = |name: &str| name.eq_ignore_ascii_case(peer);
        if !limit.to.is_empty() && !limit.to.iter().any(|n| matches(n)) {
            return false;
        }
        limit
            .policy
            .as_ref()
            .is_none_or(|policy| policy.allows_recipient(peer))
    }

    /// Commits one notice operation (`Store.ApplyNotice`).
    pub(crate) fn apply_notice(&mut self, c: &NoticeCommand) -> Result<NoticePage, CoordError> {
        let mut p = NoticePage {
            items: vec![],
            ..Default::default()
        };
        in_tx(self, true, |hub| {
            hub.db
                .execute(
                    "DELETE FROM notice_route WHERE retain_until<=?",
                    params![c.now],
                )
                .map_err(db_err)?;
            match c.action.as_str() {
                "rename" => {
                    // Internal lifecycle operation; unowned routes wait for re-registration.
                    if c.origin.is_empty() || c.name.is_empty() {
                        return Err(CoordError::NoRoute);
                    }
                    hub.db
                        .execute(
                            "UPDATE notice_route SET name=? WHERE origin=?",
                            params![c.name, c.origin],
                        )
                        .map_err(db_err)?;
                }
                "register" | "resume" => register_notice(hub, c, &mut p)?,
                "report" | "status" => report_notice(hub, c, &mut p)?,
                "poll" | "hook" => poll_notices(hub, c, &mut p)?,
                "revoke" | "ack" => {
                    let n = if c.action == "revoke" {
                        hub.db.execute(
                            "DELETE FROM notice_route WHERE owner_hash=? AND issuer=? AND job=?",
                            params![c.owner, c.issuer, c.job],
                        )
                    } else {
                        p.acknowledged = true;
                        hub.db.execute(
                            "UPDATE notice_update SET acknowledged=1 WHERE id=? AND
 route IN (SELECT grant_hash FROM notice_route WHERE owner_hash=? AND issuer=?)",
                            params![c.cursor, c.owner, c.issuer],
                        )
                    }
                    .map_err(db_err)?;
                    if n != 1 {
                        return Err(CoordError::NoRoute);
                    }
                }
                _ => return Err(CoordError::NoRoute),
            }
            Ok(())
        })?;
        Ok(p)
    }

    /// Performs one validated review operation in a single transaction
    /// (`Store.ApplyReview`). Only committed invitations and responses spend send budget.
    pub(crate) fn apply_review(
        &mut self,
        c: &ReviewCommand,
        allow: Allow<'_>,
    ) -> Result<ReviewPage, CoordError> {
        if c.owner.is_empty() || c.issuer.is_empty() {
            return Err(CoordError::NoRoute);
        }
        let mut page = ReviewPage { items: vec![] };
        let mut charged = false;
        let write = matches!(
            c.action.as_str(),
            "bind" | "task_cancel" | "request" | "respond" | "cancel"
        );
        let result = in_tx(self, write, |hub| {
            match c.action.as_str() {
                "bind" => return bind_review(hub, c),
                "bound" => return require_review_binding(hub, c),
                _ => {}
            }
            if matches!(allow, Allow::Denied)
                && c.action != "task_status"
                && c.action != "task_cancel"
            {
                return Err(CoordError::ReviewDenied);
            }
            match c.action.as_str() {
                "inbox" => review_inbox(hub, c, &mut page, &allow)?,
                "status" | "task_status" | "task_cancel" => {
                    let mut item = read_review(hub, c, &c.id, &allow)?;
                    if c.action == "task_cancel" && review_active(&item.review.state) {
                        item.review.state = "cancelled".into();
                        update_review(hub, c, &mut item.review)?;
                    }
                    page.items.push(item.review);
                }
                "request" | "respond" | "cancel" => {
                    hub.db
                        .execute(
                            "DELETE FROM review_request WHERE retain_until<=?",
                            params![c.now],
                        )
                        .map_err(db_err)?;
                    let result = mutate_review(hub, c, &allow, &mut charged)?;
                    page.items.push(result);
                }
                _ => return Err(CoordError::ReviewDenied),
            }
            Ok(())
        });
        if result.is_err() && charged {
            // Go's finish(false): a failed transaction gives the reservation back.
            self.charged = false;
        }
        result?;
        Ok(page)
    }
}

fn register_notice(hub: &mut Hub, c: &NoticeCommand, p: &mut NoticePage) -> Result<(), CoordError> {
    let matches = hub
        .db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM agent WHERE name=? AND seat=?)",
            params![c.name, c.seat],
            |r| r.get::<_, i64>(0),
        )
        .map_err(db_err)?
        != 0;
    if !matches {
        return Err(CoordError::NoRoute);
    }
    if !c.origin.is_empty() {
        // Reattach on authenticated registration or resume; passive reads never rebind.
        let n = hub
            .db
            .execute(
                "UPDATE notice_route SET origin=? WHERE owner_hash=? AND issuer=? AND name=?",
                params![c.origin, c.owner, c.issuer, c.name],
            )
            .map_err(db_err)?;
        if c.action == "resume" {
            if n == 0 {
                return Err(CoordError::NoRoute);
            }
            p.deadline_ms = hub
                .db
                .query_row(
                    "SELECT deadline FROM notice_route WHERE owner_hash=? AND issuer=? AND name=?",
                    params![c.owner, c.issuer, c.name],
                    |r| r.get(0),
                )
                .map_err(db_err)?;
            return Ok(());
        }
    } else if c.action == "resume" {
        return Err(CoordError::NoRoute);
    }
    let same = hub
        .db
        .query_row(
            "SELECT grant_hash=? AND issuer=? AND name=? AND ttl_ms=?,deadline FROM notice_route
 WHERE owner_hash=? AND job=?",
            params![
                c.grant,
                c.issuer,
                c.name,
                c.deadline - c.now,
                c.owner,
                c.job
            ],
            |r| Ok((r.get::<_, i64>(0)? != 0, r.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(db_err)?;
    if let Some((same, deadline)) = same {
        if !same {
            return Err(CoordError::Conflict);
        }
        p.deadline_ms = deadline;
        return Ok(());
    }
    let occupied = hub
        .db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM notice_route WHERE grant_hash=? OR
 (owner_hash=? AND (issuer<>? OR name<>?)))",
            params![c.grant, c.owner, c.issuer, c.name],
            |r| r.get::<_, i64>(0),
        )
        .map_err(db_err)?
        != 0;
    if occupied {
        return Err(CoordError::Conflict);
    }
    let full = hub
        .db
        .query_row(
            "SELECT count(*)>=4096 OR coalesce(sum(name=?),0)>=100 FROM notice_route",
            params![c.name],
            |r| r.get::<_, i64>(0),
        )
        .map_err(db_err)?
        != 0;
    if full {
        return Err(CoordError::Quota);
    }
    p.deadline_ms = c.deadline;
    hub.db
        .execute(
            "INSERT INTO notice_route(grant_hash,owner_hash,issuer,name,job,deadline,retain_until,ttl_ms,origin) VALUES(?,?,?,?,?,?,?,?,?)",
            params![
                c.grant,
                c.owner,
                c.issuer,
                c.name,
                c.job,
                c.deadline,
                c.deadline + REPLAY_MS,
                c.deadline - c.now,
                c.origin
            ],
        )
        .map_err(db_err)?;
    if let Some((worker, delegation, expires_ms)) = &c.delegation {
        hub.db.execute(
            "DELETE FROM protected_workflow_spent_v1 WHERE expires_ms<=?",
            [c.now],
        )?;
        let full: bool = hub.db.query_row(
            "SELECT count(*)>=8192 FROM protected_workflow_spent_v1",
            [],
            |r| r.get(0),
        )?;
        if full {
            return Err(CoordError::Quota);
        }
        if c.deadline > *expires_ms
            || hub.db.execute(
                "INSERT OR IGNORE INTO protected_workflow_spent_v1(route,expires_ms) VALUES(?,?)",
                params![c.grant, expires_ms],
            )? != 1
        {
            return Err(CoordError::Conflict);
        }

        hub.db.execute(
            "INSERT INTO protected_workflow_v1(route,worker,delegation) VALUES(?,?,?)",
            params![c.grant, worker, delegation],
        )?;
    }
    Ok(())
}

fn report_notice(hub: &mut Hub, c: &NoticeCommand, p: &mut NoticePage) -> Result<(), CoordError> {
    let route = hub
        .db
        .query_row(
            "SELECT job,deadline FROM notice_route WHERE grant_hash=? AND issuer=?",
            params![c.grant, c.issuer],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(db_err)?;
    let Some((job, deadline)) = route else {
        return Err(CoordError::NoRoute);
    };
    p.deadline_ms = deadline;
    if c.action == "report" && c.now >= deadline {
        return Err(CoordError::NoRoute);
    }
    let latest = hub
        .db
        .query_row(
            "SELECT id,update_key,state,summary,at_ms,offered,acknowledged FROM notice_update
 WHERE route=? AND (?='status' OR update_key=?) ORDER BY id DESC LIMIT 1",
            params![c.grant, c.action, c.update],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)? != 0,
                    r.get::<_, i64>(6)? != 0,
                ))
            },
        )
        .optional()
        .map_err(db_err)?;
    let n = match latest {
        Some((id, update, state, summary, at, offered, acknowledged)) => {
            p.offered = offered;
            p.acknowledged = acknowledged;
            if c.action == "report" && (state != c.state || summary != c.summary) {
                return Err(CoordError::Conflict);
            }
            JobNotice {
                id,
                job,
                update,
                state,
                summary,
                at_ms: at,
            }
        }
        None => {
            if c.action == "status" {
                return Ok(());
            }
            let (total, terminal) = hub
                .db
                .query_row(
                    "SELECT count(*),coalesce(sum(state<>'progress'),0) FROM notice_update WHERE route=?",
                    params![c.grant],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                )
                .map_err(db_err)?;
            if terminal > 0 {
                return Err(CoordError::Conflict);
            }
            if c.state == "progress" && total >= 20 {
                return Err(CoordError::Quota);
            }
            let id = hub
                .db
                .query_row(
                    "INSERT INTO notice_update(route,update_key,state,summary,at_ms) VALUES(?,?,?,?,?) RETURNING id",
                    params![c.grant, c.update, c.state, c.summary, c.now],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(db_err)?;
            JobNotice {
                id,
                job,
                update: c.update.clone(),
                state: c.state.clone(),
                summary: c.summary.clone(),
                at_ms: c.now,
            }
        }
    };
    p.items.push(n.clone());
    p.cursor = n.id;
    Ok(())
}

fn poll_notices(hub: &mut Hub, c: &NoticeCommand, p: &mut NoticePage) -> Result<(), CoordError> {
    p.cursor = c.cursor;
    if c.cursor > 0 {
        p.gap = hub
            .db
            .query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM notice_update u JOIN notice_route r ON r.grant_hash=u.route WHERE r.owner_hash=? AND r.issuer=? AND u.id=?)",
                params![c.owner, c.issuer, c.cursor],
                |r| r.get::<_, i64>(0),
            )
            .map_err(db_err)?
            != 0;
        if p.gap {
            p.cursor = 0;
        }
    }
    // Each reader sees just the newest update per operation.
    let rows = {
        let mut stmt = hub
            .db
            .prepare(
                "SELECT u.id,r.job,u.update_key,u.state,u.summary,u.at_ms FROM notice_route r
 JOIN notice_update u ON u.id=(SELECT max(id) FROM notice_update WHERE route=r.grant_hash)
 WHERE r.owner_hash=? AND r.issuer=? AND u.id>? AND (?<>'hook' OR (u.offered=0 AND u.acknowledged=0))
 ORDER BY u.id LIMIT 9",
            )
            .map_err(db_err)?;
        stmt.query_map(params![c.owner, c.issuer, p.cursor, c.action], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })
        .map_err(db_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_err)?
    };
    for (id, job, update, state, summary, at) in rows {
        if p.items.len() == 8 {
            p.more = true;
            break;
        }
        p.items.push(JobNotice {
            id,
            job,
            update,
            state,
            summary,
            at_ms: at,
        });
        p.cursor = id;
    }
    if c.action == "hook" {
        for n in &p.items {
            hub.db
                .execute(
                    "UPDATE notice_update SET offered=1 WHERE id=?",
                    params![n.id],
                )
                .map_err(db_err)?;
        }
    }
    Ok(())
}

fn bind_review(hub: &mut Hub, c: &ReviewCommand) -> Result<(), CoordError> {
    let name = hub
        .db
        .query_row(
            "SELECT name FROM agent WHERE name=? AND seat=? AND seat<>''",
            params![c.name, c.seat],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(db_err)?;
    let Some(name) = name else {
        return Err(CoordError::NoRoute);
    };
    let (existing, conflict, full) = hub
        .db
        .query_row(
            "SELECT
 EXISTS(SELECT 1 FROM review_binding WHERE name=?1 AND owner=?2 AND issuer=?3),
 EXISTS(SELECT 1 FROM review_binding WHERE name=?1 OR owner=?2),
 (SELECT count(*) FROM review_binding)>=?4",
            params![name, c.owner, c.issuer, MAX_REVIEWS],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .map_err(db_err)?;
    if existing != 0 {
        hub.db
            .execute(
                "UPDATE review_binding SET seat=? WHERE owner=?",
                params![c.seat, c.owner],
            )
            .map_err(db_err)?;
    } else if conflict != 0 {
        return Err(CoordError::Conflict);
    } else if full != 0 {
        return Err(CoordError::Quota);
    } else {
        hub.db
            .execute(
                "INSERT INTO review_binding(owner,issuer,name,seat) VALUES(?,?,?,?)",
                params![c.owner, c.issuer, name, c.seat],
            )
            .map_err(db_err)?;
    }
    Ok(())
}

/// A review row joined to both live bindings, plus the raw binding columns for authorization.
struct ReviewRow {
    review: Review,
    requester: String,
    reviewer: String,
    from_issuer: String,
    to_issuer: String,
}

const REVIEW_SELECT: &str = "SELECT r.id,a.name,b.name,r.text,r.state,r.reply,r.revision,r.created_ms,r.updated_ms,r.deadline_ms,
 r.requester,r.reviewer,a.issuer,b.issuer FROM review_request r
 JOIN review_binding a ON a.owner=r.requester JOIN review_binding b ON b.owner=r.reviewer ";

fn scan_review(row: &rusqlite::Row<'_>) -> rusqlite::Result<ReviewRow> {
    Ok(ReviewRow {
        review: Review {
            id: row.get(0)?,
            from: row.get(1)?,
            to: row.get(2)?,
            text: row.get(3)?,
            state: row.get(4)?,
            reply: row.get(5)?,
            revision: row.get(6)?,
            created_ms: row.get(7)?,
            updated_ms: row.get(8)?,
            deadline_ms: row.get(9)?,
        },
        requester: row.get(10)?,
        reviewer: row.get(11)?,
        from_issuer: row.get(12)?,
        to_issuer: row.get(13)?,
    })
}

fn read_review(
    hub: &Hub,
    c: &ReviewCommand,
    id: &str,
    allow: &Allow<'_>,
) -> Result<ReviewRow, CoordError> {
    let requester_only = c.action == "task_status" || c.action == "task_cancel";
    let row = hub
        .db
        .query_row(
            &format!(
                "{REVIEW_SELECT}WHERE r.id=?1 AND r.retain_until>?2
 AND ((a.owner=?3 AND a.issuer=?4) OR (?5 AND b.owner=?3 AND b.issuer=?4))"
            ),
            params![id, c.now, c.owner, c.issuer, !requester_only as i64],
            scan_review,
        )
        .optional()
        .map_err(db_err)?;
    let Some(mut r) = row else {
        return Err(CoordError::NoRoute);
    };
    if matches!(allow, Allow::Denied) {
        return Err(CoordError::ReviewDenied);
    }
    if c.action == "status" || c.action == "task_status" {
        let mut peer = r.review.from.clone();
        if r.requester == c.owner {
            peer = r.review.to.clone();
        }
        if !allow.permits(hub, &c.issuer, &peer) {
            return Err(CoordError::ReviewDenied);
        }
    } else if !allow.permits(hub, &r.from_issuer, &r.review.to)
        || !allow.permits(hub, &r.to_issuer, &r.review.from)
    {
        return Err(CoordError::ReviewDenied);
    }
    if c.now >= r.review.deadline_ms && review_active(&r.review.state) {
        r.review.state = "expired".into();
        r.review.updated_ms = r.review.deadline_ms;
        r.review.revision += 1;
    }
    Ok(r)
}

fn require_review_binding(hub: &Hub, c: &ReviewCommand) -> Result<(), CoordError> {
    let bound = hub
        .db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM review_binding WHERE owner=? AND issuer=?)",
            params![c.owner, c.issuer],
            |r| r.get::<_, i64>(0),
        )
        .map_err(db_err)?
        != 0;
    if !bound {
        return Err(CoordError::NoRoute);
    }
    Ok(())
}

fn review_inbox(
    hub: &Hub,
    c: &ReviewCommand,
    page: &mut ReviewPage,
    allow: &Allow<'_>,
) -> Result<(), CoordError> {
    require_review_binding(hub, c)?;
    let rows = {
        let mut stmt = hub
            .db
            .prepare(&format!(
                "{REVIEW_SELECT}WHERE b.owner=? AND b.issuer=? AND r.state IN ('pending','accepted')
 AND r.deadline_ms>? ORDER BY r.created_ms,r.id LIMIT ?"
            ))
            .map_err(db_err)?;
        stmt.query_map(
            params![c.owner, c.issuer, c.now, MAX_ACTIVE_REVIEWS],
            scan_review,
        )
        .map_err(db_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db_err)?
    };
    for r in rows {
        if allow.permits(hub, &c.issuer, &r.review.from) {
            page.items.push(r.review);
        }
    }
    Ok(())
}

/// The operation journal: identical retries replay the stored response (`mutateReview`).
fn mutate_review(
    hub: &mut Hub,
    c: &ReviewCommand,
    allow: &Allow<'_>,
    charged: &mut bool,
) -> Result<Review, CoordError> {
    if c.op.is_empty() {
        return Err(CoordError::Conflict);
    }
    // Go's json.Marshal emits compact arrays: no spaces after commas.
    let key = format!(
        "[{},{},{}]",
        go_quote(&c.owner),
        go_quote(&c.issuer),
        go_quote(&c.op)
    );
    let ttl = c.ttl;
    let revision = c.revision;
    let payload = format!(
        "[{},{},{},{},{},{ttl},{revision}]",
        go_quote(&c.action),
        go_quote(&c.id),
        go_quote(&c.to),
        go_quote(&c.text),
        go_quote(&c.state)
    );
    let op = Sha256::digest(key.as_bytes());
    let fingerprint = Sha256::digest(payload.as_bytes());
    let row = hub
        .db
        .query_row(
            "SELECT review_id,fingerprint=?,result FROM review_operation WHERE op_hash=?",
            params![fingerprint.as_slice(), op.as_slice()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)? != 0,
                    r.get::<_, Option<Vec<u8>>>(2)?,
                ))
            },
        )
        .optional()
        .map_err(db_err)?;
    if let Some((id, matches, original)) = row {
        read_review(hub, c, &id, allow)?;
        if !matches {
            return Err(CoordError::Conflict);
        }
        let original = original.ok_or_else(|| CoordError::Db("empty review result".into()))?;
        return serde_json::from_slice::<Review>(&original)
            .map_err(|e| CoordError::Other(e.to_string()));
    }
    let result = if c.action == "request" {
        invite_review(hub, c, allow, charged)?
    } else {
        change_review(hub, c, allow, charged)?
    };
    let snapshot = review_json(&result).into_bytes();
    hub.db
        .execute(
            "INSERT INTO review_operation(op_hash,fingerprint,review_id,result) VALUES(?,?,?,?)",
            params![op.as_slice(), fingerprint.as_slice(), result.id, snapshot],
        )
        .map_err(db_err)?;
    Ok(result)
}

fn invite_review(
    hub: &mut Hub,
    c: &ReviewCommand,
    allow: &Allow<'_>,
    charged: &mut bool,
) -> Result<Review, CoordError> {
    let mut r = Review::default();
    if !(1..=86400).contains(&c.ttl)
        || c.protected_until_ms
            .is_some_and(|end| c.now + c.ttl * 1000 > end)
    {
        return Err(CoordError::Conflict);
    }
    let row = hub
        .db
        .query_row(
            "SELECT a.name,b.name,b.owner,b.issuer FROM review_binding a
 JOIN agent sender ON sender.name=a.name AND sender.seat=a.seat
 JOIN review_binding b ON b.name=? JOIN agent recipient ON recipient.name=b.name AND recipient.seat=b.seat
 WHERE a.owner=? AND a.issuer=?",
            params![c.to, c.owner, c.issuer],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()
        .map_err(db_err)?;
    let Some((from, to, peer, issuer)) = row else {
        return Err(CoordError::NoRoute);
    };
    r.from = from;
    r.to = to;
    // The two protocols share quotas and transitions but never exchange bodies.
    if peer.starts_with("workflow:") != c.owner.starts_with("workflow:")
        || peer == c.owner
        || !allow.permits(hub, &c.issuer, &r.to)
        || !allow.permits(hub, &issuer, &r.from)
    {
        return Err(CoordError::ReviewDenied);
    }
    let full = hub
        .db
        .query_row(
            "SELECT
 (SELECT count(*) FROM review_request)>=?1 OR
 (SELECT count(*) FROM review_request WHERE (requester=?2 OR reviewer=?2) AND state IN ('pending','accepted') AND deadline_ms>?4)>=?5 OR
 (SELECT count(*) FROM review_request WHERE (requester=?3 OR reviewer=?3) AND state IN ('pending','accepted') AND deadline_ms>?4)>=?5",
            params![MAX_REVIEWS, c.owner, peer, c.now, MAX_ACTIVE_REVIEWS],
            |r| r.get::<_, i64>(0),
        )
        .map_err(db_err)?
        != 0;
    if full {
        return Err(CoordError::Quota);
    }
    reserve_send(hub, charged)?;
    // Bind the invitation to its authenticated envelope ID. Legacy callers
    // still receive a fresh hub-generated review ID.
    r.id = if c.owner.starts_with("workflow:") {
        c.id.clone()
    } else {
        hex::encode(rand::random::<[u8; 16]>())
    };
    r.text = c.text.clone();
    r.state = "pending".into();
    r.revision = 1;
    r.created_ms = c.now;
    r.updated_ms = c.now;
    r.deadline_ms = c.now + c.ttl * 1000;
    hub.db
        .execute(
            "INSERT INTO review_request(id,requester,reviewer,text,reply,state,revision,created_ms,updated_ms,deadline_ms,retain_until)
 VALUES(?,?,?,?,'','pending',1,?,?,?,?)",
            params![
                r.id,
                c.owner,
                peer,
                r.text,
                c.now,
                c.now,
                r.deadline_ms,
                r.deadline_ms + RETENTION_MS
            ],
        )
        .map_err(db_err)?;
    Ok(r)
}

fn review_active(state: &str) -> bool {
    state == "pending" || state == "accepted"
}

fn change_review(
    hub: &mut Hub,
    c: &ReviewCommand,
    allow: &Allow<'_>,
    charged: &mut bool,
) -> Result<Review, CoordError> {
    let mut r = read_review(hub, c, &c.id, allow)?;
    let cancel = c.action == "cancel";
    if (cancel && r.requester != c.owner) || (!cancel && r.reviewer != c.owner) {
        return Err(CoordError::ReviewDenied);
    }
    if r.review.revision != c.revision || !review_active(&r.review.state) {
        return Err(CoordError::Conflict);
    }
    match () {
        _ if cancel => r.review.state = "cancelled".into(),
        _ if r.review.state == "pending" && (c.state == "accepted" || c.state == "declined") => {
            r.review.state = c.state.clone();
        }
        _ if r.review.state == "accepted" && (c.state == "completed" || c.state == "failed") => {
            r.review.state = c.state.clone();
        }
        // Progress keeps state "accepted" and only replaces the reply.
        _ if r.review.state == "accepted" && c.state == "progress" => {
            if r.review.revision >= 2 + MAX_REVIEW_PROGRESS {
                return Err(CoordError::Quota);
            }
        }
        _ => return Err(CoordError::Conflict),
    }
    if !cancel {
        reserve_send(hub, charged)?;
        r.review.reply = c.text.clone();
    }
    update_review(hub, c, &mut r.review)?;
    Ok(r.review)
}

/// Go's `core.ReserveSend`: spend the request's send budget once, released on rollback.
fn reserve_send(hub: &mut Hub, charged: &mut bool) -> Result<(), CoordError> {
    if hub.budget_exhausted {
        hub.budget_denied = true;
        return Err(CoordError::SendBudget);
    }
    hub.charged = true;
    *charged = true;
    Ok(())
}

fn update_review(hub: &Hub, c: &ReviewCommand, r: &mut Review) -> Result<(), CoordError> {
    r.updated_ms = c.now;
    r.revision += 1;
    let mut retain = c.now + RETENTION_MS;
    if r.state == "accepted" {
        retain = r.deadline_ms + RETENTION_MS;
    }
    hub.db
        .execute(
            "UPDATE review_request SET reply=?,state=?,revision=?,updated_ms=?,retain_until=? WHERE id=?",
            params![r.reply, r.state, r.revision, r.updated_ms, retain, r.id],
        )
        .map_err(db_err)?;
    Ok(())
}
