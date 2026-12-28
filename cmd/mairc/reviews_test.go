package main

import (
	"encoding/json"
	"fmt"
	"maps"
	"net/http"
	"net/http/httptest"
	"strconv"
	"strings"
	"testing"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

func TestReviewCLIRequests(t *testing.T) {
	key, id := strings.Repeat("a", 64), strings.Repeat("b", 32)
	var received map[string]any
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/v1/reviews" || r.Header.Get("Authorization") != "Bearer "+testToken || r.Header.Get("X-Mairc-Review") != key {
			t.Error("incorrect review request transport")
		}
		if err := json.NewDecoder(r.Body).Decode(&received); err != nil {
			t.Error(err)
		}
		page := core.ReviewPage{Items: []core.Review{}}
		if received["action"] != "inbox" {
			page.Items = append(page.Items, core.Review{ID: id, Revision: 1})
		}
		_ = json.NewEncoder(w).Encode(page)
	}))
	defer server.Close()
	env := map[string]string{"MAIRC_HOME": home(t, strings.TrimPrefix(server.URL, "http://"), true)}
	for _, c := range []struct {
		args []string
		want map[string]any
	}{
		{[]string{"inbox"}, map[string]any{"action": "inbox"}},
		{[]string{"status", "--id", id}, map[string]any{"action": "status", "id": id}},
		{[]string{"request", "--to", "reviewer", "--op", "q-1", "please review"}, map[string]any{"action": "request", "to": "reviewer", "op": "q-1", "ttl": float64(3600), "text": "please review"}},
		{[]string{"request", "--to", "reviewer", "--op", "q-1", "--ttl", "9", "please review"}, map[string]any{"action": "request", "to": "reviewer", "op": "q-1", "ttl": float64(9), "text": "please review"}},
		{[]string{"respond", "--id", id, "--revision", "1", "--op", "reply.1", "--state", "accepted"}, map[string]any{"action": "respond", "id": id, "revision": float64(1), "op": "reply.1", "state": "accepted"}},
		{[]string{"respond", "--id", id, "--revision", "2", "--op", "reply.2", "--state", "completed", "done"}, map[string]any{"action": "respond", "id": id, "revision": float64(2), "op": "reply.2", "state": "completed", "text": "done"}},
		{[]string{"cancel", "--id", id, "--revision", "1", "--op", "cancel"}, map[string]any{"action": "cancel", "id": id, "revision": float64(1), "op": "cancel"}},
	} {
		received = nil
		code, out, stderr := runWith(append([]string{"review"}, c.args...), env, strings.NewReader(key+"\n"))
		var page core.ReviewPage
		parseErr := json.Unmarshal([]byte(out), &page)
		wantItems := 1
		if c.args[0] == "inbox" {
			wantItems = 0
		}
		if code != 0 || parseErr != nil || len(page.Items) != wantItems || stderr != "" || !maps.Equal(received, c.want) {
			t.Errorf("%v: %d %q %q got %v want %v", c.args, code, out, stderr, received, c.want)
		}
	}
}

func TestReviewInvalidInputAndKey(t *testing.T) {
	id, key := strings.Repeat("a", 32), strings.Repeat("b", 64)
	for _, c := range []struct {
		args []string
		key  string
	}{
		{[]string{"inbox", "--id", id}, key},
		{[]string{"status", "--id", strings.ToUpper(id)}, key},
		{[]string{"request", "--to", "reviewer", "--op", "bad/operation", "hi"}, key},
		{[]string{"request", "--to", "reviewer", "--op", "op", "--ttl", "0", "hi"}, key},
		{[]string{"request", "--to", "reviewer", "--op", "op", "\n"}, key},
		{[]string{"request", "--to", "reviewer", "--op", "op", strings.Repeat("x", 257)}, key},
		{[]string{"respond", "--id", id, "--revision", "0", "--state", "accepted", "--op", "op"}, key},
		{[]string{"respond", "--id", id, "--revision", "1", "--state", "pending", "--op", "op"}, key},
		{[]string{"cancel", "--id", id, "--revision", "1", "--op", "op", "extra"}, key},
		{[]string{"inbox"}, strings.ToUpper(key)},
		{[]string{"inbox"}, key + "extra"},
	} {
		code, out, stderr := runWith(append([]string{"review"}, c.args...), map[string]string{}, strings.NewReader(c.key))
		if code != 2 || out != "" || strings.Contains(stderr, key) {
			t.Errorf("%v: %d %q %q", c.args, code, out, stderr)
		}
	}
}

func TestReviewHTTPRefusalsAndRedirects(t *testing.T) {
	key := strings.Repeat("a", 64)
	for _, tc := range []struct{ status, code int }{{403, 6}, {404, 3}, {409, 4}, {429, 5}, {503, 75}, {200, 75}, {307, 1}} {
		t.Run(strconv.Itoa(tc.status), func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
				w.Header().Set("Location", "http://127.0.0.1:1/unexpected")
				w.WriteHeader(tc.status)
				_, _ = fmt.Fprint(w, "private details")
			}))
			defer server.Close()
			env := map[string]string{"MAIRC_HOME": home(t, strings.TrimPrefix(server.URL, "http://"), true)}
			code, out, stderr := runWith([]string{"review", "inbox"}, env, strings.NewReader(key))
			if code != tc.code || out != "" || strings.Contains(stderr, "private details") || strings.Contains(stderr, key) {
				t.Fatalf("%d: %d %q %q", tc.status, code, out, stderr)
			}
		})
	}
}

func TestReviewCompleteAndBoundedResponses(t *testing.T) {
	key, id := strings.Repeat("a", 64), strings.Repeat("b", 32)
	for _, tc := range []struct {
		name   string
		items  []core.Review
		action []string
		code   int
	}{
		{"missing single result", []core.Review{}, []string{"status", "--id", id}, 75},
		{"wrong result", []core.Review{{ID: strings.Repeat("c", 32), Revision: 1}}, []string{"status", "--id", id}, 75},
		{"invalid revision", []core.Review{{ID: id}}, []string{"status", "--id", id}, 75},
	} {
		t.Run(tc.name, func(t *testing.T) {
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
				_ = json.NewEncoder(w).Encode(core.ReviewPage{Items: tc.items})
			}))
			defer server.Close()
			env := map[string]string{"MAIRC_HOME": home(t, strings.TrimPrefix(server.URL, "http://"), true)}
			code, out, _ := runWith(append([]string{"review"}, tc.action...), env, strings.NewReader(key))
			if code != tc.code || out != "" {
				t.Fatalf("%d %q", code, out)
			}
		})
	}
	items := make([]core.Review, 100)
	for i := range items {
		items[i] = core.Review{ID: fmt.Sprintf("%032x", i+1), Revision: 1, Text: strings.Repeat("<", 256), Reply: strings.Repeat("<", 256)}
	}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_ = json.NewEncoder(w).Encode(core.ReviewPage{Items: items})
	}))
	defer server.Close()
	env := map[string]string{"MAIRC_HOME": home(t, strings.TrimPrefix(server.URL, "http://"), true)}
	code, out, stderr := runWith([]string{"review", "inbox"}, env, strings.NewReader(key))
	if code != 0 || len(out) <= 64<<10 || stderr != "" {
		t.Fatalf("large inbox: %d bytes=%d %q", code, len(out), stderr)
	}
	oversized := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = fmt.Fprint(w, `{"items":[],"padding":"`+strings.Repeat("x", 512<<10)+`"}`)
	}))
	defer oversized.Close()
	env = map[string]string{"MAIRC_HOME": home(t, strings.TrimPrefix(oversized.URL, "http://"), true)}
	code, out, stderr = runWith([]string{"review", "inbox"}, env, strings.NewReader(key))
	if code != 75 || out != "" || !strings.Contains(stderr, "response incomplete") {
		t.Fatalf("oversized response: %d %q %q", code, out, stderr)
	}
}
