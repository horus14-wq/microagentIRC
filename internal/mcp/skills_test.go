package mcp

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"strings"
	"testing"

	"github.com/horus14-wq/microagentIRC/internal/core"
	"github.com/horus14-wq/microagentIRC/skills"
)

func TestBundledSkillProtocol(t *testing.T) {
	if !strings.HasPrefix(skills.Mairc(), "---\nname: mairc\ndescription: \""+skillDescription+"\"\n---\n") {
		t.Fatal("skill frontmatter no longer matches the advertised metadata")
	}
	s := server()
	call := func(method, fields string) map[string]any {
		t.Helper()
		req := `{"jsonrpc":"2.0","id":1,"method":"` + method + `","params":{` + fields + eventMeta + `}}`
		reply := s.Handle(context.Background(), &core.Session{}, []byte(req))
		var data map[string]any
		if err := json.Unmarshal(reply.Body, &data); err != nil || !reply.Modern || reply.Status != 200 {
			t.Fatalf("%s: %s (%v)", method, reply.Body, err)
		}
		return data
	}
	result := call("skills/list", "")["result"].(map[string]any)
	entry := result["skills"].([]any)[0].(map[string]any)
	resource := entry["resources"].([]any)[0].(map[string]any)
	digest := sha256.Sum256([]byte(skills.Mairc()))
	if resource["uri"] != skillURI || resource["digest"] != fmt.Sprintf("sha256:%x", digest) || resource["size"] != float64(len(skills.Mairc())) {
		t.Fatalf("manifest: %v", resource)
	}
	get := call("skills/get", `"uri":"`+skillURI+`",`)["result"].(map[string]any)
	want, _ := json.Marshal(entry)
	got, _ := json.Marshal(get["skill"])
	if string(want) != string(got) || get["resultType"] != "complete" || get["cacheScope"] != "private" {
		t.Fatalf("get: %v", get)
	}
	read := call("resources/read", `"uri":"`+skillURI+`",`)["result"].(map[string]any)
	if read["contents"].([]any)[0].(map[string]any)["text"] != skills.Mairc() {
		t.Fatal("resource does not equal embedded skill")
	}
	if len(call("resources/list", "")["result"].(map[string]any)["resources"].([]any)) != 1 {
		t.Fatal("expected one resource")
	}
	for _, method := range []string{"skills/get", "resources/read"} {
		for _, uri := range []string{"", "skill://other/SKILL.md", "file:///etc/passwd", skillURI + "/../secret"} {
			res := call(method, `"uri":`+fmt.Sprintf("%q", uri)+`,`)
			if res["error"].(map[string]any)["code"] != float64(-32602) {
				t.Fatalf("%s %q: %v", method, uri, res)
			}
		}
	}
}
