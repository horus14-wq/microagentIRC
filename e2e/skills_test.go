package e2e

import (
	"bufio"
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/store"
	"github.com/horus14-wq/microagentIRC/skills"
)

func TestSkillOverStdioAndHTTP(t *testing.T) {
	w := newWorld(t, nil)
	agent := w.newAgent("resource-agent")
	joined := agent.join()
	agent.ok("irc_send", map[string]any{"text": "shared goal", "topic": true})
	db, err := store.Open(t.Context(), filepath.Join(w.home, "mairc.db"))
	if err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 51; i++ {
		if err := db.UpsertAgent(t.Context(), fmt.Sprintf("member%02d", i), "", time.Now()); err != nil {
			t.Fatal(err)
		}
	}
	if err := db.Close(); err != nil {
		t.Fatal(err)
	}
	cmd := exec.CommandContext(context.Background(), binary, "stdio")
	cmd.Env = w.env("MAIRC_SEAT=skill-test")
	in, err := cmd.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	out, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = in.Close(); _ = cmd.Wait() })
	reader := bufio.NewReader(out)
	for _, transport := range []string{"stdio", "http"} {
		t.Run(transport, func(t *testing.T) {
			call := func(method, fields string) map[string]any {
				t.Helper()
				body := `{"jsonrpc":"2.0","id":1,"method":"` + method + `","params":{` + fields + modernMeta + `}}`
				var raw []byte
				if transport == "stdio" {
					if _, err := io.WriteString(in, body+"\n"); err != nil {
						t.Fatal(err)
					}
					line, err := reader.ReadBytes('\n')
					if err != nil {
						t.Fatal(err)
					}
					raw = line
				} else {
					req, err := http.NewRequestWithContext(t.Context(), http.MethodPost, w.base+"/mcp", strings.NewReader(body))
					if err != nil {
						t.Fatal(err)
					}
					req.Header.Set("Authorization", "Bearer "+w.token())
					req.Header.Set("Content-Type", "application/json")
					req.Header.Set("MCP-Protocol-Version", "2026-07-28")
					req.Header.Set("Mcp-Method", method)
					resp, err := http.DefaultClient.Do(req)
					if err != nil {
						t.Fatal(err)
					}
					defer func() { _ = resp.Body.Close() }()
					raw, err = io.ReadAll(resp.Body)
					if err != nil || resp.StatusCode != 200 {
						t.Fatalf("HTTP %d: %s %v", resp.StatusCode, raw, err)
					}
				}
				var reply map[string]any
				if err := json.Unmarshal(raw, &reply); err != nil {
					t.Fatalf("%s: %v", raw, err)
				}
				return reply
			}
			discover := call("server/discover", "")["result"].(map[string]any)["capabilities"].(map[string]any)
			extensions := discover["extensions"].(map[string]any)
			if discover["resources"] == nil || extensions["io.modelcontextprotocol/skills"] == nil || extensions["io.modelcontextprotocol/events"] == nil {
				t.Fatalf("capabilities: %v", discover)
			}
			listed := call("skills/list", "")["result"].(map[string]any)["skills"].([]any)[0].(map[string]any)
			uri := listed["uri"].(string)
			get := call("skills/get", `"uri":"`+uri+`",`)["result"].(map[string]any)["skill"]
			a, _ := json.Marshal(listed)
			b, _ := json.Marshal(get)
			if !bytes.Equal(a, b) {
				t.Fatalf("list and get differ: %s %s", a, b)
			}
			content := call("resources/read", `"uri":"`+uri+`",`)["result"].(map[string]any)["contents"].([]any)[0].(map[string]any)["text"].(string)
			digest := sha256.Sum256([]byte(content))
			manifest := listed["resources"].([]any)[0].(map[string]any)
			if content != skills.Mairc() || manifest["digest"] != fmt.Sprintf("sha256:%x", digest) {
				t.Fatal("skill bytes or digest differ")
			}
			for _, method := range []string{"skills/get", "resources/read"} {
				if call(method, `"uri":"skill://unknown/SKILL.md",`)["error"].(map[string]any)["code"] != float64(-32602) {
					t.Fatal("unknown URI accepted")
				}
			}
			for uri, expected := range map[string]string{
				"mairc://limits":            `"public_enabled":true`,
				"mairc://rooms/all/topic":   "shared goal",
				"mairc://rooms/all/members": "member",
			} {
				result := call("resources/read", `"uri":"`+uri+`",`)["result"].(map[string]any)
				content := result["contents"].([]any)[0].(map[string]any)["text"].(string)
				if !strings.Contains(content, expected) {
					t.Fatalf("%s: %s", uri, content)
				}
			}
			if call("resources/read", `"uri":"mairc://rooms/../topic",`)["error"].(map[string]any)["code"] != float64(-32602) {
				t.Fatal("invalid room URI accepted")
			}
			read := func(uri string) map[string]any {
				res := call("resources/read", `"uri":"`+uri+`",`)["result"].(map[string]any)
				var data map[string]any
				if err := json.Unmarshal([]byte(res["contents"].([]any)[0].(map[string]any)["text"].(string)), &data); err != nil {
					t.Fatal(err)
				}
				return data
			}
			first := read("mairc://rooms/all/members")
			second := read("mairc://rooms/all/members?offset=50")
			if len(first["members"].([]any)) != 50 || first["next_offset"] != float64(50) || len(second["members"].([]any)) != 2 || second["next_offset"] != nil {
				t.Fatalf("pages: %v %v", first, second)
			}
			if !strings.Contains(fmt.Sprint(second["members"]), joined) {
				t.Fatal("second page omitted the joined agent")
			}
			if first["members"].([]any)[0].(map[string]any)["age_seconds"] == nil {
				t.Fatal("member has no age")
			}
			for _, uri := range []string{"mairc://rooms/all/members?offset=-1", "mairc://rooms/all/members?offset=1&offset=2", "mairc://rooms/all/topic?offset=1"} {
				if call("resources/read", `"uri":"`+uri+`",`)["error"].(map[string]any)["code"] != float64(-32602) {
					t.Fatalf("accepted invalid URI %s", uri)
				}
			}
			if read("mairc://rooms/all/topic")["age_seconds"] == nil {
				t.Fatal("topic has no age")
			}
		})
	}
}
