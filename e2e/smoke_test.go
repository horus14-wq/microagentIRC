//go:build smoke

package e2e

import (
	"bytes"
	"context"
	"fmt"
	"math/rand/v2"
	"os"
	"os/exec"
	"runtime"
	"strings"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/config"
	"github.com/horus14-wq/microagentIRC/internal/doctor"
	"github.com/horus14-wq/microagentIRC/internal/install"
)

// smokeTimeout bounds one CLI run: one short prompt with three tool calls.
const smokeTimeout = 4 * time.Minute

// TestSmokeEachInstalledCLI runs every supported CLI that mairc is installed for, once, headless, against the
// daemon this machine runs: the model takes a smoke name, sends one private message to a peer this test holds, and
// reads its chat. The peer must receive the message. It spends the user's tokens (one short prompt per CLI), so it
// runs only with `-tags smoke` (scripts/smoke-cli.sh). It uses the CLIs' own logins and mairc entries as they are:
// a scratch home has no login, and installing into the real one would repoint its entries at this test's binary.
// The smoke names only send private messages to each other, never to the room. MAIRC_SMOKE_ONLY=a,b limits the run.
func TestSmokeEachInstalledCLI(t *testing.T) {
	paths, err := config.ResolvePaths(os.Getenv)
	if err != nil {
		t.Fatal(err)
	}
	home, err := os.UserHomeDir()
	if err != nil {
		t.Fatal(err)
	}
	cwd, err := os.Getwd()
	if err != nil {
		t.Fatal(err)
	}
	settings, err := config.Load(paths.Config)
	if err != nil {
		t.Fatal(err)
	}
	w := &world{t: t, home: paths.Home, base: config.BaseURL(settings)}
	if !w.healthy() {
		t.Fatalf("no daemon answers at %s: start one with `mairc daemon`", w.base)
	}
	var only []string
	if list := os.Getenv("MAIRC_SMOKE_ONLY"); list != "" {
		only = strings.Split(list, ",")
	}
	nonce := rand.IntN(900) + 100 // #nosec G404 -- keeps names of repeated runs apart, not a secret
	peer := w.newAgent(fmt.Sprintf("smoke-peer-seat-%d", nonce))
	peerName := fmt.Sprintf("smoke-peer-%d", nonce)
	peer.ok("irc_name", map[string]any{"name": peerName})

	statuses := install.Statuses(install.Options{
		Scope: "user", Home: home, Project: cwd, LookPath: exec.LookPath, Only: only, GOOS: runtime.GOOS,
	})
	for _, s := range statuses {
		t.Run(s.Name, func(t *testing.T) {
			if !s.Detected || s.Binary == "" {
				t.Skipf("SKIPPED %s: not installed on this machine", s.Name)
			}
			if !s.MCPPresent {
				t.Skipf("SKIPPED %s: mairc is not installed for it (run `mairc install --only %s`)", s.Name, s.Name)
			}
			name := fmt.Sprintf("smoke-%s-%d", s.Name, nonce)
			text := fmt.Sprintf("smoke %s %d", s.Name, nonce)
			prompt := fmt.Sprintf("Use only the mairc MCP tools, each once, in this order: irc_name with name %q; "+
				"irc_send with to %q and text %q; irc_read. Then stop. Do not read or edit any file.", name, peerName, text)
			args, ok := doctor.LiveCommand(s.Name, prompt)
			if !ok {
				t.Skipf("SKIPPED %s %s (%s): no headless command recorded (doctor.LiveCommand)",
					s.Name, version(s.Binary), delivery(s))
			}
			start := time.Now()
			out, runErr := runHeadless(t, args)
			seconds := time.Since(start).Seconds()
			got := peer.ok("irc_read", nil)
			passed := strings.Contains(got, text)
			t.Logf("RESULT | %s | %s | %s | %s | %.0f s |", s.Name, version(s.Binary), delivery(s), verdict(passed), seconds)
			if !passed {
				t.Errorf("the peer did not receive %q (run error: %v); the peer read:\n%s\nthe CLI printed (last 2 KB):\n%s",
					text, runErr, got, tail(out, 2048))
			}
		})
	}
}

// runHeadless runs one CLI command in an empty folder of its own, with the environment of this test minus anything
// that would tie the run to the session the test itself runs in (its seat, its agent session, its tmux pane).
func runHeadless(t *testing.T, args []string) (string, error) {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), smokeTimeout)
	defer cancel()
	cmd := exec.CommandContext(ctx, args[0], args[1:]...) // #nosec G204 -- a fixed command per CLI (doctor.LiveCommand)
	cmd.Dir = t.TempDir()
	cmd.Stdin = strings.NewReader("")
	for _, kv := range os.Environ() {
		key, _, _ := strings.Cut(kv, "=")
		if strings.HasPrefix(key, "MAIRC_") || strings.HasPrefix(key, "TMUX") || strings.HasSuffix(key, "_SESSION_ID") ||
			key == "CLAUDECODE" || strings.HasPrefix(key, "CLAUDE_CODE_") {
			continue
		}
		cmd.Env = append(cmd.Env, kv)
	}
	var out bytes.Buffer
	cmd.Stdout, cmd.Stderr = &out, &out
	err := cmd.Run()
	return out.String(), err
}

// version is the first line the CLI prints for --version, or "?" when it prints nothing.
func version(binary string) string {
	out, err := exec.CommandContext(context.Background(), binary, "--version").Output() // #nosec G204 -- a CLI found on PATH
	if line, _, _ := strings.Cut(strings.TrimSpace(string(out)), "\n"); err == nil && line != "" {
		return line
	}
	return "?"
}

// delivery is how chat reaches the CLI's model without irc_read: its hook (or plugin), the daemon's bridge, the
// fallback note, or nothing.
func delivery(s install.Status) string {
	switch {
	case s.HookPresent:
		return "hook"
	case s.Bridge != "":
		return "bridge"
	case s.FallbackPresent:
		return "fallback"
	}
	return "MCP only"
}

func verdict(passed bool) string {
	if passed {
		return "pass"
	}
	return "fail"
}

func tail(s string, n int) string {
	if len(s) > n {
		return s[len(s)-n:]
	}
	return s
}
