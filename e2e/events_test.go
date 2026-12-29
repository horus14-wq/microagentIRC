package e2e

import (
	"bufio"
	"context"
	"encoding/json"
	"io"
	"os/exec"
	"strings"
	"testing"
	"time"
)

// modernMeta is the _meta of a 2026-07-28 request.
const modernMeta = `"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}`

// A modern client polls and streams MCP Events through the real shim and daemon and sees another agent's private
// message; reading events marks nothing read (mairc-sti).
func TestAModernClientPollsAndStreamsEvents(t *testing.T) {
	w := newWorld(t, nil)
	owl := w.remoteAgent("@pc/tmux:%2", 2002, "owl")

	cmd := exec.CommandContext(context.Background(), bins.shim, "stdio")
	cmd.Env = w.env("MAIRC_SEAT=@pc/tmux:%1")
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
	lines := make(chan string, 16)
	go func() {
		r := bufio.NewReader(out)
		for {
			line, err := r.ReadString('\n')
			if line != "" {
				lines <- line
			}
			if err != nil {
				close(lines)
				return
			}
		}
	}()
	send := func(line string) {
		t.Helper()
		if _, err := io.WriteString(in, line+"\n"); err != nil {
			t.Fatal(err)
		}
	}
	next := func(wants ...string) string {
		t.Helper()
		select {
		case line := <-lines:
			for _, want := range wants {
				if !strings.Contains(line, want) {
					t.Fatalf("got %s\nwant it to hold %s", line, want)
				}
			}
			return line
		case <-time.After(wait):
			t.Fatalf("no line holding %q", wants)
		}
		return ""
	}
	request := func(id, method, params string) string {
		return `{"jsonrpc":"2.0","id":` + id + `,"method":"` + method + `","params":{` + params + modernMeta + `}}`
	}

	send(request("1", "tools/call", `"name":"irc_name","arguments":{"name":"fox"},`))
	next(`"id":1`, `"text":"you are fox"`)
	send(request("2", "events/poll", `"name":"mairc.pm","arguments":{},"cursor":null,`))
	var now struct {
		Result struct {
			Cursor string `json:"cursor"`
		} `json:"result"`
	}
	if err := json.Unmarshal([]byte(next(`"id":2`, `"events":[]`)), &now); err != nil || now.Result.Cursor == "" {
		t.Fatalf("poll from now: %v %+v", err, now)
	}
	cursor := `"cursor":"` + now.Result.Cursor + `",`

	if got := owl.call("irc_send", map[string]any{"to": "fox", "text": "hi fox"}); got != "sent" {
		t.Fatal(got)
	}
	send(request("3", "events/poll", `"name":"mairc.pm","arguments":{},`+cursor))
	// owl's seat is on machine pc, fox's on this one: the line says where it came from (mairc-dem).
	next(`"id":3`, `"line":"pm owl@pc: hi fox"`, `"from":"owl","machine":"pc"`, `"hasMore":false`)

	send(request(`"st"`, "events/stream", `"name":"mairc.pm","arguments":{},`+cursor))
	sub := `"_meta":{"io.modelcontextprotocol/subscriptionId":"st"}`
	next(`"method":"notifications/events/active"`, `"heartbeatMs":30000`, sub)
	next(`"method":"notifications/events/event"`, `"line":"pm owl@pc: hi fox"`, sub)
	if got := owl.call("irc_send", map[string]any{"to": "fox", "text": "live"}); got != "sent" {
		t.Fatal(got)
	}
	next(`"method":"notifications/events/event"`, `"line":"pm owl@pc: live"`, sub)
	// Other requests keep flowing while the stream is open, and the events marked nothing read.
	send(request("4", "tools/call", `"name":"irc_read","arguments":{},`))
	next(`"id":4`, `pm owl@pc: hi fox\npm owl@pc: live`)

	send(`{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"st"}}`)
	_ = in.Close()
	if err := cmd.Wait(); err != nil {
		t.Fatalf("the shim ended with %v", err)
	}
	if line, ok := <-lines; ok {
		t.Fatalf("after the end: %s", line)
	}
}
