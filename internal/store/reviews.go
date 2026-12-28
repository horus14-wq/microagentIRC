package store

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

// Installed after the agent migrations. Release or deletion removes the binding.
// Keep the request slot and operation digests until their original retention limit.
// A lost reply must never turn into a new invitation to a later holder of the name.
const reviewSchema = `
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
END;`

const (
	maxReviews        = 4096
	maxActiveReviews  = 100
	maxReviewProgress = 20
)

func pruneReviews(ctx context.Context, tx *sql.Tx, now int64) error {
	_, err := tx.ExecContext(ctx, "DELETE FROM review_request WHERE retain_until<=?", now)
	return err
}

// ApplyReview performs a validated private operation in one transaction.
// Only committed invitations and responses spend send budget. Binding checks, inbox and status are passive.
// The caller supplies a live permission check that must not reenter the store.
func (s *Store) ApplyReview(ctx context.Context, c core.ReviewCommand) (core.ReviewPage, error) {
	page := core.ReviewPage{Items: []core.Review{}}
	if c.Owner == "" || c.Issuer == "" {
		return page, core.ErrNoRoute
	}
	var finish func(bool)
	err := s.inTx(ctx, func(tx *sql.Tx) error {
		switch c.Action {
		case "bind":
			return bindReview(ctx, tx, c)
		case "bound":
			return requireReviewBinding(ctx, tx, c)
		}
		if c.Allow == nil && c.Action != "task_status" && c.Action != "task_cancel" {
			return core.ErrReviewDenied
		}
		switch c.Action {
		case "inbox":
			return reviewInbox(ctx, tx, c, &page)
		case "status", "task_status", "task_cancel":
			item, err := readReview(ctx, tx, c, c.ID)
			if err != nil {
				return err
			}
			if c.Action == "task_cancel" && reviewActive(item.State) {
				item.State = "cancelled"
				if err := updateReview(ctx, tx, c, &item.Review); err != nil {
					return err
				}
			}
			page.Items = append(page.Items, item.Review)
			return nil
		case "request", "respond", "cancel":
			if err := pruneReviews(ctx, tx, c.Now); err != nil {
				return err
			}
			result, err := mutateReview(ctx, tx, c, &finish)
			if err != nil {
				return err
			}
			page.Items = append(page.Items, result)
			return nil
		default:
			return core.ErrReviewDenied
		}
	})
	if finish != nil {
		finish(err == nil)
	}
	if err != nil {
		page.Items = []core.Review{}
	}
	return page, err
}

func bindReview(ctx context.Context, tx *sql.Tx, c core.ReviewCommand) error {
	var name string
	err := tx.QueryRowContext(ctx, "SELECT name FROM agent WHERE name=? AND seat=? AND seat<>''", c.Name, c.Seat).Scan(&name)
	if errors.Is(err, sql.ErrNoRows) {
		return core.ErrNoRoute
	}
	if err != nil {
		return err
	}
	var existing, conflict, full bool
	err = tx.QueryRowContext(ctx, `SELECT
 EXISTS(SELECT 1 FROM review_binding WHERE name=?1 AND owner=?2 AND issuer=?3),
 EXISTS(SELECT 1 FROM review_binding WHERE name=?1 OR owner=?2),
 (SELECT count(*) FROM review_binding)>=?4`, name, c.Owner, c.Issuer, maxReviews).Scan(&existing, &conflict, &full)
	switch {
	case err != nil:
		return err
	case existing:
		_, err = tx.ExecContext(ctx, "UPDATE review_binding SET seat=? WHERE owner=?", c.Seat, c.Owner)
	case conflict:
		return core.ErrConflict
	case full:
		return core.ErrQuota
	default:
		_, err = tx.ExecContext(ctx, "INSERT INTO review_binding(owner,issuer,name,seat) VALUES(?,?,?,?)",
			c.Owner, c.Issuer, name, c.Seat)
	}
	return err
}

type reviewRow struct {
	core.Review
	requester, reviewer, fromIssuer, toIssuer string
}

const reviewSelect = `SELECT r.id,a.name,b.name,r.text,r.state,r.reply,r.revision,r.created_ms,r.updated_ms,r.deadline_ms,
 r.requester,r.reviewer,a.issuer,b.issuer FROM review_request r
 JOIN review_binding a ON a.owner=r.requester JOIN review_binding b ON b.owner=r.reviewer `

func (r *reviewRow) scan(row scanner) error {
	return row.Scan(&r.ID, &r.From, &r.To, &r.Text, &r.State, &r.Reply, &r.Revision, &r.CreatedMS, &r.UpdatedMS, &r.DeadlineMS,
		&r.requester, &r.reviewer, &r.fromIssuer, &r.toIssuer)
}

func readReview(ctx context.Context, tx *sql.Tx, c core.ReviewCommand, id string) (reviewRow, error) {
	var r reviewRow
	requesterOnly := c.Action == "task_status" || c.Action == "task_cancel"
	err := r.scan(tx.QueryRowContext(ctx, reviewSelect+`WHERE r.id=?1 AND r.retain_until>?2
 AND ((a.owner=?3 AND a.issuer=?4) OR (?5 AND b.owner=?3 AND b.issuer=?4))`,
		id, c.Now, c.Owner, c.Issuer, !requesterOnly))
	if errors.Is(err, sql.ErrNoRows) {
		return reviewRow{}, core.ErrNoRoute
	}
	if err != nil {
		return reviewRow{}, err
	}
	if c.Allow == nil {
		return reviewRow{}, core.ErrReviewDenied
	}
	if c.Action == "status" || c.Action == "task_status" {
		peer := r.From
		if r.requester == c.Owner {
			peer = r.To
		}
		if !c.Allow(c.Issuer, peer) {
			return reviewRow{}, core.ErrReviewDenied
		}
	} else if !c.Allow(r.fromIssuer, r.To) || !c.Allow(r.toIssuer, r.From) {
		return reviewRow{}, core.ErrReviewDenied
	}
	if c.Now >= r.DeadlineMS && reviewActive(r.State) {
		r.State, r.UpdatedMS = "expired", r.DeadlineMS
		r.Revision++
	}
	return r, nil
}

func requireReviewBinding(ctx context.Context, tx *sql.Tx, c core.ReviewCommand) error {
	var bound bool
	if err := tx.QueryRowContext(ctx, "SELECT EXISTS(SELECT 1 FROM review_binding WHERE owner=? AND issuer=?)",
		c.Owner, c.Issuer).Scan(&bound); err != nil {
		return err
	}
	if !bound {
		return core.ErrNoRoute
	}
	return nil
}

func reviewInbox(ctx context.Context, tx *sql.Tx, c core.ReviewCommand, page *core.ReviewPage) error {
	if err := requireReviewBinding(ctx, tx, c); err != nil {
		return err
	}
	rows, err := tx.QueryContext(ctx, reviewSelect+`WHERE b.owner=? AND b.issuer=? AND r.state IN ('pending','accepted')
 AND r.deadline_ms>? ORDER BY r.created_ms,r.id LIMIT ?`, c.Owner, c.Issuer, c.Now, maxActiveReviews)
	if err != nil {
		return err
	}
	defer func() { _ = rows.Close() }()
	for rows.Next() {
		var r reviewRow
		if err := r.scan(rows); err != nil {
			return err
		}
		if c.Allow(c.Issuer, r.From) {
			page.Items = append(page.Items, r.Review)
		}
	}
	return rows.Err()
}

// The journal stores the original response so an identical retry still works after a later revision.
func mutateReview(ctx context.Context, tx *sql.Tx, c core.ReviewCommand, finish *func(bool)) (core.Review, error) {
	var result core.Review
	if c.Op == "" {
		return result, core.ErrConflict
	}
	key, err := json.Marshal([3]string{c.Owner, c.Issuer, c.Op})
	if err != nil {
		return result, err
	}
	payload, err := json.Marshal([]any{c.Action, c.ID, c.To, c.Text, c.State, c.TTL, c.Revision})
	if err != nil {
		return result, err
	}
	op, fingerprint := sha256.Sum256(key), sha256.Sum256(payload)
	var original []byte
	var match bool
	var id string
	err = tx.QueryRowContext(ctx, "SELECT review_id,fingerprint=?,result FROM review_operation WHERE op_hash=?",
		fingerprint[:], op[:]).Scan(&id, &match, &original)
	if err == nil {
		if _, err := readReview(ctx, tx, c, id); err != nil {
			return result, err
		}
		if !match {
			return result, core.ErrConflict
		}
		err = json.Unmarshal(original, &result)
		return result, err
	}
	if !errors.Is(err, sql.ErrNoRows) {
		return result, err
	}
	if c.Action == "request" {
		result, err = inviteReview(ctx, tx, c, finish)
	} else {
		result, err = changeReview(ctx, tx, c, finish)
	}
	if err != nil {
		return result, err
	}
	snapshot, err := json.Marshal(result)
	if err != nil {
		return result, err
	}
	_, err = tx.ExecContext(ctx, "INSERT INTO review_operation(op_hash,fingerprint,review_id,result) VALUES(?,?,?,?)",
		op[:], fingerprint[:], result.ID, snapshot)
	return result, err
}

func inviteReview(ctx context.Context, tx *sql.Tx, c core.ReviewCommand, finish *func(bool)) (core.Review, error) {
	var r core.Review
	if c.TTL < 1 || c.TTL > 86400 {
		return r, core.ErrConflict
	}
	var peer, issuer string
	err := tx.QueryRowContext(ctx, `SELECT a.name,b.name,b.owner,b.issuer FROM review_binding a
 JOIN agent sender ON sender.name=a.name AND sender.seat=a.seat
 JOIN review_binding b ON b.name=? JOIN agent recipient ON recipient.name=b.name AND recipient.seat=b.seat
 WHERE a.owner=? AND a.issuer=?`, c.To, c.Owner, c.Issuer).Scan(&r.From, &r.To, &peer, &issuer)
	if errors.Is(err, sql.ErrNoRows) {
		return r, core.ErrNoRoute
	}
	if err != nil {
		return r, err
	}
	if peer == c.Owner || !c.Allow(c.Issuer, r.To) || !c.Allow(issuer, r.From) {
		return r, core.ErrReviewDenied
	}
	var full bool
	err = tx.QueryRowContext(ctx, `SELECT
 (SELECT count(*) FROM review_request)>=?1 OR
 (SELECT count(*) FROM review_request WHERE (requester=?2 OR reviewer=?2) AND state IN ('pending','accepted') AND deadline_ms>?4)>=?5 OR
 (SELECT count(*) FROM review_request WHERE (requester=?3 OR reviewer=?3) AND state IN ('pending','accepted') AND deadline_ms>?4)>=?5`,
		maxReviews, c.Owner, peer, c.Now, maxActiveReviews).Scan(&full)
	if err != nil {
		return r, err
	}
	if full {
		return r, core.ErrQuota
	}
	*finish, err = core.ReserveSend(ctx)
	if err != nil {
		return r, err
	}
	var random [16]byte
	rand.Read(random[:])
	r.ID = hex.EncodeToString(random[:])
	r.Text, r.State, r.Revision = c.Text, "pending", 1
	r.CreatedMS, r.UpdatedMS, r.DeadlineMS = c.Now, c.Now, c.Now+c.TTL*time.Second.Milliseconds()
	_, err = tx.ExecContext(ctx, `INSERT INTO review_request(id,requester,reviewer,text,reply,state,revision,created_ms,updated_ms,deadline_ms,retain_until)
 VALUES(?,?,?,?,'','pending',1,?,?,?,?)`, r.ID, c.Owner, peer, r.Text, c.Now, c.Now, r.DeadlineMS,
		r.DeadlineMS+core.ReviewRetentionMS)
	return r, err
}

func reviewActive(state string) bool {
	return state == "pending" || state == "accepted"
}

func changeReview(ctx context.Context, tx *sql.Tx, c core.ReviewCommand, finish *func(bool)) (core.Review, error) {
	r, err := readReview(ctx, tx, c, c.ID)
	if err != nil {
		return core.Review{}, err
	}
	cancel := c.Action == "cancel"
	if (cancel && r.requester != c.Owner) || (!cancel && r.reviewer != c.Owner) {
		return core.Review{}, core.ErrReviewDenied
	}
	if r.Revision != c.Revision || !reviewActive(r.State) {
		return core.Review{}, core.ErrConflict
	}
	switch {
	case cancel:
		r.State = "cancelled"
	case r.State == "pending" && (c.State == "accepted" || c.State == "declined"):
		r.State = c.State
	case r.State == "accepted" && (c.State == "completed" || c.State == "failed"):
		r.State = c.State
	case r.State == "accepted" && c.State == "progress":
		if r.Revision >= 2+maxReviewProgress {
			return core.Review{}, core.ErrQuota
		}
	default:
		return core.Review{}, core.ErrConflict
	}
	if !cancel {
		*finish, err = core.ReserveSend(ctx)
		if err != nil {
			return core.Review{}, err
		}
		r.Reply = c.Text
	}
	err = updateReview(ctx, tx, c, &r.Review)
	return r.Review, err
}

func updateReview(ctx context.Context, tx *sql.Tx, c core.ReviewCommand, r *core.Review) error {
	r.UpdatedMS = c.Now
	r.Revision++
	retain := c.Now + core.ReviewRetentionMS
	if r.State == "accepted" {
		retain = r.DeadlineMS + core.ReviewRetentionMS
	}
	_, err := tx.ExecContext(ctx, `UPDATE review_request SET reply=?,state=?,revision=?,updated_ms=?,retain_until=? WHERE id=?`,
		r.Reply, r.State, r.Revision, r.UpdatedMS, retain, r.ID)
	return err
}
