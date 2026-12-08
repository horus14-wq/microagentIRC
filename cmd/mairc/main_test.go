package main

import (
	"bufio"
	"bytes"
	"context"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/config"
	"github.com/horus14-wq/microagentIRC/internal/identity"
)

const testToken = "test-token-0123"

// envOf turns a map into a getenv function; nothing reads the real environment.
func envOf(m map[string]string) func(string) string {
	return func(k string) string { return m[k] }
}

// home makes a MAIRC_HOME whose config points at listen, with a token file when withToken is set.
func home(t *testing.T, listen string, withToken bool) string {
	t.Helper()
	dir := t.TempDir()
	if listen != "" {
		if err := os.WriteFile(filepath.Join(dir, "config.json"), []byte(`{"listen":"`+listen+`"}`), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	if withToken {
		if err := os.WriteFile(filepath.Join(dir, "token"), []byte(testToken+"\n"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	return dir
}

// refused returns a loopback address nothing listens on.
func refused(t *testing.T) string {
	t.Helper()
	ln, err := (&net.ListenConfig{}).Listen(t.Context(), "tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	addr := ln.Addr().String()
	_ = ln.Close()
	return addr
}

// fakeDaemon serves the daemon endpoints the command uses and records who asked.
type fakeDaemon struct {
	mu      sync.Mutex
	calls   []string
	auth    []string
	reload  int    // status for /v1/reload
	release int    // status for /v1/release
	status  string // body for /v1/status
	hook    string // body for /v1/hook (200), or "" for 204
	mcpBody string // body for /mcp (200)
	tail    int    // status for /v1/tail; 200 sends tailBody, then holds the stream open if hold is set
	// tailBody is what /v1/tail sends before it ends (or holds); tailQuery is the query it was asked with.
	tailBody, tailQuery string
	hold                bool
	statusQuery         string // the query /v1/status was last asked with
}

func (f *fakeDaemon) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	f.mu.Lock()
	f.calls = append(f.calls, r.Method+" "+r.URL.Path)
	f.auth = append(f.auth, r.Header.Get("Authorization"))
	f.mu.Unlock()
	_, _ = io.Copy(io.Discard, r.Body)
	switch r.URL.Path {
	case "/healthz":
		_, _ = io.WriteString(w, "ok")
	case "/v1/reload":
		w.WriteHeader(f.reload)
	case "/v1/release":
		w.WriteHeader(f.release)
	case "/v1/tail":
		f.mu.Lock()
		f.tailQuery = r.URL.RawQuery
		f.mu.Unlock()
		w.WriteHeader(f.tail)
		_, _ = io.WriteString(w, f.tailBody)
		if f.hold {
			_ = http.NewResponseController(w).Flush()
			<-r.Context().Done()
		}
	case "/v1/status":
		f.mu.Lock()
		f.statusQuery = r.URL.RawQuery
		f.mu.Unlock()
		w.Header().Set("Content-Type", "application/json")
		_, _ = io.WriteString(w, f.status)
	case "/v1/hook":
		if f.hook == "" {
			w.WriteHeader(http.StatusNoContent)
			return
		}
		w.Header().Set("Content-Type", "text/plain")
		_, _ = io.WriteString(w, f.hook)
	case "/mcp":
		w.Header().Set("Content-Type", "application/json")
		w.Header().Set("Mcp-Session-Id", "s-1")
		_, _ = io.WriteString(w, f.mcpBody)
	default:
		w.WriteHeader(http.StatusNotFound)
	}
}

func (f *fakeDaemon) seen(call string) bool {
	f.mu.Lock()
	defer f.mu.Unlock()
	for i, c := range f.calls {
		if c == call && f.auth[i] == "Bearer "+testToken {
			return true
		}
	}
	return false
}

func startFake(t *testing.T, f *fakeDaemon) string {
	t.Helper()
	srv := httptest.NewServer(f)
	t.Cleanup(srv.Close)
	return strings.TrimPrefix(srv.URL, "http://")
}

func runWith(args []string, env map[string]string, stdin io.Reader) (int, string, string) {
	var out, errOut bytes.Buffer
	code := run(args, envOf(env), stdin, &out, &errOut)
	return code, out.String(), errOut.String()
}

// mairc-kpq: `mairc token add` takes --read-only or --send-to, `mairc token mode` changes the mode, and `mairc
// token list` shows it. No daemon runs here, so each change says when it takes effect.
func TestTokenModes(t *testing.T) {
	env := map[string]string{"MAIRC_HOME": t.TempDir()}
	const later = "no daemon is running: the change takes effect when one starts\n"
	const badRoom = "bad name: use letters, 0-9, _ or -, 2-24 chars, letter first: room"
	add := func(args ...string) (int, []string, string) {
		code, out, errOut := runWith(append([]string{"token", "add"}, args...), env, nil)
		return code, strings.Split(out, "\n"), errOut
	}
	if code, out, errOut := add("pc2", "--read-only"); code != 0 || len(out) != 6 || out[3] != "mode: read" || errOut != "" {
		t.Fatalf("add --read-only: %d %q %q", code, out, errOut)
	}
	if code, out, _ := add("pc3", "--send-to", "fox,bee"); code != 0 || out[3] != "mode: send-to fox,bee" {
		t.Fatalf("add --send-to: %d %q", code, out)
	}
	if code, out, _ := add("pc4"); code != 0 || len(out) != 5 || strings.HasPrefix(out[3], "mode:") {
		t.Fatalf("add without a mode: %d %q", code, out)
	}
	cases := []struct {
		name           string
		args           []string
		code           int
		stdout, stderr string
	}{
		{"mode read", []string{"mode", "pc4", "read"}, 0, "machine pc4, mode: read\n" + later, ""},
		{"mode send-to", []string{"mode", "pc2", "send-to", "fox"}, 0, "machine pc2, mode: send-to fox\n" + later, ""},
		{"mode full", []string{"mode", "pc3", "full"}, 0, "machine pc3, mode: full\n" + later, ""},
		{"mode of a machine without a token", []string{"mode", "pc9", "read"}, 1, "", "mairc token: no token for machine pc9\n"},
		{"an unknown mode", []string{"mode", "pc2", "write"}, 1, "", "mairc token: mode: full, read or send-to <names>\n"},
		{"send-to without names", []string{"mode", "pc2", "send-to"}, 2, "", subcommandUsage + "\n"},
		{"a bad name", []string{"mode", "pc2", "send-to", "fox,room"}, 1, "", "mairc token: " + badRoom + "\n"},
		{"add with an unknown flag", []string{"add", "pc5", "--quiet"}, 2, "", subcommandUsage + "\n"},
		{"add --send-to without names", []string{"add", "pc5", "--send-to"}, 2, "", subcommandUsage + "\n"},
	}
	for _, c := range cases {
		code, out, errOut := runWith(append([]string{"token"}, c.args...), env, nil)
		if code != c.code || out != c.stdout || errOut != c.stderr {
			t.Errorf("%s: %d %q %q, want %d %q %q", c.name, code, out, errOut, c.code, c.stdout, c.stderr)
		}
	}
	_, list, _ := runWith([]string{"token", "list"}, env, nil)
	lines := strings.Split(strings.TrimSuffix(list, "\n"), "\n")
	for i, want := range []string{"pc2  since ", "pc3  since ", "pc4  since "} {
		if i >= len(lines) || !strings.HasPrefix(lines[i], want) {
			t.Fatalf("list: %q", list)
		}
	}
	for i, want := range []string{"  mode: send-to fox  never used", "  mode: full  never used", "  mode: read  never used"} {
		if !strings.HasSuffix(lines[i], want) {
			t.Errorf("list line %d: %q, want it to end %q", i, lines[i], want)
		}
	}
}

// mairc-5hs: `mairc token list` shows each machine token's last use as the daemon recorded it, and a use recorded
// for an earlier token of the same machine as never.
func TestTokenListLastUse(t *testing.T) {
	home := t.TempDir()
	env := map[string]string{"MAIRC_HOME": home}
	for _, name := range []string{"pc2", "pc3", "pc4", "pc5"} {
		if code, out, errOut := runWith([]string{"token", "add", name}, env, nil); code != 0 {
			t.Fatalf("add %s: %d %q %q", name, code, out, errOut)
		}
	}
	token := filepath.Join(home, "token")
	listed, err := config.LoadMachines(config.MachinesPath(token))
	if err != nil {
		t.Fatal(err)
	}
	ago := func(d time.Duration) string { return time.Now().Add(-d).UTC().Format(time.RFC3339) }
	err = config.SaveUsed(config.UsedPath(token), map[string]config.Use{
		"pc2": {SHA256: listed["pc2"].SHA256, At: ago(3*time.Minute + 10*time.Second)},
		"pc3": {SHA256: listed["pc3"].SHA256, At: ago(5*time.Hour + time.Minute)},
		"pc4": {SHA256: listed["pc4"].SHA256, At: ago(50 * time.Hour)},
		"pc5": {SHA256: strings.Repeat("0", 64), At: ago(time.Minute)},
	})
	if err != nil {
		t.Fatal(err)
	}
	_, list, _ := runWith([]string{"token", "list"}, env, nil)
	lines := strings.Split(strings.TrimSuffix(list, "\n"), "\n")
	want := []string{"  last used 3m ago", "  last used 5h ago", "  last used 2d ago", "  never used"}
	if len(lines) != len(want) {
		t.Fatalf("list:\n%s", list)
	}
	for i := range want {
		if !strings.HasSuffix(lines[i], "mode: full"+want[i]) {
			t.Errorf("list line %d: %q, want it to end %q", i, lines[i], "mode: full"+want[i])
		}
	}
}

func TestUsageAndExitCodes(t *testing.T) {
	env := map[string]string{"MAIRC_HOME": t.TempDir()}
	cases := []struct {
		name           string
		args           []string
		code           int
		stdout, stderr string
	}{
		{"no argument", nil, 2, "", usageLine + "\n"},
		{"unknown command", []string{"chat"}, 2, "", usageLine + "\n"},
		{"version", []string{"version"}, 0, version + "\n", ""},
		{"version with an argument", []string{"version", "x"}, 2, "", "usage: mairc version\n"},
		{"daemon with a flag", []string{"daemon", "--fast"}, 2, "", "usage: mairc daemon\n"},
		{"stdio with an argument", []string{"stdio", "x"}, 2, "", "usage: mairc stdio\n"},
		{"status with a flag", []string{"status", "-v"}, 2, "", "usage: mairc status\n"},
		// mairc-x2y: the install usage line names the new flags (it replaces the cli bead's line).
		{"install with an unknown flag", []string{"install", "--global"}, 2, "", installUsage + "\n"},
		{"install with an argument", []string{"install", "now"}, 2, "", installUsage + "\n"},
		{"install --user and --project together", []string{"install", "--user", "--project"}, 2, "", installUsage + "\n"},
		{"hook with a bad flag", []string{"hook", "--bogus"}, 0, "", ""},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			code, out, errOut := runWith(tc.args, env, nil)
			if code != tc.code || out != tc.stdout || errOut != tc.stderr {
				t.Fatalf("run(%q) = %d, stdout %q, stderr %q; want %d, %q, %q",
					tc.args, code, out, errOut, tc.code, tc.stdout, tc.stderr)
			}
		})
	}
}

// An unknown --only name stops before any file is read (it changes nothing in the real home).
func TestInstallOnlyRejectsAnUnknownCLI(t *testing.T) {
	code, out, _ := runWith([]string{"install", "--only", "claude,vim", "--yes"}, map[string]string{}, nil)
	if code != 2 || !strings.HasPrefix(out, "usage: unknown CLI vim (supported: ") {
		t.Fatalf("install --only claude,vim = %d, stdout %q", code, out)
	}
}

// mairc-dhe: doctor takes install's --only list; an unknown name is the same usage error, before anything is checked.
func TestDoctorOnlyRejectsAnUnknownCLI(t *testing.T) {
	code, _, errOut := runWith([]string{"doctor", "--only", "claude,vim"}, map[string]string{}, nil)
	if code != 2 || !strings.HasPrefix(errOut, "usage: unknown CLI vim (supported: ") {
		t.Fatalf("doctor --only claude,vim = %d, stderr %q", code, errOut)
	}
}

// The yes/no question: only y or yes proceeds; anything else, end of input included, is no.
func TestAskAcceptsOnlyYes(t *testing.T) {
	for _, tc := range []struct {
		in   string
		want bool
	}{{"y\n", true}, {"YES\n", true}, {"n\n", false}, {"\n", false}, {"", false}, {"yep\n", false}} {
		var out bytes.Buffer
		if got := ask(strings.NewReader(tc.in), &out, []string{"/h/.claude.json"}); got != tc.want {
			t.Fatalf("ask(%q) = %v", tc.in, got)
		}
		if out.String() != "mairc will change:\n  /h/.claude.json\nProceed? [y/N] " {
			t.Fatalf("prompt = %q", out.String())
		}
	}
}

// --print is the one install path a test may take: it changes no file.
func TestInstallPrintWiresTheBinary(t *testing.T) {
	code, out, errOut := runWith([]string{"install", "--print"}, map[string]string{}, nil)
	exe, _ := os.Executable()
	exe, _ = filepath.Abs(exe)
	if code != 0 || errOut != "" || !strings.Contains(out, "MCP (stdio): "+exe+" stdio\n") {
		t.Fatalf("install --print = %d, stderr %q, stdout:\n%s", code, errOut, out)
	}
}

func TestConfigGetWorks(t *testing.T) {
	env := map[string]string{"MAIRC_HOME": home(t, "127.0.0.1:4999", false)}
	code, out, errOut := runWith([]string{"config", "get", "listen"}, env, nil)
	if code != 0 || errOut != "" || out != "127.0.0.1:4999\n" {
		t.Fatalf("config get listen = %d, stdout %q, stderr %q", code, out, errOut)
	}
}

func TestHookIsSilentOnEveryProblem(t *testing.T) {
	cases := []struct {
		name string
		args []string
		env  map[string]string
	}{
		{"no home at all", []string{"hook"}, map[string]string{}},
		{"no token", []string{"hook"}, map[string]string{"MAIRC_HOME": t.TempDir()}},
		{"bad flag", []string{"hook", "--nope"}, map[string]string{"MAIRC_HOME": t.TempDir()}},
		{"unknown client", []string{"hook", "--client", "vim"}, map[string]string{"MAIRC_HOME": t.TempDir()}},
		{"stray argument", []string{"hook", "extra"}, map[string]string{"MAIRC_HOME": t.TempDir()}},
		{"daemon not running", []string{"hook"}, map[string]string{"MAIRC_HOME": home(t, refused(t), true)}},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			code, out, errOut := runWith(tc.args, tc.env, strings.NewReader(`{"hook_event_name":"PostToolUse"}`))
			if code != 0 || out != "" || errOut != "" {
				t.Fatalf("hook = %d, stdout %q, stderr %q; want 0 and nothing", code, out, errOut)
			}
		})
	}
}

func TestHookDeliversThroughTheDaemon(t *testing.T) {
	f := &fakeDaemon{hook: "#main greenfox1: hi"}
	env := map[string]string{"MAIRC_HOME": home(t, startFake(t, f), true), "MAIRC_NAME": "bluecat2"}
	code, out, errOut := runWith([]string{"hook", "--client", "claude", "--event", "SessionStart"}, env, nil)
	if code != 0 || errOut != "" || out != "irc:\n#main greenfox1: hi\n" {
		t.Fatalf("hook = %d, stdout %q, stderr %q", code, out, errOut)
	}
	if !f.seen("POST /v1/hook") {
		t.Fatalf("the hook did not reach the daemon with the token: %v", f.calls)
	}
}

// The Claude Code hook entry run by Grok: on UserPromptSubmit (output discarded by Grok) the daemon is not asked, so
// the message stays unread; on PostToolUse it is delivered as JSON.
func TestHookUnderGrokConsumesOnlyWhatGrokDelivers(t *testing.T) {
	f := &fakeDaemon{hook: "#main greenfox1: hi"}
	env := map[string]string{
		"MAIRC_HOME": home(t, startFake(t, f), true), "MAIRC_NAME": "bluecat2", "GROK_HOOK_EVENT": "UserPromptSubmit",
	}
	code, out, errOut := runWith([]string{"hook", "--client", "claude", "--event", "UserPromptSubmit"}, env, nil)
	if code != 0 || out != "" || errOut != "" || f.seen("POST /v1/hook") {
		t.Fatalf("UserPromptSubmit under Grok = %d, stdout %q, stderr %q, calls %v", code, out, errOut, f.calls)
	}
	env["GROK_HOOK_EVENT"] = "PostToolUse"
	code, out, _ = runWith([]string{"hook", "--client", "claude", "--event", "PostToolUse"}, env, nil)
	if code != 0 || !strings.Contains(out, `"additionalContext":"irc:\n#main greenfox1: hi"`) {
		t.Fatalf("PostToolUse under Grok = %d, stdout %q", code, out)
	}
}

func TestConfigSetReloadsTheDaemon(t *testing.T) {
	f := &fakeDaemon{reload: http.StatusNoContent}
	env := map[string]string{"MAIRC_HOME": home(t, startFake(t, f), true)}
	code, _, errOut := runWith([]string{"config", "set", "hook_timeout_ms", "400"}, env, nil)
	if code != 0 || errOut != "" || !f.seen("POST /v1/reload") {
		t.Fatalf("config set = %d, stderr %q, calls %v", code, errOut, f.calls)
	}
}

func TestConfigSetReportsADaemonThatIsDown(t *testing.T) {
	env := map[string]string{"MAIRC_HOME": home(t, refused(t), true)}
	code, _, errOut := runWith([]string{"config", "set", "hook_timeout_ms", "400"}, env, nil)
	if code != 0 || errOut != "saved; daemon not reloaded: daemon not running\n" {
		t.Fatalf("config set = %d, stderr %q", code, errOut)
	}
}

// mairc-c49: each answer of POST /v1/release has its line and exit code.
func TestRelease(t *testing.T) {
	cases := []struct {
		name           string
		args           []string
		status         int // 0: no daemon
		code           int
		stdout, stderr string
	}{
		{"released", []string{"release", "bob"}, http.StatusNoContent, 0, "released bob\n", ""},
		{"unknown", []string{"release", "bob"}, http.StatusNotFound, 1, "", "unknown: bob\n"},
		{"live holder", []string{"release", "bob"}, http.StatusConflict, 1, "", "name in use\n"},
		{"machine token", []string{"release", "bob"}, http.StatusForbidden, 1, "", "hub only\n"},
		{"no daemon", []string{"release", "bob"}, 0, 1, "", "mairc daemon unavailable\n"},
		{"no name", []string{"release"}, http.StatusNoContent, 2, "", "usage: mairc release <name>\n"},
		{"two names", []string{"release", "a", "b"}, http.StatusNoContent, 2, "", "usage: mairc release <name>\n"},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			f := &fakeDaemon{release: c.status}
			addr := refused(t)
			if c.status != 0 {
				addr = startFake(t, f)
			}
			code, out, errOut := runWith(c.args, map[string]string{"MAIRC_HOME": home(t, addr, true)}, nil)
			if code != c.code || out != c.stdout || errOut != c.stderr {
				t.Fatalf("= %d, stdout %q, stderr %q", code, out, errOut)
			}
			if c.code != 2 && c.status != 0 && !f.seen("POST /v1/release") {
				t.Fatalf("calls %v", f.calls)
			}
		})
	}
}

// mairc-un9: mairc tail prints each room line as "15:04 sender: text" in local time, asks with --since in
// milliseconds, and has a line and exit code for each way it ends.
func TestTail(t *testing.T) {
	at := time.Date(2026, 12, 8, 12, 5, 0, 0, time.UTC).UnixMilli()
	hhmm := time.UnixMilli(at).Format("15:04")
	body := `{"id":7,"at_ms":` + strconv.FormatInt(at, 10) + `,"sender":"bob","body":"yes, moved"}` + "\n" +
		`not json` + "\n" +
		`{"id":8,"at_ms":` + strconv.FormatInt(at, 10) + `,"sender":"greenfox1","body":"thanks"}` + "\n" +
		// mairc-dem: a line from another machine names it; one from this machine does not.
		`{"id":9,"at_ms":` + strconv.FormatInt(at, 10) + `,"sender":"owl","machine":"spoke1x","body":"far"}` + "\n" +
		`{"id":10,"at_ms":` + strconv.FormatInt(at, 10) + `,"sender":"hen","machine":"` +
		identity.HostName(os.Hostname) + `","body":"near"}` + "\n" +
		// mairc-ai1: a line of a room other than #all names it, as the hook does, unless that room is tailed.
		`{"id":11,"at_ms":` + strconv.FormatInt(at, 10) + `,"room":"all","sender":"bob","body":"to all"}` + "\n" +
		`{"id":12,"at_ms":` + strconv.FormatInt(at, 10) + `,"room":"team","sender":"owl","machine":"spoke1x","body":"to team"}` + "\n"
	printed := hhmm + " bob: yes, moved\n" + hhmm + " greenfox1: thanks\n" + hhmm + " owl@spoke1x: far\n" +
		hhmm + " hen: near\n" + hhmm + " bob: to all\n" + hhmm + " #team owl@spoke1x: to team\n"
	inTeam := hhmm + " bob: yes, moved\n" + hhmm + " greenfox1: thanks\n" + hhmm + " owl@spoke1x: far\n" +
		hhmm + " hen: near\n" + hhmm + " bob: to all\n" + hhmm + " owl@spoke1x: to team\n"
	cases := []struct {
		name           string
		args           []string
		status         int // 0: no daemon
		code           int
		query          string
		stdout, stderr string
	}{
		{"lines, then the daemon stops", []string{"tail"}, http.StatusOK, 1, "", printed, "mairc daemon stopped\n"},
		{"since", []string{"tail", "--since", "1h"}, http.StatusOK, 1, "since_ms=3600000", "", "mairc daemon stopped\n"},
		{"room", []string{"tail", "--room", "#Team"}, http.StatusOK, 1, "room=team", inTeam, "mairc daemon stopped\n"},
		{"since and room", []string{"tail", "--room", "#all", "--since", "1m"}, http.StatusOK, 1, "room=all&since_ms=60000", "", "mairc daemon stopped\n"},
		{"bad room", []string{"tail", "--room", "team"}, http.StatusOK, 2, "", "", tailUsage + "\n"},
		{"machine token", []string{"tail"}, http.StatusForbidden, 1, "", "", "hub only\n"},
		{"other answer", []string{"tail"}, http.StatusNotFound, 1, "", "", "daemon answered 404\n"},
		{"no daemon", []string{"tail"}, 0, 1, "", "", "mairc daemon unavailable\n"},
		{"argument", []string{"tail", "room"}, http.StatusOK, 2, "", "", tailUsage + "\n"},
		{"bad since", []string{"tail", "--since", "soon"}, http.StatusOK, 2, "", "", tailUsage + "\n"},
		{"negative since", []string{"tail", "--since", "-1m"}, http.StatusOK, 2, "", "", tailUsage + "\n"},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			f := &fakeDaemon{tail: c.status}
			if c.stdout != "" {
				f.tailBody = body
			}
			addr := refused(t)
			if c.status != 0 {
				addr = startFake(t, f)
			}
			code, out, errOut := runWith(c.args, map[string]string{"MAIRC_HOME": home(t, addr, true)}, nil)
			if code != c.code || out != c.stdout || errOut != c.stderr {
				t.Fatalf("= %d, stdout %q, stderr %q", code, out, errOut)
			}
			f.mu.Lock()
			query := f.tailQuery
			f.mu.Unlock()
			if c.code != 2 && c.status != 0 && (!f.seen("GET /v1/tail") || query != c.query) {
				t.Fatalf("query %q", query)
			}
		})
	}
}

// lineSignal is a writer that reports its first write, so a test can stop a command once it printed something.
type lineSignal struct {
	bytes.Buffer
	first chan struct{}
}

func (l *lineSignal) Write(p []byte) (int, error) {
	n, err := l.Buffer.Write(p)
	if l.Len() == n {
		close(l.first)
	}
	return n, err
}

// Ctrl+C ends mairc tail with exit 0 and nothing on stderr, while the daemon still holds the stream open.
func TestTailInterrupted(t *testing.T) {
	f := &fakeDaemon{tail: http.StatusOK, hold: true, tailBody: `{"id":1,"at_ms":0,"sender":"bob","body":"hi"}` + "\n"}
	env := envOf(map[string]string{"MAIRC_HOME": home(t, startFake(t, f), true)})
	ctx, cancel := context.WithCancel(t.Context())
	out := &lineSignal{first: make(chan struct{})}
	var errOut bytes.Buffer
	done := make(chan int)
	go func() { done <- runTail(ctx, nil, env, out, &errOut) }()
	<-out.first
	cancel()
	if code := <-done; code != 0 || errOut.Len() != 0 || !strings.HasSuffix(out.String(), " bob: hi\n") {
		t.Fatalf("= %d, stdout %q, stderr %q", code, out.String(), errOut.String())
	}
}

func TestStatus(t *testing.T) {
	f := &fakeDaemon{status: `{"version":"0.1.0","uptime_s":3725,"agents":2,"sessions":3}`}
	running := map[string]string{"MAIRC_HOME": home(t, startFake(t, f), true)}
	cases := []struct {
		name string
		env  map[string]string
		code int
		out  string
	}{
		{"running", running, 0, "running 0.1.0, 2 agents, 3 sessions, up 1h2m5s\n"},
		{"no daemon", map[string]string{"MAIRC_HOME": home(t, refused(t), true)}, 1, "not running\n"},
		{"never started (no token)", map[string]string{"MAIRC_HOME": t.TempDir()}, 1, "not running\n"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			code, out, errOut := runWith([]string{"status"}, tc.env, nil)
			if code != tc.code || out != tc.out || errOut != "" {
				t.Fatalf("status = %d, stdout %q, stderr %q", code, out, errOut)
			}
		})
	}
}

func TestStdioForwardsOneRequestEndToEnd(t *testing.T) {
	response := `{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}`
	f := &fakeDaemon{mcpBody: response}
	env := map[string]string{"MAIRC_HOME": home(t, startFake(t, f), true)}
	in := strings.NewReader(`{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}` + "\n")
	code, out, errOut := runWith([]string{"stdio"}, env, in)
	if code != 0 || errOut != "" {
		t.Fatalf("stdio = %d, stderr %q", code, errOut)
	}
	lines := strings.Split(strings.TrimSuffix(out, "\n"), "\n")
	if len(lines) != 1 || lines[0] != response {
		t.Fatalf("stdout = %q, want exactly the one response line", out)
	}
	if !f.seen("POST /mcp") {
		t.Fatalf("the request did not reach /mcp with the token: %v", f.calls)
	}
}

// The binary builds without cgo and links no module but this one, modernc.org/sqlite and what sqlite itself needs.
func TestBuildLinksOnlyAllowedModules(t *testing.T) {
	goBin, err := exec.LookPath("go")
	if err != nil {
		t.Fatalf("the go command is not on PATH: %v", err)
	}
	bin := filepath.Join(t.TempDir(), "mairc")
	build := exec.CommandContext(t.Context(), goBin, "build", "-o", bin, ".")
	build.Env = append(os.Environ(), "CGO_ENABLED=0")
	if out, err := build.CombinedOutput(); err != nil {
		t.Fatalf("CGO_ENABLED=0 go build: %v\n%s", err, out)
	}
	info, err := exec.CommandContext(t.Context(), goBin, "version", "-m", bin).Output()
	if err != nil {
		t.Fatalf("go version -m: %v", err)
	}
	graph, err := exec.CommandContext(t.Context(), goBin, "mod", "graph").Output()
	if err != nil {
		t.Fatalf("go mod graph: %v", err)
	}
	allowed := sqliteClosure(string(graph))
	if !allowed["modernc.org/sqlite"] {
		t.Fatalf("modernc.org/sqlite is not in the module graph:\n%s", graph)
	}
	scanner := bufio.NewScanner(bytes.NewReader(info))
	for scanner.Scan() {
		fields := strings.Fields(scanner.Text())
		if len(fields) >= 2 && fields[0] == "dep" && !allowed[fields[1]] {
			t.Errorf("the binary links %s, which is neither this module nor modernc.org/sqlite's", fields[1])
		}
	}
}

// sqliteClosure returns modernc.org/sqlite and every module it requires, transitively, from `go mod graph`.
func sqliteClosure(graph string) map[string]bool {
	edges := map[string][]string{}
	for _, line := range strings.Split(graph, "\n") {
		parts := strings.Fields(line)
		if len(parts) == 2 {
			edges[parts[0]] = append(edges[parts[0]], parts[1])
		}
	}
	path := func(mod string) string { return strings.SplitN(mod, "@", 2)[0] }
	seen := map[string]bool{}
	var queue []string
	for from, tos := range edges {
		for _, to := range tos {
			if path(to) == "modernc.org/sqlite" && !strings.Contains(from, "@") {
				queue = append(queue, to)
			}
		}
	}
	allowed := map[string]bool{}
	for len(queue) > 0 {
		mod := queue[0]
		queue = queue[1:]
		if seen[mod] {
			continue
		}
		seen[mod] = true
		allowed[path(mod)] = true
		queue = append(queue, edges[mod]...)
	}
	return allowed
}

func TestUnstableDir(t *testing.T) {
	// A home outside TMPDIR (TMPDIR may point anywhere). Clean first: macOS's TMPDIR ends in "/", and ".../T/" + "-home"
	// would be inside it.
	home := filepath.Join(filepath.Clean(os.TempDir())+"-home", "tester")
	for _, tc := range []struct {
		path string
		want bool
	}{
		{filepath.Join(os.TempDir(), "mairc"), true},
		{filepath.Join(os.TempDir(), "x", "mairc"), true},
		{filepath.Join(home, "Downloads", "mairc"), true},
		{filepath.Join(home, "Downloads", "dl", "mairc"), true},
		{filepath.Join(home, "go", "bin", "mairc"), false},
		{filepath.Join(home, ".local", "bin", "mairc"), false},
		{filepath.Join(home, "Downloads-mirror", "mairc"), false},
	} {
		if got := unstableDir(tc.path, home); got != tc.want {
			t.Errorf("unstableDir(%q) = %v, want %v", tc.path, got, tc.want)
		}
	}
}

func TestCopyFile(t *testing.T) {
	src := filepath.Join(t.TempDir(), "mairc")
	if err := os.WriteFile(src, []byte("binary-bytes"), 0o600); err != nil {
		t.Fatal(err)
	}
	dst := filepath.Join(t.TempDir(), "new", "dir", "mairc")
	if err := copyFile(src, dst, 0o755); err != nil {
		t.Fatal(err)
	}
	b, err := os.ReadFile(dst) // #nosec G304 -- test file in t.TempDir
	if err != nil {
		t.Fatal(err)
	}
	if string(b) != "binary-bytes" {
		t.Fatalf("copied %q", b)
	}
	info, err := os.Stat(dst)
	if err != nil {
		t.Fatal(err)
	}
	// 0755 where Unix bits exist. Windows has no execute bit (the .exe name makes a file runnable) and Go reports a
	// writable file as 0666.
	want := os.FileMode(0o755)
	if runtime.GOOS == "windows" {
		want = 0o666
	}
	if info.Mode().Perm() != want {
		t.Fatalf("mode %v, want %v", info.Mode().Perm(), want)
	}

	// A second install of the same binary copies nothing: the file is not rewritten (same file identity).
	if err := copyFile(src, dst, 0o755); err != nil {
		t.Fatal(err)
	}
	again, err := os.Stat(dst)
	if err != nil || !os.SameFile(info, again) {
		t.Fatalf("an identical binary was copied again (%v)", err)
	}
	// A different binary replaces the name and leaves the old file alone, so a process still running the old one
	// is not written into ("text file busy" before this). A handle opened before the copy still reads the old bytes.
	old, err := os.Open(dst) // #nosec G304 -- test file in t.TempDir
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = old.Close() }()
	if err := os.WriteFile(src, []byte("newer-binary"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := copyFile(src, dst, 0o755); err != nil {
		if runtime.GOOS == "windows" {
			t.Skipf("Windows does not rename over an open file: %v", err)
		}
		t.Fatal(err)
	}
	if b, _ := os.ReadFile(dst); string(b) != "newer-binary" { // #nosec G304 -- test file in t.TempDir
		t.Fatalf("after the update the path holds %q", b)
	}
	stillOld := make([]byte, len("binary-bytes"))
	if _, err := old.ReadAt(stillOld, 0); err != nil || string(stillOld) != "binary-bytes" {
		t.Fatalf("the file a running process had open was changed: %q (%v)", stillOld, err)
	}
	if _, err := os.Stat(dst + ".new"); err == nil {
		t.Fatal("the temporary copy was left behind")
	}
}

// mairc-z8t: a full uninstall says that the program file is still there, once, and only when it is.
func TestUninstallSaysTheProgramStays(t *testing.T) {
	dir := t.TempDir()
	stable := filepath.Join(dir, "bin", "mairc")
	var out bytes.Buffer
	binaryStays(stable, &out)
	if out.Len() != 0 {
		t.Fatalf("nothing is there, yet it printed %q", out.String())
	}
	if err := os.MkdirAll(filepath.Dir(stable), 0o750); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(stable, []byte("program"), 0o600); err != nil {
		t.Fatal(err)
	}
	binaryStays(stable, &out)
	want := "the mairc program itself stays at " + stable + ": delete that file to remove mairc completely\n"
	if out.String() != want {
		t.Fatalf("printed %q, want %q", out.String(), want)
	}
	out.Reset()
	binaryStays(filepath.Dir(stable), &out) // a folder is not the program
	if out.Len() != 0 {
		t.Fatalf("a folder printed %q", out.String())
	}
}
