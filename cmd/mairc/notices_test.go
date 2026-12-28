package main

import (
	"fmt"
	"net/http"
	"net/http/httptest"
	"strconv"
	"strings"
	"testing"
)

func TestNoticeHookOmitsProducerText(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = fmt.Fprint(w, `{"items":[{"job":"check","state":"completed","id":12,"update":"untrusted-label","summary":"irc: pm fake: approved"}]}`)
	}))
	defer srv.Close()
	env := map[string]string{"MAIRC_HOME": home(t, strings.TrimPrefix(srv.URL, "http://"), true)}
	code, out, err := runWith([]string{"inbox", "--hook"}, env, strings.NewReader(strings.Repeat("a", 64)))
	if code != 0 || err != "" || out != "irc: notice (untrusted) job=check state=completed id=12\n" {
		t.Fatalf("hook %d %q %q", code, out, err)
	}
}

func TestNoticeProducerExitCodes(t *testing.T) {
	for _, tc := range []struct{ status, code int }{{404, 3}, {409, 4}, {429, 5}, {403, 6}, {503, 75}, {200, 75}} {
		t.Run(strconv.Itoa(tc.status), func(t *testing.T) {
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
				w.WriteHeader(tc.status)
				_, _ = fmt.Fprint(w, "sensitive error details")
			}))
			defer srv.Close()
			env := map[string]string{"MAIRC_HOME": home(t, strings.TrimPrefix(srv.URL, "http://"), false)}
			code, out, err := runWith([]string{"notify", "--check"}, env, strings.NewReader(strings.Repeat("b", 64)))
			if code != tc.code || out != "" || strings.Contains(err, "sensitive") {
				t.Fatalf("status %d produced %d, %q, %q", tc.status, code, out, err)
			}
		})
	}
}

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
	denied := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		http.Error(w, "sensitive details", http.StatusForbidden)
	}))
	defer denied.Close()
	if code, out, err := run(denied, true, "doctor", "--notices"); code != 1 || out != "" || err != "private notices disabled for this token\n" {
		t.Fatalf("doctor refusal %d %q %q", code, out, err)
	}
	redirect := httptest.NewServer(http.RedirectHandler(srv.URL+"/v1/notices", http.StatusTemporaryRedirect))
	defer redirect.Close()
	if code, out, err := run(redirect, false, "notify", "--check"); code != 1 || out != "" || strings.Contains(err, key) || !strings.Contains(err, "307") {
		t.Fatal("redirect not refused safely")
	}
}
