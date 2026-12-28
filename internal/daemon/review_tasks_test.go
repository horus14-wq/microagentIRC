package daemon

import (
	"encoding/json"
	"fmt"
	"maps"
	"net/http"
	"strings"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

const (
	reviewMeta = `"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",` +
		`"io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}}}`
	taskInvite = `"name":"irc_review","arguments":{"to":"peer","text":"review change","op":"ask-1"}`
)

type taskReply struct {
	ResultType     string
	TaskID         string
	Status         string
	TTLMS          int64
	PollIntervalMS int64
	CreatedAt      time.Time
	LastUpdatedAt  time.Time
	Tools          []struct{ Name string }
	Capabilities   struct{ Extensions map[string]json.RawMessage }
	Meta           struct {
		Review struct {
			State    string
			Reply    string
			Deadline time.Time
			Revision int64
		} `json:"mairc/review"`
	} `json:"_meta"`
	IsError bool
	Result  *struct {
		ResultType        string
		StructuredContent core.Review
	}
}

func taskRPC(t *testing.T, f *fixture, auth map[string]string, method, meta, params string, wantCode int) taskReply {
	t.Helper()
	h := map[string]string{headerProtocolVersion: "2026-07-28", headerMethod: method}
	if method == "tools/call" {
		h[headerName] = "irc_review"
	}
	maps.Copy(h, auth)
	if params != "" {
		params += ","
	}
	body := fmt.Sprintf(`{"jsonrpc":"2.0","id":8,"method":%q,"params":{%s%s}}`, method, params, meta)
	rec := do(f.srv, http.MethodPost, "/mcp", h, body)
	var rpc struct {
		ID     int
		Result *taskReply
		Error  struct{ Code int }
	}
	if rec.Code != 200 || json.Unmarshal(rec.Body.Bytes(), &rpc) != nil || rpc.ID != 8 || rpc.Error.Code != wantCode ||
		(rpc.Result == nil) != (wantCode != 0) {
		t.Fatalf("%s: expected code %d, got %d %s", method, wantCode, rec.Code, rec.Body.String())
	}
	if key := h[reviewKeyHeader]; key != "" && (rec.Header().Get("Cache-Control") != "no-store" || strings.Contains(rec.Body.String(), key)) {
		t.Fatal("review credential exposed or cacheable response")
	}
	if rpc.Result != nil {
		return *rpc.Result
	}
	return taskReply{}
}

func reviewPair(t *testing.T, f *fixture) (map[string]string, map[string]string) {
	t.Helper()
	author := map[string]string{headerSession: join(t, f, "author", "desk", 1, ""), reviewKeyHeader: strings.Repeat("1", 64)}
	peer := map[string]string{headerSession: join(t, f, "peer", "desk2", 2, ""), reviewKeyHeader: strings.Repeat("2", 64)}
	reviewCall(t, f, author, bindReview, 200)
	reviewCall(t, f, peer, bindReview, 200)
	return author, peer
}

func TestReviewTaskNegotiation(t *testing.T) {
	f := boundFixture(t)
	author, peer := reviewPair(t, f)
	stranger := map[string]string{reviewKeyHeader: strings.Repeat("3", 64)}
	for _, tc := range []struct {
		headers map[string]string
		meta    string
		bound   bool
		count   int
	}{
		{nil, reviewMeta, false, 4},
		{stranger, reviewMeta, false, 4},
		{author, modernMeta, true, 4},
		{author, reviewMeta, true, 5},
	} {
		discovery := taskRPC(t, f, tc.headers, "server/discover", tc.meta, "", 0)
		list := taskRPC(t, f, tc.headers, "tools/list", tc.meta, "", 0)
		_, tasks := discovery.Capabilities.Extensions["io.modelcontextprotocol/tasks"]
		if tasks != tc.bound || len(list.Tools) != tc.count || (tc.headers != nil && (list.TTLMS != 0 || discovery.TTLMS != 0)) {
			t.Fatalf("wrong discovery or catalogue: %+v %+v", discovery, list)
		}
	}
	for _, meta := range []string{modernMeta, strings.Replace(reviewMeta, `tasks":{}`, `tasks":null`, 1)} {
		taskRPC(t, f, author, "tools/call", meta, taskInvite, -32021)
	}
	taskRPC(t, f, nil, "tools/call", reviewMeta, taskInvite, -32024)
	for _, bad := range []string{
		`"op":"dup"`, `"ttl":null`, `"ttl":0`, `"ttl":86401`, `"To":"other"`, `"owner":"other"`,
	} {
		taskRPC(t, f, author, "tools/call", reviewMeta, strings.TrimSuffix(taskInvite, "}")+","+bad+"}", -32602)
	}
	for _, bad := range []string{" ", "one\ntwo", strings.Repeat("界", 257)} {
		taskRPC(t, f, author, "tools/call", reviewMeta, strings.Replace(taskInvite, `"review change"`, fmt.Sprintf("%q", bad), 1), -32602)
	}
	if items := reviewCall(t, f, peer, checkInbox, 200); len(items) != 0 {
		t.Fatal("invalid call created an invitation")
	}
	author[headerName] = "irc_send"
	out := taskRPC(t, f, author, "tools/call", reviewMeta, `"name":"irc_send","arguments":{"text":"ordinary message","to":"peer"}`, 0)
	if out.IsError || out.ResultType != "complete" || out.TaskID != "" {
		t.Fatal("ordinary chat returned a task or failed", out)
	}
}

func TestReviewTaskOwnershipAndCancel(t *testing.T) {
	f := boundFixture(t)
	author, peer := reviewPair(t, f)
	created := taskRPC(t, f, author, "tools/call", reviewMeta, taskInvite, 0)
	if created.ResultType != "task" || created.Status != "working" || created.PollIntervalMS <= 0 || created.TTLMS != core.ReviewRetentionMS ||
		!created.CreatedAt.Equal(f.clock.Now()) || !created.Meta.Review.Deadline.Equal(f.clock.Now().Add(time.Hour)) {
		t.Fatalf("invalid task: %+v", created)
	}
	if retry := taskRPC(t, f, author, "tools/call", reviewMeta, taskInvite, 0); retry.TaskID != created.TaskID {
		t.Fatal("retry created a second invitation")
	}
	if changed := taskRPC(t, f, author, "tools/call", reviewMeta, strings.Replace(taskInvite, "review change", "other", 1), 0); !changed.IsError || changed.ResultType != "complete" {
		t.Fatal("conflicting operation must be a tool error")
	}
	if got := reviewCall(t, f, peer, checkInbox, 200); len(got) != 1 || got[0].ID != created.TaskID {
		t.Fatal("wrong inbox after retry")
	}
	params := fmt.Sprintf(`"taskId":%q`, created.TaskID)
	delete(author, headerSession)
	for _, method := range []string{"tasks/get", "tasks/cancel", "tasks/update"} {
		p := params
		if method == "tasks/update" {
			p += `,"inputResponses":{"other":{"value":"done"}}`
		}
		taskRPC(t, f, author, method, modernMeta, p, -32021)
		taskRPC(t, f, nil, method, reviewMeta, p, -32024)
		taskRPC(t, f, peer, method, reviewMeta, p, -32023)
		taskRPC(t, f, map[string]string{reviewKeyHeader: strings.Repeat("3", 64)}, method, reviewMeta, p, -32023)
	}
	taskRPC(t, f, author, "tasks/cancel", reviewMeta, params+","+params, -32602)
	taskRPC(t, f, author, "tasks/update", reviewMeta, params+`,"inputResponses":[]`, -32602)
	taskRPC(t, f, author, "tasks/update", reviewMeta, params+`,"inputResponses":{"approval":true}`, 0)
	if got := taskRPC(t, f, author, "tasks/get", reviewMeta, params, 0); got.Status != "working" || got.Meta.Review.Revision != 1 {
		t.Fatal("unrelated input or foreign credential changed state", got)
	}
	f.clock.add(4 * time.Second)
	for range 2 {
		ack := taskRPC(t, f, author, "tasks/cancel", reviewMeta, params, 0)
		if ack.ResultType != "complete" || ack.TaskID != "" {
			t.Fatal("invalid cancel acknowledgement")
		}
	}
	got := taskRPC(t, f, author, "tasks/get", reviewMeta, params, 0)
	if got.Status != "cancelled" || got.Result != nil || got.Meta.Review.Revision != 2 || got.TTLMS != core.ReviewRetentionMS+4000 {
		t.Fatal("wrong terminal state", got)
	}
	f.clock.add(24 * time.Hour)
	taskRPC(t, f, author, "tasks/get", reviewMeta, params, -32023)
}

func TestReviewTaskOutcomes(t *testing.T) {
	for _, outcome := range []string{"declined", "failed", "expired"} {
		t.Run(outcome, func(t *testing.T) {
			f := boundFixture(t)
			author, peer := reviewPair(t, f)
			id := taskRPC(t, f, author, "tools/call", reviewMeta, taskInvite, 0).TaskID
			params := fmt.Sprintf(`"taskId":%q`, id)
			respond := func(revision int, state, text string) {
				t.Helper()
				body := fmt.Sprintf(`{"action":"respond","id":%q,"revision":%d,"state":%q,"text":%q,"op":%q}`,
					id, revision, state, text, state)
				reviewCall(t, f, peer, body, 200)
			}
			switch outcome {
			case "declined":
				respond(1, outcome, "busy")
			case "failed":
				respond(1, "accepted", "")
				respond(2, "progress", "checking")
				poll := taskRPC(t, f, author, "tasks/get", reviewMeta, params, 0)
				if poll.Status != "working" || poll.Meta.Review.Reply != "checking" || poll.Meta.Review.Revision != 3 || poll.Result != nil {
					t.Fatal("progress was lost or completed the task", poll)
				}
				respond(3, outcome, "missing files")
			case "expired":
				f.clock.add(time.Hour)
			}
			taskRPC(t, f, author, "tasks/cancel", reviewMeta, params, 0)
			poll := taskRPC(t, f, author, "tasks/get", reviewMeta, params, 0)
			if poll.Status != "completed" || poll.Result == nil || poll.Result.ResultType != "complete" ||
				poll.Result.StructuredContent.State != outcome || poll.Result.StructuredContent.ID != id ||
				!poll.LastUpdatedAt.Equal(f.clock.Now()) {
				t.Fatal("peer outcome was lost", poll)
			}
		})
	}
}

func TestReviewTaskLivePermissions(t *testing.T) {
	f, token := machineFixture(t)
	role := &core.MachinePolicy{Role: "writer", Reviews: true, Send: "private", Recipients: []string{"peer"}, SendsPerMinute: 1}
	f.srv.setTokens(policyTokens(token, role))
	_, id := attachAs(f, token, "@pc2/tmux:%1")
	if _, got := callAs(f, token, id, "irc_name", `{"name":"author"}`); got != "you are author" {
		t.Fatal(got)
	}
	author := map[string]string{"Authorization": "Bearer " + token, headerSession: id, reviewKeyHeader: strings.Repeat("1", 64)}
	peer := map[string]string{headerSession: join(t, f, "peer", "terminal", 2, ""), reviewKeyHeader: strings.Repeat("2", 64)}
	reviewCall(t, f, author, bindReview, 200)
	reviewCall(t, f, peer, bindReview, 200)
	taskRPC(t, f, author, "tools/call", reviewMeta, strings.Replace(taskInvite, "peer", "other", 1), -32024)
	limited := seatSettings()
	limited.MaxPrivateLen = 4
	f.srv.reviewSettings = func() core.Settings { return limited }
	taskRPC(t, f, author, "tools/call", reviewMeta, taskInvite, -32602)
	f.srv.reviewSettings = seatSettings
	created := taskRPC(t, f, author, "tools/call", reviewMeta, taskInvite, 0)
	if retry := taskRPC(t, f, author, "tools/call", reviewMeta, taskInvite, 0); created.TaskID == "" || retry.TaskID != created.TaskID {
		t.Fatal("retry failed at the send limit")
	}
	if next := taskRPC(t, f, author, "tools/call", reviewMeta, strings.Replace(taskInvite, "ask-1", "ask-2", 1), 0); !next.IsError {
		t.Fatal("task bypassed the send limit")
	}
	params := fmt.Sprintf(`"taskId":%q`, created.TaskID)
	f.srv.setTokens(policyTokens(token, &core.MachinePolicy{Role: "writer", Send: "private"}))
	if list := taskRPC(t, f, author, "tools/list", reviewMeta, "", 0); len(list.Tools) != 4 || list.TTLMS != 0 {
		t.Fatal("revoked task tool still advertised or stale permissions cached")
	}
	taskRPC(t, f, author, "tasks/get", reviewMeta, params, -32024)
	taskRPC(t, f, author, "tasks/cancel", reviewMeta, params, -32024)
	f.srv.setTokens(policyTokens(token, role))
	if got := taskRPC(t, f, author, "tasks/get", reviewMeta, params, 0); got.Status != "working" {
		t.Fatal("revoked request changed the review")
	}
	if rec := do(f.srv, http.MethodPost, "/v1/release", nil, `{"name":"peer"}`); rec.Code != 204 {
		t.Fatal(rec.Code)
	}
	taskRPC(t, f, author, "tasks/get", reviewMeta, params, -32023)
}
