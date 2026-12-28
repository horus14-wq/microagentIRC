package daemon

import (
	"encoding/json"
	"fmt"
	"net/http"
	"strings"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

const (
	bindReview = `{"action":"bind"}`
	invitePeer = `{"action":"request","to":"peer","text":"review change","ttl":300,"op":"ask-1"}`
	checkInbox = `{"action":"inbox"}`
)

func reviewCall(t *testing.T, f *fixture, headers map[string]string, body string, want int) []core.Review {
	t.Helper()
	rec := do(f.srv, http.MethodPost, "/v1/reviews", headers, body)
	if rec.Code != want || rec.Header().Get("Cache-Control") != "no-store" {
		t.Fatalf("review %s: got %d, want %d", body, rec.Code, want)
	}
	if want != 200 {
		if rec.Body.Len() != 0 {
			t.Fatal("refusal exposed a response body")
		}
		return nil
	}
	var page core.ReviewPage
	if err := json.Unmarshal(rec.Body.Bytes(), &page); err != nil || page.Items == nil {
		t.Fatalf("invalid page %q", rec.Body.String())
	}
	return page.Items
}

func TestReviewKeyOwnership(t *testing.T) {
	f := boundFixture(t)
	owner := map[string]string{reviewKeyHeader: strings.Repeat("1", 64)}
	reviewer := map[string]string{reviewKeyHeader: strings.Repeat("2", 64)}
	stranger := map[string]string{reviewKeyHeader: strings.Repeat("3", 64)}
	reviewCall(t, f, owner, bindReview, 403)
	owner[headerSession] = join(t, f, "author", "desk", 1, "")
	reviewer[headerSession] = join(t, f, "peer", "terminal", 2, "")
	stranger[headerSession] = join(t, f, "other", "guest", 3, "")
	for _, h := range []map[string]string{owner, reviewer, stranger} {
		reviewCall(t, f, h, bindReview, 200)
	}
	reviewCall(t, f, map[string]string{reviewKeyHeader: strings.Repeat("4", 64), headerSession: reviewer[headerSession]}, bindReview, 409)
	if got := call(t, f.srv, owner[headerSession], "irc_send", `{"to":"peer","text":"ordinary PM"}`); got != "sent" {
		t.Fatal(got)
	}
	invitation := reviewCall(t, f, owner, invitePeer, 200)[0]
	status := fmt.Sprintf(`{"action":"status","id":"%s"}`, invitation.ID)
	accept := fmt.Sprintf(`{"action":"respond","id":"%s","revision":1,"state":"accepted","op":"take"}`, invitation.ID)
	reviewCall(t, f, stranger, status, 404)
	reviewCall(t, f, stranger, accept, 404)
	reviewCall(t, f, owner, accept, 403)
	reviewCall(t, f, map[string]string{reviewKeyHeader: strings.Repeat("5", 64)}, status, 404)
	for range 2 {
		if items := reviewCall(t, f, reviewer, checkInbox, 200); len(items) != 1 || items[0] != invitation {
			t.Fatalf("inbox changed on read: %v", items)
		}
	}
	if line := call(t, f.srv, reviewer[headerSession], "irc_read", `{}`); line != "pm author: ordinary PM" {
		t.Fatal(line)
	}
	if got := call(t, f.srv, reviewer[headerSession], "irc_send", `{"to":"author","text":"review complete"}`); got != "sent" {
		t.Fatal(got)
	}
	if got := reviewCall(t, f, owner, status, 200)[0]; got != invitation {
		t.Fatal("chat changed the review", got)
	}
	delete(reviewer, headerSession)
	if got := reviewCall(t, f, reviewer, accept, 200)[0]; got.State != "accepted" || got.Revision != 2 {
		t.Fatal(got)
	}
	if rec := do(f.srv, http.MethodPost, "/v1/release", nil, `{"name":"peer"}`); rec.Code != 204 {
		t.Fatal(rec.Code)
	}
	reviewCall(t, f, reviewer, status, 404)
	reviewCall(t, f, owner, invitePeer, 404)
}

func TestReviewLivePolicyAndBudget(t *testing.T) {
	f, token := machineFixture(t)
	policy := &core.MachinePolicy{Role: "writer", Reviews: true, Send: "private", Recipients: []string{"peer"}, SendsPerMinute: 1}
	f.srv.setTokens(policyTokens(token, policy))
	_, id := attachAs(f, token, "@pc2/tmux:%1")
	if _, got := callAs(f, token, id, "irc_name", `{"name":"author"}`); got != "you are author" {
		t.Fatal(got)
	}
	owner := map[string]string{"Authorization": "Bearer " + token, headerSession: id, reviewKeyHeader: strings.Repeat("1", 64)}
	reviewer := map[string]string{headerSession: join(t, f, "peer", "terminal", 2, ""), reviewKeyHeader: strings.Repeat("2", 64)}
	reviewCall(t, f, map[string]string{headerSession: id, reviewKeyHeader: strings.Repeat("4", 64)}, bindReview, 403)
	reviewCall(t, f, owner, bindReview, 200)
	reviewCall(t, f, reviewer, bindReview, 200)
	reviewCall(t, f, owner, strings.Replace(invitePeer, "peer", "other", 1), 403)
	first := reviewCall(t, f, owner, invitePeer, 200)[0]
	if retry := reviewCall(t, f, owner, invitePeer, 200)[0]; retry != first {
		t.Fatal("retry changed the invitation")
	}
	if _, got := callAs(f, token, id, "irc_send", `{"to":"peer","text":"again"}`); got != "send budget exhausted" {
		t.Fatal("review did not share chat budget", got)
	}
	next := strings.Replace(invitePeer, "ask-1", "ask-2", 1)
	reviewCall(t, f, owner, next, 429)
	f.clock.add(time.Minute)
	reviewCall(t, f, owner, next, 200)
	status := fmt.Sprintf(`{"action":"status","id":"%s"}`, first.ID)
	for _, scope := range []core.MachinePolicy{
		{Send: "private"}, {Send: "rooms", Reviews: true}, {Send: "both", Reviews: true, Recipients: []string{"other"}},
	} {
		f.srv.setTokens(policyTokens(token, &scope))
		reviewCall(t, f, owner, status, 403)
		reviewCall(t, f, owner, invitePeer, 403)
		reviewCall(t, f, reviewer, fmt.Sprintf(`{"action":"respond","id":"%s","revision":1,"state":"accepted","op":"take"}`, first.ID), 403)
	}
	f.srv.setTokens(policyTokens(token, policy))
	disabled := seatSettings()
	disabled.PrivateEnabled = false
	f.srv.reviewSettings = func() core.Settings { return disabled }
	reviewCall(t, f, owner, status, 403)
	f.srv.reviewSettings = seatSettings
	f.srv.setTokens(policyTokens(strings.Repeat("cd", 32), policy))
	owner["Authorization"] = "Bearer " + strings.Repeat("cd", 32)
	reviewCall(t, f, owner, status, 404)
}

func TestReviewInput(t *testing.T) {
	f := boundFixture(t)
	h := map[string]string{reviewKeyHeader: strings.Repeat("4", 64)}
	for _, body := range []string{
		`{}`, `{"action":"inbox","id":""}`, `{"action":"bind","action":"inbox"}`,
		`{"action":"inbox","owner":"other"}`, `{"action":"status","id":"invalid"}`,
		strings.Replace(invitePeer, "review change", "hi\\nthere", 1),
		strings.Replace(invitePeer, "review change", strings.Repeat("界", 257), 1),
		strings.Replace(invitePeer, "300", "86401", 1), strings.Replace(invitePeer, "300", "null", 1),
		strings.Replace(invitePeer, "ask-1", "a b", 1), strings.Replace(invitePeer, "peer", "#all", 1),
	} {
		reviewCall(t, f, h, body, 400)
	}
	h["Origin"] = "https://example.invalid"
	reviewCall(t, f, h, checkInbox, 403)
}
