package core

import (
	"context"
	"errors"
	"strconv"
	"strings"
	"time"
	"unicode"
)

// Envelope is the optional versioned metadata of a modern send. It conveys no authority.
type Envelope struct {
	Version     int    `json:"v"`
	Kind        string `json:"kind"`
	ID          string `json:"id"`
	Correlation string `json:"corr"`
	State       string `json:"state,omitempty"`
	Severity    string `json:"sev,omitempty"`
	ReplyTo     string `json:"reply_to,omitempty"`
	Ref         string `json:"ref,omitempty"`
	TTL         int    `json:"ttl,omitempty"`
}

// ErrEnvelope reports invalid metadata without echoing potentially sensitive input.
var ErrEnvelope = errors.New("bad message metadata")

func atom(s string) bool {
	if len(s) == 0 || len(s) > 128 {
		return false
	}
	for _, r := range s {
		valid := r >= 'a' && r <= 'z' || r >= 'A' && r <= 'Z' || r >= '0' && r <= '9' || strings.ContainsRune("._:/-", r)
		if !valid {
			return false
		}
	}
	return true
}

// ValidCorrelation reports whether a token can identify an envelope's conversation.
func ValidCorrelation(s string) bool { return atom(s) }

// ValidEnvelopeKind reports whether the version 1 vocabulary includes kind.
func ValidEnvelopeKind(kind string) bool {
	switch kind {
	case "claim", "release", "blocked", "done", "ask", "answer", "handoff", "verify", "decision", "correction":
		return true
	}
	return false
}

// ParseEnvelope recognizes a version 1 text prefix for local display and filtering.
// A match conveys no authority. Ordinary chat can contain the same text as a structured send.
func ParseEnvelope(body string) (Envelope, string, bool) {
	header, text, ok := strings.Cut(body, " | ")
	if !ok || !strings.HasPrefix(header, "v=1 ") {
		return Envelope{}, "", false
	}
	fields := make(map[string]string)
	for _, token := range strings.Fields(header) {
		k, v, found := strings.Cut(token, "=")
		if !found || k == "" || v == "" || fields[k] != "" {
			return Envelope{}, "", false
		}
		fields[k] = v
	}
	e := Envelope{
		Version: 1, Kind: fields["kind"], ID: fields["id"], Correlation: fields["corr"],
		State: fields["state"], Severity: fields["sev"], ReplyTo: fields["reply_to"], Ref: fields["ref"],
	}
	if raw := fields["ttl"]; raw != "" {
		ttl, err := strconv.Atoi(raw)
		if err != nil || ttl < 1 {
			return Envelope{}, "", false
		}
		e.TTL = ttl
	}
	if _, err := e.Render(text); err != nil {
		return Envelope{}, "", false
	}
	return e, strings.TrimSpace(text), true
}

// Render produces a readable single line whose complete length counts towards the chat limit.
func (e Envelope) Render(text string) (string, error) {
	if e.Version != 1 || !atom(e.ID) || !atom(e.Correlation) || e.TTL < 0 || e.TTL > 86400 ||
		strings.TrimSpace(text) == "" || strings.IndexFunc(text, func(r rune) bool { return !unicode.IsPrint(r) }) >= 0 {
		return "", ErrEnvelope
	}
	if !ValidEnvelopeKind(e.Kind) || (e.Kind == "correction" && e.ReplyTo == "") {
		return "", ErrEnvelope
	}
	var prefix strings.Builder
	prefix.WriteString("v=1 kind=" + e.Kind + " id=" + e.ID + " corr=" + e.Correlation)
	for _, field := range [][2]string{{"state", e.State}, {"sev", e.Severity}, {"reply_to", e.ReplyTo}, {"ref", e.Ref}} {
		if field[1] != "" {
			if !atom(field[1]) {
				return "", ErrEnvelope
			}
			prefix.WriteString(" " + field[0] + "=" + field[1])
		}
	}
	if e.TTL != 0 {
		prefix.WriteString(" ttl=" + strconv.Itoa(e.TTL))
	}
	return prefix.String() + " | " + strings.TrimSpace(text), nil
}

// SendReceipt identifies one submission on a verified session for retry and reconciliation.
type SendReceipt struct {
	Scope, Destination, Key, Fingerprint string
	MessageID                            int64
	Accepted                             time.Time
}

// ReceiptStore atomically records a retry receipt with the room or private delivery.
type ReceiptStore interface {
	FindSend(ctx context.Context, receipt *SendReceipt, now time.Time) (bool, error)
	InsertOnce(ctx context.Context, msg Message, to []string, receipt *SendReceipt) (Message, error)
}

// StructuredSender checks ordinary permissions and limits before recording a structured message.
type StructuredSender interface {
	SendOnce(ctx context.Context, from string, to []string, text string, receipt *SendReceipt) error
}
