package daemon

import (
	"bufio"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/config"
	"github.com/horus14-wq/microagentIRC/internal/core"
)

// eventRequest is a modern events/* request from a seat, with the headers that revision requires.
func eventRequest(method, event, seat, params string) (map[string]string, string) {
	headers := map[string]string{
		headerProtocolVersion: "2026-07-28", headerMethod: method, headerName: event, headerSeat: seat,
	}
	body := `{"jsonrpc":"2.0","id":"e1","method":"` + method + `","params":{"name":"` + event + `",` + params +
		modernMeta + `}}`
	return headers, body
}

// pollResult is what an events/poll result says.
type pollResult struct {
	Events []struct {
		EventID string `json:"eventId"`
		Data    struct {
			Line string `json:"line"`
		} `json:"data"`
	} `json:"events"`
	Cursor    string `json:"cursor"`
	Truncated bool   `json:"truncated"`
}

// MCP Events over HTTP (mairc-sti): a poll sees the private messages sent to the caller's name and marks nothing
// read; Mcp-Name must repeat params.name.
func TestEventsPollOverHTTP(t *testing.T) {
	f := boundFixture(t)
	seatOf := func(seat string) map[string]string { return map[string]string{headerSeat: seat} }
	for seat, name := range map[string]string{"@pc/tmux:%1": "fox", "@pc/tmux:%2": "owl"} {
		if got := modernText(t, modernCall(f.srv, seatOf(seat), "irc_name", `{"name":"`+name+`"}`)); got != "you are "+name {
			t.Fatal(got)
		}
	}
	poll := func(cursor string) pollResult {
		t.Helper()
		headers, body := eventRequest("events/poll", "mairc.pm", "@pc/tmux:%1", `"arguments":{},"cursor":`+cursor+`,`)
		rec := do(f.srv, http.MethodPost, "/mcp", headers, body)
		var resp struct {
			Result pollResult `json:"result"`
		}
		if rec.Code != http.StatusOK || json.Unmarshal(rec.Body.Bytes(), &resp) != nil {
			t.Fatalf("poll: %d %s", rec.Code, rec.Body.String())
		}
		return resp.Result
	}
	now := poll("null")
	if len(now.Events) != 0 || now.Cursor == "" {
		t.Fatalf("from now: %+v", now)
	}
	if got := modernText(t, modernCall(f.srv, seatOf("@pc/tmux:%2"), "irc_send", `{"text":"hello fox","to":"fox"}`)); got != "sent" {
		t.Fatal(got)
	}
	after := poll(`"` + now.Cursor + `"`)
	if len(after.Events) != 1 || after.Events[0].Data.Line != "pm owl: hello fox" || after.Truncated ||
		after.Cursor != after.Events[0].EventID {
		t.Fatalf("after the send: %+v", after)
	}
	// The poll marked nothing read: irc_read still delivers it.
	if got := modernText(t, modernCall(f.srv, seatOf("@pc/tmux:%1"), "irc_read", `{}`)); got != "pm owl: hello fox" {
		t.Fatalf("irc_read after the poll: %q", got)
	}

	headers, body := eventRequest("events/poll", "mairc.pm", "@pc/tmux:%1", "")
	headers[headerName] = "mairc.room"
	if rec := do(f.srv, http.MethodPost, "/mcp", headers, body); rec.Code != http.StatusBadRequest ||
		!strings.Contains(rec.Body.String(), `"code":-32020`) {
		t.Fatalf("Mcp-Name mismatch: %d %s", rec.Code, rec.Body.String())
	}
}

// events/stream over HTTP: server-sent events with active, the backlog, an event as soon as a message is sent, a
// heartbeat when the (injected) timer fires; it ends when the client goes away and when the daemon stops. A stream
// that cannot start is answered as JSON.
func TestEventsStreamOverHTTP(t *testing.T) {
	f := boundFixture(t)
	fire := make(chan time.Time)
	var mu sync.Mutex
	var asked []time.Duration
	f.srv.timer = func(d time.Duration) (<-chan time.Time, func() bool) {
		mu.Lock()
		asked = append(asked, d)
		mu.Unlock()
		return fire, func() bool { return true }
	}
	ts := httptest.NewServer(f.srv)
	defer ts.Close()
	seatOf := func(seat string) map[string]string { return map[string]string{headerSeat: seat} }
	for seat, name := range map[string]string{"@pc/tmux:%1": "fox", "@pc/tmux:%2": "owl"} {
		if got := modernText(t, modernCall(f.srv, seatOf(seat), "irc_name", `{"name":"`+name+`"}`)); got != "you are "+name {
			t.Fatal(got)
		}
	}
	if got := modernText(t, modernCall(f.srv, seatOf("@pc/tmux:%2"), "irc_send", `{"text":"before","to":"fox"}`)); got != "sent" {
		t.Fatal(got)
	}

	open := func(ctx context.Context, seat, params string) *http.Response {
		t.Helper()
		headers, body := eventRequest("events/stream", "mairc.pm", seat, params)
		req, err := http.NewRequestWithContext(ctx, http.MethodPost, ts.URL+"/mcp", strings.NewReader(body))
		if err != nil {
			t.Fatal(err)
		}
		req.Header.Set("Authorization", "Bearer "+testToken)
		for k, v := range headers {
			req.Header.Set(k, v)
		}
		resp, err := ts.Client().Do(req)
		if err != nil {
			t.Fatal(err)
		}
		return resp
	}
	// next reads one server-sent event: its data line, then the blank line after it.
	next := func(r *bufio.Reader) string {
		t.Helper()
		line, err := r.ReadString('\n')
		if err != nil || !strings.HasPrefix(line, "data: ") {
			t.Fatalf("read %q: %v", line, err)
		}
		if blank, err := r.ReadString('\n'); err != nil || blank != "\n" {
			t.Fatalf("after the data %q: %v", blank, err)
		}
		return strings.TrimSuffix(strings.TrimPrefix(line, "data: "), "\n")
	}

	ctx, cancel := context.WithCancel(t.Context())
	resp := open(ctx, "@pc/tmux:%1", `"cursor":"0","heartbeatMs":5000,`)
	for k, v := range map[string]string{
		"Content-Type": "text/event-stream", "Cache-Control": "no-cache", "X-Accel-Buffering": "no",
	} {
		if got := resp.Header.Get(k); resp.StatusCode != http.StatusOK || got != v {
			t.Fatalf("%d, %s: %q, want %q", resp.StatusCode, k, got, v)
		}
	}
	r := bufio.NewReader(resp.Body)
	sub := `"_meta":{"io.modelcontextprotocol/subscriptionId":"e1"}`
	steps := []struct {
		do   func()
		want []string
	}{
		{nil, []string{`"method":"notifications/events/active"`, `"cursor":"0"`, `"heartbeatMs":5000`, sub}},
		{nil, []string{`"method":"notifications/events/event"`, `"line":"pm owl: before"`, sub}},
		{func() {
			if got := modernText(t, modernCall(f.srv, seatOf("@pc/tmux:%2"), "irc_send", `{"text":"live","to":"fox"}`)); got != "sent" {
				t.Fatal(got)
			}
		}, []string{`"method":"notifications/events/event"`, `"line":"pm owl: live"`, sub}},
		{func() { fire <- time.Time{} }, []string{`"method":"notifications/events/heartbeat"`, sub}},
	}
	for i, step := range steps {
		if step.do != nil {
			step.do()
		}
		got := next(r)
		for _, want := range step.want {
			if !strings.Contains(got, want) {
				t.Fatalf("step %d: %s\nwant it to hold %s", i, got, want)
			}
		}
	}
	mu.Lock()
	for _, d := range asked {
		if d != 5*time.Second {
			t.Errorf("heartbeat timers %v, want 5s each", asked)
		}
	}
	mu.Unlock()
	cancel() // the client goes away; ts.Close waits for the handler to end
	_ = resp.Body.Close()

	// Even a filtered, idle stream ends when its credential is revoked.
	resp = open(t.Context(), "@pc/tmux:%1", `"arguments":{"sender":"owl"},`)
	r = bufio.NewReader(resp.Body)
	if got := next(r); !strings.Contains(got, `"method":"notifications/events/active"`) {
		t.Fatal(got)
	}
	f.srv.setTokens(tokens{hub: "replacement"})
	if rest, err := io.ReadAll(r); err != nil || len(rest) != 0 {
		t.Fatalf("after revocation: %q %v", rest, err)
	}
	_ = resp.Body.Close()
	f.srv.setTokens(tokens{hub: testToken})

	// The daemon stopping ends a stream: its body ends.
	resp = open(t.Context(), "@pc/tmux:%1", "")
	r = bufio.NewReader(resp.Body)
	if got := next(r); !strings.Contains(got, `"method":"notifications/events/active"`) {
		t.Fatal(got)
	}
	f.srv.stop()
	if rest, err := io.ReadAll(r); err != nil || len(rest) != 0 {
		t.Fatalf("after stop: %q %v", rest, err)
	}
	_ = resp.Body.Close()

	// A seat with no name cannot stream: a JSON error, not a stream.
	resp = open(t.Context(), "@pc/tmux:%3", "")
	body, _ := io.ReadAll(resp.Body)
	_ = resp.Body.Close()
	if resp.Header.Get("Content-Type") != "application/json" || !strings.Contains(string(body), `"code":-32024`) {
		t.Fatalf("nameless stream: %s %s", resp.Header.Get("Content-Type"), body)
	}
}

// tailRecord is one line of GET /v1/tail.
type tailRecord struct {
	ID      int64  `json:"id"`
	AtMS    int64  `json:"at_ms"`
	Room    string `json:"room"`
	Sender  string `json:"sender"`
	Machine string `json:"machine"`
	Body    string `json:"body"`
}

// GET /v1/tail (mairc-un9): with since_ms the kept room lines of that long ago, then each room line as it is sent;
// never a private message; no agent's room cursor moves and nothing is marked read. It ends when the client goes
// away and when the daemon stops. A machine token is 403, a bad since_ms 400, any other method 405.
func TestTailOverHTTP(t *testing.T) {
	f := boundFixture(t)
	ts := httptest.NewServer(f.srv)
	defer ts.Close()
	seatOf := func(seat string) map[string]string { return map[string]string{headerSeat: seat} }
	agents := map[string]string{"old": "@pc/tmux:%1", "owl": "@pc/tmux:%2", "fox": "@pc/tmux:%3", "hen": "@pc/tmux:%4"}
	for name, seat := range agents {
		if got := modernText(t, modernCall(f.srv, seatOf(seat), "irc_name", `{"name":"`+name+`"}`)); got != "you are "+name {
			t.Fatal(got)
		}
	}
	send := func(from, args string) {
		t.Helper()
		if got := modernText(t, modernCall(f.srv, seatOf(agents[from]), "irc_send", args)); got != "sent" {
			t.Fatalf("%s sends %s: %s", from, args, got)
		}
	}
	send("old", `{"text":"two hours ago"}`)
	f.clock.add(2 * time.Hour)
	send("owl", `{"text":"before"}`)
	send("owl", `{"text":"secret","to":"fox"}`)

	open := func(ctx context.Context, query string) *http.Response {
		t.Helper()
		req, err := http.NewRequestWithContext(ctx, http.MethodGet, ts.URL+"/v1/tail"+query, nil)
		if err != nil {
			t.Fatal(err)
		}
		req.Header.Set("Authorization", "Bearer "+testToken)
		resp, err := ts.Client().Do(req)
		if err != nil {
			t.Fatal(err)
		}
		return resp
	}
	next := func(r *bufio.Reader) tailRecord {
		t.Helper()
		line, err := r.ReadString('\n')
		var rec tailRecord
		if err != nil || json.Unmarshal([]byte(line), &rec) != nil {
			t.Fatalf("read %q: %v", line, err)
		}
		return rec
	}

	ctx, cancel := context.WithCancel(t.Context())
	resp := open(ctx, "?since_ms=3600000")
	for k, v := range map[string]string{
		"Content-Type": "application/x-ndjson", "Cache-Control": "no-cache", "X-Accel-Buffering": "no",
	} {
		if got := resp.Header.Get(k); resp.StatusCode != http.StatusOK || got != v {
			t.Fatalf("%d, %s: %q, want %q", resp.StatusCode, k, got, v)
		}
	}
	r := bufio.NewReader(resp.Body)
	// Each line names its sender's machine, for the reader to compare with its own (mairc-dem).
	if got := next(r); got.Sender != "owl" || got.Machine != "pc" || got.Body != "before" || got.AtMS != f.clock.Now().UnixMilli() ||
		got.Room != core.AllRoom {
		t.Fatalf("backlog: %+v", got)
	}
	send("fox", `{"text":"live"}`)
	if got := next(r); got.Sender != "fox" || got.Body != "live" {
		t.Fatalf("live: %+v", got)
	}
	send("owl", `{"text":"also secret","to":"hen"}`)
	send("hen", `{"text":"after"}`)
	if got := next(r); got.Sender != "hen" || got.Body != "after" {
		t.Fatalf("after a private message: %+v", got)
	}
	cancel()
	_ = resp.Body.Close()

	// Nothing was marked read and no room cursor moved.
	for _, name := range []string{"fox", "hen"} {
		rooms, err := f.store.Rooms(t.Context(), name)
		if err != nil || len(rooms) != 1 || rooms[0] != (core.RoomCursor{Room: core.AllRoom}) {
			t.Fatalf("%s: rooms %+v %v", name, rooms, err)
		}
	}
	if got := modernText(t, modernCall(f.srv, seatOf(agents["fox"]), "irc_read", `{"n":1}`)); !strings.HasPrefix(got, "pm owl: secret") {
		t.Fatalf("fox's irc_read after the tail: %q", got)
	}

	// mairc-ai1: each line names its room; room=<key> sends that room's lines only.
	f.clock.add(10 * time.Minute)
	send("fox", `{"text":"in team","to":"#team"}`)
	resp = open(t.Context(), "?room=team&since_ms=60000")
	r = bufio.NewReader(resp.Body)
	if got := next(r); got.Room != "team" || got.Sender != "fox" || got.Body != "in team" {
		t.Fatalf("room backlog: %+v", got)
	}
	send("hen", `{"text":"to all"}`)
	send("owl", `{"text":"to team","to":"#Team"}`)
	if got := next(r); got.Room != "team" || got.Sender != "owl" || got.Body != "to team" {
		t.Fatalf("room live: %+v", got)
	}
	_ = resp.Body.Close()

	// Without since_ms it starts from now; the daemon stopping ends it.
	resp = open(t.Context(), "")
	r = bufio.NewReader(resp.Body)
	send("old", `{"text":"now"}`)
	if got := next(r); got.Sender != "old" || got.Body != "now" {
		t.Fatalf("from now: %+v", got)
	}
	f.srv.stop()
	if rest, err := io.ReadAll(r); err != nil || len(rest) != 0 {
		t.Fatalf("after stop: %q %v", rest, err)
	}
	_ = resp.Body.Close()

	machine := strings.Repeat("ab", 32)
	f.srv.setTokens(tokens{hub: testToken, machines: map[string]string{config.HashToken(machine): "pc2"}})
	for _, c := range []struct {
		name, method, query, token string
		code                       int
	}{
		{"machine token", http.MethodGet, "", machine, http.StatusForbidden},
		{"no token", http.MethodGet, "", "", http.StatusUnauthorized},
		{"since 0", http.MethodGet, "?since_ms=0", testToken, http.StatusBadRequest},
		{"since not a number", http.MethodGet, "?since_ms=1h", testToken, http.StatusBadRequest},
		{"room not a room", http.MethodGet, "?room=1team", testToken, http.StatusBadRequest},
		{"room just #", http.MethodGet, "?room=%23", testToken, http.StatusBadRequest},
		{"post", http.MethodPost, "", testToken, http.StatusMethodNotAllowed},
	} {
		rec := do(f.srv, c.method, "/v1/tail"+c.query, map[string]string{"Authorization": "Bearer " + c.token}, "")
		if rec.Code != c.code {
			t.Errorf("%s: %d, want %d", c.name, rec.Code, c.code)
		}
	}
}
