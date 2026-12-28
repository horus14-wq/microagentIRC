package store

import (
	"context"
	"database/sql"
	"errors"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

const retryWindow = time.Hour

// FindSend returns the original acceptance for an identical recent request in the caller's scope.
func (s *Store) FindSend(ctx context.Context, r *core.SendReceipt, now time.Time) (bool, error) {
	var fingerprint string
	var accepted int64
	err := s.db.QueryRowContext(ctx, `SELECT fingerprint,message_id,accepted_ms FROM send_receipt
 WHERE scope=? AND destination=? AND client_id=? AND accepted_ms>?`, r.Scope, r.Destination, r.Key, ms(now.Add(-retryWindow))).Scan(&fingerprint, &r.MessageID, &accepted)
	if errors.Is(err, sql.ErrNoRows) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	if fingerprint != r.Fingerprint {
		return false, core.ErrConflict
	}
	r.Accepted = at(accepted)
	return true, nil
}

func recordSend(ctx context.Context, tx *sql.Tx, r *core.SendReceipt, m core.Message) error {
	if _, err := tx.ExecContext(ctx, "DELETE FROM send_receipt WHERE accepted_ms<=?", ms(m.At.Add(-retryWindow))); err != nil {
		return err
	}
	var count int
	if err := tx.QueryRowContext(ctx, "SELECT count(*) FROM send_receipt").Scan(&count); err != nil {
		return err
	}
	if count >= 10000 {
		return core.ErrQuota
	}
	if _, err := tx.ExecContext(ctx, "INSERT INTO send_receipt(scope,destination,client_id,fingerprint,message_id,accepted_ms) VALUES(?,?,?,?,?,?)", r.Scope, r.Destination, r.Key, r.Fingerprint, m.ID, ms(m.At)); err != nil {
		return err
	}
	r.MessageID = m.ID
	r.Accepted = m.At
	return nil
}
