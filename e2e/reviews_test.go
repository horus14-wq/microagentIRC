package e2e

import (
	"encoding/json"
	"fmt"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

func (r *remote) reviews(key, body string) []core.Review {
	r.w.t.Helper()
	status, _, text := r.w.postAs(r.bearer(), "/v1/reviews", map[string]string{
		"Mcp-Session-Id": r.id, "X-Mairc-Review": key,
	}, body)
	var page core.ReviewPage
	if status != http.StatusOK || json.Unmarshal([]byte(text), &page) != nil || page.Items == nil {
		r.w.t.Fatalf("review %s: %d %q", body, status, text)
	}
	return page.Items
}

const tasksExtension = "io.modelcontextprotocol/tasks"

type reviewResult struct {
	ResultType   string
	Capabilities struct {
		Extensions map[string]json.RawMessage
	}
	Tools  []struct{ Name string }
	TaskID string
	Status string
	Result struct {
		IsError           bool
		StructuredContent core.Review
	}
}

func (a *agent) reviewRequest(method string, params map[string]any) reviewResult {
	a.w.t.Helper()
	params["_meta"] = map[string]any{
		"io.modelcontextprotocol/protocolVersion": "2026-07-28",
		"io.modelcontextprotocol/clientCapabilities": map[string]any{
			"extensions": map[string]any{tasksExtension: map[string]any{}},
		},
	}
	raw := a.request(method, params)
	var result reviewResult
	if err := json.Unmarshal(raw, &result); err != nil {
		a.w.t.Fatalf("%s: %v: %s", method, err, raw)
	}
	return result
}

// TestReviewTaskSurvivesRestart retrieves the peer's exact reply after both the daemon and shim restart.
func TestReviewTaskSurvivesRestart(t *testing.T) {
	w := newWorld(t, nil)
	author := w.remoteAgent("author-seat", 1001, "author")
	peer := w.remoteAgent("peer-seat", 1002, "peer")
	ownerKey, peerKey := strings.Repeat("1", 64), strings.Repeat("2", 64)
	author.reviews(ownerKey, `{"action":"bind"}`)
	peer.reviews(peerKey, `{"action":"bind"}`)
	path := filepath.Join(w.home, "review.key")
	if err := os.WriteFile(path, []byte(ownerKey+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	env := "MAIRC_REVIEW_KEY_FILE=" + path
	legacy := w.newAgent("legacy-seat", env)
	var catalog reviewResult
	if raw := legacy.request("tools/list", map[string]any{}); json.Unmarshal(raw, &catalog) != nil ||
		len(catalog.Tools) != 4 || strings.Contains(string(raw), "irc_review") {
		t.Fatalf("legacy catalog: %s", raw)
	}
	legacy.close()

	client := w.stdio("request-seat", env)
	discovery := client.reviewRequest("server/discover", map[string]any{})
	if discovery.ResultType != "complete" || discovery.Capabilities.Extensions[tasksExtension] == nil {
		t.Fatalf("missing Tasks extension: %+v", discovery)
	}
	list := client.reviewRequest("tools/list", map[string]any{})
	if list.ResultType != "complete" || len(list.Tools) != 5 || list.Tools[4].Name != "irc_review" {
		t.Fatalf("modern catalog: %+v", list)
	}
	task := client.reviewRequest("tools/call", map[string]any{
		"name":      "irc_review",
		"arguments": map[string]any{"to": "peer", "text": "review change", "ttl": 300, "op": "ask-1"},
	})
	if task.ResultType != "task" || task.Status != "working" || task.TaskID == "" {
		t.Fatalf("review task: %+v", task)
	}
	inbox := peer.reviews(peerKey, `{"action":"inbox"}`)
	if len(inbox) != 1 || inbox[0].ID != task.TaskID || inbox[0].From != "author" ||
		inbox[0].To != "peer" || inbox[0].Text != "review change" || inbox[0].State != "pending" ||
		inbox[0].Revision != 1 || inbox[0].DeadlineMS-inbox[0].CreatedMS != 300_000 {
		t.Fatalf("invitation: %+v", inbox)
	}
	respond := func(revision int64, state, reply string) core.Review {
		t.Helper()
		items := peer.reviews(peerKey, fmt.Sprintf(
			`{"action":"respond","id":%q,"revision":%d,"state":%q,"text":%q,"op":%q}`,
			task.TaskID, revision, state, reply, state))
		if len(items) != 1 || items[0].ID != task.TaskID || items[0].State != state ||
			items[0].Revision != revision+1 || items[0].Reply != reply {
			t.Fatalf("%s: %+v", state, items)
		}
		return items[0]
	}
	respond(1, "accepted", "")
	completed := respond(2, "completed", "checks passed")

	w.stopDaemon()
	w.startDaemon()
	// The old session is gone. A live shim must reinitialize and retain the
	// review credential on the retry without creating another invitation.
	resumed := client.reviewRequest("tasks/get", map[string]any{"taskId": task.TaskID})
	if resumed.Status != "completed" || resumed.Result.StructuredContent != completed {
		t.Fatalf("after daemon restart: %+v, want %+v", resumed, completed)
	}
	client.close()
	reconnected := w.stdio("reconnected-seat", env)
	got := reconnected.reviewRequest("tasks/get", map[string]any{"taskId": task.TaskID})
	if got.ResultType != "complete" || got.Status != "completed" || got.Result.IsError ||
		got.Result.StructuredContent != completed {
		t.Fatalf("after restart: %+v, want %+v", got, completed)
	}
}
