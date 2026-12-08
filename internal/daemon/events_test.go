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
