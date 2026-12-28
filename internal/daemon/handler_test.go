package daemon

import (
	"bytes"
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/chat"
	"github.com/horus14-wq/microagentIRC/internal/config"
	"github.com/horus14-wq/microagentIRC/internal/core"
	"github.com/horus14-wq/microagentIRC/internal/identity"
	"github.com/horus14-wq/microagentIRC/internal/mcp"
	"github.com/horus14-wq/microagentIRC/internal/store"
	"github.com/horus14-wq/microagentIRC/internal/tools"
)

const testToken = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"

type fakeClock struct {
	mu  sync.Mutex
	now time.Time
}

func newClock() *fakeClock {
	return &fakeClock{now: time.Date(2026, 11, 17, 9, 0, 0, 0, time.UTC)}
}

func (c *fakeClock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.now
}

func (c *fakeClock) add(d time.Duration) {
	c.mu.Lock()
	c.now = c.now.Add(d)
	c.mu.Unlock()
}

// fixture is a daemon over a real store in a temporary home: h is the public Handler for black-box tests, srv an
// internal server (with a log capture) for tests that look inside. The two share the chat and the store, not the
// sessions.
type fixture struct {
	t     testing.TB
	paths config.Paths
	clock *fakeClock
	store *store.Store
	chat  *chat.Service
	srv   *server
	h     http.Handler
	logs  *[]string
}

// testSettings deliver room lines on every hook event, so one call shows both kinds.
func testSettings() core.Settings {
	s := core.DefaultSettings()
	s.CheckRoomEvery = 1
	return s
}

func newFixture(t testing.TB, settings core.Settings) *fixture {
	t.Helper()
	paths, err := config.ResolvePaths(func(key string) string {
		if key == "MAIRC_HOME" {
			return t.TempDir()
		}
		return ""
	})
	if err != nil {
		t.Fatal(err)
	}
	st, err := store.Open(t.Context(), paths.DB)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	clk := newClock()
	next := 0
	service := chat.New(t.Context(), st, clk, settings, func(n int) int { next++; return next % n })
	var logs []string
	var mu sync.Mutex
	logf := func(format string, _ ...any) {
		mu.Lock()
		logs = append(logs, format)
		mu.Unlock()
	}
	cur := &current{settings: settings}
	reload := reloader(paths.Config, service, cur, logf)
	srv := newServer(service, mcp.New(serverName, "test", tools.All(service)).WithEvents(service), testToken, "test", reload, clk, logf)
	srv.reviewSettings = cur.get
	return &fixture{
		t: t, paths: paths, clock: clk, store: st, chat: service, srv: srv,
		h: Handler(service, mcp.New(serverName, "test", tools.All(service)).WithEvents(service), testToken, "test", reload, clk), logs: &logs,
	}
}

// do sends one request with the token unless headers set Authorization themselves.
func do(h http.Handler, method, path string, headers map[string]string, body string) *httptest.ResponseRecorder {
	req := httptest.NewRequestWithContext(context.Background(), method, path, strings.NewReader(body))
	req.Header.Set("Authorization", "Bearer "+testToken)
	for k, v := range headers {
		if v == "" {
			req.Header.Del(k)
			continue
		}
		req.Header.Set(k, v)
	}
	rec := httptest.NewRecorder()
	h.ServeHTTP(rec, req)
	return rec
}

const initializeBody = `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}`

// initialize opens an MCP session with optional shim headers and returns its id.
func initialize(t testing.TB, h http.Handler, seat string, pid int) string {
	t.Helper()
	headers := map[string]string{}
	if seat != "" {
		headers[headerSeat] = seat
	}
	if pid != 0 {
		headers[headerPid] = strconv.Itoa(pid)
	}
	rec := do(h, http.MethodPost, "/mcp", headers, initializeBody)
	if rec.Code != http.StatusOK {
		t.Fatalf("initialize: %d %q", rec.Code, rec.Body.String())
	}
	id := rec.Header().Get(headerSession)
	if !regexp.MustCompile(`^[0-9a-f]{32}$`).MatchString(id) {
		t.Fatalf("session id %q", id)
	}
	return id
}

// call runs one tool in a session and returns its text.
func call(t testing.TB, h http.Handler, id, tool, args string) string {
	t.Helper()
	body := `{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"` + tool + `","arguments":` + args + `}}`
	rec := do(h, http.MethodPost, "/mcp", map[string]string{headerSession: id}, body)
	if rec.Code != http.StatusOK {
		t.Fatalf("%s: %d %q", tool, rec.Code, rec.Body.String())
	}
	var resp struct {
		Result struct {
			Content []struct {
				Text string `json:"text"`
			} `json:"content"`
		} `json:"result"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &resp); err != nil || len(resp.Result.Content) != 1 {
		t.Fatalf("%s: bad response %q", tool, rec.Body.String())
	}
	return resp.Result.Content[0].Text
}

func hook(h http.Handler, body string) *httptest.ResponseRecorder {
	return do(h, http.MethodPost, "/v1/hook", nil, body)
}

func TestAuth(t *testing.T) {
	f := newFixture(t, testSettings())
	endpoints := []struct{ method, path string }{
		{http.MethodPost, "/mcp"},
		{http.MethodGet, "/mcp"},
		{http.MethodPost, "/v1/hook"},
		{http.MethodPost, "/v1/reload"},
		{http.MethodGet, "/v1/status"},
	}
	tokens := []struct{ name, header string }{
		{"missing", ""},
		{"wrong", "Bearer " + strings.Repeat("0", 64)},
		{"not bearer", testToken},
		{"empty bearer", "Bearer "},
	}
	for _, e := range endpoints {
		for _, tok := range tokens {
			t.Run(e.method+" "+e.path+" "+tok.name, func(t *testing.T) {
				rec := do(f.h, e.method, e.path, map[string]string{"Authorization": tok.header}, initializeBody)
				if rec.Code != http.StatusUnauthorized || rec.Body.Len() != 0 {
					t.Fatalf("got %d %q, want 401 and an empty body", rec.Code, rec.Body.String())
				}
			})
		}
	}
	t.Run("healthz needs no token", func(t *testing.T) {
		rec := do(f.h, http.MethodGet, "/healthz", map[string]string{"Authorization": ""}, "")
		if rec.Code != http.StatusOK || rec.Body.String() != "ok" {
			t.Fatalf("got %d %q, want 200 ok", rec.Code, rec.Body.String())
		}
	})
}

func TestMCP(t *testing.T) {
	f := newFixture(t, testSettings())
	id := initialize(t, f.h, "", 0)
	list := `{"jsonrpc":"2.0","id":7,"method":"tools/list"}`
	cases := []struct {
		name     string
		method   string
		session  string
		body     string
		wantCode int
		wantBody string // exact; "" with wantList false means empty
		wantList bool
	}{
		{"tools/list with the session", http.MethodPost, id, list, http.StatusOK, "", true},
		{"unknown session", http.MethodPost, strings.Repeat("f", 32), list, http.StatusNotFound, "", false},
		{"missing session", http.MethodPost, "", list, http.StatusBadRequest, "", false},
		{"notification", http.MethodPost, id, `{"jsonrpc":"2.0","method":"notifications/initialized"}`, http.StatusAccepted, "", false},
		{"GET", http.MethodGet, id, "", http.StatusMethodNotAllowed, "", false},
		{"DELETE", http.MethodDelete, id, "", http.StatusMethodNotAllowed, "", false},
		{"65 KiB body", http.MethodPost, id, `{"x":"` + strings.Repeat("a", 65<<10) + `"}`, http.StatusRequestEntityTooLarge, "", false},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			rec := do(f.h, tc.method, "/mcp", map[string]string{headerSession: tc.session}, tc.body)
			if rec.Code != tc.wantCode {
				t.Fatalf("code %d, want %d (%q)", rec.Code, tc.wantCode, rec.Body.String())
			}
			if tc.wantList {
				srv := mcp.New(serverName, "test", tools.All(f.chat))
				want := `{"jsonrpc":"2.0","id":7,"result":` + string(srv.ToolListBytes()) + `}`
				if rec.Body.String() != want {
					t.Fatalf("body %q, want %q", rec.Body.String(), want)
				}
				if ct := rec.Header().Get("Content-Type"); ct != "application/json" {
					t.Fatalf("content type %q", ct)
				}
				return
			}
			if rec.Body.String() != tc.wantBody {
				t.Fatalf("body %q, want %q", rec.Body.String(), tc.wantBody)
			}
		})
	}
	t.Run("initialize answers json with a session id", func(t *testing.T) {
		rec := do(f.h, http.MethodPost, "/mcp", nil, initializeBody)
		note, _ := json.Marshal(mcp.Instructions) // the server's note to the model (bead mairc-bq0)
		want := `{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},` +
			`"serverInfo":{"name":"mairc","version":"test"},"instructions":` + string(note) + `}}`
		if rec.Code != http.StatusOK || rec.Body.String() != want || rec.Header().Get("Content-Type") != "application/json" {
			t.Fatalf("got %d %q %q", rec.Code, rec.Header().Get("Content-Type"), rec.Body.String())
		}
		if got := rec.Header().Get(headerSession); got == "" || got == id {
			t.Fatalf("session id %q", got)
		}
	})
}

func TestHookDelivery(t *testing.T) {
	cases := []struct {
		name string
		body string
	}{
		{"by pid", `{"pids":[999,4242],"event":"PostToolUse"}`},
		{"by seat", `{"pids":[999],"seat":"tmux:%2","event":"PostToolUse"}`},
		{"by name", `{"name":"bob","event":"PostToolUse"}`},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			f := newFixture(t, testSettings())
			a := initialize(t, f.h, "tmux:%1", 4141)
			b := initialize(t, f.h, "tmux:%2", 4242)
			if got := call(t, f.h, a, "irc_name", `{"name":"alice"}`); got != "you are alice" {
				t.Fatal(got)
			}
			if got := call(t, f.h, b, "irc_name", `{"name":"bob"}`); got != "you are bob" {
				t.Fatal(got)
			}
			// B's first hook loads its state; nothing is due yet.
			if rec := hook(f.h, tc.body); rec.Code != http.StatusNoContent {
				t.Fatalf("before: %d %q", rec.Code, rec.Body.String())
			}
			if got := call(t, f.h, a, "irc_send", `{"text":"hello all"}`); got != "sent" {
				t.Fatal(got)
			}
			if got := call(t, f.h, a, "irc_send", `{"text":"psst","to":"bob"}`); got != "sent" {
				t.Fatal(got)
			}
			rec := hook(f.h, tc.body)
			if rec.Code != http.StatusOK || rec.Body.String() != "pm alice: psst\nroom alice: hello all" {
				t.Fatalf("got %d %q", rec.Code, rec.Body.String())
			}
			if ct := rec.Header().Get("Content-Type"); ct != "text/plain; charset=utf-8" {
				t.Fatalf("content type %q", ct)
			}
			if rec := hook(f.h, tc.body); rec.Code != http.StatusNoContent || rec.Body.Len() != 0 {
				t.Fatalf("again: %d %q", rec.Code, rec.Body.String())
			}
		})
	}
}

func TestHookResolution(t *testing.T) {
	f := newFixture(t, testSettings())
	// Two agents started by one parent process (pid 7) are ambiguous; each also has a pid of its own.
	x := initialize(t, f.srv, "seat-x", 7)
	y := initialize(t, f.srv, "seat-y", 7)
	z := initialize(t, f.srv, "seat-z", 8)
	initialize(t, f.srv, "", 9)
	for id, name := range map[string]string{x: "xavier", y: "yvonne", z: "zelda"} {
		if got := call(t, f.srv, id, "irc_name", `{"name":"`+name+`"}`); got != "you are "+name {
			t.Fatal(got)
		}
	}
	cases := []struct {
		name string
		req  hookRequest
		want string
	}{
		{"explicit name wins", hookRequest{Name: "nora", Pids: []int{8}, Seat: "seat-x"}, "nora"},
		{"first known pid", hookRequest{Pids: []int{1000, 8}, Seat: "seat-x"}, "zelda"},
		{"ambiguous pid falls through to the next pid", hookRequest{Pids: []int{7, 8}}, "zelda"},
		{"ambiguous pid falls through to the seat", hookRequest{Pids: []int{7}, Seat: "seat-y"}, "yvonne"},
		// mairc-qg6: an agent whose own process has only an unnamed session is unnamed; it does not take another
		// agent's name through a shared seat (this case resolved to "xavier" before).
		{"unnamed session pid stops the walk", hookRequest{Pids: []int{9}, Seat: "seat-x"}, ""},
		{"unnamed session pid stops before a named parent", hookRequest{Pids: []int{9, 8}, Seat: "seat-z"}, ""},
		{"nothing known", hookRequest{Pids: []int{7, 9}, Seat: "seat-none"}, ""},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			got, err := f.srv.resolve(t.Context(), tc.req)
			if err != nil || got != tc.want {
				t.Fatalf("got %q %v, want %q", got, err, tc.want)
			}
		})
	}
}

// mairc-qg6: an agent CLI started from another agent's shell (a child process tree under the parent CLI, sharing its
// seat) must not resolve to the parent's name, before its own shim attaches (only the parent's pid is known on its
// chain, but deeper than the parent's own hooks reach it) or after (an unnamed session of its own stops the walk).
// The parent's own hook with a new session id (/clear, resume) still resolves to the parent.
func TestAChildAgentCLIDoesNotTakeItsParentsName(t *testing.T) {
	f := newFixture(t, testSettings())
	const parent, c1, c2 = 500, 520, 510
	a := initialize(t, f.srv, "seat-p", parent)
	if got := call(t, f.srv, a, "irc_name", `{"name":"alice"}`); got != "you are alice" {
		t.Fatal(got)
	}
	resolve := func(session string, pids ...int) string {
		t.Helper()
		got, err := f.srv.resolve(t.Context(), hookRequest{Pids: pids, Seat: "seat-p", Session: session})
		if err != nil {
			t.Fatal(err)
		}
		return got
	}
	bound := func(session string) string {
		f.srv.mu.Lock()
		defer f.srv.mu.Unlock()
		if b := f.srv.bound[session]; b != nil {
			return b.name
		}
		return ""
	}
	// The parent's own hook: its pid is the first in its chain.
	if got := resolve("sess-a1", parent, 1); got != "alice" {
		t.Fatalf("parent's hook resolved to %q", got)
	}
	// A child whose shim has not attached yet: only the parent's pid is known, two levels deeper.
	if got := resolve("sess-child", c1, c2, parent, 1); got != "" || bound("sess-child") != "" {
		t.Fatalf("child before its shim: %q, bound %q", got, bound("sess-child"))
	}
	// The child's shim attaches (its CLI is c2) unnamed: the walk stops there.
	initialize(t, f.srv, "seat-p", c2)
	if got := resolve("sess-child", c1, c2, parent, 1); got != "" || bound("sess-child") != "" {
		t.Fatalf("child after its shim: %q, bound %q", got, bound("sess-child"))
	}
	// The parent's own hook with a new session id at the same depth (/clear) still resolves and binds.
	if got := resolve("sess-a2", parent, 1); got != "alice" || bound("sess-a2") != "alice" {
		t.Fatalf("parent's new session: %q, bound %q", got, bound("sess-a2"))
	}
}

func TestHookUnnamed(t *testing.T) {
	f := newFixture(t, testSettings())
	cases := []struct {
		name     string
		body     string
		wantCode int
		wantBody string
	}{
		{"no body", ``, http.StatusNoContent, ""},
		{"empty object", `{}`, http.StatusNoContent, ""},
		{"other event", `{"pids":[5],"seat":"s","event":"PostToolUse"}`, http.StatusNoContent, ""},
		{"session start", `{"pids":[5],"seat":"s","event":"SessionStart"}`, http.StatusOK, "irc: call irc_name to join"},
		{"session start again", `{"event":"SessionStart"}`, http.StatusOK, "irc: call irc_name to join"},
		{"bad json", `{"pids":"x"`, http.StatusNoContent, ""},
		{"65 KiB body", `{"seat":"` + strings.Repeat("a", 65<<10) + `"}`, http.StatusRequestEntityTooLarge, ""},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			rec := hook(f.h, tc.body)
			if rec.Code != tc.wantCode || rec.Body.String() != tc.wantBody {
				t.Fatalf("got %d %q, want %d %q", rec.Code, rec.Body.String(), tc.wantCode, tc.wantBody)
			}
		})
	}
}

// mairc-oq2: the room's topic comes first on SessionStart, named or not, once after it changes, and not again; the
// tools show it at the head of irc_read and irc_who.
func TestHookTopic(t *testing.T) {
	f := newFixture(t, testSettings())
	a := initialize(t, f.srv, "seat-a", 4241)
	b := initialize(t, f.srv, "seat-b", 4242)
	if got := call(t, f.srv, a, "irc_name", `{"name":"alice"}`); got != "you are alice" {
		t.Fatal(got)
	}
	if got := call(t, f.srv, b, "irc_name", `{"name":"bob"}`); got != "you are bob" {
		t.Fatal(got)
	}
	if rec := hook(f.srv, `{"name":"bob"}`); rec.Code != http.StatusNoContent {
		t.Fatalf("no topic yet: %d %q", rec.Code, rec.Body.String())
	}
	if got := call(t, f.srv, a, "irc_send", `{"text":"x","to":"bob","topic":true}`); got != "topic is for the room" {
		t.Fatal(got)
	}
	if got := call(t, f.srv, a, "irc_send", `{"text":"goal: ship rc5","topic":true}`); got != "topic set" {
		t.Fatal(got)
	}
	const line = "topic alice: goal: ship rc5"
	for _, c := range []struct {
		name, body string
		code       int
		want       string
	}{
		{"unnamed session start", `{"pids":[5],"seat":"s","event":"SessionStart"}`, http.StatusOK, line + "\n" + joinLine},
		{"after the change", `{"name":"bob"}`, http.StatusOK, line + "\nroom alice: goal: ship rc5"},
		{"not repeated", `{"name":"bob"}`, http.StatusNoContent, ""},
		{"session start", `{"name":"bob","event":"SessionStart"}`, http.StatusOK, line},
		{"the setter", `{"name":"alice"}`, http.StatusNoContent, ""},
	} {
		if rec := hook(f.srv, c.body); rec.Code != c.code || rec.Body.String() != c.want {
			t.Fatalf("%s: %d %q, want %d %q", c.name, rec.Code, rec.Body.String(), c.code, c.want)
		}
	}
	if got := call(t, f.srv, b, "irc_who", `{}`); got != line+"\nalice\nbob" {
		t.Fatalf("irc_who = %q", got)
	}
	if got := call(t, f.srv, b, "irc_read", `{"n":1}`); got != line+"\nroom alice: goal: ship rc5" {
		t.Fatalf("irc_read = %q", got)
	}
	f.clock.add(time.Minute)
	if got := call(t, f.srv, a, "irc_send", `{"text":"goal: ship rc6","topic":true}`); got != "topic set" {
		t.Fatal(got)
	}
	if rec := hook(f.srv, `{"name":"bob"}`); rec.Code != http.StatusOK ||
		rec.Body.String() != "topic alice: goal: ship rc6\nroom alice: goal: ship rc6" {
		t.Fatalf("after a second change: %d %q", rec.Code, rec.Body.String())
	}
	f.clock.add(time.Minute)
	if got := call(t, f.srv, b, "irc_send", `{"text":"","topic":true}`); got != "topic cleared" {
		t.Fatal(got)
	}
	if rec := hook(f.srv, `{"pids":[5],"seat":"s","event":"SessionStart"}`); rec.Body.String() != joinLine {
		t.Fatalf("cleared: %q", rec.Body.String())
	}
}

// TestHookEmptyTouchesNoDatabase closes the store under a warmed-up agent: the empty path still answers 204 and
// logs nothing, so it never reached the database.
func TestHookEmptyTouchesNoDatabase(t *testing.T) {
	f := newFixture(t, testSettings())
	b := initialize(t, f.srv, "seat-b", 4242)
	if got := call(t, f.srv, b, "irc_name", `{"name":"bob"}`); got != "you are bob" {
		t.Fatal(got)
	}
	for _, body := range []string{`{"name":"bob"}`, `{"pids":[4242]}`} {
		if rec := hook(f.srv, body); rec.Code != http.StatusNoContent {
			t.Fatalf("warm-up: %d", rec.Code)
		}
	}
	if err := f.store.Close(); err != nil {
		t.Fatal(err)
	}
	for _, body := range []string{`{"name":"bob"}`, `{"pids":[4242]}`, `{"pids":[1]}`, `{"event":"SessionStart"}`} {
		rec := hook(f.srv, body)
		if rec.Code == http.StatusOK && rec.Body.String() == joinLine {
			continue
		}
		if rec.Code != http.StatusNoContent {
			t.Fatalf("%s: %d %q", body, rec.Code, rec.Body.String())
		}
	}
	if len(*f.logs) != 0 {
		t.Fatalf("logged %q: the empty path touched the database", *f.logs)
	}
	// Control: a lookup that needs the database fails and is logged, still silently.
	// (A seat no live session is attached from: one that is resolves from memory since bead mairc-648.)
	if rec := hook(f.srv, `{"seat":"seat-elsewhere"}`); rec.Code != http.StatusNoContent || len(*f.logs) != 1 {
		t.Fatalf("control: %d, logs %q", rec.Code, *f.logs)
	}
}

func TestSeatRemembersName(t *testing.T) {
	f := newFixture(t, testSettings())
	first := initialize(t, f.srv, "tmux:%5", 0)
	if got := call(t, f.srv, first, "irc_name", `{"name":"carol"}`); got != "you are carol" {
		t.Fatal(got)
	}
	cases := []struct {
		name, seat string
		pid        int
		wantName   string
	}{
		{"same seat", "tmux:%5", 5555, "carol"},
		{"other seat", "tmux:%6", 6666, ""},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			id := initialize(t, f.srv, tc.seat, tc.pid)
			f.srv.mu.Lock()
			got := f.srv.sessions[id].Name
			f.srv.mu.Unlock()
			if got != tc.wantName {
				t.Fatalf("Session.Name %q, want %q", got, tc.wantName)
			}
			// The pid index learned the name at initialize, without a tool call.
			if name, _, _ := f.srv.nameForPids(identity.HostOf(tc.seat), []int{tc.pid}); name != tc.wantName {
				t.Fatalf("pid resolves to %q, want %q", name, tc.wantName)
			}
		})
	}
}

func TestReload(t *testing.T) {
	f := newFixture(t, testSettings())
	id := initialize(t, f.h, "", 0)
	if got := call(t, f.h, id, "irc_name", `{"name":"dave"}`); got != "you are dave" {
		t.Fatal(got)
	}
	steps := []struct {
		name     string
		file     string
		wantCode int
		wantBody string
	}{
		{"valid file applies", `{"max_public_len": 5, "public_cooldown_s": 0}`, http.StatusNoContent, ""},
		{"invalid file keeps the old value", `{"max_public_len": 0}`, http.StatusBadRequest, "max_public_len: must be between 1 and 999"},
		{"unknown key keeps the old value", `{"max_public_lenx": 9}`, http.StatusBadRequest, "unknown setting: max_public_lenx"},
	}
	for _, st := range steps {
		t.Run(st.name, func(t *testing.T) {
			if err := os.WriteFile(f.paths.Config, []byte(st.file), 0o600); err != nil {
				t.Fatal(err)
			}
			rec := do(f.h, http.MethodPost, "/v1/reload", nil, "")
			if rec.Code != st.wantCode || rec.Body.String() != st.wantBody {
				t.Fatalf("got %d %q, want %d %q", rec.Code, rec.Body.String(), st.wantCode, st.wantBody)
			}
			if got := call(t, f.h, id, "irc_send", `{"text":"sixsix"}`); got != "too long 6/5" {
				t.Fatalf("send: %q", got)
			}
			if got := call(t, f.h, id, "irc_send", `{"text":"five5"}`); got != "sent" {
				t.Fatalf("send: %q", got)
			}
		})
	}
}

// mairc-name-case-0fj: names keep their case and are one name without it. The first taker sets the spelling;
// another place cannot take the name in another case; addressing ignores case; the holder respells it.
func TestNamesKeepTheirCase(t *testing.T) {
	f := newFixture(t, testSettings())
	bob := initialize(t, f.h, "seat-b", 0)
	alice := initialize(t, f.h, "seat-a", 0)
	steps := []struct{ id, tool, args, want string }{
		{bob, "irc_name", `{"name":"Bob"}`, "you are Bob"},
		{alice, "irc_name", `{"name":"bob"}`, "name taken"},
		{alice, "irc_name", `{"name":"alice"}`, "you are alice"},
		{bob, "irc_name", `{"name":"bob"}`, "you are Bob"},
		{alice, "irc_send", `{"text":"hi","to":"BOB"}`, "sent"},
		{bob, "irc_read", `{}`, "pm alice: hi"},
		{bob, "irc_name", `{"name":"BOB"}`, "you are BOB"},
		{alice, "irc_who", `{}`, "alice\nBOB"},
		{alice, "irc_name", `{"name":"ROOM"}`, "bad name: use letters, 0-9, _ or -, 2-24 chars, letter first"},
	}
	for i, st := range steps {
		if got := call(t, f.h, st.id, st.tool, st.args); got != st.want {
			t.Fatalf("step %d %s %s = %q, want %q", i, st.tool, st.args, got, st.want)
		}
	}
}

func TestStatus(t *testing.T) {
	f := newFixture(t, testSettings())
	a := initialize(t, f.h, "", 0)
	initialize(t, f.h, "", 0)
	if got := call(t, f.h, a, "irc_name", `{"name":"erin"}`); got != "you are erin" {
		t.Fatal(got)
	}
	// who_calls counts irc_who calls and nothing else (mairc-hyl: `mairc doctor --live` watches it rise).
	for range 2 {
		if got := call(t, f.h, a, "irc_who", `{}`); got != "erin" {
			t.Fatal(got)
		}
	}
	if got := call(t, f.h, a, "irc_read", `{}`); got != "nothing new" {
		t.Fatal(got)
	}
	f.clock.add(90*time.Second + 400*time.Millisecond)
	cases := []struct {
		name, method string
		wantCode     int
		wantBody     string
	}{
		{"GET", http.MethodGet, http.StatusOK, `{"version":"test","uptime_s":90,"agents":1,"sessions":2,"who_calls":2}`},
		{"POST", http.MethodPost, http.StatusMethodNotAllowed, ""},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			rec := do(f.h, tc.method, "/v1/status", nil, "")
			if rec.Code != tc.wantCode || rec.Body.String() != tc.wantBody {
				t.Fatalf("got %d %q, want %d %q", rec.Code, rec.Body.String(), tc.wantCode, tc.wantBody)
			}
			if tc.wantCode == http.StatusOK && rec.Header().Get("Content-Type") != "application/json" {
				t.Fatalf("content type %q", rec.Header().Get("Content-Type"))
			}
		})
	}
}

// TestProtocolDoc checks that docs/protocol.md documents exactly the endpoints this handler serves, with their
// status codes and headers.
func TestProtocolDoc(t *testing.T) {
	raw, err := os.ReadFile(filepath.Join("..", "..", "docs", "protocol.md"))
	if err != nil {
		t.Fatal(err)
	}
	doc := string(raw)
	var endpoints []string
	for line := range strings.SplitSeq(doc, "\n") {
		if strings.HasPrefix(line, "### `") {
			endpoints = append(endpoints, line)
		}
	}
	want := []string{
		"### `GET /healthz`",
		"### `POST /mcp`",
		"### `POST /v1/hook`",
		"### `POST /v1/reload`",
		"### `POST /v1/release`", // mairc-c49
		"### `GET /v1/status`",
		"### `GET /v1/watch`", // added by bead mairc-648
		"### `GET /v1/tail`",  // mairc-un9
	}
	if strings.Join(endpoints, "\n") != strings.Join(want, "\n") {
		t.Fatalf("endpoint headings %q, want %q", endpoints, want)
	}
	for _, s := range []string{
		"Authorization: Bearer", headerSession, headerSeat, headerPid, headerHookSession, "hook_session",
		"`200`", "`202`", "`204`", "`400`", "`401`", "`404`", "`405`", "`413`",
		"`" + joinLine + "`", `{"version":"...","uptime_s":N,"agents":N,"sessions":N,"who_calls":N}`,
		// The hook body gained `session` and `claimed` (bead mairc-seat-0fk).
		`{"pids":[int,...],"seat":"...","name":"...","event":"...","session":"...","claimed":"..."}`,
		`{"id":N,"at_ms":N,"room":"team","sender":"bob","machine":"spoke1","body":"yes, moved"}`, "application/x-ndjson",
		"`since_ms`", "Query `room`",
	} {
		if !strings.Contains(doc, s) {
			t.Errorf("docs/protocol.md does not mention %q", s)
		}
	}
}

func BenchmarkHookEmpty(b *testing.B) {
	f := newFixture(b, testSettings())
	id := initialize(b, f.h, "seat-b", 4242)
	if got := call(b, f.h, id, "irc_name", `{"name":"bob"}`); got != "you are bob" {
		b.Fatal(got)
	}
	body := []byte(`{"pids":[4242],"seat":"seat-b","event":"PostToolUse"}`)
	b.ReportAllocs()
	for b.Loop() {
		req := httptest.NewRequestWithContext(b.Context(), http.MethodPost, "/v1/hook", bytes.NewReader(body))
		req.Header.Set("Authorization", "Bearer "+testToken)
		rec := httptest.NewRecorder()
		f.h.ServeHTTP(rec, req)
		if rec.Code != http.StatusNoContent {
			b.Fatal(rec.Code)
		}
	}
}

// modernMeta is the _meta every 2026-07-28 request carries.
const modernMeta = `"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}`

// modernCall sends a 2026-07-28 tools/call with the headers that revision requires, plus extra ones.
func modernCall(h http.Handler, extra map[string]string, tool, args string) *httptest.ResponseRecorder {
	headers := map[string]string{headerProtocolVersion: "2026-07-28", headerMethod: "tools/call", headerName: tool}
	for k, v := range extra {
		headers[k] = v
	}
	body := `{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"` + tool + `","arguments":` + args + `,` +
		modernMeta + `}}`
	return do(h, http.MethodPost, "/mcp", headers, body)
}

// modernText is the text of a modern tools/call result, which must say it is complete.
func modernText(t *testing.T, rec *httptest.ResponseRecorder) string {
	t.Helper()
	var resp struct {
		Result struct {
			ResultType string `json:"resultType"`
			Content    []struct {
				Text string `json:"text"`
			} `json:"content"`
		} `json:"result"`
	}
	if rec.Code != http.StatusOK || json.Unmarshal(rec.Body.Bytes(), &resp) != nil ||
		resp.Result.ResultType != "complete" || len(resp.Result.Content) != 1 {
		t.Fatalf("%d %s", rec.Code, rec.Body.String())
	}
	return resp.Result.Content[0].Text
}

// No browser may drive the daemon, in either era (mairc-pvc).
func TestARequestWithAnOriginIsRefused(t *testing.T) {
	f := newFixture(t, core.DefaultSettings())
	for _, body := range []string{
		initializeBody,
		`{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{` + modernMeta + `}}`,
	} {
		rec := do(f.h, http.MethodPost, "/mcp", map[string]string{
			"Origin":              "https://evil.example",
			headerProtocolVersion: "2026-07-28", headerMethod: "server/discover",
		}, body)
		if rec.Code != http.StatusForbidden {
			t.Fatalf("%s: %d", body, rec.Code)
		}
	}
}

// A modern request's headers must repeat its body; otherwise 400 with -32020 (mairc-pvc).
func TestModernHeadersMustMatchTheBody(t *testing.T) {
	f := newFixture(t, core.DefaultSettings())
	const mismatch = `{"jsonrpc":"2.0","id":9,"error":{"code":-32020,"message":"header mismatch"}}`
	cases := []struct {
		name    string
		headers map[string]string
		code    int
	}{
		{"all match", nil, http.StatusOK},
		{"no version header", map[string]string{headerProtocolVersion: ""}, http.StatusBadRequest},
		{"other version header", map[string]string{headerProtocolVersion: "2025-06-18"}, http.StatusBadRequest},
		{"no method header", map[string]string{headerMethod: ""}, http.StatusBadRequest},
		{"other method header", map[string]string{headerMethod: "tools/list"}, http.StatusBadRequest},
		{"no name header", map[string]string{headerName: ""}, http.StatusBadRequest},
		{"other name header", map[string]string{headerName: "irc_send"}, http.StatusBadRequest},
	}
	for _, c := range cases {
		rec := modernCall(f.h, c.headers, "irc_who", `{}`)
		if rec.Code != c.code {
			t.Errorf("%s: %d %s", c.name, rec.Code, rec.Body.String())
			continue
		}
		if c.code == http.StatusBadRequest && rec.Body.String() != mismatch {
			t.Errorf("%s: %s", c.name, rec.Body.String())
		}
	}
	// discover names nothing, so it needs no Mcp-Name.
	rec := do(f.h, http.MethodPost, "/mcp", map[string]string{
		headerProtocolVersion: "2026-07-28",
		headerMethod:          "server/discover",
	}, `{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{`+modernMeta+`}}`)
	if rec.Code != http.StatusOK || !strings.Contains(rec.Body.String(), `"supportedVersions":["2026-07-28"]`) {
		t.Fatalf("discover: %d %s", rec.Code, rec.Body.String())
	}
	// An unsupported version whose header agrees is the version error, with its 400.
	rec = do(f.h, http.MethodPost, "/mcp", map[string]string{
		headerProtocolVersion: "2027-01-01",
		headerMethod:          "tools/list",
	}, `{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2027-01-01","io.modelcontextprotocol/clientCapabilities":{}}}}`)
	if rec.Code != http.StatusBadRequest || !strings.Contains(rec.Body.String(), `"code":-32022`) {
		t.Fatalf("version: %d %s", rec.Code, rec.Body.String())
	}
	// A modern notification is accepted with nothing sent back.
	rec = do(f.h, http.MethodPost, "/mcp", map[string]string{
		headerProtocolVersion: "2026-07-28",
		headerMethod:          "notifications/cancelled",
	}, `{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1,`+modernMeta+`}}`)
	if rec.Code != http.StatusAccepted || rec.Body.Len() != 0 {
		t.Fatalf("notification: %d %q", rec.Code, rec.Body.String())
	}
}

// A modern request without a session is who its seat is: the seat's remembered name, and irc_name in a fresh seat
// sticks for that seat's next request. Nothing is stored for it (mairc-pvc).
func TestAModernRequestWithoutASessionIsItsSeat(t *testing.T) {
	f := boundFixture(t)
	owl := initialize(t, f.h, "@pc/tmux:%2", 0)
	if got := call(t, f.h, owl, "irc_name", `{"name":"owl"}`); got != "you are owl" {
		t.Fatal(got)
	}
	fox := initialize(t, f.h, "@pc/tmux:%1", 0) // not watched: not live, so the seat is free again
	if got := call(t, f.h, fox, "irc_name", `{"name":"fox"}`); got != "you are fox" {
		t.Fatal(got)
	}
	f.srv.mu.Lock()
	before := len(f.srv.sessions)
	f.srv.mu.Unlock()

	seatOf := func(seat string) map[string]string { return map[string]string{headerSeat: seat} }
	if got := modernText(t, modernCall(f.h, seatOf("@pc/tmux:%1"), "irc_send", `{"text":"from fox","to":"owl"}`)); got != "sent" {
		t.Fatalf("send as fox: %q", got)
	}
	if got := call(t, f.h, owl, "irc_read", `{}`); got != "pm fox: from fox" {
		t.Fatalf("owl read %q", got)
	}
	// A fresh seat has no name until irc_name, which then holds for its next request.
	if got := modernText(t, modernCall(f.h, seatOf("@pc/tmux:%3"), "irc_send", `{"text":"x","to":"owl"}`)); got != "no name: call irc_name" {
		t.Fatalf("nameless send: %q", got)
	}
	if got := modernText(t, modernCall(f.h, seatOf("@pc/tmux:%3"), "irc_name", `{"name":"elk"}`)); got != "you are elk" {
		t.Fatalf("irc_name: %q", got)
	}
	if got := modernText(t, modernCall(f.h, seatOf("@pc/tmux:%3"), "irc_send", `{"text":"from elk","to":"owl"}`)); got != "sent" {
		t.Fatalf("send as elk: %q", got)
	}
	if got := call(t, f.h, owl, "irc_read", `{}`); got != "pm elk: from elk" {
		t.Fatalf("owl read %q", got)
	}
	f.srv.mu.Lock()
	after := len(f.srv.sessions)
	f.srv.mu.Unlock()
	if after != before {
		t.Fatalf("sessions %d -> %d: a request without a session was stored", before, after)
	}
	// A modern request with a session id is that session, as mairc's shim sends it.
	if got := modernText(t, modernCall(f.h, map[string]string{headerSession: fox}, "irc_send", `{"text":"again","to":"owl"}`)); got != "sent" {
		t.Fatalf("send on the session: %q", got)
	}
	if got := call(t, f.h, owl, "irc_read", `{}`); got != "pm fox: again" {
		t.Fatalf("owl read %q", got)
	}
	if rec := modernCall(f.h, map[string]string{headerSession: "nope"}, "irc_who", `{}`); rec.Code != http.StatusNotFound {
		t.Fatalf("unknown session: %d", rec.Code)
	}
}
