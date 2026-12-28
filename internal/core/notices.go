package core

import (
	"context"
	"errors"
)

// Notice errors deliberately hide the existence of any other session's work.
var (
	ErrNoRoute  = errors.New("notice route unavailable")
	ErrConflict = errors.New("conflicting update")
	ErrQuota    = errors.New("quota reached")
)

// NoticeCommand describes a single authorised operation. Credentials are digests, never bearer values.
type NoticeCommand struct {
	// Origin is a digest of the registering session ID. A new occupant of its seat cannot move these routes.
	Origin                                   string
	Action, Owner, Grant, Issuer, Name, Seat string
	Job, Update, State, Summary              string
	Now, Deadline, Cursor                    int64
}

// JobNotice is an immutable report addressed to one private inbox.
type JobNotice struct {
	ID      int64  `json:"id"`
	Job     string `json:"job"`
	Update  string `json:"update"`
	State   string `json:"state"`
	Summary string `json:"summary"`
	At      int64  `json:"at_ms"`
}

// NoticePage carries only the selected reports and a consumer-owned replay position.
type NoticePage struct {
	Version      int         `json:"notices,omitempty"`
	Items        []JobNotice `json:"items"`
	Cursor       int64       `json:"cursor"`
	Gap          bool        `json:"gap,omitempty"`
	More         bool        `json:"more,omitempty"`
	Offered      bool        `json:"offered,omitempty"`
	Acknowledged bool        `json:"acknowledged,omitempty"`
	Deadline     int64       `json:"deadline_ms,omitempty"`
}

// NoticeStore scopes grants and inboxes independently of ordinary PMs and their unread cursors.
type NoticeStore interface {
	NoticeIssuer(ctx context.Context, grant string) (string, error)
	ApplyNotice(ctx context.Context, command NoticeCommand) (NoticePage, error)
}
