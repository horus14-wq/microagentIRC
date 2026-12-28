package main

import (
	"bytes"
	"encoding/json"
	"net/http"
	"slices"
	"strings"
	"testing"
	"time"
)

func attentionLine(t *testing.T, room, sender, body string) []byte {
	t.Helper()
	line, err := json.Marshal(map[string]any{"room": room, "sender": sender, "body": body, "at_ms": 1000})
	if err != nil {
		t.Fatal(err)
	}
	return line
}

func TestHumanAttention(t *testing.T) {
	var view attentionView
	for _, tc := range []struct {
		room, sender, body string
		change             bool
	}{
		{"docs", "owl", "ordinary chat", false},
		{"docs", "owl", "v=1 kind=ask id=m1 corr=build | Which files?", true},
		{"docs", "owl", "v=1 kind=answer id=m2 corr=build reply_to=m1 | Only notes", true},
		{"test", "dog", "v=1 kind=blocked id=m1 corr=build | Waiting", true},
		{"test", "dog", "v=1 kind=done id=m2 corr=build reply_to=m1 | Ready", true},
		{"team", "fox", "v=1 kind=verify id=m2 corr=build state=passed | OK", false},
		{"team", "fox", "v=1 kind=verify id=m3 corr=build state=failed ttl=5 | Failed", true},
		{"team", "fox", "v=1 kind=handoff id=m4 corr=build | Prior notes", true},
		{"team", "fox", "v=1 kind=correction id=m5 corr=build reply_to=m4 | Superseded", true},
		{"team", "fox", "v=1 kind=decision id=m1 corr=build ref=docs/test.md | Pick a limit", true},
		{"team", "fox", "v=1 kind=decision id=m1 corr=build ref=docs/test.md | Pick a limit", false},
		{"team", "owl", "v=1 kind=done id=m2 corr=build reply_to=m1 | Not the author", false},
		{"test", "fox", "v=1 kind=answer id=m6 corr=build reply_to=m1 | Wrong room", false},
		{"team", "fox", "v=1 kind=answer id=m7 corr=other reply_to=m1 | Other group", false},
		{"team", "fox", "v=1 kind=done id=m8 corr=build reply_to=m1 id=m9 | Duplicate field", false},
		{"team", "fox", "v=2 kind=done id=m9 corr=build reply_to=m1 | Unsupported", false},
		{"team", "fox", "v=1 kind=ask id=m10 corr=build | \x1b[2J", false},
		{"team", "fox", "v=1 kind=ask id=m10 corr=build | \u202e", false},
		{"team", "fox", "v=1 kind=ask id=m10 corr=build ttl=-1 | Expired", false},
	} {
		if got := view.apply(attentionLine(t, tc.room, tc.sender, tc.body), ""); got != tc.change {
			t.Errorf("%s: changed %t", tc.body, got)
		}
	}
	now := time.Unix(5, 0)
	want := []string{
		"mairc  2 open reports  ·  peer messages only",
		"#team  build",
		"  decision  fox  4s ago  id=m1  Pick a limit  ref=docs/test.md",
		"  verify failed  fox  4s ago  id=m3  Failed",
	}
	if got := view.frame(now, ""); !slices.Equal(got, want) {
		t.Fatalf("frame: %q", got)
	}
	if view.expire(now) || !view.expire(now.Add(time.Second)) || len(view) != 1 || view[0].key.id != "m1" {
		t.Fatalf("TTL at the acceptance boundary: %+v", view)
	}
}

func TestHumanQuiet(t *testing.T) {
	for _, tc := range []struct {
		input        string
		hour, minute int
		want         bool
	}{
		{"", 0, 0, false},
		{"22:30-07:00", 22, 29, false},
		{"22:30-07:00", 22, 30, true},
		{"22:30-07:00", 1, 30, true},
		{"22:30-07:00", 7, 0, false},
		{"09:00-12:00", 11, 59, true},
		{"09:00-12:00", 12, 0, false},
	} {
		q, ok := parseQuietHours(tc.input)
		for _, offset := range []int{-4, -5} {
			now := time.Date(2026, time.November, 1, tc.hour, tc.minute, 0, 0, time.FixedZone("local", offset*3600))
			if !ok || q.contains(now) != tc.want {
				t.Errorf("%q at %v: quiet %t", tc.input, now, q.contains(now))
			}
		}
	}
	var b bytes.Buffer
	line := attentionLine(t, "all", "fox", "v=1 kind=ask id=a corr=b sev=emergency | Still quiet")
	runHuman(t.Context(), &b, bytes.NewReader(line), target{}, time.Hour, quietHours{end: 1440})
	if b.Len() != 0 {
		t.Errorf("sender bypassed quiet hours: %q", b.String())
	}
}

func TestHumanTail(t *testing.T) {
	f := &fakeDaemon{tail: http.StatusOK, tailBody: string(attentionLine(t, "team", "fox", "v=1 kind=ask id=a corr=b | Which limit?")) + "\n" +
		string(attentionLine(t, "other", "fox", "v=1 kind=ask id=c corr=b | Wrong room")) + "\n"}
	env := map[string]string{"MAIRC_HOME": home(t, startFake(t, f), true)}
	code, out, stderr := runWith([]string{"tail", "--human", "--room", "#Team", "--digest", "5m"}, env, nil)
	if code != 1 || stderr != "mairc daemon stopped\n" || !strings.Contains(out, "#team  b\n  ask  fox") ||
		!strings.Contains(out, "Which limit?") || strings.Contains(out, "Wrong room") || strings.Contains(out, "\x1b") {
		t.Fatalf("got %d %q %q", code, out, stderr)
	}
	f.mu.Lock()
	query := f.tailQuery
	f.mu.Unlock()
	if !f.seen("GET /v1/tail") || query != "room=team&since_ms=86400000" {
		t.Errorf("tail query: %q", query)
	}
	for _, args := range [][]string{
		{"tail", "--human", "--screen"},
		{"tail", "--human", "--quiet", "22:00-24:00"},
		{"tail", "--human", "--quiet", "02:00-02:00"},
		{"tail", "--human", "--digest", "-1s"},
		{"tail", "--digest", "1m"},
	} {
		if code, out, stderr := runWith(args, env, nil); code != 2 || out != "" || stderr != tailUsage+"\n" {
			t.Errorf("%q: %d %q %q", args, code, out, stderr)
		}
	}
}
