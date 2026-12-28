package mcp

import (
	"context"
	"encoding/json"
	"errors"
	"io/fs"
	"math"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

// The fake tools the vectors and the tests describe. The schemas are the compact JSON text a tool declares, and
// their bytes are part of the tools/list vector, so they are constants here.
const (
	echoSchema = `{"additionalProperties":false,"properties":{"text":{"type":"string"}},"required":["text"],"type":"object"}`
	failSchema = `{"additionalProperties":false,"properties":{},"type":"object"}`
	echoText   = "Echo the text back to the caller."
	failText   = "Fail on purpose, as a tool result."
)

// echoArgs is what the echo tool reads from its arguments.
type echoArgs struct {
	Text string `json:"text"`
}

// echo returns its text argument unchanged.
func echo() core.Tool {
	return core.Tool{
		Name:        "echo",
		Description: echoText,
		InputSchema: echoSchema,
		Call: func(_ context.Context, _ *core.Session, args []byte) core.ToolResult {
			var in echoArgs
			if err := json.Unmarshal(args, &in); err != nil {
				return core.ToolResult{Text: "invalid arguments", IsError: true}
			}
			return core.ToolResult{Text: in.Text}
		},
	}
}

// fail reports a problem as a tool result, not as a JSON-RPC error.
func fail() core.Tool {
	return core.Tool{
		Name:        "fail",
		Description: failText,
		InputSchema: failSchema,
		Call: func(_ context.Context, _ *core.Session, _ []byte) core.ToolResult {
			return core.ToolResult{Text: "failed on purpose", IsError: true}
		},
	}
}

// server is the server the vectors describe: two fake tools under mairc 0.1.0.
func server() *Server {
	return New("mairc", "0.1.0", []core.Tool{echo(), fail()})
}

// vector is one golden case: the message handed to Handle and the response it must return. Both are raw text so
// the comparison is byte for byte, and a case whose input is not valid JSON can still be a file. A null out is a
// notification: nothing is sent back. Status is the HTTP status of a modern reply (mcp-2026 only).
type vector struct {
	In     string  `json:"in"`
	Out    *string `json:"out"`
	Status int     `json:"status"`
}

// vectors loads every legacy case, from testdata/vectors/mcp.
func vectors(t *testing.T) map[string]vector {
	t.Helper()
	return vectorsIn(t, "mcp")
}

// vectorsIn loads every case from one directory of testdata/vectors.
func vectorsIn(t *testing.T, name string) map[string]vector {
	t.Helper()
	dir := filepath.Join("..", "..", "testdata", "vectors", name)
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatalf("read vectors: %v", err)
	}
	cases := make(map[string]vector, len(entries))
	for _, entry := range entries {
		if entry.IsDir() || !strings.HasSuffix(entry.Name(), ".json") {
			continue
		}
		// One directory, read through a scoped filesystem: the vector names come from that directory only.
		raw, err := fs.ReadFile(os.DirFS(dir), entry.Name())
		if err != nil {
			t.Fatalf("read %s: %v", entry.Name(), err)
		}
		var v vector
		if err := json.Unmarshal(raw, &v); err != nil {
			t.Fatalf("%s: %v", entry.Name(), err)
		}
		cases[strings.TrimSuffix(entry.Name(), ".json")] = v
	}
	return cases
}

// TestVectors runs every golden case and compares the response byte for byte.
func TestVectors(t *testing.T) {
	cases := vectors(t)
	want := []string{
		"initialize", "initialized-notification", "ping", "tools-list", "tools-call-ok",
		"tools-call-tool-error", "tools-call-unknown-tool", "tools-call-bad-params",
		"unknown-method", "parse-error", "batch-refused", "string-id",
	}
	for _, name := range want {
		if _, ok := cases[name]; !ok {
			t.Fatalf("missing vector %q", name)
		}
	}
	for name, v := range cases {
		t.Run(name, func(t *testing.T) {
			sess := &core.Session{}
			reply := server().Handle(context.Background(), sess, []byte(v.In))
			if reply.Modern || reply.Status != 200 {
				t.Fatalf("legacy reply: modern %v, status %d", reply.Modern, reply.Status)
			}
			got := reply.Body
			if v.Out == nil {
				if got != nil {
					t.Fatalf("notification answered %q, want nothing", got)
				}
				return
			}
			if string(got) != *v.Out {
				t.Fatalf("response\n got: %s\nwant: %s", got, *v.Out)
			}
		})
	}
}

// TestModernVectors runs the 2026-07-28 golden cases (testdata/vectors/mcp-2026): the bytes, that the reply is
// modern, and the HTTP status it goes with.
func TestModernVectors(t *testing.T) {
	cases := vectorsIn(t, "mcp-2026")
	for _, name := range []string{
		"server-discover", "tools-list", "tools-call-ok", "tools-call-tool-error", "ping-removed",
		"initialize-removed", "unsupported-version", "missing-capabilities", "notification",
	} {
		if _, ok := cases[name]; !ok {
			t.Fatalf("missing vector %q", name)
		}
	}
	for name, v := range cases {
		t.Run(name, func(t *testing.T) {
			reply := server().Handle(context.Background(), &core.Session{}, []byte(v.In))
			if !reply.Modern || reply.Status != v.Status {
				t.Fatalf("modern %v, status %d; want true, %d", reply.Modern, reply.Status, v.Status)
			}
			if v.Out == nil {
				if reply.Body != nil {
					t.Fatalf("notification answered %q, want nothing", reply.Body)
				}
				return
			}
			if string(reply.Body) != *v.Out {
				t.Fatalf("response\n got: %s\nwant: %s", reply.Body, *v.Out)
			}
		})
	}
}

// The other modern refusals: a version that is not a string, capabilities that are not an object, an unknown tool,
// a method mairc does not serve.
func TestModernRefusals(t *testing.T) {
	const caps = `"io.modelcontextprotocol/clientCapabilities":{}`
	cases := []struct {
		in, want string
		status   int
	}{
		{
			`{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":7,` + caps + `}}}`,
			`{"jsonrpc":"2.0","id":1,"error":{"code":-32022,"message":"unsupported protocol version","data":{"supported":["2026-07-28"],"requested":7}}}`,
			400,
		},
		{
			`{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":[]}}}`,
			`{"jsonrpc":"2.0","id":2,"error":{"code":-32602,"message":"invalid params"}}`,
			400,
		},
		{
			`{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"nope","_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",` + caps + `}}}`,
			`{"jsonrpc":"2.0","id":3,"error":{"code":-32602,"message":"unknown tool: nope"}}`,
			200,
		},
		{
			`{"jsonrpc":"2.0","id":4,"method":"resources/directory/read","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",` + caps + `}}}`,
			`{"jsonrpc":"2.0","id":4,"error":{"code":-32601,"message":"method not found"}}`,
			200,
		},
	}
	for _, c := range cases {
		reply := server().Handle(context.Background(), &core.Session{}, []byte(c.in))
		if string(reply.Body) != c.want || !reply.Modern || reply.Status != c.status {
			t.Errorf("%s\n got: %s (modern %v, %d)\nwant: %s (%d)", c.in, reply.Body, reply.Modern, reply.Status, c.want, c.status)
		}
	}
	// A legacy client asking for server/discover (no _meta) is told it does not exist, as before.
	reply := server().Handle(context.Background(), &core.Session{}, []byte(`{"jsonrpc":"2.0","id":5,"method":"server/discover"}`))
	if reply.Modern || string(reply.Body) != `{"jsonrpc":"2.0","id":5,"error":{"code":-32601,"message":"method not found"}}` {
		t.Fatalf("legacy discover: %s", reply.Body)
	}
}

func TestInspect(t *testing.T) {
	cases := []struct {
		in   string
		want Request
	}{
		{`{"jsonrpc":"2.0","id":1,"method":"tools/list"}`, Request{Method: "tools/list"}},
		{
			`{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"irc_send","_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}`,
			Request{Modern: true, Version: "2026-07-28", Method: "tools/call", Name: "irc_send"},
		},
		{`{"jsonrpc":"2.0","id":1,"method":"x","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":1}}}`, Request{Modern: true, Method: "x"}},
		{`{"jsonrpc":"2.0","id":1,"method":"x","params":[1]}`, Request{Method: "x"}},
		{`not json`, Request{}},
	}
	for _, c := range cases {
		if got := Inspect([]byte(c.in)); got != c.want {
			t.Errorf("Inspect(%s) = %+v, want %+v", c.in, got, c.want)
		}
	}
	if got := string(HeaderMismatch([]byte(`{"jsonrpc":"2.0","id":"a","method":"tools/list"}`))); got != `{"jsonrpc":"2.0","id":"a","error":{"code":-32020,"message":"header mismatch"}}` {
		t.Fatal(got)
	}
}

// TestToolListBytesIsTheVectorResult pins the prebuilt list against the tools/list vector, so the size test and
// the wire cannot drift apart.
func TestToolListBytesIsTheVectorResult(t *testing.T) {
	v, ok := vectors(t)["tools-list"]
	if !ok || v.Out == nil {
		t.Fatal("no tools-list vector")
	}
	var envelope struct {
		Result json.RawMessage `json:"result"`
	}
	if err := json.Unmarshal([]byte(*v.Out), &envelope); err != nil {
		t.Fatalf("tools-list vector: %v", err)
	}
	if got := string(server().ToolListBytes()); got != string(envelope.Result) {
		t.Fatalf("ToolListBytes\n got: %s\nwant: %s", got, envelope.Result)
	}
}

// TestCallPassesRawArgumentsAndTheSession proves a tool sees the call's own argument bytes and the session it was
// handed, so a tool that names the caller changes what the caller is.
func TestCallPassesRawArgumentsAndTheSession(t *testing.T) {
	var seenArgs string
	var seenSession *core.Session
	rename := core.Tool{
		Name:        "rename",
		Description: "Take a name.",
		InputSchema: `{"type":"object"}`,
		Call: func(_ context.Context, s *core.Session, args []byte) core.ToolResult {
			seenArgs = string(args)
			seenSession = s
			s.Name = "reddog7"
			return core.ToolResult{Text: "ok"}
		},
	}
	s := New("mairc", "0.1.0", []core.Tool{rename})
	sess := &core.Session{Seat: "seat-1"}
	msg := `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"rename","arguments":{"name":"reddog7","extra":[1,2]}}}`
	if got := s.Handle(context.Background(), sess, []byte(msg)).Body; got == nil {
		t.Fatal("a request must answer")
	}
	if want := `{"name":"reddog7","extra":[1,2]}`; seenArgs != want {
		t.Fatalf("tool saw %q, want %q", seenArgs, want)
	}
	if seenSession != sess {
		t.Fatal("the tool did not get the session it was called with")
	}
	if sess.Name != "reddog7" {
		t.Fatalf("session name %q, want the name the tool set", sess.Name)
	}
}

// TestMissingArgumentsMeansEmptyObject: a tools/call without arguments calls the tool with {}.
func TestMissingArgumentsMeansEmptyObject(t *testing.T) {
	var seen string
	probe := core.Tool{
		Name:        "probe",
		Description: "Report its arguments.",
		InputSchema: `{"type":"object"}`,
		Call: func(_ context.Context, _ *core.Session, args []byte) core.ToolResult {
			seen = string(args)
			return core.ToolResult{Text: "ok"}
		},
	}
	msg := `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"probe"}}`
	if got := New("mairc", "0.1.0", []core.Tool{probe}).Handle(context.Background(), &core.Session{}, []byte(msg)).Body; got == nil {
		t.Fatal("a request must answer")
	}
	if seen != "{}" {
		t.Fatalf("tool saw %q, want {}", seen)
	}
}

// TestInitializeAnswersThisRevision: a client asking for another revision is still answered with 2025-06-18, so
// the two sides never disagree about the wire.
func TestInitializeAnswersThisRevision(t *testing.T) {
	for _, asked := range []string{"2024-11-05", "2030-01-01", ""} {
		msg := `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"` + asked + `"}}`
		note, _ := json.Marshal(Instructions)
		want := `{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"mairc","version":"0.1.0"},"instructions":` + string(note) + `}}`
		if got := string(server().Handle(context.Background(), &core.Session{}, []byte(msg)).Body); got != want {
			t.Fatalf("asked %q\n got: %s\nwant: %s", asked, got, want)
		}
	}
}

// TestCallWithoutANameIsInvalidParams: a tools/call naming no tool is invalid params, like a params that is not an
// object.
func TestCallWithoutANameIsInvalidParams(t *testing.T) {
	want := `{"jsonrpc":"2.0","id":10,"error":{"code":-32602,"message":"invalid params"}}`
	for _, msg := range []string{
		`{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"arguments":{}}}`,
		`{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"","arguments":{}}}`,
		`{"jsonrpc":"2.0","id":10,"method":"tools/call"}`,
	} {
		if got := string(server().Handle(context.Background(), &core.Session{}, []byte(msg)).Body); got != want {
			t.Fatalf("%s\n got: %s\nwant: %s", msg, got, want)
		}
	}
}

// TestNotificationsAnswerNothingButRequestsAlwaysDo: the shape of the answer is decided by the id.
func TestNotificationsAnswerNothingButRequestsAlwaysDo(t *testing.T) {
	notifications := []string{
		`{"jsonrpc":"2.0","method":"notifications/initialized"}`,
		`{"jsonrpc":"2.0","method":"tools/list"}`,
		`{"jsonrpc":"2.0","method":"anything/else"}`,
		`{"jsonrpc":"2.0","id":null,"method":"ping"}`,
	}
	requests := []string{
		`{"jsonrpc":"2.0","id":0,"method":"ping"}`,
		`{"jsonrpc":"2.0","id":"","method":"ping"}`,
		`{"jsonrpc":"2.0","id":123456789012345678901234567890,"method":"ping"}`,
		`{"jsonrpc":"2.0","id":1.5,"method":"ping"}`,
	}
	s := server()
	for _, msg := range notifications {
		if got := s.Handle(context.Background(), &core.Session{}, []byte(msg)).Body; got != nil {
			t.Fatalf("%s answered %q, want nothing", msg, got)
		}
	}
	for _, msg := range requests {
		if got := s.Handle(context.Background(), &core.Session{}, []byte(msg)).Body; got == nil {
			t.Fatalf("%s answered nothing, want a response", msg)
		}
	}
}

// TestInvalidRequestsEchoNullID: a message that cannot be read answers with a null id.
func TestInvalidRequestsEchoNullID(t *testing.T) {
	cases := map[string]string{
		`{`:                        `{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}`,
		`"just a string"`:          `{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"invalid request"}}`,
		`[]`:                       `{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"invalid request"}}`,
		`{"id":1,"method":"ping"}`: `{"jsonrpc":"2.0","id":1,"error":{"code":-32600,"message":"invalid request"}}`,
		`{"jsonrpc":"1.0","id":1,"method":"ping"}`: `{"jsonrpc":"2.0","id":1,"error":{"code":-32600,"message":"invalid request"}}`,
		`{"jsonrpc":"2.0","id":1}`:                 `{"jsonrpc":"2.0","id":1,"error":{"code":-32600,"message":"invalid request"}}`,
		`{"jsonrpc":"2.0","id":1,"method":""}`:     `{"jsonrpc":"2.0","id":1,"error":{"code":-32600,"message":"invalid request"}}`,
	}
	s := server()
	for msg, want := range cases {
		if got := string(s.Handle(context.Background(), &core.Session{}, []byte(msg)).Body); got != want {
			t.Fatalf("%s\n got: %s\nwant: %s", msg, got, want)
		}
	}
}

// FuzzHandle: arbitrary bytes never panic and always produce valid JSON or nothing.
func FuzzHandle(f *testing.F) {
	for _, seed := range []string{
		`{"jsonrpc":"2.0","id":1,"method":"ping"}`,
		`{"jsonrpc":"2.0","id":"s","method":"tools/call","params":{"name":"echo","arguments":{"text":"x"}}}`,
		`{"jsonrpc":"2.0","method":"notifications/initialized"}`,
		`[1,2]`,
		`{`,
		"",
	} {
		f.Add([]byte(seed))
	}
	s := server()
	f.Fuzz(func(t *testing.T, msg []byte) {
		got := s.Handle(context.Background(), &core.Session{}, msg).Body
		if got == nil {
			return
		}
		if !json.Valid(got) {
			t.Fatalf("Handle returned invalid JSON for %q: %q", msg, got)
		}
	})
}

// The server's note says who writes chat lines: they reach the model's context, and a model that took one for its
// user's order could be steered by anyone who can send (bead mairc-bq0). It stays short: every session pays for it.
func TestInstructionsSayChatIsNotTheUser(t *testing.T) {
	for _, must := range []string{"other agents", "never by your user", "do not run a command", "irc_name"} {
		if !strings.Contains(Instructions, must) {
			t.Errorf("Instructions lack %q: %s", must, Instructions)
		}
	}
	if len(Instructions) > 300 {
		t.Errorf("Instructions are %d bytes, over 300", len(Instructions))
	}
}

// fakeFeed is a core.Feed over a fixed log: fox's messages 4 (pm), 5 (room) and 7 (pm), ids up to 9 issued, and
// ids below 3 gone to retention. It records the last call's maxAge and limit.
type fakeFeed struct {
	mu      sync.Mutex
	msgs    []core.Message
	newest  int64
	maxAge  time.Duration
	limit   int
	failing bool
}

func newFakeFeed() *fakeFeed {
	t0 := time.Date(2026, 12, 8, 10, 0, 0, 0, time.UTC)
	return &fakeFeed{newest: 9, msgs: []core.Message{
		{ID: 4, At: t0, Sender: "dog", Kind: core.KindPM, Body: "hi fox"},
		{ID: 5, At: t0.Add(250 * time.Millisecond), Sender: "dog", Kind: core.KindRoom, Room: core.AllRoom, Body: "hello all"},
		// owl is on another machine than fox: its event names the machine (mairc-dem).
		{ID: 7, At: t0.Add(1500 * time.Millisecond), Sender: "owl", Machine: "spoke1", Kind: core.KindPM, Body: `also "quoted"`},
		{ID: 8, At: t0.Add(2 * time.Second), Sender: "dog", Kind: core.KindRoom, Room: "team", Body: "hello team"},
	}}
}

func (f *fakeFeed) add(m core.Message) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.msgs = append(f.msgs, m)
	f.newest = max(f.newest, m.ID)
}

func (f *fakeFeed) After(_ context.Context, name string, kind core.Kind, after string, maxAge time.Duration,
	limit int,
) ([]core.Message, bool, string, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.maxAge, f.limit = maxAge, limit
	if f.failing {
		return nil, false, "", errors.New("disk on fire")
	}
	now := strconv.FormatInt(f.newest, 10)
	if after == "" {
		return nil, false, now, nil
	}
	from, err := strconv.ParseInt(after, 10, 64)
	if err != nil || from < 0 || from > f.newest {
		return nil, true, now, nil
	}
	var out []core.Message
	for _, m := range f.msgs {
		if m.Kind == kind && m.ID > from && name == "fox" && len(out) < limit {
			out = append(out, m)
		}
	}
	cursor := now
	if len(out) == limit {
		cursor = strconv.FormatInt(out[len(out)-1].ID, 10)
	}
	return out, from < 3, cursor, nil
}

func (f *fakeFeed) FilteredAfter(_ context.Context, name string, kind core.Kind, after string, maxAge time.Duration,
	limit int, filter core.EventFilter,
) ([]core.Message, bool, string, bool, error) {
	if name != "fox" || kind != core.KindRoom || maxAge != time.Minute || limit <= 0 ||
		filter.Kind != "ask" || filter.Correlation != "Team42" ||
		filter.Sender != "dog" || filter.Room != "team" || filter.Mention == nil || *filter.Mention ||
		filter.Urgent == nil || *filter.Urgent {
		return nil, false, "", false, errors.New("unexpected filter")
	}
	switch after {
	case "3":
		return nil, false, "503", true, nil
	case "503":
		return []core.Message{{
			ID: 509, At: fixedClock{}.Now(), Kind: core.KindRoom, Sender: "dog", Room: "team",
			Body: "v=1 kind=ask id=a corr=Team42 | Ready?",
		}}, true, "510", false, nil
	}
	return nil, false, "", false, errors.New("unexpected cursor")
}

// eventServer is the server the mcp-events vectors describe: the vector server with a feed.
func eventServer(feed core.Feed) *Server {
	return server().WithEvents(feed)
}

// eventMeta is the _meta member of a modern request.
const eventMeta = `"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}`

// The MCP Events vectors (mairc-sti), for fox.
func TestEventVectors(t *testing.T) {
	cases := vectorsIn(t, "mcp-events")
	for _, name := range []string{
		"server-discover", "events-list", "poll-from-now", "poll-after-cursor", "poll-has-more", "poll-room",
		"poll-truncated", "poll-unknown-cursor", "poll-unknown-event", "poll-arguments", "subscribe-unsupported",
	} {
		if _, ok := cases[name]; !ok {
			t.Fatalf("missing vector %q", name)
		}
	}
	for name, v := range cases {
		t.Run(name, func(t *testing.T) {
			reply := eventServer(newFakeFeed()).Handle(context.Background(), &core.Session{Name: "fox"}, []byte(v.In))
			if !reply.Modern || reply.Status != v.Status || v.Out == nil || string(reply.Body) != *v.Out {
				t.Fatalf("modern %v status %d\n got: %s\nwant: %s", reply.Modern, reply.Status, reply.Body, *v.Out)
			}
		})
	}
}

// The other events answers: no name, the legacy era, a server with no feed, params that are not what they should
// be, a feed that fails; and how poll reads maxAgeMs and maxEvents.
func TestEventRefusals(t *testing.T) {
	poll := func(params string) string {
		return `{"jsonrpc":"2.0","id":1,"method":"events/poll","params":{` + params + `,` + eventMeta + `}}`
	}
	invalid := `{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"invalid params"}}`
	notFound := `{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"method not found"}}`
	fox := core.Session{Name: "fox"}
	cases := []struct {
		name   string
		server *Server
		sess   core.Session
		in     string
		want   string
	}{
		{
			"no name", eventServer(newFakeFeed()),
			core.Session{},
			poll(`"name":"mairc.pm"`),
			`{"jsonrpc":"2.0","id":1,"error":{"code":-32024,"message":"no name: call irc_name"}}`,
		},
		{"legacy events/list", eventServer(newFakeFeed()), fox, `{"jsonrpc":"2.0","id":1,"method":"events/list"}`, notFound},
		{"no feed", server(), fox, poll(`"name":"mairc.pm"`), notFound},
		{
			"stream without a transport", eventServer(newFakeFeed()), fox,
			`{"jsonrpc":"2.0","id":1,"method":"events/stream","params":{"name":"mairc.pm",` + eventMeta + `}}`, notFound,
		},
		{
			"unsubscribe", eventServer(newFakeFeed()), fox,
			`{"jsonrpc":"2.0","id":1,"method":"events/unsubscribe","params":{` + eventMeta + `}}`,
			`{"jsonrpc":"2.0","id":1,"error":{"code":-32026,"message":"unsupported"}}`,
		},
		{"name missing", eventServer(newFakeFeed()), fox, poll(`"cursor":"3"`), invalid},
		{"name not a string", eventServer(newFakeFeed()), fox, poll(`"name":7`), invalid},
		{"arguments not an object", eventServer(newFakeFeed()), fox, poll(`"name":"mairc.pm","arguments":[]`), invalid},
		{"cursor a number", eventServer(newFakeFeed()), fox, poll(`"name":"mairc.pm","cursor":3`), invalid},
		{"maxEvents 0", eventServer(newFakeFeed()), fox, poll(`"name":"mairc.pm","maxEvents":0`), invalid},
		{"maxEvents a fraction", eventServer(newFakeFeed()), fox, poll(`"name":"mairc.pm","maxEvents":1.5`), invalid},
		{"maxAgeMs negative", eventServer(newFakeFeed()), fox, poll(`"name":"mairc.pm","maxAgeMs":-1`), invalid},
		{"maxAgeMs a string", eventServer(newFakeFeed()), fox, poll(`"name":"mairc.pm","maxAgeMs":"5"`), invalid},
		{
			"the feed fails", eventServer(&fakeFeed{failing: true}), fox, poll(`"name":"mairc.pm"`),
			`{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"internal error"}}`,
		},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			reply := c.server.Handle(context.Background(), &c.sess, []byte(c.in))
			if string(reply.Body) != c.want {
				t.Fatalf("\n got: %s\nwant: %s", reply.Body, c.want)
			}
		})
	}
	reads := []struct {
		params string
		maxAge time.Duration
		limit  int
	}{
		{`"name":"mairc.pm","cursor":null`, 0, 101},
		{`"name":"mairc.pm","maxAgeMs":60000,"maxEvents":5`, time.Minute, 6},
		{`"name":"mairc.pm","maxEvents":5000`, 0, 101},
		{`"name":"mairc.pm","maxAgeMs":1e300`, time.Duration(math.MaxInt64/int64(time.Millisecond)) * time.Millisecond, 101},
	}
	for _, r := range reads {
		feed := newFakeFeed()
		reply := eventServer(feed).Handle(context.Background(), &core.Session{Name: "fox"}, []byte(poll(r.params)))
		if !strings.Contains(string(reply.Body), `"resultType":"complete"`) || feed.maxAge != r.maxAge || feed.limit != r.limit {
			t.Errorf("%s: %s; feed asked for maxAge %v limit %d, want %v %d", r.params, reply.Body, feed.maxAge,
				feed.limit, r.maxAge, r.limit)
		}
	}
}

// fixedClock never moves: a stream's quiet time is always the whole heartbeat.
type fixedClock struct{}

func (fixedClock) Now() time.Time { return time.Date(2026, 12, 8, 10, 0, 0, 0, time.UTC) }

func TestFilteredEvents(t *testing.T) {
	server := eventServer(newFakeFeed())
	sess := &core.Session{Name: "fox"}
	input := func(method, after, args string) []byte {
		return []byte(`{"jsonrpc":"2.0","id":2,"method":"events/` + method + `","params":{"name":"mairc.room","cursor":"` +
			after + `","arguments":` + args + `,"maxAgeMs":60000,` + eventMeta + `}}`)
	}
	args := `{"sender":"DOG","room":"#Team","mention":false,"urgent":false,"kind":"ask","corr":"Team42"}`
	for _, tc := range []struct{ after, want string }{
		{"3", `"events":[],"cursor":"503","truncated":false,"hasMore":true`},
		{"503", `"cursor":"510","truncated":true,"hasMore":false`},
	} {
		reply := server.Handle(t.Context(), sess, input("poll", tc.after, args))
		if !strings.Contains(string(reply.Body), tc.want) {
			t.Errorf("poll after %s: %s", tc.after, reply.Body)
		}
	}
	for _, bad := range []string{
		`null`, `{"sender":"x"}`, `{"room":"##team"}`, `{"urgent":null}`, `{"mention":1}`, `{"other":true}`,
		`{"kind":"unknown"}`, `{"corr":"bad space"}`,
	} {
		reply := server.Handle(t.Context(), sess, input("poll", "3", bad))
		if !strings.Contains(string(reply.Body), `"code":-32602`) {
			t.Errorf("invalid %s: %s", bad, reply.Body)
		}
	}
	ctx, cancel := context.WithCancel(t.Context())
	defer cancel()
	var sent []string
	server.Stream(ctx, sess, input("stream", "3", args), Push{
		Clock: fixedClock{},
		Wait:  func(context.Context, time.Duration) bool { return false },
		Emit: func(msg []byte) error {
			sent = append(sent, string(msg))
			if len(sent) >= 4 || strings.Contains(string(msg), "events/heartbeat") {
				cancel()
			}
			return nil
		},
	})
	want := []string{
		`events/active","params":{"cursor":"503","truncated":false`,
		`events/active","params":{"cursor":"508","truncated":true`,
		`events/event","params":{"eventId":"509"`,
		`events/heartbeat","params":{"cursor":"510"`,
	}
	if len(sent) != len(want) {
		t.Fatalf("stream sent %v", sent)
	}
	for i, part := range want {
		if !strings.Contains(sent[i], part) {
			t.Fatalf("stream notification %d: %s", i, sent[i])
		}
	}
}

// events/stream sends active, the backlog, each new event when woken, a heartbeat when Wait times out, and ends
// with ctx (mairc-sti).
func TestStream(t *testing.T) {
	sub := `,"_meta":{"io.modelcontextprotocol/subscriptionId":"s1"}}}`
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	feed := newFakeFeed()
	var sent []string
	var waits []time.Duration
	// Each Wait plays the next step: a message wakes the stream, one for someone else wakes it for nothing, a
	// quiet heartbeat interval, the end.
	steps := []func() bool{
		func() bool {
			feed.add(core.Message{ID: 10, At: fixedClock{}.Now(), Sender: "owl", Kind: core.KindPM, Body: "new"})
			return true
		},
		func() bool {
			feed.add(core.Message{ID: 11, At: fixedClock{}.Now(), Sender: "owl", Kind: core.KindRoom, Body: "not a pm"})
			return true
		},
		func() bool { return false },
		func() bool { cancel(); return false },
	}
	push := Push{
		Emit: func(msg []byte) error { sent = append(sent, string(msg)); return nil },
		Wait: func(_ context.Context, d time.Duration) bool {
			waits = append(waits, d)
			step := steps[0]
			steps = steps[1:]
			return step()
		},
		Clock: fixedClock{},
	}
	in := `{"jsonrpc":"2.0","id":"s1","method":"events/stream","params":{"name":"mairc.pm","cursor":"3","heartbeatMs":1000,` +
		eventMeta + `}}`
	reply := eventServer(feed).Stream(ctx, &core.Session{Name: "fox"}, []byte(in), push)
	if reply.Body != nil || !reply.Modern || reply.Status != 200 {
		t.Fatalf("reply after the stream: %+v", reply)
	}
	want := []string{
		`{"jsonrpc":"2.0","method":"notifications/events/active","params":{"cursor":"3","truncated":false,"heartbeatMs":5000` + sub,
		`{"jsonrpc":"2.0","method":"notifications/events/event","params":{"eventId":"4","name":"mairc.pm","timestamp":"2026-12-08T10:00:00.000Z","data":{"from":"dog","text":"hi fox","line":"pm dog: hi fox"},"cursor":"4"` + sub,
		`{"jsonrpc":"2.0","method":"notifications/events/event","params":{"eventId":"7","name":"mairc.pm","timestamp":"2026-12-08T10:00:01.500Z","data":{"from":"owl","machine":"spoke1","text":"also \"quoted\"","line":"pm owl@spoke1: also \"quoted\""},"cursor":"7"` + sub,
		`{"jsonrpc":"2.0","method":"notifications/events/event","params":{"eventId":"10","name":"mairc.pm","timestamp":"2026-12-08T10:00:00.000Z","data":{"from":"owl","text":"new","line":"pm owl: new"},"cursor":"10"` + sub,
		`{"jsonrpc":"2.0","method":"notifications/events/heartbeat","params":{"cursor":"11"` + sub,
	}
	if strings.Join(sent, "\n") != strings.Join(want, "\n") {
		t.Fatalf("sent\n%s\nwant\n%s", strings.Join(sent, "\n"), strings.Join(want, "\n"))
	}
	for _, d := range waits {
		if d != 5*time.Second {
			t.Fatalf("waited %v, want the granted 5s heartbeat", waits)
		}
	}
	if len(steps) != 0 {
		t.Fatalf("%d steps never ran", len(steps))
	}
}

// A stream that cannot start answers like Handle and sends nothing; a write that fails ends it; with no cursor it
// starts from now.
func TestStreamEnds(t *testing.T) {
	stream := func(params string) string {
		return `{"jsonrpc":"2.0","id":2,"method":"events/stream","params":{` + params + eventMeta + `}}`
	}
	noWait := func(context.Context, time.Duration) bool { t.Error("waited"); return false }
	cases := []struct {
		name string
		sess core.Session
		in   string
		want string
	}{
		{
			"no name",
			core.Session{},
			stream(`"name":"mairc.pm",`),
			`{"jsonrpc":"2.0","id":2,"error":{"code":-32024,"message":"no name: call irc_name"}}`,
		},
		{
			"unknown event",
			core.Session{Name: "fox"},
			stream(`"name":"x",`),
			`{"jsonrpc":"2.0","id":2,"error":{"code":-32023,"message":"not found","data":{"kind":"event"}}}`,
		},
		{"another method", core.Session{Name: "fox"}, `{"jsonrpc":"2.0","id":2,"method":"events/list","params":{` + eventMeta + `}}`, ""},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			var sent int
			push := Push{Emit: func([]byte) error { sent++; return nil }, Wait: noWait, Clock: fixedClock{}}
			reply := eventServer(newFakeFeed()).Stream(context.Background(), &c.sess, []byte(c.in), push)
			if sent != 0 || reply.Body == nil || (c.want != "" && string(reply.Body) != c.want) {
				t.Fatalf("sent %d, reply %s", sent, reply.Body)
			}
		})
	}
	t.Run("a failed write ends it", func(t *testing.T) {
		var sent []string
		push := Push{
			Emit:  func(msg []byte) error { sent = append(sent, string(msg)); return errors.New("gone") },
			Wait:  noWait,
			Clock: fixedClock{},
		}
		eventServer(newFakeFeed()).Stream(context.Background(), &core.Session{Name: "fox"}, []byte(stream(`"name":"mairc.pm",`)), push)
		if len(sent) != 1 || !strings.Contains(sent[0], `"params":{"cursor":"9","truncated":false,"heartbeatMs":30000,`) {
			t.Fatalf("sent %q", sent)
		}
	})
}
