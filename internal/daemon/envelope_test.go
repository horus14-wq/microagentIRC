package daemon

import (
	"encoding/json"
	"net/http"
	"strings"
	"testing"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

func TestMessageReceipts(t *testing.T) {
	f := newFixture(t, core.DefaultSettings())
	id := join(t, f, "sender", "desk", 10, "")
	one := join(t, f, "first", "next", 11, "")
	two := join(t, f, "second", "last", 12, "")
	send := func(to, text, metadata string) string {
		t.Helper()
		headers := map[string]string{headerProtocolVersion: "2026-07-28", headerMethod: "tools/call", headerName: "irc_send", headerSession: id}
		body := `{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"irc_send","arguments":{"to":"` + to + `","text":"` + text + `"},` +
			strings.TrimSuffix(modernMeta, "}") + `,"mairc/message":` + metadata + `}}}`
		rec := do(f.srv, http.MethodPost, "/mcp", headers, body)
		if rec.Code != 200 || !json.Valid(rec.Body.Bytes()) {
			t.Fatalf("send %d %s", rec.Code, rec.Body.String())
		}
		return rec.Body.String()
	}
	const meta = `{"v":1,"kind":"ask","id":"m1","corr":"check"}`
	const changed = `{"v":1,"kind":"ask","id":"m2","corr":"check"}`
	for _, invalid := range []string{
		`{"v":1,"kind":"ask","id":"m1","id":"m2","corr":"check"}`,
		`{"v":1,"kind":"ask","id":"m1","\u0069d":"m2","corr":"check"}`,
		`{"v":1,"kind":"ask","ID":"m1","corr":"check"}`,
		`{"v":1,"kind":"ask","id":"m1","corr":"check","ref":null}`,
		`{"v":1,"kind":"ask","id":"m1","corr":"check","ttl":null}`,
		meta + `,"mairc/message":` + changed,
	} {
		if got := send("first", "ambiguous", invalid); !strings.Contains(got, `"code":-32602`) {
			t.Errorf("accepted ambiguous metadata %s: %s", invalid, got)
		}
	}
	for _, dst := range []string{`first","to":"second`, `first","TO":"second`} {
		if got := send(dst, "ambiguous", meta); !strings.Contains(got, `"code":-32602`) {
			t.Errorf("accepted ambiguous destination %s: %s", dst, got)
		}
	}
	legacy := `{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"irc_send","arguments":{"to":"first","text":"unprotected"},"_meta":{"mairc/message":` + meta + `}}}`
	if rec := do(f.srv, http.MethodPost, "/mcp", map[string]string{headerSession: id}, legacy); !strings.Contains(rec.Body.String(), `"code":-32602`) {
		t.Fatal("legacy call ignored message metadata")
	}
	line := "v=1 kind=ask id=m1 corr=check | "
	limit := core.DefaultSettings().MaxPublicLen - len(line)
	if rejected := send("#work", strings.Repeat("界", limit+1), meta); !strings.Contains(rejected, "too long") {
		t.Fatal(rejected)
	}
	if got := send("first,second", "ready?", strings.Replace(meta, "1", "2", 1)); !strings.Contains(got, "bad message metadata") {
		t.Fatal(got)
	}
	got := send("first,second", "ready?", meta)
	if !strings.Contains(got, `"messageId":`) || !strings.Contains(got, `"acceptedAt":`) {
		t.Fatal(got)
	}
	if retry := send("SECOND,first,First", "ready?", meta); retry != got {
		t.Fatalf("retry %s, original %s", retry, got)
	}
	if conflict := send("first,second", "changed", meta); !strings.Contains(conflict, "conflicting update") {
		t.Fatal(conflict)
	}
	if refused := send("first,second", "changed", changed); !strings.Contains(refused, "cooldown") {
		t.Fatal(refused)
	}
	for _, reader := range []string{one, two} {
		if line := call(t, f.srv, reader, "irc_read", `{}`); line != "pm sender: v=1 kind=ask id=m1 corr=check | ready?" {
			t.Fatal(line)
		}
	}
	if room := send("#work", strings.Repeat("界", limit), meta); !strings.Contains(room, `"messageId":`) || room == got {
		t.Fatal(room)
	}
	if roster := call(t, f.srv, id, "irc_who", `{"prefix":"#work"}`); !strings.Contains(roster, "sender") {
		t.Fatal(roster)
	}
}
