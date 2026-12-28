package daemon

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

type noticeInput struct {
	Action  string `json:"action"`
	Job     string `json:"job"`
	Grant   string `json:"grant"`
	TTL     int64  `json:"ttl"`
	Cursor  int64  `json:"cursor"`
	Wait    int64  `json:"wait_ms"`
	Update  string `json:"update"`
	State   string `json:"state"`
	Summary string `json:"summary"`
}

func noticeKey(s string) bool {
	if len(s) != 64 {
		return false
	}
	_, err := hex.DecodeString(s)
	return err == nil && strings.ToLower(s) == s
}

func noticeDigest(s string) string {
	digest := sha256.Sum256([]byte(s))
	return hex.EncodeToString(digest[:])
}

func noticeLabel(s string) bool {
	if len(s) == 0 || len(s) > 64 {
		return false
	}
	for _, r := range s {
		valid := r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9' || strings.ContainsRune("-_.:", r)
		if !valid {
			return false
		}
	}
	return true
}

func (in noticeInput) valid() bool {
	if in.Action != "poll" && in.Wait != 0 || in.Action != "register" && (in.Grant != "" || in.TTL != 0) ||
		in.Action != "register" && in.Action != "revoke" && in.Job != "" ||
		in.Action != "poll" && in.Action != "ack" && in.Cursor != 0 ||
		in.Action != "report" && (in.Summary != "" || in.Update != "" || in.State != "") {
		return false
	}
	switch in.Action {
	case "register":
		return noticeLabel(in.Job) && noticeKey(in.Grant) && in.TTL >= 1 && in.TTL <= 86400
	case "revoke":
		return noticeLabel(in.Job)
	case "ack":
		return in.Cursor > 0
	case "poll":
		return in.Cursor >= 0 && in.Wait >= 0 && in.Wait <= 3000
	case "hook", "status", "check", "resume":
		return in.Cursor == 0
	case "report":
		switch in.State {
		case "progress", "completed", "failed", "cancelled":
			return noticeLabel(in.Update) && strings.TrimSpace(in.Summary) != "" && utf8.RuneCountInString(in.Summary) <= 256 &&
				strings.IndexFunc(in.Summary, func(r rune) bool { return !unicode.IsPrint(r) }) < 0
		}
	}
	return false
}

// noticeIssuerAllowed rechecks the originating token on every delegated update.
// A restricted machine cannot turn a report grant into a general send.
func (s *server) noticeIssuerAllowed(issuer string) bool {
	hash, expected, valid := strings.Cut(issuer, ":")
	if !valid {
		return false
	}
	s.authMu.RLock()
	defer s.authMu.RUnlock()
	if len(s.hub) > 0 && hash == noticeDigest(string(s.hub)) {
		return expected == ""
	}
	machine, ok := s.machines[hash]
	limit := s.limits[machine]
	return ok && machine == expected && !limit.ReadOnly && len(limit.To) == 0 && (limit.Policy == nil || limit.Policy.Notices)
}

func (s *server) serveNotices(w http.ResponseWriter, r *http.Request, machine string, producer bool) {
	refuse := func() {
		if producer {
			w.WriteHeader(http.StatusForbidden)
			s.noteRefused(r.URL.Path, http.StatusForbidden, "notice")
			return
		}
		s.forbid(w, r, machine)
	}
	w.Header().Set("Cache-Control", "no-store")
	if !method(w, r, http.MethodPost) {
		return
	}
	if len(r.Header.Values("Origin")) != 0 {
		refuse()
		return
	}
	body, ok := readBody(w, r)
	if !ok {
		return
	}
	var input noticeInput
	decoder := json.NewDecoder(bytes.NewReader(body))
	decoder.DisallowUnknownFields()
	if !utf8.Valid(body) || decoder.Decode(&input) != nil || !errors.Is(decoder.Decode(new(any)), io.EOF) || !input.valid() {
		w.WriteHeader(http.StatusBadRequest)
		return
	}
	s.mu.Lock()
	db, _ := s.bindings.(core.NoticeStore)
	s.mu.Unlock()
	if db == nil {
		w.WriteHeader(http.StatusServiceUnavailable)
		return
	}
	now := s.clock.Now().UnixMilli()
	cmd := core.NoticeCommand{Action: input.Action, Job: input.Job, Update: input.Update, State: input.State, Summary: input.Summary, Cursor: input.Cursor, Now: now}
	auth := r.Header.Get("Authorization")
	if input.Action == "check" && !producer {
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusOK)
		_, _ = io.WriteString(w, `{"items":[],"cursor":0,"notices":1}`)
		return
	}
	if producer {
		grant := strings.TrimPrefix(auth, "Notice ")
		if !noticeKey(grant) || (input.Action != "report" && input.Action != "status") {
			refuse()
			return
		}
		cmd.Grant = noticeDigest(grant)
		issuer, err := db.NoticeIssuer(r.Context(), cmd.Grant)
		if err != nil && !errors.Is(err, core.ErrNoRoute) {
			w.WriteHeader(http.StatusServiceUnavailable)
			return
		}
		if err != nil || !s.noticeIssuerAllowed(issuer) {
			w.WriteHeader(http.StatusNotFound)
			return
		}
		cmd.Issuer = issuer
	} else {
		proof := r.Header.Get("X-Mairc-Inbox")
		if !noticeKey(proof) || input.Action == "report" || input.Action == "status" {
			refuse()
			return
		}
		cmd.Owner = noticeDigest(proof)
		cmd.Issuer = noticeDigest(strings.TrimPrefix(auth, "Bearer ")) + ":" + machine
		if !s.noticeIssuerAllowed(cmd.Issuer) {
			refuse()
			return
		}
		if input.Action == "register" || input.Action == "resume" {
			token := strings.TrimPrefix(auth, "Bearer ")
			if proof == input.Grant || proof == token || input.Grant == token {
				refuse()
				return
			}
			// The registered connection and its actual seat must agree. Never
			// reconstruct grant authority from caller-supplied pids or a name.
			s.mu.Lock()
			sess := s.sessions[r.Header.Get(headerSession)]
			if sess != nil && sess.machine == machine && !sess.Acting {
				cmd.Name, cmd.Seat = sess.Name, sess.Seat
			}
			s.mu.Unlock()
			if cmd.Name == "" || cmd.Seat == "" {
				refuse()
				return
			}
			cmd.Grant = noticeDigest(input.Grant)
			cmd.Origin = noticeDigest("notice:" + r.Header.Get(headerSession))
			cmd.Deadline = now + input.TTL*time.Second.Milliseconds()
		}
	}
	var page core.NoticePage
	var err error
	if input.Wait > 0 {
		page, err = s.waitInbox(r, db, cmd, time.Duration(input.Wait)*time.Millisecond)
	} else {
		page, err = db.ApplyNotice(r.Context(), cmd)
	}
	if err == nil && (cmd.Action == "report" || cmd.Action == "revoke") {
		s.noticeBell.ring()
	}
	switch {
	case errors.Is(err, core.ErrNoRoute):
		w.WriteHeader(http.StatusNotFound)
	case errors.Is(err, core.ErrConflict):
		w.WriteHeader(http.StatusConflict)
	case errors.Is(err, core.ErrQuota):
		w.WriteHeader(http.StatusTooManyRequests)
	case err != nil:
		w.WriteHeader(http.StatusServiceUnavailable)
	default:
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(page)
	}
}

// Arm before reading so a completion between the query and the wait cannot be lost.
func (s *server) waitInbox(r *http.Request, db core.NoticeStore, cmd core.NoticeCommand, wait time.Duration) (core.NoticePage, error) {
	s.mu.Lock()
	if s.noticeReaders >= 128 {
		s.mu.Unlock()
		return core.NoticePage{}, core.ErrQuota
	}
	s.noticeReaders++
	s.mu.Unlock()
	defer func() { s.mu.Lock(); s.noticeReaders--; s.mu.Unlock() }()
	timer := time.NewTimer(wait)
	defer timer.Stop()
	for {
		wake := s.noticeBell.current()
		if !s.noticeIssuerAllowed(cmd.Issuer) {
			return core.NoticePage{}, core.ErrNoRoute
		}
		cmd.Now = s.clock.Now().UnixMilli()
		page, err := db.ApplyNotice(r.Context(), cmd)
		if err != nil || page.Gap || len(page.Items) > 0 {
			return page, err
		}
		select {
		case <-wake:
		case <-timer.C:
			return page, nil
		case <-r.Context().Done():
			return core.NoticePage{}, r.Context().Err()
		}
	}
}
