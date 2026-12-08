package daemon

import (
	"fmt"
	"net/http"
	"os"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/config"
)

// auditLog makes the fixture's daemon log formatted lines, and returns them so far on each call.
func auditLog(f *fixture) func() []string {
	var mu sync.Mutex
	var lines []string
	f.srv.logf = func(format string, args ...any) {
		mu.Lock()
		lines = append(lines, fmt.Sprintf(format, args...))
		mu.Unlock()
	}
	return func() []string {
		mu.Lock()
		defer mu.Unlock()
		return slices.Clone(lines)
	}
}

// mairc-5hs: a refused request writes one audit line naming the endpoint, the status and the kind of token, and
// nothing secret; the requests made with a machine token are summed once an hour, the hub's not at all.
func TestAuditLines(t *testing.T) {
	f, pc2 := machineFixture(t)
	logs := auditLog(f)
	for _, tc := range []struct {
		name, token, path string
		headers           map[string]string
		body              string
		want              int
	}{
		{"no token", "", "/v1/status", map[string]string{"Authorization": ""}, "", http.StatusUnauthorized},
		{"an unknown token", strings.Repeat("cd", 32), "/mcp", nil, initializeBody, http.StatusUnauthorized},
		{"a path of the caller's own", "", "/v1/x%0Ainjected", map[string]string{"Authorization": ""}, "", http.StatusUnauthorized},
		{"a browser", testToken, "/mcp", map[string]string{"Origin": "https://example.com"}, initializeBody, http.StatusForbidden},
		{"a machine reloading", pc2, "/v1/reload", nil, "", http.StatusForbidden},
		{"a machine for another's seat", pc2, "/mcp", map[string]string{headerSeat: "@pc1/tmux:%1"}, initializeBody, http.StatusForbidden},
		{"a machine naming an agent in its hook", pc2, "/v1/hook", nil, `{"seat":"@pc2/tmux:%1","name":"fox"}`, http.StatusForbidden},
	} {
		if rec := as(f.srv, tc.token, http.MethodPost, tc.path, tc.headers, tc.body); rec.Code != tc.want {
			t.Errorf("%s: %d, want %d", tc.name, rec.Code, tc.want)
		}
	}
	want := []string{
		"audit refused /v1/status 401 token=none",
		"audit refused /mcp 401 token=unknown",
		"audit refused other 401 token=none",
		"audit refused /mcp 403 token=hub",
		"audit refused /v1/reload 403 token=machine:pc2",
		"audit refused /mcp 403 token=machine:pc2",
		"audit refused /v1/hook 403 token=machine:pc2",
	}
	if got := logs(); !slices.Equal(got, want) {
		t.Fatalf("audit lines:\n%s\nwant:\n%s", strings.Join(got, "\n"), strings.Join(want, "\n"))
	}

	// Accepted requests: the machine's are counted (with the three refused above), the hub's are not.
	_, spoke := attachAs(f, pc2, "@pc2/tmux:%1")
	callAs(f, pc2, spoke, "irc_who", `{}`)
	_, hub := attachAs(f, testToken, "@pc1/tmux:%1")
	callAs(f, testToken, hub, "irc_who", `{}`)
	f.clock.add(59 * time.Minute)
	f.srv.flushAudit(f.clock.Now(), false)
	if got := logs(); len(got) != len(want) {
		t.Fatalf("a summary before the hour: %q", got[len(want):])
	}
	f.clock.add(time.Minute)
	f.srv.flushAudit(f.clock.Now(), false)
	f.clock.add(2 * time.Hour) // an hour without a request writes nothing
	f.srv.flushAudit(f.clock.Now(), false)
	got := logs()
	if summary := got[len(want):]; !slices.Equal(summary, []string{"audit used machine:pc2 5 requests"}) {
		t.Fatalf("summary: %q", summary)
	}
	for _, line := range got {
		if strings.Contains(line, pc2) || strings.Contains(line, testToken) || strings.Contains(line, config.HashToken(pc2)) {
			t.Fatalf("a secret in the log: %q", line)
		}
	}

	// A flood of refused requests is logged one by one only up to the window's allowance, then counted.
	before := len(got)
	for range auditRefusedPerWindow + 10 {
		as(f.srv, "", http.MethodGet, "/v1/status", map[string]string{"Authorization": ""}, "")
	}
	if n := len(logs()) - before; n != auditRefusedPerWindow {
		t.Fatalf("refused lines in a flood: %d, want %d", n, auditRefusedPerWindow)
	}
	f.srv.flushAudit(f.clock.Now(), true) // as when the daemon stops
	if got := logs(); got[len(got)-1] != "audit refused 10 more requests, not logged one by one" {
		t.Fatalf("after the flood: %q", got[len(got)-1])
	}
}

// mairc-5hs: a machine token's use is recorded in machines-used.json at most once an hour, with the token's hash
// so that a token made again for the machine starts unused; the hub's own use is not recorded.
func TestMachineTokenLastUse(t *testing.T) {
	f, pc2 := machineFixture(t)
	path := config.UsedPath(f.paths.Token)
	f.srv.recordUse(path)
	read := func() map[string]config.Use {
		t.Helper()
		used, err := config.LoadUsed(path)
		if err != nil {
			t.Fatal(err)
		}
		return used
	}
	start := f.clock.Now().UTC().Format(time.RFC3339)
	if rec := as(f.srv, testToken, http.MethodGet, "/v1/status", nil, ""); rec.Code != http.StatusOK {
		t.Fatal(rec.Code)
	}
	if _, err := os.Stat(path); !os.IsNotExist(err) {
		t.Fatalf("the hub's own request wrote the file: %v", err)
	}
	for _, tc := range []struct {
		name  string
		after time.Duration
		want  string
	}{
		{"the first use", 0, start},
		{"half an hour later: not written", 30 * time.Minute, start},
		{"an hour after the recorded use", 30 * time.Minute, f.clock.Now().Add(time.Hour).UTC().Format(time.RFC3339)},
	} {
		f.clock.add(tc.after)
		if rec := as(f.srv, pc2, http.MethodGet, "/v1/status", nil, ""); rec.Code != http.StatusOK {
			t.Fatal(rec.Code)
		}
		if got := read()["pc2"]; got.At != tc.want || got.SHA256 != config.HashToken(pc2) {
			t.Errorf("%s: %+v, want at %s", tc.name, got, tc.want)
		}
	}
	raw, _ := os.ReadFile(path) // #nosec G304 -- a file the daemon under test wrote in t.TempDir
	if strings.Contains(string(raw), pc2) {
		t.Fatalf("the token itself is in the file:\n%s", raw)
	}

	// A token made again for the machine is recorded at once, whatever the old one's record says.
	again := strings.Repeat("ef", 32)
	f.srv.setTokens(tokens{hub: testToken, machines: map[string]string{config.HashToken(again): "pc2"}})
	f.clock.add(time.Minute)
	as(f.srv, again, http.MethodGet, "/v1/status", nil, "")
	if got := read()["pc2"]; got.SHA256 != config.HashToken(again) {
		t.Errorf("the new token's use: %+v", got)
	}
	// A daemon that starts again goes on from the file.
	f.srv.recordUse(path)
	f.clock.add(time.Minute)
	as(f.srv, again, http.MethodGet, "/v1/status", nil, "")
	if got := read()["pc2"]; got.At != f.clock.Now().Add(-time.Minute).UTC().Format(time.RFC3339) {
		t.Errorf("after a restart the record was written again within the hour: %+v", got)
	}
}
