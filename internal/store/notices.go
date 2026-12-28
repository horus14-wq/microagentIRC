package store

import (
	"context"
	"database/sql"
	"errors"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

// Installed after the legacy agent-table rebuild. Remove the old seat trigger on
// upgrade. An implicit seat move is routine when two clients reconnect in reverse.
// Only ReleaseName and forgetting the agent revoke routes by name.
const noticeSchema = `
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
AFTER DELETE ON agent BEGIN DELETE FROM notice_route WHERE name = OLD.name; END;`

const replayMS = int64(24 * time.Hour / time.Millisecond)

// PruneCoordination removes expired notices, receipts and reviews even when all clients are idle.
func (s *Store) PruneCoordination(ctx context.Context, now time.Time) error {
	return s.inTx(ctx, func(tx *sql.Tx) error {
		if _, err := tx.ExecContext(ctx, "DELETE FROM notice_route WHERE retain_until<=?", ms(now)); err != nil {
			return err
		}
		if err := pruneReviews(ctx, tx, ms(now)); err != nil {
			return err
		}
		_, err := tx.ExecContext(ctx, "DELETE FROM send_receipt WHERE accepted_ms<=?", ms(now.Add(-retryWindow)))
		return err
	})
}

// NoticeIssuer looks up the token verifier for validating a delegated grant against live policy.
func (s *Store) NoticeIssuer(ctx context.Context, grant string) (string, error) {
	var issuer string
	err := s.db.QueryRowContext(ctx, "SELECT issuer FROM notice_route WHERE grant_hash=?", grant).Scan(&issuer)
	if errors.Is(err, sql.ErrNoRows) {
		return "", core.ErrNoRoute
	}
	return issuer, err
}

// ApplyNotice commits a notice operation before returning any accepted update ID.
func (s *Store) ApplyNotice(ctx context.Context, c core.NoticeCommand) (core.NoticePage, error) {
	p := core.NoticePage{Items: []core.JobNotice{}}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return p, err
	}
	defer func() { _ = tx.Rollback() }()
	if _, err = tx.ExecContext(ctx, "DELETE FROM notice_route WHERE retain_until<=?", c.Now); err != nil {
		return p, err
	}
	switch c.Action {
	case "rename":
		// Internal lifecycle operation. An upgraded route without a known
		// origin stays put until its owner proves control on registration.
		if c.Origin == "" || c.Name == "" {
			return p, core.ErrNoRoute
		}
		_, err = tx.ExecContext(ctx, "UPDATE notice_route SET name=? WHERE origin=?", c.Name, c.Origin)
	case "register", "resume":
		err = registerNotice(ctx, tx, c, &p)
	case "report", "status":
		err = reportNotice(ctx, tx, c, &p)
	case "poll", "hook":
		err = pollNotices(ctx, tx, c, &p)
	case "revoke", "ack":
		var outcome sql.Result
		if c.Action == "revoke" {
			outcome, err = tx.ExecContext(ctx, "DELETE FROM notice_route WHERE owner_hash=? AND issuer=? AND job=?", c.Owner, c.Issuer, c.Job)
		} else {
			outcome, err = tx.ExecContext(ctx, `UPDATE notice_update SET acknowledged=1 WHERE id=? AND
 route IN (SELECT grant_hash FROM notice_route WHERE owner_hash=? AND issuer=?)`, c.Cursor, c.Owner, c.Issuer)
			p.Acknowledged = true
		}
		if err == nil {
			var n int64
			n, err = outcome.RowsAffected()
			if err == nil && n != 1 {
				return p, core.ErrNoRoute
			}
		}
	default:
		return p, core.ErrNoRoute
	}
	if err != nil {
		return p, err
	}
	return p, tx.Commit()
}

func registerNotice(ctx context.Context, tx *sql.Tx, c core.NoticeCommand, p *core.NoticePage) error {
	var matches bool
	if err := tx.QueryRowContext(ctx, "SELECT EXISTS(SELECT 1 FROM agent WHERE name=? AND seat=?)", c.Name, c.Seat).Scan(&matches); err != nil {
		return err
	}
	if !matches {
		return core.ErrNoRoute
	}
	if c.Origin != "" {
		// Reattach on authenticated registration or resume. A plain seat lookup
		// or a passive inbox read must never change the binding.
		result, err := tx.ExecContext(ctx, `UPDATE notice_route SET origin=? WHERE owner_hash=? AND issuer=? AND name=?`, c.Origin, c.Owner, c.Issuer, c.Name)
		if err != nil {
			return err
		}
		if c.Action == "resume" {
			n, err := result.RowsAffected()
			if err != nil {
				return err
			}
			if n == 0 {
				return core.ErrNoRoute
			}
			return nil
		}
	} else if c.Action == "resume" {
		return core.ErrNoRoute
	}
	var same bool
	err := tx.QueryRowContext(ctx, `SELECT grant_hash=? AND issuer=? AND name=? AND ttl_ms=?,deadline FROM notice_route
 WHERE owner_hash=? AND job=?`, c.Grant, c.Issuer, c.Name, c.Deadline-c.Now, c.Owner, c.Job).Scan(&same, &p.Deadline)
	if err == nil {
		if !same {
			return core.ErrConflict
		}
		return nil
	}
	if !errors.Is(err, sql.ErrNoRows) {
		return err
	}
	var occupied bool
	if err = tx.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM notice_route WHERE grant_hash=? OR
 (owner_hash=? AND (issuer<>? OR name<>?)))`, c.Grant, c.Owner, c.Issuer, c.Name).Scan(&occupied); err != nil {
		return err
	}
	if occupied {
		return core.ErrConflict
	}
	var full bool
	if err = tx.QueryRowContext(ctx, `SELECT count(*)>=4096 OR coalesce(sum(name=?),0)>=100 FROM notice_route`, c.Name).Scan(&full); err != nil {
		return err
	}
	if full {
		return core.ErrQuota
	}
	p.Deadline = c.Deadline
	_, err = tx.ExecContext(ctx, `INSERT INTO notice_route(grant_hash,owner_hash,issuer,name,job,deadline,retain_until,ttl_ms,origin) VALUES(?,?,?,?,?,?,?,?,?)`,
		c.Grant, c.Owner, c.Issuer, c.Name, c.Job, c.Deadline, c.Deadline+replayMS, c.Deadline-c.Now, c.Origin)
	return err
}

func reportNotice(ctx context.Context, tx *sql.Tx, c core.NoticeCommand, p *core.NoticePage) error {
	var n core.JobNotice
	err := tx.QueryRowContext(ctx, "SELECT job,deadline FROM notice_route WHERE grant_hash=? AND issuer=?", c.Grant, c.Issuer).Scan(&n.Job, &p.Deadline)
	if errors.Is(err, sql.ErrNoRows) {
		return core.ErrNoRoute
	}
	if err != nil {
		return err
	}
	if c.Action == "report" && c.Now >= p.Deadline {
		return core.ErrNoRoute
	}
	err = tx.QueryRowContext(ctx, `SELECT id,update_key,state,summary,at_ms,offered,acknowledged FROM notice_update
 WHERE route=? AND (?='status' OR update_key=?) ORDER BY id DESC LIMIT 1`, c.Grant, c.Action, c.Update).Scan(&n.ID, &n.Update, &n.State, &n.Summary, &n.At, &p.Offered, &p.Acknowledged)
	switch {
	case err == nil:
		if c.Action == "report" && (n.State != c.State || n.Summary != c.Summary) {
			return core.ErrConflict
		}
	case !errors.Is(err, sql.ErrNoRows):
		return err
	case c.Action == "status":
		return nil
	default:
		var total, terminal int
		if err = tx.QueryRowContext(ctx, `SELECT count(*),coalesce(sum(state<>'progress'),0) FROM notice_update WHERE route=?`, c.Grant).Scan(&total, &terminal); err != nil {
			return err
		}
		if terminal > 0 {
			return core.ErrConflict
		}
		if c.State == "progress" && total >= 20 {
			return core.ErrQuota
		}
		n.Update, n.State, n.Summary, n.At = c.Update, c.State, c.Summary, c.Now
		if err = tx.QueryRowContext(ctx, `INSERT INTO notice_update(route,update_key,state,summary,at_ms) VALUES(?,?,?,?,?) RETURNING id`, c.Grant, n.Update, n.State, n.Summary, n.At).Scan(&n.ID); err != nil {
			return err
		}
	}
	p.Items = append(p.Items, n)
	p.Cursor = n.ID
	return nil
}

func pollNotices(ctx context.Context, tx *sql.Tx, c core.NoticeCommand, p *core.NoticePage) error {
	p.Cursor = c.Cursor
	if c.Cursor > 0 {
		if err := tx.QueryRowContext(ctx, `SELECT NOT EXISTS(SELECT 1 FROM notice_update u JOIN notice_route r ON r.grant_hash=u.route WHERE r.owner_hash=? AND r.issuer=? AND u.id=?)`, c.Owner, c.Issuer, c.Cursor).Scan(&p.Gap); err != nil {
			return err
		}
		if p.Gap {
			p.Cursor = 0
		}
	}
	// Each reader sees just the newest update per operation. Earlier updates
	// remain addressable for retry checks until the route expires.
	rows, err := tx.QueryContext(ctx, `SELECT u.id,r.job,u.update_key,u.state,u.summary,u.at_ms FROM notice_route r
 JOIN notice_update u ON u.id=(SELECT max(id) FROM notice_update WHERE route=r.grant_hash)
 WHERE r.owner_hash=? AND r.issuer=? AND u.id>? AND (?<>'hook' OR (u.offered=0 AND u.acknowledged=0))
 ORDER BY u.id LIMIT 9`, c.Owner, c.Issuer, p.Cursor, c.Action)
	if err != nil {
		return err
	}
	defer func() { _ = rows.Close() }()
	for rows.Next() {
		var n core.JobNotice
		if err = rows.Scan(&n.ID, &n.Job, &n.Update, &n.State, &n.Summary, &n.At); err != nil {
			return err
		}
		if len(p.Items) == 8 {
			p.More = true
			break
		}
		p.Items = append(p.Items, n)
		p.Cursor = n.ID
	}
	if err = rows.Err(); err != nil {
		return err
	}
	if err = rows.Close(); err != nil {
		return err
	}
	if c.Action == "hook" {
		for _, n := range p.Items {
			if _, err = tx.ExecContext(ctx, "UPDATE notice_update SET offered=1 WHERE id=?", n.ID); err != nil {
				return err
			}
		}
	}
	return nil
}
