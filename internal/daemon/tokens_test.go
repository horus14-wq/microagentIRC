package daemon

import (
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/config"
	"github.com/horus14-wq/microagentIRC/internal/core"
)

// as sends one request with the given bearer token.
func as(h http.Handler, token, method, path string, headers map[string]string, body string) *httptest.ResponseRecorder {
	all := map[string]string{"Authorization": "Bearer " + token}
	for k, v := range headers {
		all[k] = v
	}
	return do(h, method, path, all, body)
}

// machineFixture is a daemon that accepts the hub token and one machine token, for the machine "pc2".
func machineFixture(t *testing.T) (f *fixture, machineToken string) {
	t.Helper()
	f = boundFixture(t)
	machineToken = strings.Repeat("ab", 32)
	f.srv.setTokens(tokens{hub: testToken, machines: map[string]string{config.HashToken(machineToken): "pc2"}})
	return f, machineToken
}

// attachAs opens a session with a token and a seat and returns the status and the session id.
func attachAs(f *fixture, token, seat string) (int, string) {
	headers := map[string]string{}
	if seat != "" {
		headers[headerSeat] = seat
	}
	rec := as(f.srv, token, http.MethodPost, "/mcp", headers, initializeBody)
	return rec.Code, rec.Header().Get(headerSession)
}

// callAs calls a tool in a session with a token and returns the status and the text.
func callAs(f *fixture, token, id, tool, args string) (int, string) {
	body := `{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"` + tool + `","arguments":` + args + `}}`
	rec := as(f.srv, token, http.MethodPost, "/mcp", map[string]string{headerSession: id}, body)
	// The tool's answer is the one text block of the result; on anything else the raw body is returned.
	var resp struct {
		Result struct {
			Content []struct {
				Text string `json:"text"`
			} `json:"content"`
		} `json:"result"`
	}
	if json.Unmarshal(rec.Body.Bytes(), &resp) == nil && len(resp.Result.Content) == 1 {
		return rec.Code, resp.Result.Content[0].Text
	}
	return rec.Code, rec.Body.String()
}

// A machine token opens sessions only for seats on its own machine, and nobody else's token can use them.
func TestAMachineTokenActsOnlyForItsOwnMachine(t *testing.T) {
	f, pc2 := machineFixture(t)
	for _, tc := range []struct {
		name, token, seat string
		want              int
	}{
		{"its own machine", pc2, "@pc2/tmux:%1", http.StatusOK},
		{"another machine's seat", pc2, "@pc1/tmux:%1", http.StatusForbidden},
		{"a seat without a machine", pc2, "tmux:%1", http.StatusForbidden},
		{"no seat", pc2, "", http.StatusForbidden},
		{"the hub token, any seat", testToken, "@pc1/tmux:%1", http.StatusOK},
		{"the hub token, no seat", testToken, "", http.StatusOK},
		{"an unknown token", strings.Repeat("cd", 32), "@pc2/tmux:%1", http.StatusUnauthorized},
		{"an empty token", "", "@pc2/tmux:%1", http.StatusUnauthorized},
	} {
		if got, _ := attachAs(f, tc.token, tc.seat); got != tc.want {
			t.Errorf("%s: initialize answered %d, want %d", tc.name, got, tc.want)
		}
	}

	_, spoke := attachAs(f, pc2, "@pc2/tmux:%1")
	_, hub := attachAs(f, testToken, "@pc1/tmux:%1")
	if code, text := callAs(f, pc2, spoke, "irc_name", `{"name":"owl"}`); code != http.StatusOK || text != "you are owl" {
		t.Fatalf("the machine's own session: %d %q", code, text)
	}
	if code, text := callAs(f, testToken, hub, "irc_name", `{"name":"fox"}`); code != http.StatusOK || text != "you are fox" {
		t.Fatalf("the hub's session: %d %q", code, text)
	}
	// A session answers only to the token that opened it.
	if code, _ := callAs(f, pc2, hub, "irc_who", `{}`); code != http.StatusNotFound {
		t.Errorf("the hub's session used with the machine token: %d, want 404", code)
	}
	if code, _ := callAs(f, testToken, spoke, "irc_who", `{}`); code != http.StatusNotFound {
		t.Errorf("the machine's session used with the hub token: %d, want 404", code)
	}
	if rec := as(f.srv, pc2, http.MethodGet, "/v1/watch", map[string]string{headerSession: hub}, ""); rec.Code != http.StatusNotFound {
		t.Errorf("watching the hub's session with the machine token: %d, want 404", rec.Code)
	}
	// The machine can see the daemon's status; settings and tokens are the hub's to reload.
	if rec := as(f.srv, pc2, http.MethodGet, "/v1/status", nil, ""); rec.Code != http.StatusOK {
		t.Errorf("status with the machine token: %d", rec.Code)
	}
	if rec := as(f.srv, pc2, http.MethodPost, "/v1/reload", nil, ""); rec.Code != http.StatusForbidden {
		t.Errorf("reload with the machine token: %d, want 403", rec.Code)
	}
	// A name on another machine cannot be taken from here: the name is bound to its seat.
	if _, text := callAs(f, pc2, spoke, "irc_name", `{"name":"fox"}`); text != "name taken" {
		t.Errorf("taking the hub agent's name answered %q", text)
	}
}

// A machine's hook is given only that machine's agents' messages, however it asks.
func TestAMachineTokensHookReadsOnlyItsOwnAgents(t *testing.T) {
	f, pc2 := machineFixture(t)
	_, spoke := attachAs(f, pc2, "@pc2/tmux:%1")
	_, hub := attachAs(f, testToken, "@pc1/tmux:%1")
	callAs(f, pc2, spoke, "irc_name", `{"name":"owl"}`)
	callAs(f, testToken, hub, "irc_name", `{"name":"fox"}`)
	// fox's hook, on the hub, teaches the daemon fox's CLI session.
	if rec := as(f.srv, testToken, http.MethodPost, "/v1/hook", nil, `{"seat":"@pc1/tmux:%1","session":"cli-fox"}`); rec.Code != http.StatusNoContent {
		t.Fatalf("fox's own hook: %d", rec.Code)
	}
	if _, text := callAs(f, pc2, spoke, "irc_send", `{"text":"for fox","to":"fox"}`); text != "sent" {
		t.Fatal(text)
	}
	if _, text := callAs(f, testToken, hub, "irc_send", `{"text":"for owl","to":"owl"}`); text != "sent" {
		t.Fatal(text)
	}
	hook := func(body string) (int, string) {
		rec := as(f.srv, pc2, http.MethodPost, "/v1/hook", nil, body)
		return rec.Code, rec.Body.String()
	}
	for _, tc := range []struct {
		name, body string
		want       int
	}{
		{"another machine's seat", `{"seat":"@pc1/tmux:%1"}`, http.StatusForbidden},
		{"no seat", `{}`, http.StatusForbidden},
		{"naming an agent outright", `{"seat":"@pc2/tmux:%1","name":"fox"}`, http.StatusForbidden},
		{"even its own agent by name", `{"seat":"@pc2/tmux:%1","name":"owl"}`, http.StatusForbidden},
		// Its own seat, but the CLI session of an agent on the hub: resolved, then found to be another machine's.
		{"another machine's CLI session", `{"seat":"@pc2/cwd:/x","session":"cli-fox"}`, http.StatusNoContent},
	} {
		if code, body := hook(tc.body); code != tc.want || strings.Contains(body, "for fox") {
			t.Errorf("%s: %d %q, want %d and nothing of fox's", tc.name, code, body, tc.want)
		}
	}
	// fox's message is still there for fox, and owl's hook gets owl's, each naming the other's machine (mairc-dem).
	if rec := as(f.srv, testToken, http.MethodPost, "/v1/hook", nil, `{"session":"cli-fox"}`); rec.Body.String() != "pm owl@pc2: for fox" {
		t.Errorf("fox's hook: %d %q", rec.Code, rec.Body.String())
	}
	if code, body := hook(`{"seat":"@pc2/tmux:%1","session":"cli-owl"}`); code != http.StatusOK || body != "pm fox@pc1: for owl" {
		t.Errorf("owl's hook: %d %q", code, body)
	}
}

// Revoking a machine's token puts it out at once: the token is refused and its sessions are gone. A reload reads
// the tokens again, so a rotated hub token replaces the old one without a restart.
func TestTokensAreReloadedAndARevokedMachineIsOut(t *testing.T) {
	f, pc2 := machineFixture(t)
	_, spoke := attachAs(f, pc2, "@pc2/tmux:%1")
	_, hub := attachAs(f, testToken, "@pc1/tmux:%1")

	hubToken, machines := testToken, map[string]string{config.HashToken(pc2): "pc2"}
	var loadErr error
	f.srv.loadTokens = func() (tokens, error) { return tokens{hub: hubToken, machines: machines}, loadErr }

	// Revoke pc2: after the reload its token is unknown and its session does not exist, the hub's is untouched.
	machines = map[string]string{}
	if rec := as(f.srv, testToken, http.MethodPost, "/v1/reload", nil, ""); rec.Code != http.StatusNoContent {
		t.Fatalf("reload: %d %q", rec.Code, rec.Body.String())
	}
	if code, _ := callAs(f, pc2, spoke, "irc_who", `{}`); code != http.StatusUnauthorized {
		t.Errorf("the revoked token: %d, want 401", code)
	}
	f.srv.mu.Lock()
	_, spokeLives := f.srv.sessions[spoke]
	_, hubLives := f.srv.sessions[hub]
	f.srv.mu.Unlock()
	if spokeLives || !hubLives {
		t.Errorf("after the revoke: the machine's session lives %v, the hub's %v", spokeLives, hubLives)
	}

	// Rotate the hub token: the reload is asked with the old one, which then stops working.
	hubToken = strings.Repeat("ef", 32)
	if rec := as(f.srv, testToken, http.MethodPost, "/v1/reload", nil, ""); rec.Code != http.StatusNoContent {
		t.Fatalf("reload for the rotation: %d", rec.Code)
	}
	if rec := as(f.srv, testToken, http.MethodGet, "/v1/status", nil, ""); rec.Code != http.StatusUnauthorized {
		t.Errorf("the old hub token: %d, want 401", rec.Code)
	}
	if code, _ := callAs(f, hubToken, hub, "irc_who", `{}`); code != http.StatusOK {
		t.Errorf("the new hub token with the session opened under the old one: %d, want 200", code)
	}
	// Token files that cannot be read keep the tokens in force.
	loadErr = errors.New("machines.json: unexpected end of JSON input")
	if rec := as(f.srv, hubToken, http.MethodPost, "/v1/reload", nil, ""); rec.Code != http.StatusBadRequest {
		t.Errorf("reload with unreadable tokens: %d, want 400", rec.Code)
	}
	if rec := as(f.srv, hubToken, http.MethodGet, "/v1/status", nil, ""); rec.Code != http.StatusOK {
		t.Errorf("after a failed reload the token in force: %d", rec.Code)
	}
}

// mairc-kpq: a machine token's mode limits what its agents send, and only that: a read-only machine is refused
// every send and stores nothing but still reads; a send-to machine reaches the listed names only; the hub's own
// agents are not limited; a changed mode counts from the next request, in the same session, after a reload.
func TestAMachineTokensModeLimitsItsSends(t *testing.T) {
	f, pc2 := machineFixture(t)
	machines := map[string]string{config.HashToken(pc2): "pc2"}
	limits := map[string]core.SendLimit{"pc2": {ReadOnly: true}}
	f.srv.loadTokens = func() (tokens, error) { return tokens{hub: testToken, machines: machines, limits: limits}, nil }
	reload := func() {
		t.Helper()
		if rec := as(f.srv, testToken, http.MethodPost, "/v1/reload", nil, ""); rec.Code != http.StatusNoContent {
			t.Fatalf("reload: %d %q", rec.Code, rec.Body.String())
		}
	}
	reload()
	_, spoke := attachAs(f, pc2, "@pc2/tmux:%1")
	_, hub := attachAs(f, testToken, "@pc1/tmux:%1")
	_, other := attachAs(f, testToken, "@pc1/tmux:%2")
	callAs(f, pc2, spoke, "irc_name", `{"name":"owl"}`)
	callAs(f, testToken, hub, "irc_name", `{"name":"fox"}`)
	callAs(f, testToken, other, "irc_name", `{"name":"bee"}`)
	if _, text := callAs(f, testToken, hub, "irc_send", `{"text":"main is broken"}`); text != "sent" {
		t.Fatalf("the hub's agent: %q", text)
	}
	room := func() int {
		t.Helper()
		lines, err := f.store.RoomTail(t.Context(), core.AllRoom, 100, 0)
		if err != nil {
			t.Fatal(err)
		}
		return len(lines)
	}

	for _, tc := range []struct{ name, args, want string }{
		{"read: the room", `{"text":"hi"}`, "read only"},
		{"read: private", `{"text":"hi","to":"fox"}`, "read only"},
		{"read: the topic", `{"text":"hi","topic":true}`, "read only"},
	} {
		if _, text := callAs(f, pc2, spoke, "irc_send", tc.args); text != tc.want {
			t.Errorf("%s: %q, want %q", tc.name, text, tc.want)
		}
	}
	if n := room(); n != 1 {
		t.Errorf("a read-only machine's sends stored room lines: %d, want 1", n)
	}
	if _, text := callAs(f, testToken, hub, "irc_read", `{}`); strings.Contains(text, "owl") {
		t.Errorf("a read-only machine's private message reached fox: %q", text)
	}
	if _, text := callAs(f, pc2, spoke, "irc_read", `{}`); !strings.Contains(text, "main is broken") {
		t.Errorf("a read-only machine does not read the room: %q", text)
	}
	if _, text := callAs(f, pc2, spoke, "irc_who", `{}`); !strings.Contains(text, "fox") {
		t.Errorf("a read-only machine's irc_who: %q", text)
	}

	limits = map[string]core.SendLimit{"pc2": {To: []string{"fox"}}}
	reload()
	for _, tc := range []struct{ name, args, want string }{
		{"send-to: the room", `{"text":"hi"}`, "room not allowed"},
		{"send-to: the topic", `{"text":"hi","topic":true}`, "room not allowed"},
		{"send-to: others", `{"text":"hi","to":"bee,fox,cat"}`, "not allowed: bee,cat"},
		{"send-to: a listed name, any case", `{"text":"hi","to":"FOX"}`, "sent"},
	} {
		if _, text := callAs(f, pc2, spoke, "irc_send", tc.args); text != tc.want {
			t.Errorf("%s: %q, want %q", tc.name, text, tc.want)
		}
	}
	if _, text := callAs(f, testToken, other, "irc_read", `{}`); strings.Contains(text, "owl") {
		t.Errorf("bee got a message from a machine that may not send to it: %q", text)
	}
	if _, text := callAs(f, testToken, hub, "irc_send", `{"text":"for owl","to":"owl"}`); text != "sent" {
		t.Errorf("the hub's agent to a limited machine's agent: %q", text)
	}

	limits = map[string]core.SendLimit{}
	reload()
	if _, text := callAs(f, pc2, spoke, "irc_send", `{"text":"back"}`); text != "sent" {
		t.Errorf("after the mode went back to full: %q", text)
	}
	if n := room(); n != 2 {
		t.Errorf("room lines: %d, want 2", n)
	}
}

// loadTokens reads each machine's mode from machines.json, and refuses one it cannot read rather than drop the
// limit.
func TestLoadTokensReadsModes(t *testing.T) {
	dir := t.TempDir()
	tokenPath := filepath.Join(dir, "token")
	if err := config.WriteToken(tokenPath, testToken); err != nil {
		t.Fatal(err)
	}
	machinesPath := config.MachinesPath(tokenPath)
	write := func(json string) {
		t.Helper()
		if err := os.WriteFile(machinesPath, []byte(json), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	hash := func(s string) string { return config.HashToken(strings.Repeat(s, 32)) }
	write(`{"pc2":{"sha256":"` + hash("ab") + `","created":"x","mode":"read"},` +
		`"pc3":{"sha256":"` + hash("cd") + `","created":"x","mode":"pm:fox,bee"},` +
		`"pc4":{"sha256":"` + hash("ef") + `","created":"x"}}`)
	now := time.Date(2026, 12, 8, 9, 0, 0, 0, time.UTC)
	got, err := loadTokens(tokenPath, now)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.machines) != 3 || !got.limits["pc2"].ReadOnly || !slices.Equal(got.limits["pc3"].To, []string{"fox", "bee"}) {
		t.Errorf("loaded %+v", got)
	}
	if _, limited := got.limits["pc4"]; limited {
		t.Errorf("a machine without a mode is limited: %+v", got.limits["pc4"])
	}
	write(`{"pc2":{"sha256":"` + hash("ab") + `","created":"x","mode":"everything"}}`)
	if _, err := loadTokens(tokenPath, now); err == nil || !strings.Contains(err.Error(), "machine pc2: mode: ") {
		t.Errorf("a mode it cannot read: %v", err)
	}
}

// A shim whose session is refused initializes again and still sends the old session's id. The old session is the
// same agent's: it is retired, so the agent keeps its seat and its name. Before, the old session (still watched)
// counted as another live agent in the seat, and the agent came back without a name (found by rotating a token
// while agents ran: mairc-edl). A session id with another seat retires nothing.
func TestAShimThatInitializesAgainKeepsItsName(t *testing.T) {
	f := boundFixture(t)
	const seat = "@pc/tmux:%1"
	first, _ := attach(t, f, seat, 100)
	if got := call(t, f.srv, first, "irc_name", `{"name":"fox"}`); got != "you are fox" {
		t.Fatal(got)
	}
	stop := watching(t, f, first) // the shim is alive and watching: the session is known to be live
	defer stop()

	again := do(f.srv, http.MethodPost, "/mcp", map[string]string{
		headerSeat: seat, headerWatch: "1", headerSession: first,
	}, initializeBody)
	second := again.Header().Get(headerSession)
	if again.Code != http.StatusOK || again.Header().Get(headerSeat) != seat || sessionName(f, second) != "fox" {
		t.Fatalf("initializing again: %d, seat %q, name %q; want the same seat and fox",
			again.Code, again.Header().Get(headerSeat), sessionName(f, second))
	}
	if got := sessionName(f, first); got != "<no session>" {
		t.Fatalf("the old session is still there as %q", got)
	}

	// Another agent that somehow presents that id from another seat retires nothing and gets no name.
	other := do(f.srv, http.MethodPost, "/mcp", map[string]string{
		headerSeat: "@pc/tmux:%2", headerWatch: "1", headerSession: second,
	}, initializeBody)
	if got := sessionName(f, other.Header().Get(headerSession)); got != "" {
		t.Fatalf("a session id from another seat gave the name %q", got)
	}
	if got := sessionName(f, second); got != "fox" {
		t.Fatalf("fox's session was retired by another seat: %q", got)
	}
}

// mairc-tx3: GET /v1/status?who=1 adds irc_who's agents and the room's topic, for the hub token only; plain status
// is unchanged.
func TestStatusWho(t *testing.T) {
	f, pc2 := machineFixture(t)
	_, owl := attachAs(f, pc2, "@pc2/tmux:%1")
	if _, got := callAs(f, pc2, owl, "irc_name", `{"name":"owl","doing":"store migration"}`); !strings.HasPrefix(got, "you are owl") {
		t.Fatal(got)
	}
	if _, got := callAs(f, pc2, owl, "irc_send", `{"text":"goal: ship rc5","topic":true}`); got != "topic set" {
		t.Fatal(got)
	}
	f.clock.add(3 * time.Minute)
	type who struct {
		Name  string `json:"name"`
		Doing string `json:"doing"`
		AgeS  int64  `json:"age_s"`
	}
	type topic struct {
		Setter  string `json:"setter"`
		Machine string `json:"machine"`
		Text    string `json:"text"`
	}
	for _, tc := range []struct {
		name, token, path string
		code              int
		withWho           bool
	}{
		{"plain status", testToken, "/v1/status", http.StatusOK, false},
		{"with who", testToken, "/v1/status?who=1", http.StatusOK, true},
		{"a machine, plain", pc2, "/v1/status", http.StatusOK, false},
		{"a machine, with who", pc2, "/v1/status?who=1", http.StatusForbidden, false},
	} {
		rec := as(f.srv, tc.token, http.MethodGet, tc.path, nil, "")
		if rec.Code != tc.code {
			t.Fatalf("%s: %d", tc.name, rec.Code)
		}
		if rec.Code != http.StatusOK {
			continue
		}
		var st struct {
			Agents int    `json:"agents"`
			Who    []who  `json:"who"`
			Topic  *topic `json:"topic"`
		}
		if err := json.Unmarshal(rec.Body.Bytes(), &st); err != nil {
			t.Fatalf("%s: %v", tc.name, err)
		}
		if !tc.withWho {
			if strings.Contains(rec.Body.String(), `"who"`) || strings.Contains(rec.Body.String(), `"topic"`) {
				t.Fatalf("%s: %s", tc.name, rec.Body.String())
			}
			continue
		}
		if len(st.Who) != st.Agents || !slices.Contains(st.Who, who{"owl", "store migration", 180}) {
			t.Errorf("%s: who %+v of %d agents", tc.name, st.Who, st.Agents)
		}
		if st.Topic == nil || *st.Topic != (topic{"owl", "pc2", "goal: ship rc5"}) {
			t.Errorf("%s: topic %+v", tc.name, st.Topic)
		}
	}

	// mairc-ai1: with room=<key>, that room's members and topic; #all's are irc_who's and #all's.
	if _, got := callAs(f, pc2, owl, "irc_send", `{"text":"parser","to":"#team","topic":true}`); got != "topic set" {
		t.Fatal(got)
	}
	_, fox := attachAs(f, pc2, "@pc2/tmux:%2")
	if _, got := callAs(f, pc2, fox, "irc_name", `{"name":"fox"}`); got != "you are fox" {
		t.Fatal(got)
	}
	for _, tc := range []struct {
		path  string
		code  int
		who   []string
		topic topic
	}{
		{"/v1/status?who=1&room=team", http.StatusOK, []string{"owl"}, topic{"owl", "pc2", "parser"}},
		{"/v1/status?who=1&room=all", http.StatusOK, []string{"fox", "owl"}, topic{"owl", "pc2", "goal: ship rc5"}},
		{"/v1/status?who=1&room=%23", http.StatusBadRequest, nil, topic{}},
	} {
		rec := as(f.srv, testToken, http.MethodGet, tc.path, nil, "")
		if rec.Code != tc.code {
			t.Fatalf("%s: %d", tc.path, rec.Code)
		}
		if rec.Code != http.StatusOK {
			continue
		}
		var st struct {
			Who   []who  `json:"who"`
			Topic *topic `json:"topic"`
		}
		if err := json.Unmarshal(rec.Body.Bytes(), &st); err != nil {
			t.Fatalf("%s: %v", tc.path, err)
		}
		names := make([]string, 0, len(st.Who))
		for _, e := range st.Who {
			names = append(names, e.Name)
		}
		slices.Sort(names)
		if !slices.Equal(names, tc.who) || st.Topic == nil || *st.Topic != tc.topic {
			t.Errorf("%s: who %v, topic %+v", tc.path, names, st.Topic)
		}
	}
}
