package core

import (
	"context"
	"errors"
	"time"
)

// ReviewRetentionMS is the lifetime of a terminal review, measured from its final transition.
const ReviewRetentionMS = int64(24 * time.Hour / time.Millisecond)

// ErrReviewInput indicates an invalid invitation or one above the live private text limit.
var ErrReviewInput = errors.New("invalid review request")

// ErrReviewDenied means the current token or its peer cannot perform this operation.
var ErrReviewDenied = errors.New("review not allowed")

// ReviewCommand describes one authenticated review operation with a caller-held key digest.
// Name and Seat are taken from the live session at bind time. Now is Unix milliseconds.
// TTL is in seconds. Allow checks a token verifier against current peer permissions.
// The internal bound action checks the registration. Only the requester may use
// task_status or task_cancel. The latter serializes against the current revision
// and preserves an existing terminal result.
type ReviewCommand struct {
	Action, Owner, Issuer, Name, Seat string
	ID, To, Text, Op, State           string
	Now, TTL, Revision                int64
	Allow                             func(issuer, otherName string) bool
}

// Review records the current outcome of a private peer request. Times are Unix milliseconds.
// The revision starts at one. Progress updates keep State accepted and replace Reply.
type Review struct {
	ID         string `json:"id"`
	From       string `json:"from"`
	To         string `json:"to"`
	Text       string `json:"text"`
	State      string `json:"state"`
	Reply      string `json:"reply"`
	Revision   int64  `json:"revision"`
	CreatedMS  int64  `json:"created_ms"`
	UpdatedMS  int64  `json:"updated_ms"`
	DeadlineMS int64  `json:"deadline_ms"`
}

// ReviewPage contains the caller's pending work or a single authorized review.
type ReviewPage struct {
	Items []Review `json:"items"`
}

// ReviewStore serializes binding, invitation and state transitions independently of chat delivery.
type ReviewStore interface {
	// ApplyReview returns ErrNoRoute for missing or unrelated work and ErrConflict
	// for stale revisions or incompatible retries. ErrQuota bounds retained work.
	ApplyReview(ctx context.Context, c ReviewCommand) (ReviewPage, error)
}
