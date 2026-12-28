package mcp

import (
	"context"
	"encoding/json"
	"testing"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

func TestModernTypedResultsAndAnnotations(t *testing.T) {
	tools := make([]core.Tool, 0, 4)
	for _, name := range []string{"irc_name", "irc_send", "irc_read", "irc_who"} {
		tools = append(tools, core.Tool{Name: name, InputSchema: `{}`, Call: func(context.Context, *core.Session, []byte) core.ToolResult {
			return core.ToolResult{Text: "visible", Structured: map[string]any{"lines": []string{"visible"}}}
		}})
	}
	s := New("mairc", "1", tools)
	request := func(method, params string) map[string]any {
		t.Helper()
		msg := `{"jsonrpc":"2.0","id":1,"method":"` + method + `","params":{` + params + `}}`
		var reply map[string]any
		if err := json.Unmarshal(s.Handle(t.Context(), &core.Session{}, []byte(msg)).Body, &reply); err != nil {
			t.Fatal(err)
		}
		return reply["result"].(map[string]any)
	}
	modern := request("tools/list", eventMeta)
	for _, item := range modern["tools"].([]any) {
		item := item.(map[string]any)
		name := item["name"].(string)
		annotations := item["annotations"].(map[string]any)
		if item["outputSchema"] == nil || annotations["readOnlyHint"] != (name == "irc_who") || annotations["destructiveHint"] != (name != "irc_who") {
			t.Fatalf("%s: %v", name, item)
		}
	}
	legacy := request("tools/list", "")
	for _, item := range legacy["tools"].([]any) {
		if item.(map[string]any)["annotations"] != nil || item.(map[string]any)["outputSchema"] != nil {
			t.Fatal("legacy catalog changed")
		}
	}
	result := request("tools/call", `"name":"irc_read","arguments":{},`+eventMeta)
	if result["structuredContent"].(map[string]any)["lines"].([]any)[0] != "visible" {
		t.Fatalf("typed result: %v", result)
	}
	if request("tools/call", `"name":"irc_read","arguments":{}`)["structuredContent"] != nil {
		t.Fatal("legacy result changed")
	}
}

func TestModernCooldownStructuredContent(t *testing.T) {
	s := New("mairc", "1", []core.Tool{{Name: "irc_send", InputSchema: `{}`, Call: func(context.Context, *core.Session, []byte) core.ToolResult {
		return core.ToolResult{Text: "cooldown 7s", IsError: true, Structured: map[string]any{"error": "cooldown 7s", "cooldown_seconds": 7}}
	}}})
	message := `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"irc_send","arguments":{},` + eventMeta + `}}`
	var reply struct {
		Result struct {
			IsError    bool           `json:"isError"`
			Structured map[string]any `json:"structuredContent"`
		} `json:"result"`
	}
	if err := json.Unmarshal(s.Handle(t.Context(), &core.Session{}, []byte(message)).Body, &reply); err != nil {
		t.Fatal(err)
	}
	if !reply.Result.IsError || reply.Result.Structured["cooldown_seconds"] != float64(7) {
		t.Fatalf("reply: %+v", reply)
	}
}

func TestModernOutputSchemasDescribeReceiptsAndCooldowns(t *testing.T) {
	for _, name := range []string{"irc_name", "irc_send", "irc_read", "irc_who"} {
		var metadata map[string]any
		if err := json.Unmarshal([]byte(`{"name":"`+name+`"`+modernToolMetadata(name)+`}`), &metadata); err != nil {
			t.Fatal(err)
		}
		schema := metadata["outputSchema"].(map[string]any)
		variants := schema["anyOf"].([]any)
		cooldown := variants[1].(map[string]any)["properties"].(map[string]any)
		if cooldown["error"] == nil || cooldown["cooldown_seconds"] == nil {
			t.Fatalf("%s: %v", name, schema)
		}
		fields := variants[0].(map[string]any)["properties"].(map[string]any)
		if name == "irc_send" {
			for _, field := range []string{"messageId", "acceptedAt", "message"} {
				if fields[field] == nil {
					t.Fatalf("missing %s: %v", field, fields)
				}
			}
			message := fields["message"].(map[string]any)["properties"].(map[string]any)
			for _, field := range []string{"v", "kind", "id", "corr", "state", "sev", "reply_to", "ref", "ttl"} {
				if message[field] == nil {
					t.Fatalf("missing message.%s: %v", field, message)
				}
			}
		}
		if name == "irc_who" && (fields["rooms"] == nil || fields["topic_timestamp"] == nil) {
			t.Fatalf("who: %v", fields)
		}
	}
}
