package daemon

import (
	"bufio"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/config"
	"github.com/horus14-wq/microagentIRC/internal/core"
)

func policyTokens(token string, role *core.MachinePolicy) tokens {
	return tokens{hub: testToken, machines: map[string]string{config.HashToken(token): "pc2"}, policies: map[string]*core.MachinePolicy{"pc2": role}}
}

func TestRoleReloadAndRemoval(t *testing.T) {
	f, token := machineFixture(t)
	path := f.paths.Token
	if err := config.WriteToken(path, testToken); err != nil {
		t.Fatal(err)
	}
	write := func(file, body string) {
		t.Helper()
		if err := os.WriteFile(file, []byte(body), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	write(config.MachinesPath(path), `{"pc2":{"sha256":"`+config.HashToken(token)+`","created":"x"}}`)
	const rules = `{"version":1,"roles":{"view":{"rooms":["#all"],"send":"none"}},"machines":{"pc2":"view"}}`
	policy := config.PolicyPath(path)
	write(policy, rules)
	f.srv.loadTokens = func() (tokens, error) { return loadTokens(path, f.clock.Now()) }
	reload := func(code int) {
		t.Helper()
		if rec := do(f.srv, http.MethodPost, "/v1/reload", nil, ""); rec.Code != code {
			t.Fatalf("reload got %d %s", rec.Code, rec.Body.String())
		}
	}
	_, id := attachAs(f, token, "@pc2/tmux:%1")
	if _, got := callAs(f, token, id, "irc_name", `{"name":"reader"}`); got != "you are reader" {
		t.Fatal(got)
	}
	reload(204)
	denied := func() {
		t.Helper()
		if _, got := callAs(f, token, id, "irc_send", `{"text":"forbidden"}`); got != "room not allowed" {
			t.Fatalf("policy lost: %s", got)
		}
	}
	denied()
	write(policy, `{"version":1,"roles":{}}`)
	reload(400)
	denied()
	// Losing the file during a live update cannot silently reopen access.
	f.srv.loadTokens = func() (tokens, error) {
		return tokens{hub: testToken, machines: map[string]string{config.HashToken(token): "pc2"}}, nil
	}
	reload(400)
	denied()
	f.srv.loadTokens = func() (tokens, error) { return loadTokens(path, f.clock.Now()) }
	write(config.MachinesPath(path), `{}`)
	reload(400)
	if code, _ := callAs(f, token, id, "irc_who", `{}`); code != 401 {
		t.Fatalf("invalid policy masked revocation: %d", code)
	}
	write(config.MachinesPath(path), `{"pc2":{"sha256":"`+config.HashToken(token)+`","created":"x"}}`)
	write(policy, `{"version":1,"roles":{},"machines":{}}`)
	reload(204)
	if code, _ := attachAs(f, token, "@pc2/tmux:%1"); code != 401 {
		t.Fatal("unlisted machine gained access")
	}
}

func TestRoleBudgetAndReplay(t *testing.T) {
	f, token := machineFixture(t)
	var audit []string
	f.srv.logf = func(format string, args ...any) {
		if strings.HasPrefix(format, "audit refused ") {
			audit = append(audit, fmt.Sprintf(format, args...))
		}
	}
	role := &core.MachinePolicy{Role: "writer", Rooms: []string{"all"}, Send: "both", SendsPerMinute: 1}
	f.srv.setTokens(policyTokens(token, role))
	_, id := attachAs(f, token, "@pc2/tmux:%1")
	_, other := attachAs(f, token, "@pc2/tmux:%2")
	callAs(f, token, id, "irc_name", `{"name":"writer"}`)
	callAs(f, token, other, "irc_name", `{"name":"second"}`)
	join(t, f, "reader", "desk", 33, "")
	send := func() string {
		headers := map[string]string{headerSession: id, headerProtocolVersion: "2026-07-28", headerMethod: "tools/call", headerName: "irc_send"}
		body := `{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"irc_send","arguments":{"to":"reader","text":"ready?"},` +
			strings.TrimSuffix(modernMeta, "}") + `,"mairc/message":{"v":1,"kind":"ask","id":"m1","corr":"check"}}}}`
		return modernText(t, as(f.srv, token, http.MethodPost, "/mcp", headers, body))
	}
	if got := send(); got != "sent" {
		t.Fatal(got)
	}
	if got := send(); got != "sent" {
		t.Fatal("retry charged twice", got)
	}
	f.srv.setTokens(policyTokens(token, role))
	if _, got := callAs(f, token, other, "irc_send", `{"text":"hidden report","to":"reader"}`); got != "send budget exhausted" {
		t.Fatalf("budget was not shared: %q", got)
	}
	restricted := *role
	restricted.Send = "rooms"
	f.srv.setTokens(policyTokens(token, &restricted))
	if got := send(); got != "pm off" {
		t.Fatal("receipt bypassed policy", got)
	}
	if strings.Join(audit, "\n") != "audit refused /mcp 429 token=machine:pc2\naudit refused /mcp 403 token=machine:pc2" {
		t.Fatalf("unexpected refusal log: %q", audit)
	}
	f.clock.add(time.Minute)
	if _, got := callAs(f, token, other, "irc_send", `{"text":"new window"}`); got != "sent" {
		t.Fatal(got)
	}
}

func TestRoleBudgetConcurrency(t *testing.T) {
	var b sendBudgets
	now := newClock().Now()
	var group sync.WaitGroup
	accepted := make(chan func(bool), 16)
	for range 16 {
		group.Go(func() {
			finish, err := b.reserve("pc2", 3, now)
			if err == nil {
				accepted <- finish
			}
		})
	}
	group.Wait()
	close(accepted)
	if len(accepted) != 3 {
		t.Fatalf("reserved %d", len(accepted))
	}
	for finish := range accepted {
		finish(false)
		finish(false)
	}
	for range 3 {
		finish, err := b.reserve("pc2", 3, now)
		if err != nil {
			t.Fatal(err)
		}
		finish(true)
		finish(false)
	}
	if _, err := b.reserve("pc2", 3, now); err == nil {
		t.Fatal("double rollback reopened a slot")
	}
}

func TestRoomStreamEndsOnRoleChange(t *testing.T) {
	f, token := machineFixture(t)
	role := &core.MachinePolicy{Role: "reader", Rooms: []string{"all"}, Send: "none"}
	f.srv.setTokens(policyTokens(token, role))
	_, id := attachAs(f, token, "@pc2/tmux:%1")
	callAs(f, token, id, "irc_name", `{"name":"reader"}`)
	ts := httptest.NewServer(f.srv)
	defer ts.Close()
	headers, body := eventRequest("events/stream", "mairc.room", "", `"arguments":{"room":"#all"},`)
	req, err := http.NewRequestWithContext(t.Context(), http.MethodPost, ts.URL+"/mcp", strings.NewReader(body))
	if err != nil {
		t.Fatal(err)
	}
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	req.Header.Set(headerSession, id)
	req.Header.Set("Authorization", "Bearer "+token)
	client := ts.Client()
	client.Timeout = 5 * time.Second
	resp, err := client.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = resp.Body.Close() }()
	reader := bufio.NewReader(resp.Body)
	if line, err := reader.ReadString('\n'); err != nil || !strings.Contains(line, "events/active") {
		t.Fatalf("not active: %q %v", line, err)
	}
	if _, err := reader.ReadString('\n'); err != nil {
		t.Fatal(err)
	}
	changed := *role
	changed.Rooms = []string{"docs"}
	f.srv.setTokens(policyTokens(token, &changed))
	if rest, err := io.ReadAll(reader); err != nil || len(rest) > 0 {
		t.Fatalf("stream after restriction: %s %v", rest, err)
	}
}

func TestRoleNoticeAndHook(t *testing.T) {
	f, token := machineFixture(t)
	role := &core.MachinePolicy{Role: "member", Rooms: []string{"all"}, Send: "both", Notices: true}
	f.srv.setTokens(policyTokens(token, role))
	_, id := attachAs(f, token, "@pc2/tmux:%1")
	callAs(f, token, id, "irc_name", `{"name":"reader"}`)
	grant := strings.Repeat("3", 64)
	owner := map[string]string{"Authorization": "Bearer " + token, headerSession: id, "X-Mairc-Inbox": strings.Repeat("4", 64)}
	producer := map[string]string{"Authorization": "Notice " + grant}
	probe := map[string]string{"Authorization": "Bearer " + token}
	sendNotice(t, f, probe, `{"action":"check"}`, 200)
	sendNotice(t, f, owner, fmt.Sprintf(`{"action":"register","job":"test","grant":"%s","ttl":60}`, grant), 200)
	sendNotice(t, f, producer, completion, 200)
	writer := join(t, f, "writer", "desk", 20, "")
	if got := call(t, f.srv, writer, "irc_send", `{"topic":true,"text":"private-topic"}`); got != "topic set" {
		t.Fatal(got)
	}
	changed := *role
	changed.Rooms = []string{"docs"}
	changed.Notices = false
	f.srv.setTokens(policyTokens(token, &changed))
	sendNotice(t, f, probe, `{"action":"check"}`, 403)
	sendNotice(t, f, producer, `{"action":"status"}`, 404)
	sendNotice(t, f, owner, `{"action":"poll"}`, 403)
	for _, seat := range []string{"@pc2/tmux:%1", "@pc2/tmux:%3"} {
		rec := as(f.srv, token, http.MethodPost, "/v1/hook", nil, fmt.Sprintf(`{"seat":"%s","event":"SessionStart"}`, seat))
		if rec.Code != 200 && rec.Code != 204 || strings.Contains(rec.Body.String(), "private-topic") {
			t.Fatal("denied topic visible in hook", rec.Body.String())
		}
	}
	if rec := as(f.srv, token, http.MethodGet, "/v1/tail", nil, ""); rec.Code != 403 {
		t.Fatal("tail")
	}
	if rec := as(f.srv, token, http.MethodGet, "/v1/status?who=1", nil, ""); rec.Code != 403 {
		t.Fatal("status")
	}
	for _, mode := range []core.SendLimit{{ReadOnly: true}, {To: []string{"reader"}}} {
		restricted := policyTokens(token, role)
		restricted.limits = map[string]core.SendLimit{"pc2": mode}
		f.srv.setTokens(restricted)
		sendNotice(t, f, probe, `{"action":"check"}`, 403)
	}
}
