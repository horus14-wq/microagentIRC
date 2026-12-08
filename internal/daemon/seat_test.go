package daemon

import (
	"context"
	"net/http"
	"net/http/httptest"
	"runtime"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
	"github.com/horus14-wq/microagentIRC/internal/identity"
	"github.com/horus14-wq/microagentIRC/internal/mcp"
	"github.com/horus14-wq/microagentIRC/internal/names"
	"github.com/horus14-wq/microagentIRC/internal/tools"
)

// seatSettings: no cooldown between private messages, and no room lines in the way.
func seatSettings() core.Settings {
	s := core.DefaultSettings()
	s.PrivateCooldownS = 0
	s.CheckRoomEvery = 1000
	return s
}

// boundFixture is a fixture whose server stores hook-session bindings in the fixture's database.
func boundFixture(t *testing.T) *fixture {
	t.Helper()
	f := newFixture(t, seatSettings())
	if err := f.srv.useBindings(t.Context(), f.store); err != nil {
		t.Fatal(err)
	}
	return f
}

// join opens a session with the shim headers given and names it.
func join(t *testing.T, f *fixture, name, seat string, pid int, hookSession string) string {
	t.Helper()
	headers := map[string]string{}
	if seat != "" {
		headers[headerSeat] = seat
	}
	if pid != 0 {
		headers[headerPid] = strconv.Itoa(pid)
	}
	if hookSession != "" {
		headers[headerHookSession] = hookSession
	}
	rec := do(f.srv, http.MethodPost, "/mcp", headers, initializeBody)
	if rec.Code != http.StatusOK {
		t.Fatalf("initialize: %d", rec.Code)
	}
	id := rec.Header().Get(headerSession)
	if name != "" {
		if got := call(t, f.srv, id, "irc_name", `{"name":"`+name+`"}`); got != "you are "+name {
			t.Fatalf("irc_name: %q", got)
		}
	}
	return id
}

// pm sends a private message from one session to a name.
func pm(t *testing.T, f *fixture, from, to, text string) {
	t.Helper()
	if got := call(t, f.srv, from, "irc_send", `{"text":"`+text+`","to":"`+to+`"}`); got != "sent" {
		t.Fatalf("irc_send to %s: %q", to, got)
	}
}

// delivered runs one hook request and returns what it delivered ("" for a 204).
func delivered(t *testing.T, f *fixture, body string) string {
	t.Helper()
	rec := hook(f.srv, body)
	switch rec.Code {
	case http.StatusNoContent:
		return ""
	case http.StatusOK:
		return rec.Body.String()
	}
	t.Fatalf("hook %s: %d", body, rec.Code)
	return ""
}

func TestAHookSessionIsLearnedAndThenResolvesByItself(t *testing.T) {
	f := boundFixture(t)
	fox := join(t, f, "fox", "@pc/tmux:%1", 100, "")
	dog := join(t, f, "dog", "@pc/tmux:%2", 200, "")

	// Resolved by process id the first time; the daemon learns the session.
	pm(t, f, dog, "fox", "one")
	if got := delivered(t, f, `{"pids":[100],"seat":"@pc/tmux:%1","session":"sess-fox"}`); got != "pm dog: one" {
		t.Fatalf("by process id: %q", got)
	}
	// From now on the session alone is enough: the seat and the process chain match nothing.
	pm(t, f, dog, "fox", "two")
	if got := delivered(t, f, `{"pids":[999],"seat":"@elsewhere/cwd:/x","session":"sess-fox"}`); got != "pm dog: two" {
		t.Fatalf("by session alone: %q", got)
	}
	// Learned from the seat as well.
	pm(t, f, fox, "dog", "three")
	if got := delivered(t, f, `{"seat":"@pc/tmux:%2","session":"sess-dog"}`); got != "pm fox: three" {
		t.Fatalf("by seat: %q", got)
	}
	pm(t, f, fox, "dog", "four")
	if got := delivered(t, f, `{"session":"sess-dog"}`); got != "pm fox: four" {
		t.Fatalf("dog by session alone: %q", got)
	}
	// A bound session is not re-bound by a process id or a seat that points at someone else: the binding wins.
	pm(t, f, dog, "fox", "five")
	pm(t, f, fox, "dog", "six")
	if got := delivered(t, f, `{"pids":[200],"seat":"@pc/tmux:%2","session":"sess-fox"}`); got != "pm dog: five" {
		t.Fatalf("a bound session keeps its name: %q", got)
	}
	// An invalid session id is ignored, not trusted: resolution falls back to the seat.
	if got := delivered(t, f, `{"seat":"@pc/tmux:%2","session":"bad id"}`); got != "pm fox: six" {
		t.Fatalf("invalid session id: %q", got)
	}

	stored, err := f.store.HookSessions(t.Context())
	if err != nil || len(stored) != 2 || stored["sess-fox"] != "fox" || stored["sess-dog"] != "dog" {
		t.Fatalf("stored bindings: %v (%v)", stored, err)
	}
}

func TestBindingsSurviveARestart(t *testing.T) {
	f := boundFixture(t)
	fox := join(t, f, "fox", "@pc/tmux:%1", 100, "")
	dog := join(t, f, "dog", "@pc/tmux:%2", 200, "")
	if got := delivered(t, f, `{"pids":[100],"seat":"@pc/cwd:/w","session":"sess-fox"}`); got != "" {
		t.Fatalf("nothing is due yet: %q", got)
	}
	pm(t, f, dog, "fox", "after the restart")
	_ = fox

	// A new daemon over the same database: no MCP session exists, so no process id or seat can resolve anything.
	restarted := newServer(f.chat, mcp.New(serverName, "test", tools.All(f.chat)), testToken, "test",
		func() error { return nil }, f.clock, func(string, ...any) {})
	if err := restarted.useBindings(t.Context(), f.store); err != nil {
		t.Fatal(err)
	}
	rec := hook(restarted, `{"pids":[4242],"seat":"@nowhere/cwd:/","session":"sess-fox"}`)
	if rec.Code != http.StatusOK || rec.Body.String() != "pm dog: after the restart" {
		t.Fatalf("after a restart the stored binding resolves the hook: %d %q", rec.Code, rec.Body.String())
	}
	// Without the stored bindings the same request resolves nobody.
	forgetful := newServer(f.chat, mcp.New(serverName, "test", tools.All(f.chat)), testToken, "test",
		func() error { return nil }, f.clock, func(string, ...any) {})
	if rec := hook(forgetful, `{"pids":[4242],"seat":"@nowhere/cwd:/","session":"sess-fox"}`); rec.Code != http.StatusNoContent {
		t.Fatalf("control: a daemon without bindings answered %d", rec.Code)
	}
}

// Three agents whose shims report the same process id and no usable seat: nothing but the result of irc_name,
// read by each agent's own hook, can tell them apart.
func TestTheNameIsClaimedFromTheIRCNameResult(t *testing.T) {
	f := boundFixture(t)
	fox := join(t, f, "fox", "", 7, "")
	dog := join(t, f, "dog", "", 7, "")
	owl := join(t, f, "owl", "", 7, "")

	// Each agent's next hook event carries its session id and the name it was just given.
	for name, hookSession := range map[string]string{"fox": "hs-fox", "dog": "hs-dog"} {
		if got := delivered(t, f, `{"pids":[7],"session":"`+hookSession+`","claimed":"`+name+`"}`); got != "" {
			t.Fatalf("%s: nothing is due yet: %q", name, got)
		}
	}
	pm(t, f, owl, "fox", "for fox")
	pm(t, f, owl, "dog", "for dog")
	if got := delivered(t, f, `{"pids":[7],"session":"hs-dog"}`); got != "pm owl: for dog" {
		t.Fatalf("dog's hook: %q", got)
	}
	if got := delivered(t, f, `{"pids":[7],"session":"hs-fox"}`); got != "pm owl: for fox" {
		t.Fatalf("fox's hook: %q", got)
	}

	refused := []struct {
		name string
		prep func()
		body string
	}{
		{"no session id", func() {}, `{"pids":[7],"claimed":"owl"}`},
		{"a name irc_name did not just give", func() {}, `{"pids":[7],"session":"hs-x","claimed":"nobody"}`},
		{"an invalid name", func() {}, `{"pids":[7],"session":"hs-x","claimed":"Not A Name"}`},
		{"after the window", func() { f.clock.add(61 * time.Second) }, `{"pids":[7],"session":"hs-owl","claimed":"owl"}`},
	}
	pm(t, f, fox, "owl", "for owl")
	for _, tc := range refused {
		tc.prep()
		if got := delivered(t, f, tc.body); got != "" {
			t.Fatalf("%s: the claim was accepted and delivered %q", tc.name, got)
		}
	}
	// Inside the window it is accepted: owl confirms its name, and its hook claims it.
	if got := call(t, f.srv, owl, "irc_name", `{"name":"owl"}`); got != "you are owl" {
		t.Fatal(got)
	}
	f.clock.add(59 * time.Second)
	if got := delivered(t, f, `{"pids":[7],"session":"hs-owl","claimed":"owl"}`); got != "pm fox: for owl" {
		t.Fatalf("a claim inside the window: %q", got)
	}

	// A new session of the same agent takes the name over with a fresh claim; the old session no longer resolves.
	if got := call(t, f.srv, fox, "irc_name", `{"name":"fox"}`); got != "you are fox" {
		t.Fatal(got)
	}
	if got := delivered(t, f, `{"pids":[7],"session":"hs-fox-2","claimed":"fox"}`); got != "" {
		t.Fatalf("nothing is due: %q", got)
	}
	pm(t, f, dog, "fox", "to the new session")
	if got := delivered(t, f, `{"session":"hs-fox"}`); got != "" {
		t.Fatalf("the old session still resolves: %q", got)
	}
	if got := delivered(t, f, `{"session":"hs-fox-2"}`); got != "pm dog: to the new session" {
		t.Fatalf("the new session: %q", got)
	}
}

// A claim is only the caller's to make: in the minute after fox confirms its name, no other agent's hook can take
// the name (and with it fox's private messages), whatever it says it read. Regression test: before the claim was
// tied to the agent that called irc_name, each of the refused requests below was accepted and delivered fox's
// message to the wrong hook.
func TestAnotherAgentCannotClaimAFreshName(t *testing.T) {
	refused := []struct{ name, body string }{
		{"a different process chain", `{"pids":[900,1],"seat":"@pc/tmux:%3","session":"hs-b","claimed":"fox"}`},
		{"the same process id on another machine", `{"pids":[100],"seat":"@other/tmux:%1","session":"hs-b","claimed":"fox"}`},
		{"no process chain and another seat", `{"seat":"@pc/tmux:%2","session":"hs-b","claimed":"fox"}`},
		{"no process chain and no seat", `{"session":"hs-b","claimed":"fox"}`},
	}
	for _, tc := range refused {
		t.Run(tc.name, func(t *testing.T) {
			f := boundFixture(t)
			fox := join(t, f, "fox", "@pc/tmux:%1", 100, "")
			dog := join(t, f, "dog", "@pc/tmux:%2", 200, "")
			if got := delivered(t, f, `{"pids":[100],"seat":"@pc/tmux:%1","session":"hs-a","claimed":"fox"}`); got != "" {
				t.Fatalf("fox's own claim: nothing is due yet, got %q", got)
			}
			pm(t, f, dog, "fox", "for fox only")
			if got := delivered(t, f, tc.body); strings.Contains(got, "for fox only") {
				t.Fatalf("another agent claimed fox and was given %q", got)
			}
			if got := delivered(t, f, `{"session":"hs-a"}`); got != "pm dog: for fox only" {
				t.Fatalf("fox's hook was given %q", got)
			}
			_ = fox
		})
	}

	// Without a process id on either side, the caller's seat is what ties the claim to it.
	f := boundFixture(t)
	fox := join(t, f, "fox", "@pc/tmux:%1", 0, "")
	dog := join(t, f, "dog", "@pc/tmux:%2", 0, "")
	if got := delivered(t, f, `{"seat":"@pc/tmux:%2","session":"hs-b","claimed":"fox"}`); got != "" {
		t.Fatalf("from another seat: %q", got)
	}
	pm(t, f, dog, "fox", "hello")
	if got := delivered(t, f, `{"pids":[55],"seat":"@pc/tmux:%1","session":"hs-a","claimed":"fox"}`); got != "pm dog: hello" {
		t.Fatalf("from the caller's seat: %q", got)
	}
	_ = fox
}

func TestProcessIDsAreMatchedPerHost(t *testing.T) {
	f := boundFixture(t)
	fox := join(t, f, "fox", "@pc1/tmux:%1", 50, "")
	dog := join(t, f, "dog", "@pc2/tmux:%1", 50, "")
	pm(t, f, dog, "fox", "to fox")
	pm(t, f, fox, "dog", "to dog")
	// The same process id on two machines: the hook's own machine decides.
	// Each sees the other's lines with its machine (mairc-dem).
	if got := delivered(t, f, `{"pids":[50],"seat":"@pc2/cwd:/z"}`); got != "pm fox@pc1: to dog" {
		t.Fatalf("pc2: %q", got)
	}
	if got := delivered(t, f, `{"pids":[50],"seat":"@pc1/cwd:/z"}`); got != "pm dog@pc2: to fox" {
		t.Fatalf("pc1: %q", got)
	}
	// A hook that names no machine matches only shims that named none.
	pm(t, f, dog, "fox", "again")
	if got := delivered(t, f, `{"pids":[50],"seat":"cwd:/z"}`); got != "" {
		t.Fatalf("no host: %q", got)
	}
	old := join(t, f, "cat", "tmux:%9", 60, "")
	pm(t, f, fox, "cat", "to an old client")
	if got := delivered(t, f, `{"pids":[60]}`); got != "pm fox: to an old client" {
		t.Fatalf("an old client's shim and hook, neither with a host: %q", got)
	}
	_ = old
}

func TestANameRememberedUnderAnOldSeatIsAdopted(t *testing.T) {
	f := boundFixture(t)
	// An older version remembered this agent under a seat without a host.
	join(t, f, "fox", "tmux:%7", 0, "")
	// The same place, as this version names it.
	id := join(t, f, "", "@pc/tmux:%7", 0, "")
	f.srv.mu.Lock()
	got := f.srv.sessions[id].Name
	f.srv.mu.Unlock()
	if got != "fox" {
		t.Fatalf("the new-form seat starts with the name %q, want fox", got)
	}
	a, ok, err := f.store.AgentBySeat(t.Context(), "@pc/tmux:%7")
	if err != nil || !ok || a.Name != "fox" {
		t.Fatalf("the name moved to the new seat: %+v ok=%v err=%v", a, ok, err)
	}
	if _, ok, _ := f.store.AgentBySeat(t.Context(), "tmux:%7"); ok {
		t.Fatal("the old seat still holds the name")
	}
	// The hook finds it by the new seat too, and a different machine with the same pane does not.
	sender := join(t, f, "dog", "@pc/tmux:%8", 0, "")
	pm(t, f, sender, "fox", "hello")
	if got := delivered(t, f, `{"seat":"@other/tmux:%7"}`); got != "" {
		t.Fatalf("another machine's pane %%7 got %q", got)
	}
	if got := delivered(t, f, `{"seat":"@pc/tmux:%7"}`); got != "pm dog: hello" {
		t.Fatalf("by the new seat: %q", got)
	}
}

func TestARenameMovesTheBinding(t *testing.T) {
	f := boundFixture(t)
	fox := join(t, f, "fox", "@pc/tmux:%1", 100, "")
	dog := join(t, f, "dog", "@pc/tmux:%2", 200, "")
	delivered(t, f, `{"pids":[100],"seat":"@pc/cwd:/w","session":"sess-fox"}`) // learned
	if got := call(t, f.srv, fox, "irc_name", `{"name":"redfox"}`); got != "you are redfox" {
		t.Fatal(got)
	}
	pm(t, f, dog, "redfox", "to the new name")
	if got := delivered(t, f, `{"session":"sess-fox"}`); got != "pm dog: to the new name" {
		t.Fatalf("the session follows the rename: %q", got)
	}
	stored, _ := f.store.HookSessions(t.Context())
	if stored["sess-fox"] != "redfox" {
		t.Fatalf("stored binding after the rename: %v", stored)
	}
}

// Two agents in one seat: the second starts with the name remembered for the seat, which is the first one's. When
// it takes its own name, the first agent's hook stays with the first agent.
func TestASecondAgentInTheSeatDoesNotTakeTheFirstOnesHook(t *testing.T) {
	f := boundFixture(t)
	fox := join(t, f, "fox", "@pc/cwd:/w", 7, "")
	if got := delivered(t, f, `{"pids":[7],"seat":"@pc/cwd:/w","session":"hs-fox","claimed":"fox"}`); got != "" {
		t.Fatalf("nothing is due: %q", got)
	}
	dog := join(t, f, "dog", "@pc/cwd:/w", 7, "") // starts as fox, then names itself dog
	if got := delivered(t, f, `{"pids":[7],"seat":"@pc/cwd:/w","session":"hs-dog","claimed":"dog"}`); got != "" {
		t.Fatalf("nothing is due: %q", got)
	}
	pm(t, f, dog, "fox", "for fox")
	pm(t, f, fox, "dog", "for dog")
	if got := delivered(t, f, `{"pids":[7],"seat":"@pc/cwd:/w","session":"hs-fox"}`); got != "pm dog: for fox" {
		t.Fatalf("fox's hook: %q", got)
	}
	if got := delivered(t, f, `{"pids":[7],"seat":"@pc/cwd:/w","session":"hs-dog"}`); got != "pm fox: for dog" {
		t.Fatalf("dog's hook: %q", got)
	}
}

// A CLI started from inside another CLI inherits the outer one's session id in its environment. Its shim reports
// that id, but the id is already bound to the outer agent and stays there.
func TestAnInheritedSessionIDDoesNotMoveTheOuterAgentsHook(t *testing.T) {
	f := boundFixture(t)
	outer := join(t, f, "fox", "@pc/tmux:%1", 100, "cli-1")
	inner := join(t, f, "dog", "@pc/tmux:%2", 200, "cli-1")
	pm(t, f, inner, "fox", "for the outer agent")
	if got := delivered(t, f, `{"session":"cli-1"}`); got != "pm dog: for the outer agent" {
		t.Fatalf("the outer agent's session: %q", got)
	}
	_ = outer
}

func TestAShimThatKnowsItsSessionBindsIt(t *testing.T) {
	f := boundFixture(t)
	join(t, f, "fox", "", 0, "cli-session-1")
	dog := join(t, f, "dog", "", 0, "")
	pm(t, f, dog, "fox", "hi")
	if got := delivered(t, f, `{"session":"cli-session-1"}`); got != "pm dog: hi" {
		t.Fatalf("a session id the shim reported: %q", got)
	}
}

// mairc-agent-prune-ah5: the minute prune forgets a name not seen for 30 days, unless it has an unread private
// message or a live session holds it; a forgotten name can be taken by another place.
func TestUnusedNamesAreForgotten(t *testing.T) {
	ctx := t.Context()
	f := boundFixture(t)
	now := f.clock.Now()
	day := 24 * time.Hour
	for name, seen := range map[string]time.Duration{"stale": 31 * day, "recent": 29 * day, "inbox": 31 * day} {
		if err := f.store.UpsertAgent(ctx, name, "@pc/tmux:%"+name, now.Add(-seen)); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := f.store.InsertPM(ctx, "recent", []string{"inbox"}, "unread", now); err != nil {
		t.Fatal(err)
	}
	// A live session whose name was last seen long ago.
	held := join(t, f, "held", "@pc/tmux:%held", 0, "")
	ageHeld := func() {
		t.Helper()
		if err := f.store.Touch(ctx, "held", f.clock.Now().Add(-40*day)); err != nil {
			t.Fatal(err)
		}
	}
	ageHeld()
	known := func() map[string]bool {
		t.Helper()
		out := map[string]bool{}
		for _, name := range []string{"stale", "recent", "inbox", "held"} {
			_, ok, err := f.store.Agent(ctx, name)
			if err != nil {
				t.Fatal(err)
			}
			out[name] = ok
		}
		return out
	}

	f.srv.dropIdle(ctx, now)
	if got := known(); got["stale"] || !got["recent"] || !got["inbox"] || !got["held"] {
		t.Fatalf("after the first prune: %v; want stale forgotten, the rest kept", got)
	}
	// The other place takes the freed name.
	if got := call(t, f.srv, join(t, f, "", "@pc/tmux:%new", 0, ""), "irc_name", `{"name":"stale"}`); got != "you are stale" {
		t.Fatalf("taking a forgotten name: %q", got)
	}

	// Once the age prune has removed inbox's unread message, the next tick forgets inbox.
	set := seatSettings()
	f.clock.add(time.Duration(set.KeepHours+1) * time.Hour)
	call(t, f.srv, held, "irc_who", `{}`) // the session stays in use
	ageHeld()
	if _, err := f.store.Prune(ctx, f.clock.Now(), set.KeepHours, set.KeepMessages); err != nil {
		t.Fatal(err)
	}
	f.srv.dropIdle(ctx, f.clock.Now())
	if got := known(); got["inbox"] || !got["held"] {
		t.Fatalf("after the age prune: %v; want inbox forgotten and held kept", got)
	}
}

func TestUnusedBindingsAreDropped(t *testing.T) {
	f := boundFixture(t)
	join(t, f, "fox", "@pc/tmux:%1", 100, "")
	join(t, f, "dog", "@pc/tmux:%2", 200, "")
	delivered(t, f, `{"pids":[100],"seat":"@pc/cwd:/w","session":"sess-fox"}`)
	delivered(t, f, `{"pids":[200],"seat":"@pc/cwd:/w","session":"sess-dog"}`)
	f.clock.add(6 * 24 * time.Hour)
	delivered(t, f, `{"session":"sess-dog"}`) // dog's session is still in use
	f.clock.add(2 * 24 * time.Hour)
	f.srv.dropIdle(t.Context(), f.clock.Now())
	stored, err := f.store.HookSessions(t.Context())
	if err != nil || len(stored) != 1 || stored["sess-dog"] != "dog" {
		t.Fatalf("after eight days, fox unused for eight and dog for two: %v (%v)", stored, err)
	}
	f.srv.mu.Lock()
	_, foxBound := f.srv.bound["sess-fox"]
	_, dogBound := f.srv.bound["sess-dog"]
	f.srv.mu.Unlock()
	if foxBound || !dogBound {
		t.Fatalf("in memory: fox bound %v, dog bound %v", foxBound, dogBound)
	}
}

// The empty path of a session-resolved hook runs no SQL: the database is closed and nothing is logged.
func TestASessionResolvedHookTouchesNoDatabaseWhenNothingIsDue(t *testing.T) {
	f := boundFixture(t)
	join(t, f, "fox", "@pc/tmux:%1", 100, "")
	delivered(t, f, `{"pids":[100],"seat":"@pc/cwd:/w","session":"sess-fox"}`) // learned and stored
	if err := f.store.Close(); err != nil {
		t.Fatal(err)
	}
	for range 3 {
		if got := delivered(t, f, `{"session":"sess-fox","seat":"@pc/cwd:/moved"}`); got != "" {
			t.Fatalf("delivered %q", got)
		}
	}
	if len(*f.logs) != 0 {
		t.Fatalf("logged %q: the empty path touched the database", *f.logs)
	}
}

// attach opens a session the way a current shim does (it announces a watch) and returns the session id and the
// seat the daemon put in force.
func attach(t *testing.T, f *fixture, seat string, pid int) (id, inForce string) {
	t.Helper()
	headers := map[string]string{headerSeat: seat, headerWatch: "1"}
	if pid != 0 {
		headers[headerPid] = strconv.Itoa(pid)
	}
	rec := do(f.srv, http.MethodPost, "/mcp", headers, initializeBody)
	if rec.Code != http.StatusOK {
		t.Fatalf("initialize: %d", rec.Code)
	}
	return rec.Header().Get(headerSession), rec.Header().Get(headerSeat)
}

func sessionName(f *fixture, id string) string {
	f.srv.mu.Lock()
	defer f.srv.mu.Unlock()
	if sess := f.srv.sessions[id]; sess != nil {
		return sess.Name
	}
	return "<no session>"
}

// watching holds a watch open for the session until the returned function is called, which waits for the daemon
// to have dropped the session.
func watching(t *testing.T, f *fixture, id string) (stop func()) {
	t.Helper()
	ctx, cancel := context.WithCancel(t.Context())
	done := make(chan int, 1)
	go func() {
		req := httptest.NewRequestWithContext(ctx, http.MethodGet, "/v1/watch", http.NoBody)
		req.Header.Set("Authorization", "Bearer "+testToken)
		req.Header.Set(headerSession, id)
		rec := httptest.NewRecorder()
		f.srv.ServeHTTP(rec, req)
		done <- rec.Code
	}()
	// A wall-clock deadline, not a count of yields: on a loaded host thousands of yields can pass before the
	// goroutine registers the watch (mairc-watch-flake-0eo). A passing run is no slower; nothing sleeps.
	for deadline := time.Now().Add(10 * time.Second); time.Now().Before(deadline); {
		f.srv.mu.Lock()
		sess := f.srv.sessions[id]
		open := sess != nil && sess.watchers == 1
		f.srv.mu.Unlock()
		if open {
			return func() {
				cancel()
				if code := <-done; code != http.StatusOK {
					t.Fatalf("watch answered %d", code)
				}
			}
		}
		runtime.Gosched()
	}
	cancel()
	t.Fatal("the watch never opened")
	return nil
}

// Agents that share a seat each get their own name, also when they let irc_name choose it.
func TestASecondLiveAgentInASeatGetsItsOwnSeatAndName(t *testing.T) {
	f := boundFixture(t)
	const seat = "@pc/cwd:/w"
	first, firstSeat := attach(t, f, seat, 7)
	if firstSeat != seat {
		t.Fatalf("the first agent keeps the seat it sent, got %q", firstSeat)
	}
	firstName := strings.TrimPrefix(call(t, f.srv, first, "irc_name", `{}`), "you are ")

	second, secondSeat := attach(t, f, seat, 7)
	if identity.SharedSeat(secondSeat) != seat || secondSeat == seat {
		t.Fatalf("the second agent's seat is %q, want its own under %q", secondSeat, seat)
	}
	if got := sessionName(f, second); got != "" {
		t.Fatalf("the second agent starts with the name %q, want none", got)
	}
	secondName := strings.TrimPrefix(call(t, f.srv, second, "irc_name", `{}`), "you are ")
	if secondName == firstName || !names.Valid(secondName) {
		t.Fatalf("the second agent was named %q, the first %q", secondName, firstName)
	}
	if got := sessionName(f, first); got != firstName {
		t.Fatalf("the first agent is now %q, was %q", got, firstName)
	}

	// After a daemon restart each shim sends the seat it was given, and gets its own name back in any order.
	restarted := newServer(f.chat, mcp.New(serverName, "test", tools.All(f.chat)), testToken, "test",
		func() error { return nil }, f.clock, func(string, ...any) {})
	for _, tc := range []struct{ seat, want string }{{secondSeat, secondName}, {firstSeat, firstName}} {
		rec := do(restarted, http.MethodPost, "/mcp", map[string]string{headerSeat: tc.seat, headerWatch: "1"},
			initializeBody)
		id := rec.Header().Get(headerSession)
		restarted.mu.Lock()
		got := restarted.sessions[id].Name
		restarted.mu.Unlock()
		if got != tc.want || rec.Header().Get(headerSeat) != tc.seat {
			t.Fatalf("after a restart seat %q is %q in seat %q, want %q", tc.seat, got, rec.Header().Get(headerSeat), tc.want)
		}
	}
}

// A session counts as live only while its shim watches it (or for a moment after it attached). An agent that
// restarts in its seat therefore gets its name back, however its old shim ended.
func TestANameIsFreeAgainWhenItsWatchEnds(t *testing.T) {
	f := boundFixture(t)
	const seat = "@pc/tmux:%1"
	first, _ := attach(t, f, seat, 100)
	if got := call(t, f.srv, first, "irc_name", `{"name":"fox"}`); got != "you are fox" {
		t.Fatal(got)
	}
	stop := watching(t, f, first)
	f.clock.add(time.Hour) // long past the moment of grace: only the open watch keeps the name in use
	if id, inForce := attach(t, f, seat, 200); sessionName(f, id) != "" || inForce == seat {
		t.Fatalf("while fox is watched, another agent in its seat got name %q and seat %q", sessionName(f, id), inForce)
	}
	stop()
	if got := sessionName(f, first); got != "<no session>" {
		t.Fatalf("the session outlived its watch: %q", got)
	}
	f.clock.add(time.Hour)
	id, inForce := attach(t, f, seat, 300)
	if got := sessionName(f, id); got != "fox" || inForce != seat {
		t.Fatalf("the restarted agent is %q in seat %q, want fox in %q", got, inForce, seat)
	}

	// A shim that announced a watch and never opened one is live for ten seconds only.
	const other = "@pc/tmux:%2"
	stale, _ := attach(t, f, other, 400)
	if got := call(t, f.srv, stale, "irc_name", `{"name":"dog"}`); got != "you are dog" {
		t.Fatal(got)
	}
	f.clock.add(9 * time.Second)
	if id, _ := attach(t, f, other, 500); sessionName(f, id) != "" {
		t.Fatal("inside the ten seconds the name is in use")
	}
	f.clock.add(2 * time.Second)
	if id, _ := attach(t, f, other, 600); sessionName(f, id) != "dog" {
		t.Fatalf("after the ten seconds the name is free, got %q", sessionName(f, id))
	}
}

// mairc-f7w: an agent that comes back to its place gets its name back, though the daemon gave it another own seat
// of that place; a live agent keeps its name against anyone, and another place still cannot take it.
func TestARestartedAgentGetsItsNameBackInItsPlace(t *testing.T) {
	f := boundFixture(t)
	const place = "@pc/cwd:/w"
	first, _ := attach(t, f, place, 1)
	if got := call(t, f.srv, first, "irc_name", `{"name":"alpha"}`); got != "you are alpha" {
		t.Fatal(got)
	}
	defer watching(t, f, first)()

	// oliveduck shares the place, so the daemon gives it an own seat of it.
	before, beforeSeat := attach(t, f, place, 2)
	if beforeSeat == place {
		t.Fatalf("the second agent kept the shared seat %q", beforeSeat)
	}
	if got := call(t, f.srv, before, "irc_name", `{"name":"oliveduck"}`); got != "you are oliveduck" {
		t.Fatal(got)
	}
	stop := watching(t, f, before)
	f.clock.add(time.Minute)

	// While its old session is live, nobody else in the place may take the name.
	intruder, _ := attach(t, f, place, 3)
	if got := call(t, f.srv, intruder, "irc_name", `{"name":"oliveduck"}`); got != "name taken" {
		t.Fatalf("a second agent took the live agent's name: %q", got)
	}

	// The restart: the old shim ends, the new one is given a different own seat of the same place.
	stop()
	f.clock.add(time.Minute)
	after, afterSeat := attach(t, f, place, 4)
	if afterSeat == beforeSeat || identity.SharedSeat(afterSeat) != place {
		t.Fatalf("the restarted agent's seat is %q, the old one %q", afterSeat, beforeSeat)
	}
	if got := call(t, f.srv, after, "irc_name", `{"name":"oliveduck"}`); got != "you are oliveduck" {
		t.Fatalf("the restarted agent could not take its name back: %q", got)
	}
	a, ok, err := f.store.Agent(t.Context(), "oliveduck")
	if err != nil || !ok || a.Seat != afterSeat {
		t.Fatalf("oliveduck is bound to %q (ok %v, err %v), want %q", a.Seat, ok, err, afterSeat)
	}

	// Another place is refused, live holder or not.
	f.clock.add(time.Hour)
	elsewhere, _ := attach(t, f, "@pc/cwd:/other", 5)
	if got := call(t, f.srv, elsewhere, "irc_name", `{"name":"oliveduck"}`); got != "name taken" {
		t.Fatalf("another place took the name: %q", got)
	}
}

// A seat that agents with different names share says nothing about which of them a hook runs for.
func TestASeatSharedByDifferentNamesIsSkipped(t *testing.T) {
	f := boundFixture(t)
	const seat = "@pc/cwd:/w"
	fox, _ := attach(t, f, seat, 0)
	if got := call(t, f.srv, fox, "irc_name", `{"name":"fox"}`); got != "you are fox" {
		t.Fatal(got)
	}
	// One live agent: the seat is that agent.
	sender := join(t, f, "owl", "@pc/tmux:%9", 0, "")
	pm(t, f, sender, "fox", "one")
	if got := delivered(t, f, `{"seat":"`+seat+`"}`); got != "pm owl: one" {
		t.Fatalf("one agent in the seat: %q", got)
	}
	dog, _ := attach(t, f, seat, 0)
	if got := call(t, f.srv, dog, "irc_name", `{"name":"dog"}`); got != "you are dog" {
		t.Fatal(got)
	}
	pm(t, f, sender, "fox", "two")
	pm(t, f, sender, "dog", "three")
	if got := delivered(t, f, `{"seat":"`+seat+`","session":"hs-unknown"}`); got != "" {
		t.Fatalf("two agents in the seat, and the hook was given %q", got)
	}
	f.srv.mu.Lock()
	_, learned := f.srv.bound["hs-unknown"]
	f.srv.mu.Unlock()
	if learned {
		t.Fatal("a session was bound from an ambiguous seat")
	}
	// Each is still found by what is its own.
	if got := delivered(t, f, `{"seat":"`+seat+`","name":"dog"}`); got != "pm owl: three" {
		t.Fatalf("dog by name: %q", got)
	}
}

// actingSession reports the session's name and whether it acts as its agent ("<no session>" when there is none).
func actingSession(f *fixture, id string) (string, bool) {
	f.srv.mu.Lock()
	defer f.srv.mu.Unlock()
	if sess := f.srv.sessions[id]; sess != nil {
		return sess.Name, sess.Acting
	}
	return "<no session>", false
}

// initializeScript initializes a code-mode client in the seat with the process chain pids.
func initializeScript(t *testing.T, f *fixture, seat, pids string) (id, inForce string) {
	t.Helper()
	rec := do(f.srv, http.MethodPost, "/mcp", map[string]string{headerSeat: seat, headerPids: pids}, initializeBody)
	if rec.Code != http.StatusOK {
		t.Fatalf("initialize: %d", rec.Code)
	}
	return rec.Header().Get(headerSession), rec.Header().Get(headerSeat)
}

// A script an agent runs in code mode is a child of the agent CLI, as the agent's shim is. Its chain reaches the
// shim's process, so it acts as that agent: same name, same seat, and it can confirm the name but not change it
// (mairc-sdk-act-as-9hy).
func TestACodeModeClientActsAsTheAgentThatStartedIt(t *testing.T) {
	f := boundFixture(t)
	const seat = "@pc/tmux:%1"
	agent, _ := attach(t, f, seat, 100)
	if got := call(t, f.srv, agent, "irc_name", `{"name":"fox"}`); got != "you are fox" {
		t.Fatal(got)
	}
	stop := watching(t, f, agent)
	owl, _ := attach(t, f, "@pc/tmux:%2", 200)
	if got := call(t, f.srv, owl, "irc_name", `{"name":"owl"}`); got != "you are owl" {
		t.Fatal(got)
	}

	script, inForce := initializeScript(t, f, seat, "4242, 100,1")
	if name, acting := actingSession(f, script); name != "fox" || !acting || inForce != seat {
		t.Fatalf("script: name %q, acting %v, seat %q; want fox, true, %s", name, acting, inForce, seat)
	}
	for _, c := range []struct{ args, want string }{
		{`{}`, "you are fox"},
		{`{"name":"Fox"}`, "you are fox"},
		{`{"name":"wolf"}`, "name taken"},
	} {
		if got := call(t, f.srv, script, "irc_name", c.args); got != c.want {
			t.Errorf("irc_name %s: %q, want %q", c.args, got, c.want)
		}
	}
	if got := call(t, f.srv, script, "irc_send", `{"text":"from code","to":"owl"}`); got != "sent" {
		t.Fatal(got)
	}
	if got := delivered(t, f, `{"name":"owl"}`); got != "pm fox: from code" {
		t.Fatalf("owl got %q", got)
	}
	if got := sessionName(f, agent); got != "fox" {
		t.Fatalf("the agent's session is now %q", got)
	}
	// The agent's own hook still finds the agent's session.
	if got := call(t, f.srv, owl, "irc_send", `{"text":"back","to":"fox"}`); got != "sent" {
		t.Fatal(got)
	}
	if got := delivered(t, f, `{"pids":[100],"seat":"`+seat+`"}`); got != "pm owl: back" {
		t.Fatalf("fox's hook got %q", got)
	}

	// The script is never a live agent: when the agent leaves, the next agent in the seat gets the seat's name.
	stop()
	next, _ := attach(t, f, seat, 300)
	if got := sessionName(f, next); got != "fox" {
		t.Fatalf("an agent arriving after fox left got %q, want fox", got)
	}
}

// A chain that reaches no agent, reaches one on another machine or an agent with no name, or cannot be read, leaves
// the client a client of its own, as before.
func TestACodeModeClientWithoutItsAgentIsAClientOfItsOwn(t *testing.T) {
	f := boundFixture(t)
	agent, _ := attach(t, f, "@pc/tmux:%1", 100)
	if got := call(t, f.srv, agent, "irc_name", `{"name":"fox"}`); got != "you are fox" {
		t.Fatal(got)
	}
	attach(t, f, "@pc/tmux:%3", 500) // an agent with no name yet
	cases := []struct{ seat, pids string }{
		{"@pc/cwd:/w", "999"},
		{"@pc/cwd:/w", "abc,100"},
		{"@pc/cwd:/w", "0,100"},
		{"@pc/cwd:/w", ""},
		{"@other/cwd:/w", "100"},
		{"@pc/cwd:/w", "500,100"},
	}
	for _, c := range cases {
		id, _ := initializeScript(t, f, c.seat, c.pids)
		if name, acting := actingSession(f, id); name != "" || acting {
			t.Errorf("seat %s, pids %q: name %q, acting %v; want a client of its own", c.seat, c.pids, name, acting)
		}
	}
}

// With a machine token, a code-mode client acts as an agent on that machine.
func TestACodeModeClientOnAMachineToken(t *testing.T) {
	f, token := machineFixture(t)
	rec := as(f.srv, token, http.MethodPost, "/mcp",
		map[string]string{headerSeat: "@pc2/tmux:%1", headerPid: "100", headerWatch: "1"}, initializeBody)
	agent := rec.Header().Get(headerSession)
	if code, got := callAs(f, token, agent, "irc_name", `{"name":"fox"}`); code != http.StatusOK || got != "you are fox" {
		t.Fatal(code, got)
	}
	rec = as(f.srv, token, http.MethodPost, "/mcp",
		map[string]string{headerSeat: "@pc2/cwd:/w", headerPids: "7,100"}, initializeBody)
	if name, acting := actingSession(f, rec.Header().Get(headerSession)); name != "fox" || !acting {
		t.Fatalf("name %q, acting %v; want fox, true", name, acting)
	}
}

func TestParsePids(t *testing.T) {
	many := strings.TrimSuffix(strings.Repeat("7,", maxPids+4), ",")
	cases := []struct {
		in   string
		want []int
	}{
		{"", nil},
		{"12", []int{12}},
		{" 12 , 3", []int{12, 3}},
		{"12,x", nil},
		{"12,-3", nil},
		{"12,,3", nil},
		{many, []int{7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7}},
	}
	for _, c := range cases {
		got := parsePids(c.in)
		if len(got) != len(c.want) {
			t.Errorf("parsePids(%q) = %v, want %v", c.in, got, c.want)
			continue
		}
		for i := range got {
			if got[i] != c.want[i] {
				t.Errorf("parsePids(%q) = %v, want %v", c.in, got, c.want)
				break
			}
		}
	}
}

// mairc-c49: POST /v1/release frees a name for an agent that moved. Only the hub may, only while no live session
// holds it, and the agent's unread messages go to whoever takes the name next.
func TestReleaseFreesANameForAnAgentThatMoved(t *testing.T) {
	f, machineToken := machineFixture(t)
	release := func(token, name string) int {
		return do(f.srv, http.MethodPost, "/v1/release", map[string]string{"Authorization": "Bearer " + token},
			`{"name":"`+name+`"}`).Code
	}
	bob, _ := attach(t, f, "@pc/cwd:/old", 1)
	if got := call(t, f.srv, bob, "irc_name", `{"name":"bob"}`); got != "you are bob" {
		t.Fatal(got)
	}
	stop := watching(t, f, bob)
	sender := join(t, f, "owl", "@pc/tmux:%9", 0, "")
	pm(t, f, sender, "bob", "kept for you")

	cases := []struct {
		name, token string
		want        int
	}{
		{"bob", testToken, http.StatusConflict},     // live holder
		{"bob", machineToken, http.StatusForbidden}, // a machine token
		{"carol", testToken, http.StatusNotFound},   // nobody has it
	}
	for _, c := range cases {
		if got := release(c.token, c.name); got != c.want {
			t.Errorf("release %s: %d, want %d", c.name, got, c.want)
		}
	}
	if got := do(f.srv, http.MethodPost, "/v1/release", nil, `{}`).Code; got != http.StatusBadRequest {
		t.Errorf("no name: %d", got)
	}

	stop()
	f.clock.add(time.Minute)
	moved, _ := attach(t, f, "@pc/cwd:/new", 2)
	if got := call(t, f.srv, moved, "irc_name", `{"name":"bob"}`); got != "name taken" {
		t.Fatalf("before the release another place took the name: %q", got)
	}
	if got := release(testToken, "BOB"); got != http.StatusNoContent {
		t.Fatalf("release: %d", got)
	}
	if got := call(t, f.srv, moved, "irc_name", `{"name":"bob"}`); got != "you are bob" {
		t.Fatalf("after the release: %q", got)
	}
	if got := call(t, f.srv, moved, "irc_read", `{}`); !strings.Contains(got, "pm owl: kept for you") {
		t.Errorf("the unread message did not carry over: %q", got)
	}

	// A client that never watches is not known to be live: its name can be released, and it loses it.
	dave := join(t, f, "dave", "@pc/cwd:/d", 0, "")
	if got := release(testToken, "dave"); got != http.StatusNoContent {
		t.Fatalf("release dave: %d", got)
	}
	if got := call(t, f.srv, dave, "irc_read", `{}`); got != "no name: call irc_name" {
		t.Errorf("the session still speaks as dave: %q", got)
	}
}
