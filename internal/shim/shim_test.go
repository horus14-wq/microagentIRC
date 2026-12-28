package shim

import (
	"bytes"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

func TestReviewCredentialScope(t *testing.T) {
	key := strings.Repeat("a", 64)
	s := &shim{o: Options{BaseURL: "http://example.test", ReviewKey: key}}
	for _, tc := range []struct {
		version, method, name string
		init, want            bool
	}{
		{"2026-07-28", "server/discover", "", false, true},
		{"2026-07-28", "tools/list", "", false, true},
		{"2026-07-28", "tools/call", "irc_review", false, true},
		{"2026-07-28", "tasks/get", "", false, true},
		{"2026-07-28", "tasks/cancel", "", false, true},
		{"2026-07-28", "tasks/update", "", false, true},
		{"2026-07-28", "tools/call", "irc_send", false, false},
		{"2026-07-28", "events/stream", "", false, false},
		{"2026-07-28", "initialize", "", false, false},
		{"2026-07-28", "tools/list", "", true, false},
		{"2025-06-18", "tools/list", "", false, false},
	} {
		req, err := s.request(context.Background(), nil, tc.init, &modernRequest{version: tc.version, method: tc.method, name: tc.name})
		if err != nil {
			t.Fatal(err)
		}
		if (req.Header.Get("X-Mairc-Review") == key) != tc.want {
			t.Fatalf("incorrect scope for %s %s", tc.method, tc.name)
		}
	}
	req, err := s.request(context.Background(), nil, false, nil)
	if err != nil || req.Header.Get("X-Mairc-Review") != "" {
		t.Fatal("credential on legacy request")
	}
	s.o.ReviewKey = "invalid"
	req, err = s.request(context.Background(), nil, false, &modernRequest{version: "2026-07-28", method: "tools/list"})
	if err != nil || req.Header.Get("X-Mairc-Review") != "" {
		t.Fatal("invalid credential forwarded")
	}
	s.o.ReviewKey, s.o.Token = key, key
	req, err = s.request(context.Background(), nil, false, &modernRequest{version: "2026-07-28", method: "tools/list"})
	if err != nil || req.Header.Get("X-Mairc-Review") != "" {
		t.Fatal("bearer token forwarded as review credential")
	}
}

func TestReviewCredentialDoesNotFollowRedirect(t *testing.T) {
	var reached atomic.Bool
	dest := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { reached.Store(true) }))
	defer dest.Close()
	src := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Redirect(w, r, dest.URL, http.StatusTemporaryRedirect)
	}))
	defer src.Close()
	s := &shim{o: Options{BaseURL: src.URL, ReviewKey: strings.Repeat("a", 64)}, client: src.Client()}
	resp, err := s.post(context.Background(), nil, false, &modernRequest{version: "2026-07-28", method: "tools/list"})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode != http.StatusTemporaryRedirect || reached.Load() {
		t.Fatal("credentialed redirect followed")
	}
}

func TestReviewCredentialForwardedByStdio(t *testing.T) {
	key := strings.Repeat("a", 64)
	var headers []string
	_, srv := newFakeDaemon(t, func(_ reqSeen, r *http.Request) (int, string, http.Header) {
		headers = append(headers, r.Header.Get("X-Mairc-Review"))
		h := http.Header{}
		h.Set("Mcp-Session-Id", "session")
		return http.StatusOK, `{"jsonrpc":"2.0","id":1,"result":{}}`, h
	})
	modern := `"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}`
	input := `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{` + modern + `,"name":"irc_review"}}` + "\n" +
		`{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{` + modern + `,"name":"irc_send"}}` + "\n"
	var output bytes.Buffer
	if err := runShim(Options{BaseURL: srv.URL, ReviewKey: key, In: strings.NewReader(input), Out: &output}); err != nil {
		t.Fatal(err)
	}
	if !slices.Equal(headers, []string{"", key, ""}) {
		t.Fatal("review credential was not scoped to the modern review call")
	}
}

// reqSeen records what the fake daemon observed on POST /mcp.
type reqSeen struct {
	auth      string
	seat      string
	pid       string
	sessionID string
	body      string
}

// fakeDaemon serves /healthz and a scripted /mcp.
type fakeDaemon struct {
	t       *testing.T
	handler func(reqSeen, *http.Request) (int, string, http.Header)
	seen    chan reqSeen
	watches chan string // the session id of each watch the shim opened
	up      atomic.Bool
}

func newFakeDaemon(t *testing.T, handler func(reqSeen, *http.Request) (int, string, http.Header)) (*fakeDaemon, *httptest.Server) {
	d := &fakeDaemon{t: t, handler: handler, seen: make(chan reqSeen, 32), watches: make(chan string, 32)}
	d.up.Store(true)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == healthPath {
			if !d.up.Load() {
				w.WriteHeader(http.StatusServiceUnavailable)
				return
			}
			w.WriteHeader(http.StatusOK)
			return
		}
		if r.URL.Path == watchPath {
			// The shim's watch (bead mairc-648) is not one of the scripted /mcp exchanges: it is counted apart
			// and held open until the shim goes away, as the daemon holds it.
			d.watches <- r.Header.Get("Mcp-Session-Id")
			w.WriteHeader(http.StatusOK)
			w.(http.Flusher).Flush()
			<-r.Context().Done()
			return
		}
		body, _ := io.ReadAll(r.Body)
		seen := reqSeen{
			auth:      r.Header.Get("Authorization"),
			seat:      r.Header.Get("X-Mairc-Seat"),
			pid:       r.Header.Get("X-Mairc-Pid"),
			sessionID: r.Header.Get("Mcp-Session-Id"),
			body:      string(body),
		}
		d.seen <- seen
		code, text, hdr := d.handler(seen, r)
		for k, vs := range hdr {
			for _, v := range vs {
				w.Header().Add(k, v)
			}
		}
		w.WriteHeader(code)
		if text != "" {
			_, _ = w.Write([]byte(text))
		}
	}))
	t.Cleanup(srv.Close)
	return d, srv
}

func runShim(o Options) error {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	if o.StartDaemon == nil {
		o.StartDaemon = func() error { return nil }
	}
	return Run(ctx, o)
}

func outLines(b *bytes.Buffer) []string {
	s := strings.TrimSuffix(b.String(), "\n")
	if s == "" {
		return nil
	}
	return strings.Split(s, "\n")
}

func TestForwardsInitializeThenToolsList(t *testing.T) {
	d, srv := newFakeDaemon(t, func(s reqSeen, _ *http.Request) (int, string, http.Header) {
		var m map[string]json.RawMessage
		_ = json.Unmarshal([]byte(s.body), &m)
		method := ""
		_ = json.Unmarshal(m["method"], &method)
		h := http.Header{}
		if method == "initialize" {
			h.Set("Mcp-Session-Id", "sess-abc")
			return http.StatusOK, `{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}`, h
		}
		return http.StatusOK, `{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}`, h
	})
	var out bytes.Buffer
	in := strings.NewReader(
		`{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}` + "\n" +
			`{"jsonrpc":"2.0","id":2,"method":"tools/list"}` + "\n")
	err := runShim(Options{BaseURL: srv.URL, Token: "tok", Seat: "tmux:%9", AgentPID: 4242, In: in, Out: &out})
	if err != nil {
		t.Fatal(err)
	}
	lines := outLines(&out)
	if len(lines) != 2 {
		t.Fatalf("out = %q", out.String())
	}
	if !strings.Contains(lines[0], `"id":1`) || !strings.Contains(lines[1], `"tools":[]`) {
		t.Fatalf("lines = %v", lines)
	}
	first := <-d.seen
	if first.auth != "Bearer tok" || first.seat != "tmux:%9" || first.pid != "4242" || first.sessionID != "" {
		t.Fatalf("initialize headers = %+v", first)
	}
	second := <-d.seen
	if second.sessionID != "sess-abc" || second.seat != "" || second.pid != "" {
		t.Fatalf("tools/list headers = %+v", second)
	}
}

func TestNotificationWritesNothing(t *testing.T) {
	_, srv := newFakeDaemon(t, func(_ reqSeen, _ *http.Request) (int, string, http.Header) {
		return http.StatusAccepted, "", nil
	})
	var out bytes.Buffer
	in := strings.NewReader(`{"jsonrpc":"2.0","method":"notifications/initialized"}` + "\n")
	if err := runShim(Options{BaseURL: srv.URL, Token: "t", In: in, Out: &out}); err != nil {
		t.Fatal(err)
	}
	if out.Len() != 0 {
		t.Fatalf("notification produced output %q", out.String())
	}
}

func TestStartsDaemonWhenDown(t *testing.T) {
	d, srv := newFakeDaemon(t, func(_ reqSeen, _ *http.Request) (int, string, http.Header) {
		return http.StatusOK, `{"jsonrpc":"2.0","id":1,"result":{}}`, nil
	})
	d.up.Store(false)
	starts := 0
	var out bytes.Buffer
	in := strings.NewReader(`{"jsonrpc":"2.0","id":1,"method":"ping"}` + "\n")
	err := Run(context.Background(), Options{
		BaseURL: srv.URL, Token: "t", In: in, Out: &out,
		// The daemon comes up as it is started, so the shim's first health check after the start finds it.
		StartDaemon: func() error { starts++; d.up.Store(true); return nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	if starts != 1 {
		t.Fatalf("StartDaemon called %d times", starts)
	}
	if len(outLines(&out)) != 1 {
		t.Fatalf("out = %q", out.String())
	}
}

func TestDaemonNeverComesUp(t *testing.T) {
	d, srv := newFakeDaemon(t, func(_ reqSeen, _ *http.Request) (int, string, http.Header) {
		t.Error("a request reached the daemon while it was down")
		return 500, "", nil
	})
	d.up.Store(false)
	var out bytes.Buffer
	in := strings.NewReader(
		`{"jsonrpc":"2.0","id":7,"method":"tools/list"}` + "\n" +
			`{"jsonrpc":"2.0","id":"abc-1","method":"tools/list"}` + "\n" +
			`{"jsonrpc":"2.0","method":"notifications/x"}` + "\n")
	err := Run(context.Background(), Options{
		BaseURL: srv.URL, Token: "t", In: in, Out: &out,
		StartDaemon: func() error { return nil },
	})
	if err != nil {
		t.Fatal(err)
	}
	lines := outLines(&out)
	if len(lines) != 2 {
		t.Fatalf("out = %q", out.String())
	}
	for i, id := range []string{"7", `"abc-1"`} {
		var m map[string]json.RawMessage
		if err := json.Unmarshal([]byte(lines[i]), &m); err != nil {
			t.Fatalf("line %d not JSON: %v", i, err)
		}
		if string(m["id"]) != id || !strings.Contains(lines[i], "-32000") ||
			!strings.Contains(lines[i], "mairc daemon unavailable") {
			t.Fatalf("line %d = %q, want -32000 echoing id %s", i, lines[i], id)
		}
	}
}

func TestStructuredSendDoesNotReplayAcrossSessions(t *testing.T) {
	var sends atomic.Int32
	_, srv := newFakeDaemon(t, func(s reqSeen, _ *http.Request) (int, string, http.Header) {
		if strings.Contains(s.body, "initialize") {
			h := http.Header{}
			h.Set("Mcp-Session-Id", "session")
			return http.StatusOK, `{"jsonrpc":"2.0","id":1,"result":{}}`, h
		}
		sends.Add(1)
		return http.StatusNotFound, "", nil
	})
	var out bytes.Buffer
	in := strings.NewReader(`{"jsonrpc":"2.0","id":1,"method":"initialize"}
{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"irc_send","_meta":{"mairc/message":{"v":1},"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}
`)
	if err := runShim(Options{BaseURL: srv.URL, Token: "t", In: in, Out: &out}); err != nil || sends.Load() != 1 || !strings.Contains(out.String(), "unavailable") {
		t.Fatalf("replayed or silently dropped send: %v %d %s", err, sends.Load(), out.String())
	}
}

func TestDaemonRestartReinitializes(t *testing.T) {
	var calls atomic.Int32
	_, srv := newFakeDaemon(t, func(s reqSeen, _ *http.Request) (int, string, http.Header) {
		n := calls.Add(1)
		var m map[string]json.RawMessage
		_ = json.Unmarshal([]byte(s.body), &m)
		method := ""
		_ = json.Unmarshal(m["method"], &method)
		h := http.Header{}
		switch {
		case method == "initialize":
			h.Set("Mcp-Session-Id", "sess-"+strings.Repeat("x", int(n)))
			return http.StatusOK, `{"jsonrpc":"2.0","id":1,"result":{}}`, h
		case n == 2: // the request after initialize: the daemon "restarted", session unknown
			return http.StatusNotFound, "", nil
		default:
			return http.StatusOK, `{"jsonrpc":"2.0","id":9,"result":{"tools":["irc_who"]}}`, h
		}
	})
	var out bytes.Buffer
	in := strings.NewReader(
		`{"jsonrpc":"2.0","id":1,"method":"initialize"}` + "\n" +
			`{"jsonrpc":"2.0","id":9,"method":"tools/list"}` + "\n")
	err := runShim(Options{BaseURL: srv.URL, Token: "t", In: in, Out: &out})
	if err != nil {
		t.Fatal(err)
	}
	// initialize, failed tools/list, re-initialize, retried tools/list.
	if calls.Load() != 4 {
		t.Fatalf("daemon saw %d posts, want 4", calls.Load())
	}
	lines := outLines(&out)
	if len(lines) != 2 || !strings.Contains(lines[1], "irc_who") {
		t.Fatalf("out = %v", lines)
	}
}

func TestBigLinePasses(t *testing.T) {
	_, srv := newFakeDaemon(t, func(s reqSeen, _ *http.Request) (int, string, http.Header) {
		return http.StatusOK, s.body, nil
	})
	var out bytes.Buffer
	big := `{"jsonrpc":"2.0","id":1,"method":"x","pad":"` + strings.Repeat("y", 1<<20-64) + `"}`
	err := runShim(Options{BaseURL: srv.URL, Token: "t", In: strings.NewReader(big + "\n"), Out: &out})
	if err != nil {
		t.Fatal(err)
	}
	if strings.TrimSpace(out.String()) != big {
		t.Fatalf("1 MiB line: got %d bytes", out.Len())
	}
	for _, l := range outLines(&out) {
		if !json.Valid([]byte(l)) {
			t.Fatal("non-JSON line written to Out")
		}
	}
}

func TestInvalidJSONForwarded(t *testing.T) {
	_, srv := newFakeDaemon(t, func(_ reqSeen, _ *http.Request) (int, string, http.Header) {
		return http.StatusOK, `{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}`, nil
	})
	var out bytes.Buffer
	err := runShim(Options{BaseURL: srv.URL, Token: "t", In: strings.NewReader("not json\n"), Out: &out})
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(out.String(), "parse error") {
		t.Fatalf("out = %q", out.String())
	}
}

func TestEOFReturnsNil(t *testing.T) {
	_, srv := newFakeDaemon(t, func(_ reqSeen, _ *http.Request) (int, string, http.Header) {
		return http.StatusOK, "{}", nil
	})
	var out bytes.Buffer
	if err := runShim(Options{BaseURL: srv.URL, Token: "t", In: strings.NewReader(""), Out: &out}); err != nil {
		t.Fatalf("EOF = %v", err)
	}
	// And a final line without a trailing newline is still forwarded.
	err := runShim(Options{BaseURL: srv.URL, Token: "t", In: strings.NewReader(`{"jsonrpc":"2.0","id":1,"method":"ping"}`), Out: &out})
	if err != nil || !strings.Contains(out.String(), "{}") {
		t.Fatalf("no-newline line: err=%v out=%q", err, out.String())
	}
}

// The shim announces a watch on initialize, opens one for each session it gets, and sends the seat the daemon put
// in force when it initializes again after a daemon restart.
func TestTheShimWatchesItsSessionAndKeepsTheSeatItWasGiven(t *testing.T) {
	var inits atomic.Int32
	var failed atomic.Bool
	initSeats := make(chan string, 4)
	announced := make(chan string, 4)
	d, srv := newFakeDaemon(t, func(s reqSeen, r *http.Request) (int, string, http.Header) {
		var m map[string]json.RawMessage
		_ = json.Unmarshal([]byte(s.body), &m)
		method := ""
		_ = json.Unmarshal(m["method"], &method)
		h := http.Header{}
		if method == "initialize" {
			n := inits.Add(1)
			initSeats <- s.seat
			announced <- r.Header.Get("X-Mairc-Watch")
			h.Set("Mcp-Session-Id", "sess-"+strconv.Itoa(int(n)))
			h.Set("X-Mairc-Seat", "seat-a#0011aabb") // the daemon made the seat this session's own
			return http.StatusOK, `{"jsonrpc":"2.0","id":1,"result":{}}`, h
		}
		if failed.CompareAndSwap(false, true) {
			return http.StatusNotFound, "", h // the daemon restarted and forgot the session
		}
		return http.StatusOK, `{"jsonrpc":"2.0","id":9,"result":{"tools":[]}}`, h
	})
	// The agent CLI keeps the shim's stdin open until the watches have been seen: a watch lives as long as the shim.
	in, feed := io.Pipe()
	done := make(chan error, 1)
	go func() {
		done <- runShim(Options{BaseURL: srv.URL, Token: "t", Seat: "seat-a", In: in, Out: io.Discard})
	}()
	if _, err := io.WriteString(feed, `{"jsonrpc":"2.0","id":1,"method":"initialize"}`+"\n"+
		`{"jsonrpc":"2.0","id":9,"method":"tools/list"}`+"\n"); err != nil {
		t.Fatal(err)
	}
	defer func() {
		_ = feed.Close()
		if err := <-done; err != nil {
			t.Errorf("the shim ended with %v", err)
		}
	}()
	if first, second := <-initSeats, <-initSeats; first != "seat-a" || second != "seat-a#0011aabb" {
		t.Fatalf("initialize sent seats %q then %q", first, second)
	}
	if first, second := <-announced, <-announced; first != "1" || second != "1" {
		t.Fatalf("X-Mairc-Watch on initialize: %q then %q", first, second)
	}
	// The session in use, sess-2, is watched. sess-1's watch opens in its own goroutine and is ended when the 404
	// replaces sess-1, so it reaches the daemon only if it got there first; either way is right.
	timeout := time.After(5 * time.Second)
	for watched := []string{}; !slices.Contains(watched, "sess-2"); {
		select {
		case got := <-d.watches:
			if got != "sess-1" && got != "sess-2" {
				t.Fatalf("a watch for session %q", got)
			}
			watched = append(watched, got)
		case <-timeout:
			t.Fatalf("no watch for sess-2; watches seen: %v", watched)
		}
	}
}

// A 401 means the token was changed (`mairc token rotate`): the shim reads the token file again and retries once
// with what it finds, so the agent keeps working without a restart. With the same token there it does not retry.
func TestAChangedTokenIsPickedUpOnA401(t *testing.T) {
	var posts atomic.Int32
	_, srv := newFakeDaemon(t, func(s reqSeen, _ *http.Request) (int, string, http.Header) {
		posts.Add(1)
		if s.auth != "Bearer new-token" {
			return http.StatusUnauthorized, "", nil
		}
		return http.StatusOK, `{"jsonrpc":"2.0","id":9,"result":{"tools":[]}}`, http.Header{"Mcp-Session-Id": {"sess-1"}}
	})
	var out bytes.Buffer
	reads := 0
	o := Options{
		BaseURL: srv.URL, Token: "old-token", Out: &out,
		In:        strings.NewReader(`{"jsonrpc":"2.0","id":9,"method":"tools/list"}` + "\n"),
		ReadToken: func() (string, error) { reads++; return "new-token", nil },
	}
	if err := runShim(o); err != nil {
		t.Fatal(err)
	}
	if lines := outLines(&out); len(lines) != 1 || !strings.Contains(lines[0], `"tools":[]`) || posts.Load() != 2 || reads != 1 {
		t.Fatalf("out %v, %d posts, %d token reads; want the answer after one retry", outLines(&out), posts.Load(), reads)
	}

	// The file still holds the refused token: one attempt, and the usual error.
	posts.Store(0)
	out.Reset()
	o.In = strings.NewReader(`{"jsonrpc":"2.0","id":9,"method":"tools/list"}` + "\n")
	o.ReadToken = func() (string, error) { return "old-token", nil }
	if err := runShim(o); err != nil {
		t.Fatal(err)
	}
	if lines := outLines(&out); len(lines) != 1 || !strings.Contains(lines[0], "mairc daemon unavailable") || posts.Load() != 1 {
		t.Fatalf("out %v, %d posts; want the unavailable error after one attempt", outLines(&out), posts.Load())
	}
}

// A spoke's shim reaches the hub over HTTPS (setting hub, bead mairc-y17): the same exchanges, through TLS.
func TestForwardsOverHTTPS(t *testing.T) {
	var sawTLS atomic.Bool
	srv := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		sawTLS.Store(r.TLS != nil)
		switch r.URL.Path {
		case healthPath:
			w.WriteHeader(http.StatusOK)
		case watchPath:
			w.WriteHeader(http.StatusOK)
			w.(http.Flusher).Flush()
			<-r.Context().Done()
		default:
			body, _ := io.ReadAll(r.Body)
			if strings.Contains(string(body), `"initialize"`) {
				w.Header().Set("Mcp-Session-Id", "s1")
				_, _ = w.Write([]byte(`{"jsonrpc":"2.0","id":1,"result":{}}`))
				return
			}
			if r.Header.Get("Mcp-Session-Id") != "s1" {
				w.WriteHeader(http.StatusNotFound)
				return
			}
			_, _ = w.Write([]byte(`{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}`))
		}
	}))
	t.Cleanup(srv.Close)
	var out bytes.Buffer
	in := strings.NewReader(`{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}` + "\n" +
		`{"jsonrpc":"2.0","id":2,"method":"tools/list"}` + "\n")
	client := srv.Client()
	client.Timeout = 10 * time.Second
	ctx, cancel := context.WithCancel(context.Background())
	t.Cleanup(cancel) // ends the watch before the server closes (cleanups run last-in, first-out)
	err := Run(ctx, Options{BaseURL: srv.URL, Token: "t", Seat: "s", In: in, Out: &out, Client: client})
	if err != nil {
		t.Fatal(err)
	}
	if lines := outLines(&out); len(lines) != 2 || !strings.Contains(lines[1], `"tools":[]`) || !sawTLS.Load() {
		t.Fatalf("out %q, TLS %v", out.String(), sawTLS.Load())
	}
}

// With no way to start a daemon (a spoke whose hub is unreachable), every request is answered at once with the
// daemon-unavailable error.
func TestUnreachableHubIsAnUnavailableDaemon(t *testing.T) {
	srv := httptest.NewTLSServer(http.NotFoundHandler())
	url := srv.URL
	srv.Close() // nothing listens there any more
	var out bytes.Buffer
	in := strings.NewReader(`{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}` + "\n")
	if err := Run(context.Background(), Options{BaseURL: url, Token: "t", In: in, Out: &out}); err != nil {
		t.Fatal(err)
	}
	if got := strings.TrimSpace(out.String()); got != `{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"mairc daemon unavailable"}}` {
		t.Fatalf("out %q", got)
	}
}

// A modern (2026-07-28) client sends no initialize: the shim opens the daemon session itself, with this agent's
// seat, process id and watch, then forwards each request on it with the headers that revision requires. A modern
// error comes back with HTTP 400 and is passed on, not turned into "daemon unavailable" (mairc-pvc).
func TestAModernClientGetsASessionTheShimOpens(t *testing.T) {
	const meta = `"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}`
	type headers struct{ version, method, name string }
	got := make(chan headers, 8)
	d, srv := newFakeDaemon(t, func(s reqSeen, r *http.Request) (int, string, http.Header) {
		h := http.Header{}
		if strings.Contains(s.body, `"method":"initialize"`) {
			h.Set("Mcp-Session-Id", "s1")
			return http.StatusOK, `{"jsonrpc":"2.0","id":"mairc-stdio","result":{}}`, h
		}
		got <- headers{r.Header.Get("MCP-Protocol-Version"), r.Header.Get("Mcp-Method"), r.Header.Get("Mcp-Name")}
		if strings.Contains(s.body, `"id":2`) {
			return http.StatusBadRequest, `{"jsonrpc":"2.0","id":2,"error":{"code":-32022,"message":"unsupported protocol version"}}`, h
		}
		return http.StatusOK, `{"jsonrpc":"2.0","id":1,"result":{"resultType":"complete","content":[]}}`, h
	})
	// stdin stays open until the watch is seen: a watch lives as long as the shim, and one the shim ends on its way
	// out may never reach the daemon.
	var out bytes.Buffer
	in, feed := io.Pipe()
	done := make(chan error, 1)
	go func() {
		done <- runShim(Options{BaseURL: srv.URL, Token: "t", Seat: "tmux:%3", AgentPID: 77, In: in, Out: &out})
	}()
	stop := sync.OnceValue(func() error {
		_ = feed.Close()
		return <-done
	})
	defer func() { _ = stop() }()
	if _, err := io.WriteString(feed,
		`{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"irc_who","arguments":{},`+meta+`}}`+"\n"+
			`{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{`+meta+`}}`+"\n"); err != nil {
		t.Fatal(err)
	}
	select {
	case id := <-d.watches:
		if id != "s1" {
			t.Fatalf("watch on %q", id)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("no watch was opened")
	}
	if err := stop(); err != nil {
		t.Fatal(err)
	}
	lines := outLines(&out)
	if len(lines) != 2 || !strings.Contains(lines[0], `"resultType":"complete"`) || !strings.Contains(lines[1], `-32022`) {
		t.Fatalf("out %q", out.String())
	}
	init := <-d.seen
	if !strings.Contains(init.body, `"id":"mairc-stdio"`) || init.seat != "tmux:%3" || init.pid != "77" {
		t.Fatalf("own initialize: %+v", init)
	}
	for i, want := range []headers{{"2026-07-28", "tools/call", "irc_who"}, {"2026-07-28", "tools/list", ""}} {
		if s := <-d.seen; s.sessionID != "s1" {
			t.Fatalf("request %d on session %q", i, s.sessionID)
		}
		if h := <-got; h != want {
			t.Fatalf("request %d headers %+v, want %+v", i, h, want)
		}
	}
}

// lineWriter hands each write (the shim writes whole lines) to a channel.
type lineWriter chan string

func (w lineWriter) Write(b []byte) (int, error) {
	w <- string(b)
	return len(b), nil
}

// streamDaemon is a daemon whose events/stream answers with server-sent events the test sends through frames,
// until the shim goes away (ended gets a value) or frames is closed. Every other request is answered at once.
func streamDaemon(t *testing.T, frames chan string, ended chan struct{}, cancelled chan string) *httptest.Server {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case healthPath:
			return
		case watchPath:
			w.WriteHeader(http.StatusOK)
			w.(http.Flusher).Flush()
			<-r.Context().Done()
			return
		}
		body, _ := io.ReadAll(r.Body)
		var msg struct {
			ID     json.RawMessage `json:"id"`
			Method string          `json:"method"`
		}
		_ = json.Unmarshal(body, &msg)
		switch {
		case msg.Method == "initialize":
			w.Header().Set("Mcp-Session-Id", "s1")
			_, _ = w.Write([]byte(`{"jsonrpc":"2.0","id":"mairc-stdio","result":{}}`))
		case msg.Method == "notifications/cancelled":
			cancelled <- string(body)
			w.WriteHeader(http.StatusAccepted)
		case r.Header.Get("Mcp-Method") == "events/stream" && r.Header.Get("Mcp-Name") == "mairc.pm":
			w.Header().Set("Content-Type", "text/event-stream")
			_, _ = w.Write([]byte("data: {\"active\":1}\n\n"))
			w.(http.Flusher).Flush()
			for {
				select {
				case f, ok := <-frames:
					if !ok {
						return
					}
					_, _ = w.Write([]byte("data: " + f + "\n\n"))
					w.(http.Flusher).Flush()
				case <-r.Context().Done():
					ended <- struct{}{}
					return
				}
			}
		default:
			_, _ = w.Write([]byte(`{"jsonrpc":"2.0","id":` + string(msg.ID) + `,"result":{}}`))
		}
	}))
	t.Cleanup(srv.Close)
	return srv
}

// An events/stream runs beside the line loop: each server-sent event reaches the agent as one line while other
// requests keep flowing; notifications/cancelled or the end of stdin ends it without an answer; a stream the
// daemon ends is answered as unavailable (mairc-sti).
func TestAnEventStreamRunsBesideTheLoop(t *testing.T) {
	const meta = `"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}`
	const open = `{"jsonrpc":"2.0","id":"st","method":"events/stream","params":{"name":"mairc.pm",` + meta + `}}` + "\n"
	const call = `{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"irc_who","arguments":{},` + meta + `}}` + "\n"
	const cancel = `{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"st"}}` + "\n"
	cases := []struct {
		name string
		end  func(t *testing.T, stdin io.WriteCloser, frames chan string, cancelled chan string)
		last string // what the agent hears when the stream ends
	}{
		{"cancelled", func(t *testing.T, stdin io.WriteCloser, _, cancelled chan string) {
			_, _ = io.WriteString(stdin, cancel)
			if got := <-cancelled; !strings.Contains(got, `"requestId":"st"`) {
				t.Errorf("the daemon was told %q", got)
			}
		}, ""},
		{"stdin ends", func(_ *testing.T, stdin io.WriteCloser, _, _ chan string) { _ = stdin.Close() }, ""},
		{
			"the daemon ends it", func(_ *testing.T, _ io.WriteCloser, frames, _ chan string) { close(frames) },
			`{"jsonrpc":"2.0","id":"st","error":{"code":-32000,"message":"mairc daemon unavailable"}}` + "\n",
		},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			frames, ended, cancelled := make(chan string), make(chan struct{}, 1), make(chan string, 1)
			srv := streamDaemon(t, frames, ended, cancelled)
			stdin, stdinW := io.Pipe()
			out := make(lineWriter, 16)
			done := make(chan error, 1)
			go func() {
				done <- runShim(Options{BaseURL: srv.URL, Token: "t", Seat: "tmux:%3", In: stdin, Out: out})
			}()
			_, _ = io.WriteString(stdinW, open)
			if got := <-out; got != "{\"active\":1}\n" {
				t.Fatalf("first line %q", got)
			}
			_, _ = io.WriteString(stdinW, call)
			if got := <-out; got != `{"jsonrpc":"2.0","id":5,"result":{}}`+"\n" {
				t.Fatalf("a call while the stream is open: %q", got)
			}
			frames <- `{"n":2}`
			if got := <-out; got != "{\"n\":2}\n" {
				t.Fatalf("second frame %q", got)
			}
			c.end(t, stdinW, frames, cancelled)
			if c.last != "" {
				if got := <-out; got != c.last {
					t.Fatalf("at the end %q, want %q", got, c.last)
				}
			} else {
				<-ended // the daemon saw the stream go
			}
			_ = stdinW.Close()
			if err := <-done; err != nil {
				t.Fatal(err)
			}
			if len(out) != 0 {
				t.Fatalf("more was written: %q", <-out)
			}
		})
	}
}
