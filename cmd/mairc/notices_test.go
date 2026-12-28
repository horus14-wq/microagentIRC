package main

import (
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestNoticeCLI(t *testing.T) {
	key := strings.Repeat("a", 64)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/v1/notices" || r.Method != "POST" {
			t.Error("wrong endpoint")
		}
		switch r.Header.Get("Authorization") {
		case "Bearer " + testToken:
			if r.Header.Get("X-Mairc-Inbox") == "" {
				_, _ = fmt.Fprint(w, `{"items":[],"cursor":0,"notices":1}`)
				return
			}
			if r.Header.Get("X-Mairc-Inbox") != key {
				t.Error("missing inbox")
			}
			_, _ = fmt.Fprint(w, `{"items":[]}`)
		case "Notice " + key:
			if r.Header.Get("X-Mairc-Inbox") != "" {
				t.Error("producer has inbox")
			}
			_, _ = fmt.Fprint(w, `{"items":[],"cursor":2}`)
		default:
			t.Error("unexpected authorization")
		}
	}))
	defer srv.Close()
	run := func(server *httptest.Server, owner bool, args ...string) (int, string, string) {
		env := map[string]string{"MAIRC_HOME": home(t, strings.TrimPrefix(server.URL, "http://"), owner)}
		return runWith(args, env, strings.NewReader(key+"\n"))
	}
	if code, out, err := run(srv, false, "notify", "--status", "completed", "--update", "done", "passed"); code != 0 || !strings.Contains(out, `"cursor":2`) || err != "" {
		t.Fatalf("notify %d %s %s", code, out, err)
	}
	if code, out, err := run(srv, true, "inbox", "--hook"); code != 0 || out != "" || err != "" {
		t.Fatalf("hook %d %s %s", code, out, err)
	}
	if code, out, err := run(srv, true, "doctor", "--notices"); code != 0 || !strings.Contains(out, "dry run") || err != "" {
		t.Fatal("doctor probe failed")
	}
	redirect := httptest.NewServer(http.RedirectHandler(srv.URL+"/v1/notices", http.StatusTemporaryRedirect))
	defer redirect.Close()
	if code, out, err := run(redirect, false, "notify", "--check"); code != 1 || out != "" || strings.Contains(err, key) || !strings.Contains(err, "307") {
		t.Fatal("redirect not refused safely")
	}
}
