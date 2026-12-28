// Package shim implements `mairc stdio`: it speaks MCP over stdio to the agent and forwards every
// message to the daemon over HTTP. It keeps no chat state; it exists so that many agents share one
// daemon while each still gets an ordinary stdio MCP server.
package shim

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Options carries everything Run needs: the daemon address, auth, who this agent is, the stdio
// ends, and how to start the daemon when it is not answering.
type Options struct {
	BaseURL     string       // e.g. "http://127.0.0.1:4747"
	Token       string       // Authorization: Bearer <token>
	ReviewKey   string       // optional bound review credential, scoped to modern review calls
	Seat        string       // X-Mairc-Seat on initialize
	AgentPID    int          // X-Mairc-Pid on initialize: the parent agent CLI
	Session     string       // X-Mairc-Session on initialize: the CLI session id, when the environment has one
	In          io.Reader    // the agent's stdout -> our stdin
	Out         io.Writer    // our stdout -> the agent
	StartDaemon func() error // starts the daemon detached; called when /healthz does not answer
	// ReadToken re-reads the token file; called once when the daemon answers 401, so that a changed token is
	// picked up without restarting the agent CLI. nil: the token given at start is the only one tried.
	ReadToken func() (string, error)
	Client    *http.Client // default: 10 s timeout
}

// ownInit is the initialize the shim sends for a modern (2026-07-28) client, which never sends one: the daemon
// session it opens carries this agent's seat, process id and watch, as an agent's own initialize does.
const ownInit = `{"jsonrpc":"2.0","id":"mairc-stdio","method":"initialize","params":{"protocolVersion":"2025-06-18",` +
	`"capabilities":{},"clientInfo":{"name":"mairc-stdio","version":"1"}}}`

const (
	errUnavailable = `{"code":-32000,"message":"mairc daemon unavailable"}`
	healthPath     = "/healthz"
	mcpPath        = "/mcp"
	watchPath      = "/v1/watch"
)

// Run forwards messages until In reaches end of file or ctx is cancelled. It returns nil on end of
// file.
func Run(ctx context.Context, o Options) error {
	client := o.Client
	if client == nil {
		client = &http.Client{Timeout: 10 * time.Second}
	}
	s := &shim{o: o, client: client, br: bufio.NewReader(o.In)}
	if !s.healthy(ctx) {
		if o.StartDaemon != nil {
			_ = o.StartDaemon()
			for wait := 0; wait < 3000; wait += 50 {
				if s.healthy(ctx) {
					break
				}
				timer := time.NewTimer(50 * time.Millisecond)
				select {
				case <-ctx.Done():
					timer.Stop()
					return ctx.Err()
				case <-timer.C:
				}
			}
		}
		s.down = !s.healthy(ctx)
	}
	return s.loop(ctx)
}

// shim is the running forwarder.
type shim struct {
	o         Options
	client    *http.Client
	br        *bufio.Reader
	down      bool   // daemon did not answer /healthz yet
	sessionID string // last Mcp-Session-Id seen
	initLine  []byte // the raw initialize request, for re-initializing after a daemon restart
	stopWatch func() // ends the open watch, if any

	// Event streams (events/stream) run beside the line loop, so writes to Out are serialized.
	streams sync.WaitGroup
	mu      sync.Mutex             // guards Out and open
	open    map[string]*openStream // by the request id's JSON text
}

// openStream is one events/stream the shim is forwarding.
type openStream struct {
	cancel context.CancelFunc
}

// healthy reports whether GET /healthz answers within 500 ms.
func (s *shim) healthy(ctx context.Context) bool {
	hctx, cancel := context.WithTimeout(ctx, 500*time.Millisecond)
	defer cancel()
	req, err := http.NewRequestWithContext(hctx, http.MethodGet, s.o.BaseURL+healthPath, nil)
	if err != nil {
		return false
	}
	resp, err := s.client.Do(req)
	if err != nil {
		return false
	}
	_ = resp.Body.Close()
	return resp.StatusCode == http.StatusOK
}

// loop reads one line at a time and forwards it, strictly in order.
func (s *shim) loop(ctx context.Context) error {
	// What the loop starts (event streams) ends with it.
	ctx, stop := context.WithCancel(ctx)
	defer func() {
		stop()
		s.streams.Wait() // nothing is written after Run returns
	}()
	for {
		line, err := s.br.ReadBytes('\n')
		if len(bytes.TrimSpace(line)) > 0 {
			if e := s.forward(ctx, bytes.TrimSpace(line)); e != nil {
				return e
			}
		}
		if err != nil {
			if errors.Is(err, io.EOF) {
				return nil
			}
			return err
		}
	}
}

// forward sends one raw message line to the daemon and writes the reply to Out.
func (s *shim) forward(ctx context.Context, line []byte) error {
	var probe struct {
		ID     json.RawMessage `json:"id"`
		Method string          `json:"method"`
		Params struct {
			Meta map[string]json.RawMessage `json:"_meta"`
		} `json:"params"`
	}
	_ = json.Unmarshal(line, &probe) // invalid JSON is forwarded as it is
	if s.down {
		if s.healthy(ctx) {
			s.down = false
		} else {
			return s.unavailable(probe.ID)
		}
	}
	isInit := probe.Method == "initialize"
	modern := modernHeaders(line, probe.Method)
	if modern != nil && len(s.initLine) == 0 {
		// A modern client: it has no initialize of its own, so the shim opens the daemon session for it.
		if !s.initialize(ctx) {
			return s.unavailable(probe.ID)
		}
	}
	if probe.Method == "notifications/cancelled" {
		s.cancelStream(line) // and the daemon is told as well, as before
	}
	if modern != nil && probe.Method == "events/stream" && probe.ID != nil {
		s.stream(ctx, line, probe.ID, modern)
		return nil
	}
	post := func() (*http.Response, error) { return s.post(ctx, line, isInit, modern) }
	resp, err := post()
	if err == nil && resp.StatusCode == http.StatusUnauthorized && s.o.ReadToken != nil {
		// The token was changed (`mairc token rotate`, or a new machine token was put in place): read the file
		// again and, if it holds another token, retry once with it. The session is still the daemon's.
		if token, terr := s.o.ReadToken(); terr == nil && token != "" && token != s.o.Token {
			_ = resp.Body.Close()
			s.o.Token = token
			resp, err = post()
		}
	}
	if err == nil && resp.StatusCode == http.StatusNotFound && len(s.initLine) > 0 {
		_ = resp.Body.Close()
		// The daemon restarted and forgot the session: re-initialize, then retry once.
		initResp, ierr := s.post(ctx, s.initLine, true, nil)
		if ierr != nil {
			return s.unavailable(probe.ID)
		}
		s.takeSession(initResp)
		_ = initResp.Body.Close()
		s.watch(ctx)
		if probe.Params.Meta["mairc/message"] != nil {
			// A different session has no receipt for a possibly committed send.
			return s.unavailable(probe.ID)
		}
		resp, err = post()
	}
	if err != nil {
		return s.unavailable(probe.ID)
	}
	defer func() { _ = resp.Body.Close() }()
	if isInit && resp.StatusCode == http.StatusOK {
		s.sessionID = resp.Header.Get("Mcp-Session-Id")
		s.initLine = append([]byte(nil), line...)
		s.takeSeat(resp)
		s.watch(ctx)
	}
	return s.answer(resp, probe.ID)
}

// answer writes the daemon's JSON reply to Out.
func (s *shim) answer(resp *http.Response, id json.RawMessage) error {
	switch resp.StatusCode {
	case http.StatusOK, http.StatusBadRequest:
		// A modern error (unsupported version, header mismatch, invalid _meta) comes with 400 and a JSON-RPC body;
		// a 400 without one is the daemon refusing the request itself.
		body, err := io.ReadAll(resp.Body)
		if err != nil || len(bytes.TrimSpace(body)) == 0 {
			return s.unavailable(id)
		}
		s.write(append(bytes.TrimRight(body, " \r\n\t"), '\n'))
	case http.StatusAccepted:
		// A notification: nothing is written.
	default:
		return s.unavailable(id)
	}
	return nil
}

// write writes one or more whole lines to Out, never interleaved with another writer's.
func (s *shim) write(b []byte) {
	s.mu.Lock()
	defer s.mu.Unlock()
	_, _ = s.o.Out.Write(b)
}

// stream forwards an events/stream request (mairc-sti). The daemon answers it with server-sent events; each one is
// written to the agent as one line, beside the line loop, until the agent cancels the request
// (notifications/cancelled), stdin ends, or the daemon ends the stream, which the agent then hears as unavailable.
// The request is built here, in the loop; the goroutine touches nothing of the shim's but Out and open.
func (s *shim) stream(ctx context.Context, line []byte, id json.RawMessage, m *modernRequest) {
	ctx, cancel := context.WithCancel(ctx)
	req, err := s.request(ctx, line, false, m)
	if err != nil {
		cancel()
		_ = s.unavailable(id)
		return
	}
	key := string(bytes.TrimSpace(id))
	entry := &openStream{cancel: cancel}
	s.mu.Lock()
	if s.open == nil {
		s.open = make(map[string]*openStream)
	}
	s.open[key] = entry
	s.mu.Unlock()
	// The same transport as every other request, but without the client's overall time limit.
	client := &http.Client{Transport: s.client.Transport}
	s.streams.Add(1)
	go func() {
		defer s.streams.Done()
		defer func() {
			s.mu.Lock()
			if s.open[key] == entry {
				delete(s.open, key)
			}
			s.mu.Unlock()
			cancel()
		}()
		resp, err := client.Do(req)
		if err != nil {
			if ctx.Err() == nil {
				_ = s.unavailable(id)
			}
			return
		}
		defer func() { _ = resp.Body.Close() }()
		if !strings.HasPrefix(resp.Header.Get("Content-Type"), "text/event-stream") {
			_ = s.answer(resp, id) // it never started: an error, as JSON
			return
		}
		r := bufio.NewReader(resp.Body)
		for {
			frame, err := r.ReadBytes('\n')
			if data, ok := bytes.CutPrefix(bytes.TrimRight(frame, "\r\n"), []byte("data: ")); ok {
				s.write(append(data, '\n'))
			}
			if err != nil {
				break
			}
		}
		if ctx.Err() == nil {
			_ = s.unavailable(id)
		}
	}()
}

// cancelStream ends the stream a notifications/cancelled names by its requestId, if the shim has it open.
func (s *shim) cancelStream(line []byte) {
	var n struct {
		Params struct {
			RequestID json.RawMessage `json:"requestId"`
		} `json:"params"`
	}
	if json.Unmarshal(line, &n) != nil {
		return
	}
	s.mu.Lock()
	entry := s.open[string(bytes.TrimSpace(n.Params.RequestID))]
	s.mu.Unlock()
	if entry != nil {
		entry.cancel()
	}
}

// initialize opens the daemon session for a modern client with the shim's own initialize, and reports whether it
// did. The session is then kept exactly as an agent's own: re-initialized after a 404, and watched.
func (s *shim) initialize(ctx context.Context) bool {
	resp, err := s.post(ctx, []byte(ownInit), true, nil)
	if err != nil {
		return false
	}
	defer func() { _ = resp.Body.Close() }()
	_, _ = io.Copy(io.Discard, resp.Body)
	if resp.StatusCode != http.StatusOK || resp.Header.Get("Mcp-Session-Id") == "" {
		return false
	}
	s.sessionID = resp.Header.Get("Mcp-Session-Id")
	s.initLine = []byte(ownInit)
	s.takeSeat(resp)
	s.watch(ctx)
	return true
}

// modernRequest is what the 2026-07-28 revision repeats of a request in HTTP headers.
type modernRequest struct {
	version, method, name string
}

func validReviewKey(key string) bool {
	if len(key) != 64 {
		return false
	}
	for _, c := range key {
		if (c < '0' || c > '9') && (c < 'a' || c > 'f') {
			return false
		}
	}
	return true
}

func reviewRequest(m *modernRequest) bool {
	if m == nil || m.version != "2026-07-28" {
		return false
	}
	switch m.method {
	case "server/discover", "tools/list", "tasks/get", "tasks/cancel", "tasks/update":
		return true
	case "tools/call":
		return m.name == "irc_review"
	default:
		return false
	}
}

// modernHeaders reads a modern request's version, method and params.name; nil for a legacy message.
func modernHeaders(line []byte, method string) *modernRequest {
	var m struct {
		Params struct {
			Name json.RawMessage            `json:"name"`
			Meta map[string]json.RawMessage `json:"_meta"`
		} `json:"params"`
	}
	if json.Unmarshal(line, &m) != nil {
		return nil
	}
	raw, ok := m.Params.Meta["io.modelcontextprotocol/protocolVersion"]
	if !ok {
		return nil
	}
	h := &modernRequest{method: method}
	_ = json.Unmarshal(raw, &h.version) // not a string: no header, and the daemon answers the version error
	_ = json.Unmarshal(m.Params.Name, &h.name)
	return h
}

// post sends one raw message to POST /mcp with auth, seat/pid on initialize, the session id when one is known, and
// a modern request's headers.
func (s *shim) post(ctx context.Context, body []byte, isInit bool, m *modernRequest) (*http.Response, error) {
	req, err := s.request(ctx, body, isInit, m)
	if err != nil {
		return nil, err
	}
	if req.Header.Get("X-Mairc-Review") != "" {
		client := *s.client
		client.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
		return client.Do(req)
	}
	return s.client.Do(req)
}

// request builds post's request.
func (s *shim) request(ctx context.Context, body []byte, isInit bool, m *modernRequest) (*http.Request, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, s.o.BaseURL+mcpPath, bytes.NewReader(body))
	if err != nil {
		return nil, err
	}
	req.Header.Set("Authorization", "Bearer "+s.o.Token)
	req.Header.Set("Content-Type", "application/json")
	if isInit {
		req.Header.Set("X-Mairc-Seat", s.o.Seat)
		req.Header.Set("X-Mairc-Pid", strconv.Itoa(s.o.AgentPID))
		if s.o.Session != "" {
			req.Header.Set("X-Mairc-Session", s.o.Session)
		}
		req.Header.Set("X-Mairc-Watch", "1") // a watch follows (see watch)
	}
	if s.sessionID != "" {
		req.Header.Set("Mcp-Session-Id", s.sessionID)
	}
	if m != nil {
		if m.version != "" {
			req.Header.Set("MCP-Protocol-Version", m.version)
		}
		req.Header.Set("Mcp-Method", m.method)
		if m.name != "" {
			req.Header.Set("Mcp-Name", m.name)
		}
	}
	if !isInit && s.o.ReviewKey != s.o.Token && validReviewKey(s.o.ReviewKey) && reviewRequest(m) {
		req.Header.Set("X-Mairc-Review", s.o.ReviewKey)
	}
	return req, nil
}

// takeSession remembers the session id off a re-initialize response.
func (s *shim) takeSession(resp *http.Response) {
	if id := resp.Header.Get("Mcp-Session-Id"); id != "" {
		s.sessionID = id
	}
	s.takeSeat(resp)
}

// takeSeat remembers the seat the daemon put in force for this session. When another agent already uses the name
// of the seat we sent, the daemon gives this session a seat of its own; sending that one when initializing again
// (after a daemon restart) gets this agent its own name back.
func (s *shim) takeSeat(resp *http.Response) {
	if seat := resp.Header.Get("X-Mairc-Seat"); seat != "" {
		s.o.Seat = seat
	}
}

// watch holds one request open on the daemon for as long as this shim runs with the session: the daemon takes the
// open connection as proof that the agent is still there, and drops the session the moment it closes, however this
// process ends. A watch for an earlier session is ended first. A daemon that does not know the endpoint (an older
// one) answers at once and nothing more happens.
func (s *shim) watch(ctx context.Context) {
	if s.stopWatch != nil {
		s.stopWatch()
		s.stopWatch = nil
	}
	if s.sessionID == "" {
		return
	}
	wctx, cancel := context.WithCancel(ctx)
	s.stopWatch = cancel
	req, err := http.NewRequestWithContext(wctx, http.MethodGet, s.o.BaseURL+watchPath, http.NoBody)
	if err != nil {
		return
	}
	req.Header.Set("Authorization", "Bearer "+s.o.Token)
	req.Header.Set("Mcp-Session-Id", s.sessionID)
	// The same transport as every other request, but without the client's overall time limit.
	client := &http.Client{Transport: s.client.Transport}
	go func() {
		resp, err := client.Do(req)
		if err != nil {
			return
		}
		_, _ = io.Copy(io.Discard, resp.Body)
		_ = resp.Body.Close()
	}()
}

// unavailable answers a request with the -32000 error; a notification gets nothing.
func (s *shim) unavailable(id json.RawMessage) error {
	if id == nil {
		return nil
	}
	s.write(fmt.Appendf(nil, `{"jsonrpc":"2.0","id":%s,"error":%s}`+"\n", id, errUnavailable))
	return nil
}
