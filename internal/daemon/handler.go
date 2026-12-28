package daemon

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
	"github.com/horus14-wq/microagentIRC/internal/identity"
	"github.com/horus14-wq/microagentIRC/internal/mcp"
	"github.com/horus14-wq/microagentIRC/internal/names"
)

// maxBody is the largest request body any endpoint reads.
const maxBody = 64 << 10

// sessionIdle is how long an MCP session may go unused before the retention ticker drops it.
const sessionIdle = 24 * time.Hour

// joinLine is the hook's answer to an unnamed agent on a session-start event.
const joinLine = "irc: call irc_name to join"

// sessionStart is the hook event that earns an unnamed agent the join line.
const sessionStart = "SessionStart"

// The HTTP header names of the protocol.
const (
	headerSession = "Mcp-Session-Id"
	headerSeat    = "X-Mairc-Seat"
	headerPid     = "X-Mairc-Pid"
	// headerHookSession is the agent CLI's own session id, when the shim's environment has one.
	headerHookSession = "X-Mairc-Session"
	// headerWatch is "1" on an initialize whose shim is about to open a watch (GET /v1/watch).
	headerWatch = "X-Mairc-Watch"
	// headerPids is a code-mode client's process chain on initialize, nearest first: "812,640,77".
	headerPids = "X-Mairc-Pids"
	// The modern revision's headers (2026-07-28): each repeats a value of the body, for what routes requests
	// without reading them. They must agree with the body.
	headerProtocolVersion = "MCP-Protocol-Version"
	headerMethod          = "Mcp-Method"
	headerName            = "Mcp-Name"
)

const (
	// watchGrace is how long after such an initialize the session counts as live before its watch has arrived.
	watchGrace = 10 * time.Second
	// claimWindow is how long after an irc_name call a hook may claim the name that call gave.
	claimWindow = 60 * time.Second
	// bindingIdle is how long an unused hook-session binding is kept.
	bindingIdle = 7 * 24 * time.Hour
	// agentKeep is how long a name nobody uses stays taken. It is not a setting.
	agentKeep = 30 * 24 * time.Hour
	// bindingSave is how often a binding in use has its last-used time written to the database.
	bindingSave = time.Hour
	// maxPids is how many process ids of X-Mairc-Pids are looked at.
	maxPids = 16
)

// session is one MCP session: what the tools see, the process id a shim reported, and when it was last used.
type session struct {
	core.Session
	pid         int
	hookSession string // the agent CLI's session id the shim reported, or ""
	machine     string // the machine whose token opened the session; "" for the hub token
	lastUsed    time.Time
	// A session is known to be live while a shim watches it (serveWatch), and for watchGrace after an initialize
	// that announced a watch. Sessions of clients that never watch are not known to be live.
	watchers int
	grace    time.Time
}

// live reports whether the session's agent is known to be there now. Callers hold mu.
func (sess *session) live(now time.Time) bool {
	return sess.watchers > 0 || now.Before(sess.grace)
}

// pidKey is a shim's process id on one machine. The machine comes from the session's seat ("" for a client that
// sends no host), so a process id on one machine never matches a shim on another.
type pidKey struct {
	host string
	pid  int
}

// binding is what the daemon knows about one agent CLI session's hook: the name it runs for.
type binding struct {
	name     string
	lastUsed time.Time
	saved    time.Time // when it was last written to the database
}

// server is the HTTP handler. Its mutable state (sessions and the pid index) sits behind one mutex.
type server struct {
	reviewSettings func() core.Settings
	noticeBell     bell
	noticeReaders  int
	chat           core.Chat
	// feed reads the room for GET /v1/tail; nil when chat is not also a core.Feed, and the endpoint is then 404.
	feed core.Feed
	mcp  *mcp.Server
	// The tokens the daemon accepts (guarded by authMu; replaced as a whole by setTokens): the hub token, which may
	// do everything, and the SHA-256 of each machine token, which may act only for seats on its machine. With no hub
	// token every protected request is refused.
	authMu    sync.RWMutex
	refreshMu sync.Mutex
	policies  map[string]*core.MachinePolicy
	budgets   sendBudgets
	hub       []byte                    // the hub token
	machines  map[string]string         // SHA-256 (hex) of a machine token -> the machine's name
	limits    map[string]core.SendLimit // a machine's name -> what its agents may send; not listed: anything
	// loadTokens re-reads the tokens from disk for POST /v1/reload; nil keeps the ones given at start.
	loadTokens func() (tokens, error)
	version    string
	reload     func() error
	clock      core.Clock
	logf       func(format string, args ...any)
	start      time.Time

	mu       sync.Mutex
	sessions map[string]*session
	// pids maps a shim's process id to the names of the live sessions that reported it, each with how many
	// sessions carry it. One name means the pid resolves; more than one means it is ambiguous.
	pids map[pidKey]map[string]int
	// bound maps an agent CLI session id to the name its hook runs for. It is learned (from a process id, a seat
	// or the result of irc_name), kept in memory for the hot path and stored through bindings.
	whoCalls int64      // irc_who calls served since start (status.WhoCalls); guarded by mu
	attach   sync.Mutex // serializes newSession; taken before mu, never while holding it
	// stopping is closed when the daemon shuts down, to end the open watches and event streams.
	stopping chan struct{}
	// bell wakes the open event streams after a message may have been sent (mairc-sti).
	bell bell
	// timer starts a heartbeat interval for an event stream; tests replace it to end one at will.
	timer    func(d time.Duration) (fired <-chan time.Time, stop func() bool)
	stopOnce sync.Once
	bound    map[string]*binding
	// named, nameHost and reach are keyed by names.Key: Bob and bob are one name.
	// named is the irc_name call that last set or confirmed each name, for the claim window.
	named map[string]namedBy
	// nameHost remembers which machine a name's seat is on, for hooks that ask with a machine token.
	nameHost map[string]string
	// reach is, per name, the shallowest depth in a hook's process chain at which the agent's own hooks (bound by
	// session id or by its irc_name result) reached its process (noteReach). An irc_name call resets it.
	reach    map[string]int
	bindings core.Bindings // nil: bindings live in memory only
	// audit is what the audit lines and the machine tokens' last use are made from (audit.go).
	audit audit
}

// Handler returns the HTTP handler alone, for tests (httptest) and for the end-to-end test.
func Handler(chat core.Chat, mcpServer *mcp.Server, token, version string, reload func() error,
	clock core.Clock,
) http.Handler {
	return newServer(chat, mcpServer, token, version, reload, clock, func(string, ...any) {})
}

func newServer(chat core.Chat, mcpServer *mcp.Server, token, version string, reload func() error,
	clock core.Clock, logf func(format string, args ...any),
) *server {
	feed, _ := chat.(core.Feed)
	return &server{
		chat:     chat,
		feed:     feed,
		mcp:      mcpServer,
		hub:      []byte(token),
		version:  version,
		reload:   reload,
		clock:    clock,
		logf:     logf,
		start:    clock.Now(),
		sessions: make(map[string]*session),
		pids:     make(map[pidKey]map[string]int),
		bound:    make(map[string]*binding),
		named:    make(map[string]namedBy),
		nameHost: make(map[string]string),
		reach:    make(map[string]int),
		stopping: make(chan struct{}),
		audit:    audit{from: clock.Now(), used: make(map[string]int)},
		timer: func(d time.Duration) (<-chan time.Time, func() bool) {
			t := time.NewTimer(d)
			return t.C, t.Stop
		},
	}
}

// bell wakes whoever waits on it: each ring closes the channel the waiters hold and starts a new one.
type bell struct {
	mu sync.Mutex
	ch chan struct{}
}

// current returns the channel the next ring closes.
func (b *bell) current() <-chan struct{} {
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.ch == nil {
		b.ch = make(chan struct{})
	}
	return b.ch
}

// ring wakes everyone waiting.
func (b *bell) ring() {
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.ch != nil {
		close(b.ch)
		b.ch = nil
	}
}

// useBindings gives the server its durable bindings and loads the stored ones, so a restarted daemon still knows
// which name each agent CLI session's hook runs for.
func (s *server) useBindings(ctx context.Context, b core.Bindings) error {
	stored, err := b.HookSessions(ctx)
	if err != nil {
		return err
	}
	now := s.clock.Now()
	s.mu.Lock()
	defer s.mu.Unlock()
	s.bindings = b
	for sessionID, name := range stored {
		s.bound[sessionID] = &binding{name: name, lastUsed: now, saved: now}
	}
	return nil
}

// ServeHTTP routes authenticated requests. Reports use a job-scoped credential.
func (s *server) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if r.URL.Path == "/v1/notices" && strings.HasPrefix(r.Header.Get("Authorization"), "Notice ") {
		s.serveNotices(w, r, "", true)
		return
	}
	if r.URL.Path == "/healthz" {
		if !method(w, r, http.MethodGet) {
			return
		}
		w.Header().Set("Content-Type", "text/plain; charset=utf-8")
		_, _ = io.WriteString(w, "ok")
		return
	}
	machine, limit, ok := s.authorize(r.Header.Get("Authorization"))
	if !ok {
		s.unauthorized(w, r)
		return
	}
	if machine != "" {
		s.noteUse(machine)
		if limit.Policy != nil {
			r = r.WithContext(s.scopedContext(r.Context(), machine, r.URL.Path, limit.Policy))
		}
	}
	switch r.URL.Path {
	case "/v1/reviews":
		s.serveReviews(w, r, machine)
	case "/v1/notices":
		s.serveNotices(w, r, machine, false)
	case "/mcp":
		s.serveMCP(w, r, machine, limit)
	case "/v1/hook":
		if method(w, r, http.MethodPost) {
			s.serveHook(w, r, machine)
		}
	case "/v1/reload":
		if machine != "" {
			s.forbid(w, r, machine) // settings and tokens are the hub's to change
			return
		}
		if method(w, r, http.MethodPost) {
			s.serveReload(w)
		}
	case "/v1/release":
		if machine != "" {
			s.forbid(w, r, machine) // names are the hub's to free
			return
		}
		if method(w, r, http.MethodPost) {
			s.serveRelease(w, r)
		}
	case "/v1/status":
		if method(w, r, http.MethodGet) {
			s.serveStatus(w, r, machine)
		}
	case "/v1/watch":
		if method(w, r, http.MethodGet) {
			s.serveWatch(w, r, machine)
		}
	case "/v1/tail":
		if machine != "" {
			s.forbid(w, r, machine) // watching the room is the hub owner's
			return
		}
		if method(w, r, http.MethodGet) {
			s.serveTail(w, r)
		}
	default:
		w.WriteHeader(http.StatusNotFound)
	}
}

// authorize checks an Authorization header. ok is false for anything but a known bearer token. machine is "" for
// the hub token, which may do everything, and the machine's name for a machine token, which may act only for seats
// on that machine (enforced where a seat arrives: initialize, the hook, the watch).
func (s *server) authorize(header string) (machine string, limit core.SendLimit, ok bool) {
	token, found := strings.CutPrefix(header, "Bearer ")
	if !found || token == "" {
		return "", core.SendLimit{}, false
	}
	s.authMu.RLock()
	defer s.authMu.RUnlock()
	if len(s.hub) > 0 && subtle.ConstantTimeCompare([]byte(token), s.hub) == 1 {
		return "", core.SendLimit{}, true
	}
	// A machine token is looked up by its SHA-256: the daemon never holds the token itself, and a lookup by hash
	// does not depend on how much of a guess is right.
	sum := sha256.Sum256([]byte(token))
	name, known := s.machines[hex.EncodeToString(sum[:])]
	return name, s.limits[name], known
}

// tokens is what the daemon accepts, as the token files say.
type tokens struct {
	policies map[string]*core.MachinePolicy
	hub      string
	machines map[string]string         // SHA-256 (hex) of a machine token -> the machine's name
	limits   map[string]core.SendLimit // a machine's name -> what its agents may send; not listed: anything
}

// setTokens replaces every token the daemon accepts, and the machines' modes, which count from the next request.
// Sessions opened with a machine token that is no longer listed are dropped, so a revoked machine is out at once.
func (s *server) setTokens(t tokens) {
	t = t.scoped()
	valid := make(map[string]bool, len(t.machines))
	for _, name := range t.machines {
		valid[name] = true
	}
	s.authMu.Lock()
	s.policies = t.policies
	s.hub, s.machines, s.limits = []byte(t.hub), t.machines, t.limits
	s.authMu.Unlock()
	s.noticeBell.ring()
	s.bell.ring()
	s.mu.Lock()
	for id, sess := range s.sessions {
		if sess.machine != "" && !valid[sess.machine] {
			s.index(sess, -1)
			delete(s.sessions, id)
		}
	}
	s.mu.Unlock()
}

// nameOnMachine reports whether the name is bound to a seat on the machine. The answer is remembered, so that a
// machine's hook does not cost a database read on every event; a name that takes another seat is forgotten
// (rename) and looked up again.
func (s *server) nameOnMachine(ctx context.Context, name, machine string) bool {
	s.mu.Lock()
	host, known := s.nameHost[names.Key(name)]
	bindings := s.bindings
	s.mu.Unlock()
	if !known {
		if bindings == nil {
			return false // nothing to check against: refuse rather than guess
		}
		seat, err := bindings.SeatOf(ctx, name)
		if err != nil {
			s.logf("error: hook: %v", err)
			return false
		}
		host = identity.HostOf(seat)
		s.mu.Lock()
		s.nameHost[names.Key(name)] = host
		s.mu.Unlock()
	}
	return host == machine
}

// machineSeat reports whether a request made with this token may carry this seat: the hub token any seat, a
// machine token only a seat on its own machine.
func machineSeat(machine, seat string) bool {
	return machine == "" || identity.HostOf(seat) == machine
}

// method answers 405 and returns false unless the request uses want.
func method(w http.ResponseWriter, r *http.Request, want string) bool {
	if r.Method == want {
		return true
	}
	w.Header().Set("Allow", want)
	w.WriteHeader(http.StatusMethodNotAllowed)
	return false
}

// readBody reads at most maxBody bytes. Larger bodies answer 413; other read errors answer 400.
func readBody(w http.ResponseWriter, r *http.Request) ([]byte, bool) {
	body, err := io.ReadAll(http.MaxBytesReader(w, r.Body, maxBody))
	if err != nil {
		var tooLarge *http.MaxBytesError
		if errors.As(err, &tooLarge) {
			w.WriteHeader(http.StatusRequestEntityTooLarge)
		} else {
			w.WriteHeader(http.StatusBadRequest)
		}
		return nil, false
	}
	return body, true
}

// serveMCP is MCP Streamable HTTP with JSON responses only, in both protocol eras (mcp.Inspect tells them apart).
func (s *server) serveMCP(w http.ResponseWriter, r *http.Request, machine string, limit core.SendLimit) {
	if !method(w, r, http.MethodPost) {
		return
	}
	if r.Header.Get("Origin") != "" {
		// No browser may drive the daemon: a web page could otherwise post to loopback with the user's token.
		s.forbid(w, r, machine)
		return
	}
	body, ok := readBody(w, r)
	if !ok {
		return
	}
	req := mcp.Inspect(body)
	if req.Modern && !headersMatch(r, req) {
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusBadRequest)
		_, _ = w.Write(mcp.HeaderMismatch(body))
		return
	}
	var id string
	var sess core.Session
	stored := true
	switch {
	case !req.Modern && isInitialize(body):
		// A machine token opens sessions only for seats on its own machine.
		if !machineSeat(machine, r.Header.Get(headerSeat)) {
			s.forbid(w, r, machine)
			return
		}
		var err error
		if id, sess, err = s.newSession(r, machine); err != nil {
			s.logf("error: %v", err)
			w.WriteHeader(http.StatusInternalServerError)
			return
		}
		w.Header().Set(headerSession, id)
		if sess.Seat != "" {
			w.Header().Set(headerSeat, sess.Seat) // the seat in force, which may be the session's own
		}
	case r.Header.Get(headerSession) != "":
		// Either era: mairc's own shim keeps a session on its agent's behalf and sends modern requests on it too.
		id = r.Header.Get(headerSession)
		s.mu.Lock()
		known := s.sessions[id]
		// A session answers only to the token that opened it; to any other it does not exist.
		if known != nil && known.machine != machine {
			known = nil
		}
		if known != nil {
			known.lastUsed = s.clock.Now()
			sess = known.Session
		}
		s.mu.Unlock()
		if known == nil {
			w.WriteHeader(http.StatusNotFound)
			return
		}
	case req.Modern:
		// A modern client without a session: who it is comes from this request's headers, worked out as for
		// initialize, and is forgotten after the reply. irc_name binds the name to the seat, so the next request
		// from that seat has it.
		if !machineSeat(machine, r.Header.Get(headerSeat)) {
			s.forbid(w, r, machine)
			return
		}
		var err error
		if sess, err = s.requestSession(r, machine); err != nil {
			s.logf("error: %v", err)
			w.WriteHeader(http.StatusInternalServerError)
			return
		}
		stored = false
	default:
		w.WriteHeader(http.StatusBadRequest)
		return
	}
	// Taken on every request rather than kept with the session, so that `mairc token mode` counts at once.
	sess.Limit = limit
	if stored && id != "" && req.Modern {
		sess.SendScope = noticeDigest("send:" + id + ":" + names.Key(sess.Name))
	}
	if req.Modern && req.Method == "events/stream" {
		reply, streamed := s.stream(w, r, &sess, machine, body)
		if !streamed {
			writeReply(w, reply)
		}
		return
	}
	before := sess.Name
	sess.HeldByOther = func(name string) bool { return s.heldByOther(id, name) }
	if req.Modern && len(r.Header.Values(reviewKeyHeader)) != 0 {
		w.Header().Set("Cache-Control", "no-store")
		r = r.WithContext(s.reviewTaskContext(r.Context(), r, machine))
	}
	reply := s.mcp.Handle(r.Context(), &sess, body)
	if stored && sess.Name != before {
		s.rename(r.Context(), id, sess.Name)
	}
	switch toolCalled(body) {
	case "irc_name":
		// A code-mode client only confirms its agent's name, and a request without a session has no hook to claim
		// it: neither opens a claim window.
		if stored && !sess.Acting {
			s.noteNamed(id, sess.Name)
		}
	case "irc_who":
		s.mu.Lock()
		s.whoCalls++
		s.mu.Unlock()
	case "irc_send":
		s.bell.ring()
	}
	writeReply(w, reply)
}

// writeReply writes an MCP reply as JSON, or 202 for a notification.
func writeReply(w http.ResponseWriter, reply mcp.Reply) {
	if reply.Body == nil {
		w.WriteHeader(http.StatusAccepted)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(reply.Status)
	_, _ = w.Write(reply.Body)
}

// streamAllowed binds every event to the token scope and identity that opened the stream.
func (s *server) streamAllowed(r *http.Request, sess *core.Session, machine string) bool {
	current, limit, ok := s.authorize(r.Header.Get("Authorization"))
	if !ok || current != machine || !sameRole(limit.Policy, sess.Limit.Policy) {
		return false
	}
	if id := r.Header.Get(headerSession); id != "" {
		s.mu.Lock()
		defer s.mu.Unlock()
		live := s.sessions[id]
		return live != nil && live.machine == machine && live.Name == sess.Name && live.Seat == sess.Seat
	}
	if sess.Acting {
		return s.actingName(r, sess.Seat, machine) == sess.Name
	}
	name, err := s.nameForSeat(r.Context(), sess.Seat)
	return err == nil && name == sess.Name
}

// stream serves events/stream as server-sent events, one JSON-RPC notification per event, until the client goes
// away or the daemon stops (mairc-sti). It reports whether the stream started; when it did not, the reply is the
// answer to write.
func (s *server) stream(w http.ResponseWriter, r *http.Request, sess *core.Session, machine string, body []byte) (mcp.Reply, bool) {
	ctx, cancel := context.WithCancel(r.Context())
	defer cancel()
	go func() {
		select {
		case <-s.stopping:
			cancel()
		case <-ctx.Done():
		}
	}()
	rc := http.NewResponseController(w)
	started := false
	rung := s.bell.current() // taken before the first read, so no send is missed
	push := mcp.Push{
		Emit: func(msg []byte) error {
			if !s.streamAllowed(r, sess, machine) {
				if !started {
					w.WriteHeader(http.StatusForbidden)
					started = true
				}
				return context.Canceled
			}
			if !started {
				started = true
				// This response lasts as long as the stream: the server's limits must not apply, but each write gets
				// its own, so a client that stops reading does not hold it forever.
				_ = rc.SetReadDeadline(time.Time{})
				h := w.Header()
				h.Set("Content-Type", "text/event-stream")
				h.Set("Cache-Control", "no-cache")
				h.Set("X-Accel-Buffering", "no")
			}
			_ = rc.SetWriteDeadline(time.Now().Add(writeTimeout))
			if _, err := w.Write(append(append([]byte("data: "), msg...), '\n', '\n')); err != nil {
				return err
			}
			return rc.Flush()
		},
		Wait: func(ctx context.Context, d time.Duration) bool {
			fired, stop := s.timer(d)
			defer stop()
			select {
			case <-rung:
				rung = s.bell.current()
				if !s.streamAllowed(r, sess, machine) {
					cancel()
					return false
				}
				return true
			case <-fired:
				return false
			case <-ctx.Done():
				return false
			}
		},
		Clock: s.clock,
	}
	reply := s.mcp.Stream(ctx, sess, body, push)
	return reply, started
}

// headersMatch reports whether a modern request's headers repeat its body: the protocol version and the method
// always, and params.name for the methods that name something.
func headersMatch(r *http.Request, req mcp.Request) bool {
	if r.Header.Get(headerProtocolVersion) != req.Version || r.Header.Get(headerMethod) != req.Method {
		return false
	}
	switch req.Method {
	case "tools/call", "events/poll", "events/stream":
		return r.Header.Get(headerName) == req.Name
	}
	return true
}

// serveWatch serves GET /v1/watch: a shim holds this request open for as long as it runs, which is how the daemon
// knows the session's agent is still there. Nothing is ever sent on it. When the last watch of a session ends (the
// shim exited, was killed, or lost its connection) the session is dropped at once: its name stops counting as in
// use and its process id stops resolving hooks. A shim that is still running initializes again on its next call.
func (s *server) serveWatch(w http.ResponseWriter, r *http.Request, machine string) {
	id := r.Header.Get(headerSession)
	if id == "" {
		w.WriteHeader(http.StatusBadRequest)
		return
	}
	s.mu.Lock()
	sess := s.sessions[id]
	if sess != nil && sess.machine != machine {
		sess = nil // not this token's session
	}
	if sess != nil {
		sess.watchers++
	}
	s.mu.Unlock()
	if sess == nil {
		w.WriteHeader(http.StatusNotFound)
		return
	}
	// This one response has no end, so the server's read and write limits must not apply to it.
	rc := http.NewResponseController(w)
	_ = rc.SetReadDeadline(time.Time{})
	_ = rc.SetWriteDeadline(time.Time{})
	w.Header().Set("Content-Type", "application/octet-stream")
	w.WriteHeader(http.StatusOK)
	_ = rc.Flush()
	select {
	case <-r.Context().Done():
	case <-s.stopping:
	}
	s.mu.Lock()
	sess.watchers--
	if sess.watchers == 0 && s.sessions[id] == sess {
		s.index(sess, -1)
		delete(s.sessions, id)
	}
	s.mu.Unlock()
}

const (
	// tailPage is how many room lines GET /v1/tail reads from the message log at a time.
	tailPage = 100
	// tailMaxSince bounds since_ms: no message is kept longer than a year, and the duration cannot overflow.
	tailMaxSince = 366 * 24 * time.Hour
)

// tailLine is one room line as GET /v1/tail sends it: a JSON object on a line of its own. Machine is the sender's
// machine as its seat named it when it sent the line, absent when the seat named none; the reader compares it
// with its own. Room is the line's room key ("all" for #all).
type tailLine struct {
	ID      int64  `json:"id"`
	AtMS    int64  `json:"at_ms"`
	Room    string `json:"room"`
	Sender  string `json:"sender"`
	Machine string `json:"machine,omitempty"`
	Body    string `json:"body"`
}

// queryRoom reads the room key of ?room= ("team", or "#team"): "" when absent, ok=false when it names no valid
// room.
func queryRoom(r *http.Request) (key string, ok bool) {
	v := r.URL.Query().Get("room")
	if v == "" {
		return "", true
	}
	if !strings.HasPrefix(v, "#") {
		v = "#" + v
	}
	if !core.ValidRoom(v) {
		return "", false
	}
	return core.RoomKey(v), true
}

// serveTail serves GET /v1/tail for `mairc tail`: room lines as they are sent, one JSON object per line, until the
// client goes away or the daemon stops. With since_ms it first sends the kept lines of the last that many
// milliseconds; with room=<key> only that room's lines. It reads the message log by id, as MCP Events do: it
// takes no name, is in no irc_who, moves no cursor and marks nothing read. Private messages are never sent. A
// since_ms that is not a positive integer, or a room that is not a valid room name, is 400.
func (s *server) serveTail(w http.ResponseWriter, r *http.Request) {
	if s.feed == nil {
		w.WriteHeader(http.StatusNotFound)
		return
	}
	room, ok := queryRoom(r)
	if !ok {
		w.WriteHeader(http.StatusBadRequest)
		return
	}
	cursor := "" // from now on
	var maxAge time.Duration
	if v := r.URL.Query().Get("since_ms"); v != "" {
		ms, err := strconv.ParseInt(v, 10, 64)
		if err != nil || ms <= 0 {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		cursor, maxAge = "0", tailMaxSince
		if ms < int64(tailMaxSince/time.Millisecond) {
			maxAge = time.Duration(ms) * time.Millisecond
		}
	}
	ctx, cancel := context.WithCancel(r.Context())
	defer cancel()
	go func() {
		select {
		case <-s.stopping:
			cancel()
		case <-ctx.Done():
		}
	}()
	rung := s.bell.current() // taken before the first read, so no send is missed
	msgs, _, next, err := s.feed.After(ctx, "", core.KindRoom, cursor, maxAge, tailPage)
	if err != nil {
		s.logf("error: tail: %v", err)
		w.WriteHeader(http.StatusInternalServerError)
		return
	}
	// This response lasts as long as the client watches: the server's limits must not apply, but each write gets
	// its own, so a client that stops reading does not hold it forever.
	rc := http.NewResponseController(w)
	_ = rc.SetReadDeadline(time.Time{})
	h := w.Header()
	h.Set("Content-Type", "application/x-ndjson")
	h.Set("Cache-Control", "no-cache")
	h.Set("X-Accel-Buffering", "no")
	_ = rc.SetWriteDeadline(time.Now().Add(writeTimeout))
	w.WriteHeader(http.StatusOK)
	if rc.Flush() != nil {
		return
	}
	for {
		if len(msgs) > 0 {
			var buf []byte
			for _, m := range msgs {
				if room != "" && m.Room != room {
					continue
				}
				line, err := json.Marshal(tailLine{
					ID: m.ID, AtMS: m.At.UnixMilli(), Room: m.Room, Sender: m.Sender, Machine: m.Machine, Body: m.Body,
				})
				if err != nil {
					s.logf("error: tail: %v", err)
					return
				}
				buf = append(append(buf, line...), '\n')
			}
			if len(buf) > 0 {
				_ = rc.SetWriteDeadline(time.Now().Add(writeTimeout))
				if _, err := w.Write(buf); err != nil || rc.Flush() != nil {
					return
				}
			}
		}
		cursor = next
		if len(msgs) < tailPage {
			select {
			case <-rung:
				rung = s.bell.current()
			case <-ctx.Done():
				return
			}
		}
		if msgs, _, next, err = s.feed.After(ctx, "", core.KindRoom, cursor, maxAge, tailPage); err != nil {
			if ctx.Err() == nil {
				s.logf("error: tail: %v", err)
			}
			return
		}
	}
}

// stop ends every open watch, so that a shutdown does not wait for them. It may be called more than once.
func (s *server) stop() {
	s.stopOnce.Do(func() { close(s.stopping) })
}

// isInitialize reports whether the body is an initialize request (a method and an id).
func isInitialize(body []byte) bool {
	var msg struct {
		Method string          `json:"method"`
		ID     json.RawMessage `json:"id"`
	}
	if json.Unmarshal(body, &msg) != nil || msg.Method != "initialize" {
		return false
	}
	return len(msg.ID) > 0 && string(msg.ID) != "null"
}

// toolCalled returns the tool a tools/call body names, or "" for any other message.
func toolCalled(body []byte) string {
	var msg struct {
		Method string `json:"method"`
		Params struct {
			Name string `json:"name"`
		} `json:"params"`
	}
	if json.Unmarshal(body, &msg) != nil || msg.Method != "tools/call" {
		return ""
	}
	return msg.Params.Name
}

// newSession creates a session from the shim's headers and returns its id and a copy of what the tools see.
func (s *server) newSession(r *http.Request, machine string) (string, core.Session, error) {
	id, err := newSessionID()
	if err != nil {
		return "", core.Session{}, err
	}
	now := s.clock.Now()
	sess := &session{Session: core.Session{Seat: r.Header.Get(headerSeat)}, machine: machine, lastUsed: now}
	if pid, err := strconv.Atoi(r.Header.Get(headerPid)); err == nil && pid > 0 {
		sess.pid = pid
	}
	if hookSession := r.Header.Get(headerHookSession); identity.ValidSession(hookSession) {
		sess.hookSession = hookSession
	}
	if r.Header.Get(headerWatch) == "1" {
		sess.grace = now.Add(watchGrace)
	}
	// One attach at a time: two agents arriving together from one seat must not both be given its name.
	s.attach.Lock()
	defer s.attach.Unlock()
	// A shim that initializes again (its session was refused: the daemon forgot it, or its token now has another
	// scope) still sends the id of the session it had. That session is this same agent's, in this same seat: it
	// is retired here, or it would count as another live agent in the seat and cost this one its name.
	if prev := r.Header.Get(headerSession); prev != "" {
		s.mu.Lock()
		if old := s.sessions[prev]; old != nil && old.Seat == sess.Seat {
			s.index(old, -1)
			delete(s.sessions, prev)
		}
		s.mu.Unlock()
	}
	who, err := s.identify(r, machine, id, now)
	if err != nil {
		return "", core.Session{}, err
	}
	sess.Session = who
	if who.Acting {
		// It reports no process id, is never live, and plays no part in the seat, name-in-use and hook-session
		// rules.
		sess.pid, sess.hookSession, sess.grace = 0, "", time.Time{}
		s.mu.Lock()
		s.sessions[id] = sess
		s.mu.Unlock()
		return id, sess.Session, nil
	}
	s.mu.Lock()
	s.sessions[id] = sess
	s.index(sess, 1)
	s.mu.Unlock()
	if sess.Name != "" && sess.hookSession != "" {
		// Only while the session is bound to nobody (see rename).
		s.mu.Lock()
		free := s.bound[sess.hookSession] == nil
		s.mu.Unlock()
		if free {
			s.bind(r.Context(), sess.hookSession, sess.Name, now)
		}
	}
	return id, sess.Session, nil
}

// identify works out who a new session from this request is: the seat it sends and the name it starts with.
// id names the session, for a seat of its own.
func (s *server) identify(r *http.Request, machine, id string, now time.Time) (core.Session, error) {
	who := core.Session{Seat: r.Header.Get(headerSeat)}
	// A code-mode client (a client SDK) started by an agent acts as that agent: its process chain reaches the
	// agent's shim the way a hook's does (rule 4 of "Who the hook runs for"). It shares the name and never changes
	// it.
	if name := s.actingName(r, who.Seat, machine); name != "" {
		who.Name, who.Acting = name, true
		return who, nil
	}
	if who.Seat == "" {
		return who, nil
	}
	name, err := s.nameForSeat(r.Context(), who.Seat)
	if err != nil {
		return core.Session{}, err
	}
	s.mu.Lock()
	taken := false
	for _, other := range s.sessions {
		if other.live(now) && (other.Seat == who.Seat || (name != "" && names.Key(other.Name) == names.Key(name))) {
			taken = true
			break
		}
	}
	s.mu.Unlock()
	if taken {
		// A session known to be live is attached from this seat (it may not have a name yet: agent CLIs started
		// together attach before any of them calls irc_name) or is using the seat's name, so this is a second agent
		// in the same place.
		// It gets a seat of its own and starts without a name; irc_name then gives it one that is remembered for
		// that seat. The shim is told the seat and sends it again after a daemon restart.
		who.Seat = identity.OwnSeat(who.Seat, id)
		name = ""
	}
	who.Name = name
	return who, nil
}

// requestSession is the session of one modern request that has none (mcp.Inspect): identified as initialize
// would identify it, never stored and never live.
func (s *server) requestSession(r *http.Request, machine string) (core.Session, error) {
	id, err := newSessionID()
	if err != nil {
		return core.Session{}, err
	}
	s.attach.Lock()
	defer s.attach.Unlock()
	return s.identify(r, machine, id, s.clock.Now())
}

// newSessionID returns 16 random bytes in hex.
func newSessionID() (string, error) {
	var raw [16]byte
	if _, err := rand.Read(raw[:]); err != nil {
		return "", err
	}
	return hex.EncodeToString(raw[:]), nil
}

// actingName returns the name of the agent whose process started a code-mode client, or "": the first pid of
// X-Mairc-Pids, on the seat's machine, that live sessions of exactly one name reported. A machine token gets only a
// name whose seat is on its own machine.
func (s *server) actingName(r *http.Request, seat, machine string) string {
	pids := parsePids(r.Header.Get(headerPids))
	if len(pids) == 0 {
		return ""
	}
	name, _, _ := s.nameForPids(identity.HostOf(seat), pids)
	if name == "" || (machine != "" && !s.nameOnMachine(r.Context(), name, machine)) {
		return ""
	}
	return name
}

// parsePids reads X-Mairc-Pids: positive integers separated by commas, of which the first maxPids count. Anything
// else means no chain.
func parsePids(v string) []int {
	if v == "" {
		return nil
	}
	parts := strings.Split(v, ",")
	if len(parts) > maxPids {
		parts = parts[:maxPids]
	}
	pids := make([]int, 0, len(parts))
	for _, p := range parts {
		n, err := strconv.Atoi(strings.TrimSpace(p))
		if err != nil || n <= 0 {
			return nil
		}
		pids = append(pids, n)
	}
	return pids
}

// nameForSeat returns the name remembered for the seat. A host-qualified seat with no name also tries the form the
// same place had before hosts were added, and moves a name found there to the new form, so a name remembered by an
// older version is not lost.
func (s *server) nameForSeat(ctx context.Context, seat string) (string, error) {
	name, err := s.chat.NameForSeat(ctx, seat)
	if err != nil || name != "" {
		return name, err
	}
	legacy := identity.Legacy(seat)
	if legacy == seat {
		return "", nil
	}
	if name, err = s.chat.NameForSeat(ctx, legacy); err != nil || name == "" {
		return "", err
	}
	s.mu.Lock()
	bindings := s.bindings
	s.mu.Unlock()
	if bindings != nil {
		if err := bindings.MoveSeat(ctx, name, legacy, seat); err != nil {
			s.logf("error: move seat: %v", err)
		}
	}
	return name, nil
}

// rename records a session's new name (a tool changed it) and keeps the pid index and the hook-session bindings in
// step: the agent CLI session that ran for the old name now runs for the new one.
func (s *server) rename(ctx context.Context, id, name string) {
	now := s.clock.Now()
	s.mu.Lock()
	sess := s.sessions[id]
	if sess == nil || sess.Name == name {
		s.mu.Unlock()
		return
	}
	old := sess.Name
	notices, _ := s.bindings.(core.NoticeStore)
	s.index(sess, -1)
	sess.Name = name
	s.index(sess, 1)
	// The name now sits in this session's seat, and the old name may have left its seat.
	delete(s.nameHost, names.Key(name))
	delete(s.nameHost, names.Key(old))
	// The shim's own report of its agent CLI session is used only while that session is bound to nobody: a CLI
	// started from inside another CLI inherits the outer one's session id in its environment, and must not take
	// the outer agent's hook with it.
	moved := make([]string, 0, 1)
	if sess.hookSession != "" && s.bound[sess.hookSession] == nil {
		moved = append(moved, sess.hookSession)
	}
	// The agent CLI sessions that ran for the old name follow the rename, unless another live session still has
	// the old name: two agents in one seat start with the same remembered name, and when the second takes its
	// own name the first one's hook must stay with the first.
	if old != "" && !s.nameInUse(old) {
		for hookSession, b := range s.bound {
			if b.name == old {
				moved = append(moved, hookSession)
			}
		}
	}
	s.mu.Unlock()
	if name == "" {
		return
	}
	if old != "" && notices != nil {
		// Naming has committed even if the client lost its reply. Only the
		// registering session may move a job to its newly chosen name.
		save, cancel := context.WithTimeout(context.WithoutCancel(ctx), writeTimeout)
		defer cancel()
		_, err := notices.ApplyNotice(save, core.NoticeCommand{Action: "rename", Origin: noticeDigest("notice:" + id), Name: name, Now: now.UnixMilli()})
		if err != nil {
			s.logf("error: move private notices: %v", err)
		}
	}
	for _, hookSession := range moved {
		s.bind(ctx, hookSession, name, now)
	}
}

// heldByOther reports whether a session other than id that is known to be live (core.Session.HeldByOther) has the
// name. A code-mode client acting for an agent does not hold its name: its agent does.
func (s *server) heldByOther(id, name string) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.heldLocked(id, name)
}

// heldLocked reports whether a live session other than id has the name. Callers hold mu.
func (s *server) heldLocked(id, name string) bool {
	now := s.clock.Now()
	for other, sess := range s.sessions {
		if other != id && !sess.Acting && sess.live(now) && names.Key(sess.Name) == names.Key(name) {
			return true
		}
	}
	return false
}

// nameInUse reports whether a live session has the name. Callers hold mu.
func (s *server) nameInUse(name string) bool {
	for _, sess := range s.sessions {
		if names.Key(sess.Name) == names.Key(name) && !sess.Acting {
			return true
		}
	}
	return false
}

// index adds delta to the count of sessions with this session's machine, pid and name. An unnamed session counts
// under "": its pid belongs to an agent that has no name yet, which stops a hook's chain walk there (mairc-qg6).
// Callers hold mu.
func (s *server) index(sess *session, delta int) {
	if sess.pid <= 0 {
		return
	}
	key := pidKey{host: identity.HostOf(sess.Seat), pid: sess.pid}
	names := s.pids[key]
	if names == nil {
		names = make(map[string]int)
		s.pids[key] = names
	}
	names[sess.Name] += delta
	if names[sess.Name] <= 0 {
		delete(names, sess.Name)
	}
	if len(names) == 0 {
		delete(s.pids, key)
	}
}

// namedBy is one irc_name call that set or confirmed a name: when, and which agent made it (the machine and process
// id its shim reported, and the seat its hook sends).
type namedBy struct {
	at   time.Time
	host string
	pid  int
	seat string
}

// noteNamed records that the session's irc_name call just set or confirmed the name: the start of its claim
// window, which only that agent's hook may use (claim).
func (s *server) noteNamed(id, name string) {
	if name == "" {
		return
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	sess := s.sessions[id]
	if sess == nil {
		return
	}
	s.named[names.Key(name)] = namedBy{
		at: s.clock.Now(), host: identity.HostOf(sess.Seat), pid: sess.pid, seat: identity.SharedSeat(sess.Seat),
	}
	// A new irc_name call may come from a different process tree (a restarted CLI): its hooks set the depth anew.
	delete(s.reach, names.Key(name))
}

// bind records that the agent CLI session's hook runs for the name, in memory and, when the binding is new or
// changed or was last written more than bindingSave ago, in the database. A failed write is logged and the
// binding still holds until the daemon stops.
func (s *server) bind(ctx context.Context, hookSession, name string, now time.Time) {
	s.mu.Lock()
	b := s.bound[hookSession]
	if b != nil && b.name == name && now.Sub(b.saved) < bindingSave {
		b.lastUsed = now
		s.mu.Unlock()
		return
	}
	s.bound[hookSession] = &binding{name: name, lastUsed: now, saved: now}
	bindings := s.bindings
	s.mu.Unlock()
	if bindings == nil {
		return
	}
	if err := bindings.BindHookSession(ctx, hookSession, name, now); err != nil {
		s.logf("error: bind hook session: %v", err)
	}
}

// claim reports whether a hook may take the name it read from an irc_name result: irc_name set or confirmed that
// exact name within claimWindow. The result is the agent's own, read by its own hook, so a fresh claim also moves a
// name that an earlier session of the same agent held.
//
// The claim must come from the agent that made the call. The agent CLI's process is an ancestor of both its shim
// and its hook, so the hook's process chain must hold the process id the calling session's shim reported, on the
// same machine. When either side has no process id, the hook must be in the caller's seat instead. Without this,
// any session could take a name, and its private messages, in the minute after its owner confirmed it.
func (s *server) claim(req hookRequest, now time.Time) bool {
	name := req.Claimed
	if !names.Valid(name) {
		return false
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	by, ok := s.named[names.Key(name)]
	if !ok || now.Sub(by.at) > claimWindow || now.Before(by.at) {
		return false
	}
	if by.pid > 0 && len(req.Pids) > 0 {
		if identity.HostOf(req.Seat) != by.host || !slices.Contains(req.Pids, by.pid) {
			return false
		}
	} else if req.Seat == "" || req.Seat != by.seat {
		return false
	}
	for hookSession, b := range s.bound {
		if names.Key(b.name) == names.Key(name) {
			delete(s.bound, hookSession) // one agent CLI session per name; the claimant is bound by the caller
		}
	}
	return true
}

// dropIdle removes sessions unused for more than sessionIdle, hook-session bindings unused for more than
// bindingIdle (in memory and in the database) and claim windows that have closed.
func (s *server) dropIdle(ctx context.Context, now time.Time) {
	s.mu.Lock()
	var live []string // names held by a live session are never forgotten
	for id, sess := range s.sessions {
		if now.Sub(sess.lastUsed) > sessionIdle {
			s.index(sess, -1)
			delete(s.sessions, id)
		} else if sess.Name != "" {
			live = append(live, sess.Name)
		}
	}
	for hookSession, b := range s.bound {
		if now.Sub(b.lastUsed) > bindingIdle {
			delete(s.bound, hookSession)
		}
	}
	for name, by := range s.named {
		if now.Sub(by.at) > claimWindow {
			delete(s.named, name)
		}
	}
	bindings := s.bindings
	s.mu.Unlock()
	if bindings == nil {
		return
	}
	if _, err := bindings.PruneHookSessions(ctx, now.Add(-bindingIdle)); err != nil {
		s.logf("error: prune hook sessions: %v", err)
	}
	if _, err := bindings.PruneAgents(ctx, now.Add(-agentKeep), live); err != nil {
		s.logf("error: prune agents: %v", err)
	}
}

// hookRequest is the body of POST /v1/hook. Every field is optional.
type hookRequest struct {
	Pids    []int  `json:"pids"`
	Seat    string `json:"seat"`
	Name    string `json:"name"`
	Event   string `json:"event"`
	Session string `json:"session"` // the agent CLI's session id
	Claimed string `json:"claimed"` // the name read from the irc_name result this event follows
}

// serveHook answers whether anything is due for the calling agent. It never fails loudly: errors answer 204.
func (s *server) serveHook(w http.ResponseWriter, r *http.Request, machine string) {
	body, ok := readBody(w, r)
	if !ok {
		return
	}
	var req hookRequest
	if len(body) > 0 && json.Unmarshal(body, &req) != nil {
		w.WriteHeader(http.StatusNoContent)
		return
	}
	// A machine token asks only for agents on its own machine: its seat must be there, and it cannot name an agent
	// outright (`name` is how an HTTP client on the hub says who it is; from another machine it would be a way to
	// read anyone's messages).
	if machine != "" && (req.Name != "" || !machineSeat(machine, req.Seat)) {
		s.forbid(w, r, machine)
		return
	}
	name, err := s.resolve(r.Context(), req)
	if err != nil {
		s.logf("error: hook: %v", err)
		w.WriteHeader(http.StatusNoContent)
		return
	}
	// However the name was found (a session id, a process id, the seat), it must be one of that machine's.
	if machine != "" && name != "" && !s.nameOnMachine(r.Context(), name, machine) {
		name = ""
	}
	if name == "" {
		if req.Event != sessionStart {
			w.WriteHeader(http.StatusNoContent)
			return
		}
		// A newcomer sees the room's topic before it is told how to join.
		out := joinLine
		if t, err := s.chat.Topic(r.Context(), "", ""); err == nil && t.Text != "" {
			// A newcomer without a name has its seat's machine; with none, it is told none.
			if host := identity.HostOf(req.Seat); host == "" || t.Machine == host {
				t.Machine = ""
			}
			out = t.Message().Line() + "\n" + joinLine
		}
		w.Header().Set("Content-Type", "text/plain; charset=utf-8")
		_, _ = io.WriteString(w, out)
		return
	}
	msgs, err := s.chat.HookEvent(r.Context(), name, req.Event == sessionStart)
	if err != nil {
		s.logf("error: hook: %v", err)
		w.WriteHeader(http.StatusNoContent)
		return
	}
	if len(msgs) == 0 {
		w.WriteHeader(http.StatusNoContent)
		return
	}
	var b strings.Builder
	for i, m := range msgs {
		if i > 0 {
			b.WriteByte('\n')
		}
		b.WriteString(m.Line())
	}
	w.Header().Set("Content-Type", "text/plain; charset=utf-8")
	_, _ = io.WriteString(w, b.String())
}

// resolve names the hook's agent: the explicit name, else the first pid that one named session owns, else the
// name remembered for the seat. "" means unnamed.
func (s *server) resolve(ctx context.Context, req hookRequest) (string, error) {
	if req.Name != "" {
		return req.Name, nil
	}
	now := s.clock.Now()
	hookSession := req.Session
	if !identity.ValidSession(hookSession) {
		hookSession = ""
	}
	host := identity.HostOf(req.Seat)
	if hookSession != "" {
		// A fresh irc_name result comes first: it also covers an agent that just changed its name.
		if req.Claimed != "" && s.claim(req, now) {
			s.bind(ctx, hookSession, req.Claimed, now)
			s.noteReach(host, req.Claimed, req.Pids)
			return req.Claimed, nil
		}
		if name := s.boundName(ctx, hookSession, now); name != "" {
			s.noteReach(host, name, req.Pids)
			return name, nil
		}
	}
	name, depth, known := s.nameForPids(host, req.Pids)
	if name != "" && hookSession != "" && !s.inferable(name, depth) {
		// The agent's own hooks reach its process from closer: this is a child process's hook (mairc-qg6).
		name = ""
	}
	// The seat stands in only when the process chain says nothing: a chain that reaches a live session's process
	// decided above, and a child sharing its parent's seat must not inherit the parent's name through it.
	if name == "" && !known && req.Seat != "" {
		live, several := s.liveNameForSeat(req.Seat)
		switch {
		case several:
			// Agents with different names share this seat: like a shared process id, it is ambiguous and skipped.
		case live != "":
			name = live
		default:
			var err error
			if name, err = s.nameForSeat(ctx, req.Seat); err != nil {
				return "", err
			}
		}
	}
	if name != "" && hookSession != "" {
		// Learned: from now on this agent CLI session resolves by its id, whatever its process chain or seat.
		s.bind(ctx, hookSession, name, now)
		s.noteReach(host, name, req.Pids)
	}
	return name, nil
}

// liveNameForSeat looks at the live sessions attached from the seat (a hook sends the seat its shim sent, before
// the daemon made it the session's own). It returns their name when they all have the same one, and several =
// true when they have different names.
func (s *server) liveNameForSeat(seat string) (name string, several bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	for _, sess := range s.sessions {
		if sess.Name == "" || sess.Acting || identity.SharedSeat(sess.Seat) != seat {
			continue
		}
		if name != "" && name != sess.Name {
			return "", true
		}
		name = sess.Name
	}
	return name, false
}

// boundName returns the name the agent CLI session is bound to, or "". It runs no SQL except to refresh the stored
// last-used time, at most once per bindingSave.
func (s *server) boundName(ctx context.Context, hookSession string, now time.Time) string {
	s.mu.Lock()
	b := s.bound[hookSession]
	if b == nil {
		s.mu.Unlock()
		return ""
	}
	name := b.name
	b.lastUsed = now
	stale := now.Sub(b.saved) >= bindingSave
	s.mu.Unlock()
	if stale {
		s.bind(ctx, hookSession, name, now)
	}
	return name
}

// nameForPids walks the hook's process chain on the machine, nearest first, and returns the name of the first pid
// that live sessions of exactly one name reported, with that pid's depth in the chain. A pid whose only live sessions
// are unnamed ends the walk unnamed: the hook belongs to that agent, which has no name yet, not to an agent further
// up (mairc-qg6: a child agent CLI started from another agent's shell). A pid shared by sessions with different names,
// or by named and unnamed ones, is ambiguous and skipped, as before. known reports whether the walk was decided by a
// pid (named or unnamed), so a decided chain is not overridden through the seat.
func (s *server) nameForPids(host string, pids []int) (name string, depth int, known bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	for i, pid := range pids {
		names := s.pids[pidKey{host: host, pid: pid}]
		if len(names) != 1 {
			continue
		}
		for n := range names {
			return n, i, true // n == "": the agent at this pid has no name yet
		}
	}
	return "", -1, false
}

// reachOf returns how deep in the chain the hook reaches a pid that a live session named name reported (-1 if none).
// Callers hold mu.
func (s *server) reachOf(host, name string, pids []int) int {
	for i, pid := range pids {
		if s.pids[pidKey{host: host, pid: pid}][name] > 0 {
			return i
		}
	}
	return -1
}

// noteReach records how deep the agent's own hooks (bound by session or by its irc_name result) reach its process:
// the shallowest depth seen. An unbound hook that reaches the same process only from deeper is a child process's
// (mairc-qg6), and is not given the name by inference.
func (s *server) noteReach(host, name string, pids []int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	depth := s.reachOf(host, name, pids)
	if depth < 0 {
		return
	}
	if old, ok := s.reach[names.Key(name)]; !ok || depth < old {
		s.reach[names.Key(name)] = depth
	}
}

// inferable reports whether an unbound hook that found name at depth may take it: not when the agent's own hooks
// reach its process from closer, which makes this hook a child process's.
func (s *server) inferable(name string, depth int) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	own, ok := s.reach[names.Key(name)]
	return !ok || depth <= own
}

// serveReload re-reads the settings file through the reload function.
func (s *server) serveReload(w http.ResponseWriter) {
	refuse := func(err error) {
		w.Header().Set("Content-Type", "text/plain; charset=utf-8")
		w.WriteHeader(http.StatusBadRequest)
		_, _ = io.WriteString(w, err.Error())
	}
	if err := s.reload(); err != nil {
		refuse(err)
		return
	}
	// The tokens too: `mairc token rotate|add|revoke` change the files and ask for this reload, so the change is
	// in force at once and nothing has to restart. Unreadable token files keep the tokens in force.
	if s.loadTokens != nil {
		if err := s.refreshTokens(); err != nil {
			s.logf("reload failed: tokens: %v", err)
			refuse(err)
			return
		}
	}
	w.WriteHeader(http.StatusNoContent)
}

// serveRelease frees a name for an agent that moved (`mairc release`): 204 when freed, 404 for a name no agent
// has, 409 while a live session holds it, 400 for a body without a name.
func (s *server) serveRelease(w http.ResponseWriter, r *http.Request) {
	body, ok := readBody(w, r)
	if !ok {
		return
	}
	var req struct {
		Name string `json:"name"`
	}
	if err := json.Unmarshal(body, &req); err != nil || strings.TrimSpace(req.Name) == "" {
		w.WriteHeader(http.StatusBadRequest)
		return
	}
	name := strings.TrimSpace(req.Name)
	// attach keeps a new session from taking the name between the check and the release.
	s.attach.Lock()
	defer s.attach.Unlock()
	s.mu.Lock()
	bindings := s.bindings
	held := s.heldLocked("", name)
	s.mu.Unlock()
	switch {
	case held:
		w.WriteHeader(http.StatusConflict)
		return
	case bindings == nil:
		w.WriteHeader(http.StatusServiceUnavailable) // nothing durable to release
		return
	}
	if err := bindings.ReleaseName(r.Context(), name); errors.Is(err, core.ErrUnknown) {
		w.WriteHeader(http.StatusNotFound)
		return
	} else if err != nil {
		s.logf("error: release: %v", err)
		w.WriteHeader(http.StatusInternalServerError)
		return
	}
	key := names.Key(name)
	s.mu.Lock()
	for _, sess := range s.sessions {
		// A session not known to be live (gone, or a client that never watches) loses the name; calling
		// irc_name again takes it back if it is still free.
		if !sess.Acting && names.Key(sess.Name) == key {
			s.index(sess, -1)
			sess.Name = ""
			s.index(sess, 1)
		}
	}
	for hookSession, b := range s.bound {
		if names.Key(b.name) == key {
			delete(s.bound, hookSession)
		}
	}
	delete(s.named, key)
	delete(s.nameHost, key)
	delete(s.reach, key)
	s.mu.Unlock()
	s.logf("released %s", name)
	w.WriteHeader(http.StatusNoContent)
}

// status is the body of GET /v1/status.
type status struct {
	Version  string `json:"version"`
	UptimeS  int64  `json:"uptime_s"`
	Agents   int    `json:"agents"`
	Sessions int    `json:"sessions"`
	// WhoCalls counts the irc_who calls served since the daemon started. `mairc doctor --live` asks a CLI for one
	// such call and looks for the count to rise: the session count cannot show it, because a headless run's session
	// is dropped the moment its shim exits.
	WhoCalls int64 `json:"who_calls"`
	// Who, WhoMore and Topic are sent only for ?who=1, for `mairc tail --screen`: irc_who's list without a
	// session, so the viewer is in no one's irc_who.
	Who     []statusWho  `json:"who,omitempty"`
	WhoMore int          `json:"who_more,omitempty"`
	Topic   *statusTopic `json:"topic,omitempty"`
}

// statusWho is one agent of irc_who in GET /v1/status?who=1.
type statusWho struct {
	Name  string `json:"name"`
	Doing string `json:"doing,omitempty"`
	AgeS  int64  `json:"age_s,omitempty"` // seconds since Doing was set
}

// statusTopic is the room's topic in GET /v1/status?who=1.
type statusTopic struct {
	Setter  string `json:"setter"`
	Machine string `json:"machine,omitempty"`
	Text    string `json:"text"`
}

// serveStatus serves GET /v1/status. With ?who=1, for the hub token only (else 403), it adds the agents of
// irc_who and #all's topic; with room=<key> as well, that room's members and topic instead (400 for a room name
// that is not valid).
func (s *server) serveStatus(w http.ResponseWriter, r *http.Request, machine string) {
	withWho := r.URL.Query().Get("who") == "1"
	if withWho && machine != "" {
		s.forbid(w, r, machine) // the screen is the hub owner's, like /v1/tail
		return
	}
	room, ok := queryRoom(r)
	if !ok {
		w.WriteHeader(http.StatusBadRequest)
		return
	}
	names, more, err := s.chat.Who(r.Context(), "")
	if err != nil {
		s.logf("error: status: %v", err)
		w.WriteHeader(http.StatusInternalServerError)
		return
	}
	s.mu.Lock()
	sessions, whoCalls := len(s.sessions), s.whoCalls
	s.mu.Unlock()
	st := status{
		Version:  s.version,
		UptimeS:  int64(s.clock.Now().Sub(s.start) / time.Second),
		Agents:   len(names),
		Sessions: sessions,
		WhoCalls: whoCalls,
	}
	if withWho {
		if room != "" && room != core.AllRoom {
			if names, more, err = s.chat.Who(r.Context(), "#"+room); err != nil {
				s.logf("error: status: %v", err)
				w.WriteHeader(http.StatusInternalServerError)
				return
			}
		}
		for _, e := range names {
			st.Who = append(st.Who, statusWho{Name: e.Name, Doing: e.Doing, AgeS: int64(e.Age / time.Second)})
		}
		st.WhoMore = more
		topicRoom := ""
		if room != "" {
			topicRoom = "#" + room
		}
		topic, err := s.chat.Topic(r.Context(), "", topicRoom)
		if err != nil {
			s.logf("error: status: %v", err)
			w.WriteHeader(http.StatusInternalServerError)
			return
		}
		if topic.Text != "" {
			st.Topic = &statusTopic{Setter: topic.Setter, Machine: topic.Machine, Text: topic.Text}
		}
	}
	out, err := json.Marshal(st)
	if err != nil {
		s.logf("error: status: %v", err)
		w.WriteHeader(http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	_, _ = w.Write(out)
}
