package daemon

import (
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
	"github.com/horus14-wq/microagentIRC/internal/store"
)

func sendNotice(t *testing.T, f *fixture, headers map[string]string, body string, want int) core.NoticePage {
	t.Helper()
	rec := do(f.srv, http.MethodPost, "/v1/notices", headers, body)
	if rec.Code != want {
		t.Fatalf("notice returned %d, want %d", rec.Code, want)
	}
	var p core.NoticePage
	if want == 200 {
		if err := json.Unmarshal(rec.Body.Bytes(), &p); err != nil {
			t.Fatal(err)
		}
	}
	return p
}

func setupRoute(t *testing.T, f *fixture) (map[string]string, map[string]string) {
	t.Helper()
	id := join(t, f, "builder", "desk", 10, "")
	proof, grant := strings.Repeat("1", 64), strings.Repeat("2", 64)
	owner := map[string]string{headerSession: id, "X-Mairc-Inbox": proof}
	producer := map[string]string{"Authorization": "Notice " + grant}
	body := `{"action":"register","job":"check-1","ttl":60,"grant":"` + grant + `"}`
	sendNotice(t, f, map[string]string{"X-Mairc-Inbox": proof}, body, 403)
	deadline := sendNotice(t, f, owner, body, 200).Deadline
	if deadline != f.clock.Now().Add(time.Minute).UnixMilli() {
		t.Fatal("wrong deadline")
	}
	sendNotice(t, f, owner, body, 200)
	return owner, producer
}

const completion = `{"action":"report","state":"completed","update":"done","summary":"all clear"}`

func TestNoticeReplayAndOwnership(t *testing.T) {
	f := boundFixture(t)
	owner, producer := setupRoute(t, f)
	sendNotice(t, f, producer, `{"action":"poll"}`, 403)
	sendNotice(t, f, owner, completion, 403)
	if status := do(f.srv, http.MethodPost, "/mcp", producer, initializeBody).Code; status != 401 {
		t.Fatal("report grant acquired chat access")
	}
	sendNotice(t, f, producer, `{"action":"report","state":"progress","update":"p1","summary":"working"}`, 200)
	accepted := sendNotice(t, f, producer, completion, 200)
	if len(accepted.Items) != 1 || accepted.Items[0].Job != "check-1" {
		t.Fatal("wrong job")
	}
	again := sendNotice(t, f, producer, completion, 200)
	if again.Cursor != accepted.Cursor {
		t.Fatal("duplicate terminal")
	}
	sendNotice(t, f, producer, strings.ReplaceAll(completion, "all clear", "other"), 409)
	sendNotice(t, f, producer, strings.ReplaceAll(completion, "done", "other"), 409)
	if page := sendNotice(t, f, map[string]string{"X-Mairc-Inbox": strings.Repeat("3", 64)}, `{"action":"poll"}`, 200); len(page.Items) != 0 {
		t.Fatal("cross-inbox report")
	}
	if page := sendNotice(t, f, owner, `{"action":"hook"}`, 200); len(page.Items) != 1 || page.Cursor != accepted.Cursor {
		t.Fatal("coalescing or hook")
	}
	if page := sendNotice(t, f, owner, `{"action":"hook"}`, 200); len(page.Items) != 0 {
		t.Fatal("duplicate hook")
	}
	// Reopen the same database without any live sessions.
	if err := f.store.Close(); err != nil {
		t.Fatal(err)
	}
	reopened, err := store.Open(t.Context(), f.paths.DB)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = reopened.Close() }()
	f.srv = newServer(nil, nil, testToken, "test", nil, f.clock, func(string, ...any) {})
	if err = f.srv.useBindings(t.Context(), reopened); err != nil {
		t.Fatal(err)
	}
	delete(owner, headerSession)
	page := sendNotice(t, f, owner, `{"action":"poll"}`, 200)
	if page.Cursor != accepted.Cursor || len(page.Items) != 1 {
		t.Fatal("lost accepted completion")
	}
	sendNotice(t, f, owner, fmt.Sprintf(`{"action":"ack","cursor":%d}`, page.Cursor), 200)
	status := sendNotice(t, f, producer, `{"action":"status"}`, 200)
	if !status.Offered || !status.Acknowledged {
		t.Fatal("missing acknowledgement")
	}
	sendNotice(t, f, owner, `{"action":"revoke","job":"check-1"}`, 200)
	sendNotice(t, f, producer, completion, 404)
	if page = sendNotice(t, f, owner, fmt.Sprintf(`{"action":"poll","cursor":%d}`, page.Cursor), 200); !page.Gap {
		t.Fatal("lost gap")
	}
}

func TestNoticeResumeBeforeRename(t *testing.T) {
	f := boundFixture(t)
	owner, producer := setupRoute(t, f)
	const resume = `{"action":"resume"}`
	proof := owner["X-Mairc-Inbox"]
	sendNotice(t, f, map[string]string{"X-Mairc-Inbox": proof}, resume, 403)
	other := join(t, f, "other", "second", 21, "")
	sendNotice(t, f, map[string]string{headerSession: other, "X-Mairc-Inbox": proof}, resume, 404)
	reconnected := join(t, f, "builder", "desk", 22, "")
	sendNotice(t, f, map[string]string{headerSession: reconnected, "X-Mairc-Inbox": strings.Repeat("4", 64)}, resume, 404)
	owner[headerSession] = reconnected
	sendNotice(t, f, owner, resume, 200)
	sendNotice(t, f, owner, resume, 200)
	if got := call(t, f.srv, reconnected, "irc_name", `{"name":"fresh"}`); got != "you are fresh" {
		t.Fatal(got)
	}
	if rec := do(f.srv, http.MethodPost, "/v1/release", nil, `{"name":"builder"}`); rec.Code != 204 {
		t.Fatal(rec.Code)
	}
	sendNotice(t, f, producer, completion, 200)
	if page := sendNotice(t, f, owner, `{"action":"poll"}`, 200); len(page.Items) != 1 {
		t.Fatal("lost reattached completion")
	}
}

func TestNoticeFollowsOnlyRegisteringSessionRename(t *testing.T) {
	f := boundFixture(t)
	owner, producer := setupRoute(t, f)
	if got := call(t, f.srv, owner[headerSession], "irc_name", `{"name":"renamed"}`); got != "you are renamed" {
		t.Fatal(got)
	}
	join(t, f, "builder", "elsewhere", 20, "")
	if rec := do(f.srv, http.MethodPost, "/v1/release", nil, `{"name":"builder"}`); rec.Code != 204 {
		t.Fatal(rec.Code)
	}
	sendNotice(t, f, producer, completion, 200)
	sendNotice(t, f, owner, `{"action":"register","job":"another","ttl":60,"grant":"`+strings.Repeat("3", 64)+`"}`, 200)
	if rec := do(f.srv, http.MethodPost, "/v1/release", nil, `{"name":"renamed"}`); rec.Code != 204 {
		t.Fatal(rec.Code)
	}
	sendNotice(t, f, producer, completion, 404)
}

func TestNoticesSurviveReverseSeatReconnect(t *testing.T) {
	f := boundFixture(t)
	const seat = "@pc/cwd:/work"
	names := []string{"xray", "yank"}
	grants := []string{strings.Repeat("a", 64), strings.Repeat("b", 64)}
	inboxes := []string{strings.Repeat("1", 64), strings.Repeat("2", 64)}
	nameClient := func(i int) string {
		t.Helper()
		id, _ := attach(t, f, seat, 100+i)
		if got := call(t, f.srv, id, "irc_name", `{"name":"`+names[i]+`"}`); got != "you are "+names[i] {
			t.Fatal(got)
		}
		return id
	}
	for i := range names {
		headers := map[string]string{headerSession: nameClient(i), "X-Mairc-Inbox": inboxes[i]}
		sendNotice(t, f, headers, `{"action":"register","job":"same","ttl":120,"grant":"`+grants[i]+`"}`, 200)
	}
	// Both clients lose the daemon-assigned seat suffix. Their original shared seat
	// is claimed by the second client when the old sessions stop counting as live.
	f.clock.add(watchGrace + time.Second)
	second := nameClient(1)
	first := nameClient(0)
	for i, session := range []string{first, second} {
		headers := map[string]string{"Authorization": "Notice " + grants[i]}
		sendNotice(t, f, headers, strings.Replace(completion, "all clear", names[i], 1), 200)
		empty := sendNotice(t, f, map[string]string{headerSession: session, "X-Mairc-Inbox": strings.Repeat("3", 64)}, `{"action":"poll"}`, 200)
		if len(empty.Items) > 0 {
			t.Fatal("seat inherited an inbox")
		}
	}
	for i := range names {
		page := sendNotice(t, f, map[string]string{"X-Mairc-Inbox": inboxes[i]}, `{"action":"poll"}`, 200)
		if len(page.Items) != 1 || page.Items[0].Summary != names[i] {
			t.Fatalf("wrong inbox for %s", names[i])
		}
	}
}

func TestNoticeMachineRestrictions(t *testing.T) {
	f, token := machineFixture(t)
	_, id := attachAs(f, token, "@pc2/tmux:%1")
	if code, line := callAs(f, token, id, "irc_name", `{"name":"builder"}`); code != 200 || line != "you are builder" {
		t.Fatal(code, line)
	}
	owner := map[string]string{"Authorization": "Bearer " + token, headerSession: id, "X-Mairc-Inbox": strings.Repeat("1", 64)}
	grant := strings.Repeat("2", 64)
	producer := map[string]string{"Authorization": "Notice " + grant}
	body := `{"action":"register","job":"check","ttl":60,"grant":"` + grant + `"}`
	sendNotice(t, f, owner, body, 200)
	sendNotice(t, f, producer, completion, 200)
	for _, limit := range []core.SendLimit{{ReadOnly: true}, {To: []string{"peer"}}} {
		f.srv.setTokens(tokens{hub: testToken, machines: map[string]string{noticeDigest(token): "pc2"}, limits: map[string]core.SendLimit{"pc2": limit}})
		sendNotice(t, f, owner, body, 403)
		sendNotice(t, f, owner, `{"action":"hook"}`, 403)
		sendNotice(t, f, producer, completion, 404)
		sendNotice(t, f, producer, `{"action":"status"}`, 404)
	}
}

func TestNoticeAuthorityAndReplay(t *testing.T) {
	f := boundFixture(t)
	owner, producer := setupRoute(t, f)
	sendNotice(t, f, producer, strings.Replace(completion, `"summary"`, `"job":"unrelated","summary"`, 1), 400)
	sendNotice(t, f, owner, `{"action":"poll","wait_ms":3001}`, 400)
	sendNotice(t, f, owner, `{"action":"register","job":"check-1","ttl":61,"grant":"`+strings.Repeat("2", 64)+`"}`, 409)
	sendNotice(t, f, owner, `{"action":"check"}`, 200)
	result := make(chan string, 1)
	go func() {
		rec := do(f.srv, http.MethodPost, "/v1/notices", owner, `{"action":"poll","wait_ms":3000}`)
		result <- rec.Body.String()
	}()
	sendNotice(t, f, producer, completion, 200)
	if got := <-result; !strings.Contains(got, "all clear") {
		t.Fatal("missing long poll result")
	}
	// The old bearer was reclassified as a machine token. No previous route follows it.
	f.srv.setTokens(tokens{hub: "replacement", machines: map[string]string{noticeDigest(testToken): "desk"}})
	sendNotice(t, f, producer, completion, 404)
	if page := sendNotice(t, f, owner, `{"action":"poll"}`, 200); len(page.Items) > 0 {
		t.Fatal("route followed old token")
	}
	f.srv.setTokens(tokens{hub: "replacement"})
	sendNotice(t, f, producer, completion, 404)
	sendNotice(t, f, owner, `{"action":"poll"}`, 401)
}

func TestNoticeTerminalRaceAndReassignment(t *testing.T) {
	f := boundFixture(t)
	owner, producer := setupRoute(t, f)
	codes := make(chan int, 2)
	var group sync.WaitGroup
	for _, state := range []string{"completed", "failed"} {
		group.Go(func() {
			codes <- do(f.srv, http.MethodPost, "/v1/notices", producer, strings.ReplaceAll(completion, "completed", state)).Code
		})
	}
	group.Wait()
	a, b := <-codes, <-codes
	if min(a, b) != 200 || max(a, b) != 409 {
		t.Fatalf("race returned %d and %d", a, b)
	}
	if r := do(f.srv, http.MethodPost, "/v1/release", nil, `{"name":"builder"}`); r.Code != 204 {
		t.Fatalf("release %d", r.Code)
	}
	join(t, f, "builder", "elsewhere", 11, "")
	sendNotice(t, f, producer, completion, 404)
	if p := sendNotice(t, f, owner, `{"action":"poll"}`, 200); len(p.Items) != 0 {
		t.Fatal("name release kept notices")
	}
}

func TestNoticeQuotaAndExpiry(t *testing.T) {
	f := boundFixture(t)
	owner, producer := setupRoute(t, f)
	for i := range 21 {
		code := 200
		if i == 20 {
			code = 429
		}
		sendNotice(t, f, producer, fmt.Sprintf(`{"action":"report","update":"%d","state":"progress","summary":"working"}`, i), code)
	}
	p := sendNotice(t, f, producer, completion, 200)
	f.clock.add(time.Minute)
	sendNotice(t, f, producer, completion, 404)
	if len(sendNotice(t, f, owner, `{"action":"poll"}`, 200).Items) != 1 {
		t.Fatal("report expiry lost terminal result")
	}
	f.clock.add(24 * time.Hour)
	if err := f.store.PruneCoordination(t.Context(), f.clock.Now()); err != nil {
		t.Fatal(err)
	}
	if _, err := f.store.NoticeIssuer(t.Context(), noticeDigest(strings.Repeat("2", 64))); !errors.Is(err, core.ErrNoRoute) {
		t.Fatal("expired grant retained")
	}
	page := sendNotice(t, f, owner, fmt.Sprintf(`{"action":"poll","cursor":%d}`, p.Cursor), 200)
	if len(page.Items) > 0 || !page.Gap {
		t.Fatal("expired notification")
	}
}
