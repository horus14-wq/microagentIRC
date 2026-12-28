package daemon

import (
	"net/http"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/config"
)

// The audit trail (mairc-5hs) puts in the daemon log what a token owner needs to see misuse, and never message
// text, a token or its hash:
//
//   - refused requests and policy denials (401, 403, 429): `audit refused <endpoint> <status> token=<kind>`, at most
//     auditRefusedPerWindow an hour, then one line counting the rest, so that a flood cannot grow the log;
//   - once an hour, one line per machine token used in it: `audit used machine:<name> <count> requests`. Requests
//     are too many to log one by one (every hook run is one), and the hub's own are not counted;
//   - each machine token's last use, in machines-used.json for `mairc token list`, written at most once an hour
//     per token so that the disk is not written on every request.
const (
	auditEvery            = time.Hour
	auditRefusedPerWindow = 60
)

// audit is what the daemon has seen of its tokens in the current window. It has its own mutex, taken last: no
// other lock is taken while holding it.
type audit struct {
	mu      sync.Mutex
	from    time.Time      // the start of the current window
	used    map[string]int // a machine's name -> requests made with its token in the window
	refused int            // refused requests logged one by one in the window
	dropped int            // refused requests past auditRefusedPerWindow, counted only
	// usedPath is machines-used.json ("" records nothing), and lastUse what it holds.
	usedPath string
	lastUse  map[string]config.Use
}

// recordUse makes the daemon keep each machine token's last use in the file at path, starting from what it holds.
// A file it cannot read is logged and started afresh.
func (s *server) recordUse(path string) {
	used, err := config.LoadUsed(path)
	if err != nil {
		s.logf("error: %v", err)
		used = map[string]config.Use{}
	}
	s.audit.mu.Lock()
	s.audit.usedPath, s.audit.lastUse = path, used
	s.audit.mu.Unlock()
}

// noteUse counts one request made with a machine's token, and records the token's use when the recorded one is
// an hour old or of another token.
func (s *server) noteUse(machine string) {
	now := s.clock.Now()
	hash := s.hashOf(machine)
	s.audit.mu.Lock()
	defer s.audit.mu.Unlock()
	s.audit.used[machine]++
	if s.audit.usedPath == "" || hash == "" {
		return
	}
	if last, ok := s.audit.lastUse[machine]; ok && last.SHA256 == hash {
		if at, err := time.Parse(time.RFC3339, last.At); err == nil && now.Sub(at) < auditEvery {
			return
		}
	}
	s.audit.lastUse[machine] = config.Use{SHA256: hash, At: now.UTC().Format(time.RFC3339)}
	// Under the mutex, so that two writes never land out of order; it happens once an hour per token.
	if err := config.SaveUsed(s.audit.usedPath, s.audit.lastUse); err != nil {
		s.logf("error: %v", err)
	}
}

// hashOf returns the SHA-256 of the machine's token in force, or "".
func (s *server) hashOf(machine string) string {
	s.authMu.RLock()
	defer s.authMu.RUnlock()
	for hash, name := range s.machines {
		if name == machine {
			return hash
		}
	}
	return ""
}

// forbid answers 403 to a request made with a known token (machine "" for the hub's) and audits it.
func (s *server) forbid(w http.ResponseWriter, r *http.Request, machine string) {
	w.WriteHeader(http.StatusForbidden)
	kind := "hub"
	if machine != "" {
		kind = "machine:" + machine
	}
	s.noteRefused(r.URL.Path, http.StatusForbidden, kind)
}

// unauthorized answers 401 to a request without a known token and audits it: kind none when it carries no bearer
// token, unknown when it carries one the daemon does not accept.
func (s *server) unauthorized(w http.ResponseWriter, r *http.Request) {
	w.WriteHeader(http.StatusUnauthorized)
	kind := "none"
	if token, found := strings.CutPrefix(r.Header.Get("Authorization"), "Bearer "); found && token != "" {
		kind = "unknown"
	}
	s.noteRefused(r.URL.Path, http.StatusUnauthorized, kind)
}

// noteRefused logs one refused request, or past the window's allowance only counts it.
func (s *server) noteRefused(path string, status int, kind string) {
	s.audit.mu.Lock()
	logged := s.audit.refused < auditRefusedPerWindow
	if logged {
		s.audit.refused++
	} else {
		s.audit.dropped++
	}
	s.audit.mu.Unlock()
	if logged {
		s.logf("audit refused %s %d token=%s", endpoint(path), status, kind)
	}
}

// endpoint names a request's path in the log: one of the daemon's own, or "other", so that a caller cannot write
// what it likes into the log through the path.
func endpoint(path string) string {
	switch path {
	case "/mcp", "/v1/hook", "/v1/reload", "/v1/release", "/v1/status", "/v1/watch", "/v1/tail", "/v1/notices", "/v1/reviews":
		return path
	}
	return "other"
}

// flushAudit logs the window's summary and starts the next one, once the window is an hour old or when the daemon
// stops (force): a line per machine token used, in name order, and the refused requests not logged one by one.
func (s *server) flushAudit(now time.Time, force bool) {
	s.audit.mu.Lock()
	if !force && now.Sub(s.audit.from) < auditEvery {
		s.audit.mu.Unlock()
		return
	}
	used, dropped := s.audit.used, s.audit.dropped
	s.audit.from, s.audit.used, s.audit.refused, s.audit.dropped = now, map[string]int{}, 0, 0
	s.audit.mu.Unlock()
	machines := make([]string, 0, len(used))
	for name := range used {
		machines = append(machines, name)
	}
	sort.Strings(machines)
	for _, name := range machines {
		s.logf("audit used machine:%s %d requests", name, used[name])
	}
	if dropped > 0 {
		s.logf("audit refused %d more requests, not logged one by one", dropped)
	}
}
