package daemon

import (
	"bytes"
	"context"
	"encoding/hex"
	"encoding/json"
	"encoding/json/jsontext"
	"errors"
	"net/http"
	"slices"
	"strings"
	"unicode"
	"unicode/utf8"

	"github.com/horus14-wq/microagentIRC/internal/core"
	"github.com/horus14-wq/microagentIRC/internal/mcp"
	"github.com/horus14-wq/microagentIRC/internal/names"
)

const reviewKeyHeader = "X-Mairc-Review"

type reviewInput struct {
	Action   string `json:"action"`
	ID       string `json:"id"`
	To       string `json:"to"`
	Text     string `json:"text"`
	State    string `json:"state"`
	Op       string `json:"op"`
	TTL      int64  `json:"ttl"`
	Revision int64  `json:"revision"`
}

// A single operation cannot smuggle parameters intended for another action.
// Reject ambiguous keys before decoding into a case-insensitive Go struct.
func decodeReview(body []byte, in *reviewInput) bool {
	var fields map[string]json.RawMessage
	if !jsontext.Value(body).IsValid() || json.Unmarshal(body, &fields) != nil || json.Unmarshal(body, in) != nil {
		return false
	}
	exact := func(allowed ...string) bool {
		for name, value := range fields {
			if (name != "action" && !slices.Contains(allowed, name)) || bytes.Equal(value, []byte("null")) {
				return false
			}
		}
		return true
	}
	validID := func() bool {
		_, err := hex.DecodeString(in.ID)
		return len(in.ID) == 32 && strings.ToLower(in.ID) == in.ID && err == nil
	}
	switch in.Action {
	case "bind", "inbox":
		return exact()
	case "status":
		return exact("id") && validID()
	case "request":
		return exact("to", "text", "ttl", "op") && validInvitation(in.To, in.Text, in.Op, in.TTL)
	case "cancel":
		return exact("id", "revision", "op") && validID() && in.Revision > 0 && noticeLabel(in.Op)
	case "respond":
		switch in.State {
		case "accepted", "declined", "progress", "completed", "failed":
			return exact("id", "revision", "state", "op", "text") && validID() && in.Revision > 0 && noticeLabel(in.Op) &&
				(in.Text == "" || validReviewText(in.Text))
		}
	}
	return false
}

func validReviewText(text string) bool {
	return strings.TrimSpace(text) != "" && utf8.RuneCountInString(text) <= 256 &&
		strings.IndexFunc(text, func(r rune) bool { return !unicode.IsPrint(r) }) < 0
}

func validInvitation(to, text, op string, ttl int64) bool {
	return names.Valid(to) && validReviewText(text) && ttl > 0 && ttl <= 86400 && noticeLabel(op)
}

// The store calls this again for the actual participants. Never route to a
// revoked token, even if its machine has been issued a replacement.
func (s *server) reviewAllowed(issuer, peer string) bool {
	hash, expected, ok := strings.Cut(issuer, ":")
	if !ok || s.reviewSettings == nil || !s.reviewSettings().PrivateEnabled {
		return false
	}
	s.authMu.RLock()
	defer s.authMu.RUnlock()
	if expected == "" {
		return len(s.hub) > 0 && hash == noticeDigest(string(s.hub))
	}
	if s.machines[hash] != expected {
		return false
	}
	limit := s.limits[expected]
	if limit.ReadOnly || limit.Policy != nil && (!limit.Policy.Reviews || !limit.Policy.CanSendPrivate()) {
		return false
	}
	if peer == "" {
		return true
	}
	matches := func(name string) bool { return strings.EqualFold(name, peer) }
	if len(limit.To) > 0 && !slices.ContainsFunc(limit.To, matches) {
		return false
	}
	return limit.Policy == nil || limit.Policy.Recipients == nil || slices.ContainsFunc(limit.Policy.Recipients, matches)
}

func (s *server) reviewActor(r *http.Request, machine string) (owner, issuer string, ok bool) {
	token := strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer ")
	key := r.Header.Get(reviewKeyHeader)
	issuer = noticeDigest(token) + ":" + machine
	if len(r.Header.Values("Origin")) != 0 || len(r.Header.Values("Authorization")) != 1 ||
		len(r.Header.Values(reviewKeyHeader)) != 1 || !noticeKey(key) || key == token || !s.reviewAllowed(issuer, "") {
		return "", "", false
	}
	return noticeDigest("review:" + key), issuer, true
}

// The bearer and review key belong to this request alone. Do not store
// either in the chat session or accept authority from a tool argument.
func (s *server) reviewTaskContext(ctx context.Context, r *http.Request, machine string) context.Context {
	owner, issuer, ok := s.reviewActor(r, machine)
	if !ok {
		return mcp.WithReviewTasks(ctx, nil)
	}
	s.mu.Lock()
	db, _ := s.bindings.(core.ReviewStore)
	s.mu.Unlock()
	if db == nil {
		return mcp.WithReviewTasks(ctx, nil)
	}
	return mcp.WithReviewTasks(ctx, func(ctx context.Context, c core.ReviewCommand) (core.ReviewPage, error) {
		switch c.Action {
		case "bound", "task_status", "task_cancel":
		case "request":
			if !validInvitation(c.To, c.Text, c.Op, c.TTL) || utf8.RuneCountInString(c.Text) > s.reviewSettings().MaxPrivateLen {
				return core.ReviewPage{}, core.ErrReviewInput
			}
			if !s.reviewAllowed(issuer, c.To) {
				return core.ReviewPage{}, core.ErrReviewDenied
			}
		default:
			return core.ReviewPage{}, core.ErrReviewDenied
		}
		c.Owner, c.Issuer, c.Allow, c.Now = owner, issuer, s.reviewAllowed, s.clock.Now().UnixMilli()
		return db.ApplyReview(ctx, c)
	})
}

func (s *server) serveReviews(w http.ResponseWriter, r *http.Request, machine string) {
	w.Header().Set("Cache-Control", "no-store")
	if !method(w, r, http.MethodPost) {
		return
	}
	owner, issuer, ok := s.reviewActor(r, machine)
	if !ok {
		s.forbid(w, r, machine)
		return
	}
	body, ok := readBody(w, r)
	if !ok {
		return
	}
	var in reviewInput
	if !decodeReview(body, &in) || utf8.RuneCountInString(in.Text) > s.reviewSettings().MaxPrivateLen {
		w.WriteHeader(http.StatusBadRequest)
		return
	}
	cmd := core.ReviewCommand{
		Action: in.Action, Owner: owner, Issuer: issuer,
		ID: in.ID, To: in.To, Text: in.Text, State: in.State, Op: in.Op,
		TTL: in.TTL, Revision: in.Revision, Now: s.clock.Now().UnixMilli(), Allow: s.reviewAllowed,
	}
	s.mu.Lock()
	db, _ := s.bindings.(core.ReviewStore)
	if in.Action == "bind" && len(r.Header.Values(headerSession)) == 1 {
		sess := s.sessions[r.Header.Get(headerSession)]
		if sess != nil && sess.machine == machine && !sess.Acting {
			cmd.Name, cmd.Seat = sess.Name, sess.Seat
		}
	}
	s.mu.Unlock()
	if in.Action == "bind" && (cmd.Name == "" || cmd.Seat == "") ||
		in.Action == "request" && !s.reviewAllowed(issuer, in.To) {
		s.forbid(w, r, machine)
		return
	}
	if db == nil {
		w.WriteHeader(http.StatusServiceUnavailable)
		return
	}
	page, err := db.ApplyReview(r.Context(), cmd)
	switch {
	case errors.Is(err, core.ErrReviewDenied):
		s.forbid(w, r, machine)
	case errors.Is(err, core.ErrNoRoute):
		w.WriteHeader(http.StatusNotFound)
	case errors.Is(err, core.ErrConflict):
		w.WriteHeader(http.StatusConflict)
	case errors.Is(err, core.ErrQuota), errors.Is(err, core.ErrSendBudget):
		w.WriteHeader(http.StatusTooManyRequests)
	case err != nil:
		w.WriteHeader(http.StatusServiceUnavailable)
	default:
		w.Header().Set("Content-Type", "application/json")
		if page.Items == nil {
			page.Items = []core.Review{}
		}
		_ = json.NewEncoder(w).Encode(page)
	}
}
