package main

import (
	"bytes"
	"context"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"
)

// mairc-tx3: a frame is the header, the topic, who is here in a third of the rows with "+N more", a rule and the
// newest lines that fit, every row cut at the width. mairc-ai1: the header names the room.
func TestScreenFrame(t *testing.T) {
	at := time.Date(2026, 12, 8, 9, 5, 0, 0, time.Local)
	lines := []string{"09:01 bob: one", "09:02 fox: two", "09:03 owl@pc2: three", "09:04 bob: !four"}
	rule := func(n int) string { return strings.Repeat("─", n) }
	for _, tc := range []struct {
		name       string
		room       string
		who        screenWho
		lines      []string
		cols, rows int
		want       []string
	}{
		{
			"everything fits",
			"all",
			screenWho{who: []string{"bob (store migration, 3m)", "fox"}, topic: "topic bob: ship rc5"},
			lines, 40, 10,
			[]string{
				"mairc on hub1 #all  2 agents  09:05", "topic bob: ship rc5", "bob (store migration, 3m)", "fox", rule(40),
				"09:01 bob: one", "09:02 fox: two", "09:03 owl@pc2: three", "09:04 bob: !four",
			},
		},
		{
			"another room and its topic",
			"team",
			screenWho{who: []string{"bob"}, topic: "topic #team bob: parser"},
			lines[:1], 40, 10,
			[]string{"mairc on hub1 #team  1 agents  09:05", "topic #team bob: parser", "bob", rule(40), "09:01 bob: one"},
		},
		{
			"who past a third of the rows, and only the newest lines",
			"all",
			screenWho{who: []string{"a", "b", "c", "d", "e"}, more: 2},
			lines, 40, 7,
			[]string{"mairc on hub1 #all  7 agents  09:05", "a", "+6 more", rule(40), "09:02 fox: two", "09:03 owl@pc2: three", "09:04 bob: !four"},
		},
		{
			"more agents than the daemon listed",
			"all",
			screenWho{who: []string{"a"}, more: 4},
			nil, 20, 9,
			[]string{"mairc on hub1 #all …", "a", "+4 more", rule(20)},
		},
		{
			"cut at the width",
			"all",
			screenWho{},
			lines, 12, 5,
			[]string{"mairc on hu…", rule(12), "09:02 fox: …", "09:03 owl@p…", "09:04 bob: …"},
		},
		{
			"a terminal of one row",
			"all",
			screenWho{who: []string{"a"}},
			lines, 40, 1,
			[]string{"mairc on hub1 #all  1 agents  09:05"},
		},
	} {
		v := screenView{hub: "hub1", room: tc.room, now: at, who: tc.who, lines: tc.lines}
		got := v.frame(tc.cols, tc.rows)
		if !slices.Equal(got, tc.want) {
			t.Errorf("%s:\n%s\nwant:\n%s", tc.name, strings.Join(got, "\n"), strings.Join(tc.want, "\n"))
		}
		for _, row := range got {
			if n := len([]rune(row)); n > tc.cols {
				t.Errorf("%s: a row of %d characters: %q", tc.name, n, row)
			}
		}
	}
}

// mairc-tx3: the screen opens the alternate screen, draws a frame at the start and on a tick only when it changed,
// and restores the terminal when Ctrl+C cancels it or the daemon ends the stream.
func TestShowScreen(t *testing.T) {
	at := time.Date(2026, 12, 8, 9, 5, 0, 0, time.Local)
	size := func() (int, int) { return 30, 6 }
	view := func(who screenWho, lines ...string) string {
		return paint(screenView{hub: "hub1", room: "team", now: at, who: who, lines: lines}.frame(size()))
	}
	for _, tc := range []struct {
		name        string
		endByCancel bool
	}{
		{"Ctrl+C", true},
		{"the daemon stops", false},
	} {
		lines, who, tick := make(chan string), make(chan screenWho), make(chan time.Time)
		ctx, cancel := context.WithCancel(t.Context())
		var out bytes.Buffer
		done := make(chan bool)
		go func() {
			done <- showScreen(ctx, &out, "hub1", "team", at, screenFeed{lines: lines, who: who, tick: tick, size: size})
		}()
		w := screenWho{who: []string{"bob"}}
		who <- w
		lines <- "09:04 bob: hi"
		tick <- at
		tick <- at.Add(10 * time.Second) // nothing changed: no frame
		if tc.endByCancel {
			cancel()
		} else {
			close(lines)
		}
		stopped := <-done
		cancel()
		if stopped == tc.endByCancel {
			t.Errorf("%s: stopped %v", tc.name, stopped)
		}
		want := screenEnter + view(screenWho{}) + view(w, "09:04 bob: hi") + screenLeave
		if got := out.String(); got != want {
			t.Errorf("%s:\n%q\nwant\n%q", tc.name, got, want)
		}
	}
}

// mairc-ai1: the screen asks who is in its room, and shows that room's topic naming the room as the hook does
// (the setter's machine dropped when it is this one).
func TestScreenFetchWho(t *testing.T) {
	for _, tc := range []struct{ room, query, topic string }{
		{"team", "who=1&room=team", "topic #team owl: parser"},
		{"all", "who=1&room=all", "topic owl: parser"},
	} {
		f := &fakeDaemon{status: `{"who":[{"name":"bob","doing":"x","age_s":120}],"who_more":2,` +
			`"topic":{"setter":"owl","machine":"hub1","text":"parser"}}`}
		addr := startFake(t, f)
		w, err := fetchWho(t.Context(), target{base: "http://" + addr, token: testToken, here: "hub1", room: tc.room})
		f.mu.Lock()
		query := f.statusQuery
		f.mu.Unlock()
		if err != nil || !slices.Equal(w.who, []string{"bob (x, 2m)"}) || w.more != 2 || w.topic != tc.topic ||
			query != tc.query || !f.seen("GET /v1/status") {
			t.Errorf("room %s: %+v, %v, asked %q", tc.room, w, err, query)
		}
	}
}

// mairc-tx3: --screen needs a terminal on stdout; a pipe or a file is refused before the daemon is asked.
func TestTailScreenNotATerminal(t *testing.T) {
	code, out, errOut := runWith([]string{"tail", "--screen"}, map[string]string{"MAIRC_HOME": t.TempDir()}, nil)
	if code != 2 || out != "" || errOut != "not a terminal\n" {
		t.Fatalf("to a buffer: %d %q %q", code, out, errOut)
	}
	f, err := os.Create(filepath.Join(t.TempDir(), "out"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = f.Close() }()
	var stderr bytes.Buffer
	if code := runTail(t.Context(), []string{"--screen"}, func(string) string { return "" }, f, &stderr); code != 2 || stderr.String() != "not a terminal\n" {
		t.Fatalf("to a file: %d %q", code, stderr.String())
	}
}
