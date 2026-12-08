package main

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
	"github.com/horus14-wq/microagentIRC/internal/tools"
)

// `mairc tail --screen` (mairc-tx3) is a full-screen view of one room (#all, or the --room room) for the hub's
// owner: a header naming the room, its topic, its members, and below a rule its newest lines. It uses ANSI escape codes only, reads no keys and needs no raw
// mode, so it works in the terminals of Linux, macOS and Windows 10 and later alike.
const (
	// screenSince is how far back the screen starts when --since is not given: the default retention.
	screenSince = 24 * time.Hour
	// screenKeep is how many room lines the screen keeps, more than any terminal shows.
	screenKeep = 500
	// screenWhoEvery is how often the screen asks who is here.
	screenWhoEvery = 5 * time.Second
	// screenEnter switches to the alternate screen and hides the cursor; screenLeave undoes both.
	screenEnter = "\x1b[?1049h\x1b[?25l"
	screenLeave = "\x1b[?25h\x1b[?1049l"
)

// screenWho is who is here, as GET /v1/status?who=1 gives it: irc_who's lines, how many more agents there are, and
// the topic line ("" for none).
type screenWho struct {
	who   []string
	more  int
	topic string
}

// screenView is what one frame shows.
type screenView struct {
	hub   string
	room  string // the room key
	now   time.Time
	who   screenWho
	lines []string // the newest last
}

// frame lays the view out on a cols x rows terminal, one string per row, none wider than cols characters: the
// header naming the room, its topic, who is in it in at most a third of the rows (the last of them "+N more" when
// not all fit), a rule, then the newest room lines that fit.
func (v screenView) frame(cols, rows int) []string {
	total := len(v.who.who) + v.who.more
	out := []string{fmt.Sprintf("mairc on %s #%s  %d agents  %s", v.hub, v.room, total, v.now.Format("15:04"))}
	if v.who.topic != "" {
		out = append(out, v.who.topic)
	}
	if total > 0 {
		fit := max(rows/3, 1)
		if total <= fit && len(v.who.who) == total {
			out = append(out, v.who.who...)
		} else {
			shown := v.who.who[:min(len(v.who.who), fit-1)]
			out = append(out, shown...)
			out = append(out, "+"+strconv.Itoa(total-len(shown))+" more")
		}
	}
	out = append(out, strings.Repeat("─", max(cols, 0)))
	if room := rows - len(out); room > 0 {
		out = append(out, v.lines[max(len(v.lines)-room, 0):]...)
	}
	out = out[:min(len(out), max(rows, 0))]
	for i, row := range out {
		out[i] = cut(row, cols)
	}
	return out
}

// cut shortens s to at most cols characters, ending a cut one with "…".
func cut(s string, cols int) string {
	r := []rune(s)
	if len(r) <= cols {
		return s
	}
	if cols <= 0 {
		return ""
	}
	return string(r[:cols-1]) + "…"
}

// paint is the bytes that draw a frame over the previous one: each row from the top left, the rest of each row and
// of the screen cleared.
func paint(rows []string) string {
	var b strings.Builder
	b.WriteString("\x1b[H")
	for i, row := range rows {
		if i > 0 {
			b.WriteString("\r\n")
		}
		b.WriteString(row)
		b.WriteString("\x1b[K")
	}
	b.WriteString("\x1b[J")
	return b.String()
}

// screenFeed is what the screen is drawn from: the room's lines as they come (closed when the daemon ends the
// stream), who is here when it was asked, the redraw clock, and the terminal's size, read at each tick.
type screenFeed struct {
	lines <-chan string
	who   <-chan screenWho
	tick  <-chan time.Time
	size  func() (cols, rows int)
}

// showScreen draws the screen on out from first to the end of ctx (Ctrl+C) or of the stream, and then restores the
// terminal: the alternate screen off, the cursor shown. A frame is drawn at the start and on a tick when it differs
// from the last one, so at most once a tick. It reports whether the stream ended (the daemon stopped).
func showScreen(ctx context.Context, out io.Writer, hub, room string, first time.Time, f screenFeed) (stopped bool) {
	_, _ = io.WriteString(out, screenEnter)
	defer func() { _, _ = io.WriteString(out, screenLeave) }()
	v := screenView{hub: hub, room: room, now: first}
	drawn := ""
	draw := func() {
		if s := paint(v.frame(f.size())); s != drawn {
			_, _ = io.WriteString(out, s)
			drawn = s
		}
	}
	draw()
	for {
		select {
		case <-ctx.Done():
			return false
		case line, ok := <-f.lines:
			if !ok {
				return true
			}
			v.lines = append(v.lines, line)
			if len(v.lines) > screenKeep {
				v.lines = v.lines[len(v.lines)-screenKeep:]
			}
		case w := <-f.who:
			v.who = w
		case now := <-f.tick:
			v.now = now
			draw()
		}
	}
}

// runScreen shows the screen on term over the open stream body until ctx ends (false) or the stream does (true).
func runScreen(ctx context.Context, term *os.File, getenv func(string) string, t target, body io.Reader) bool {
	enableVT(term)
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	lines := make(chan string)
	go func() {
		defer close(lines)
		scan := bufio.NewScanner(body)
		for scan.Scan() {
			if line, ok := tailLine(scan.Bytes(), t.here, t.room); ok {
				select {
				case lines <- line:
				case <-ctx.Done():
					return
				}
			}
		}
	}()
	who := make(chan screenWho)
	go func() {
		every := time.NewTicker(screenWhoEvery)
		defer every.Stop()
		for {
			if w, err := fetchWho(ctx, t); err == nil {
				select {
				case who <- w:
				case <-ctx.Done():
					return
				}
			}
			select {
			case <-every.C:
			case <-ctx.Done():
				return
			}
		}
	}()
	tick := time.NewTicker(time.Second)
	defer tick.Stop()
	size := func() (int, int) { return screenSize(term, getenv) }
	return showScreen(ctx, term, t.hub, t.room, time.Now(), screenFeed{lines: lines, who: who, tick: tick.C, size: size})
}

// screenSize is the terminal's size: COLUMNS and LINES when both are set, else what the terminal says, else 80x24.
func screenSize(term *os.File, getenv func(string) string) (cols, rows int) {
	c, errC := strconv.Atoi(getenv("COLUMNS"))
	r, errR := strconv.Atoi(getenv("LINES"))
	if errC == nil && errR == nil && c > 0 && r > 0 {
		return c, r
	}
	if c, r, ok := termSize(term); ok && c > 0 && r > 0 {
		return c, r
	}
	return 80, 24
}

// fetchWho asks GET /v1/status?who=1 for the room with the token, 1 s, and renders its members as irc_who does and
// its topic as the hook does, with the setter's machine when it is not here.
func fetchWho(ctx context.Context, t target) (screenWho, error) {
	ctx, cancel := context.WithTimeout(ctx, controlTimeout)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, t.base+"/v1/status?who=1&room="+url.QueryEscape(t.room), nil)
	if err != nil {
		return screenWho{}, err
	}
	req.Header.Set("Authorization", "Bearer "+t.token)
	resp, err := controlClient().Do(req)
	if err != nil {
		return screenWho{}, err
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode != http.StatusOK {
		return screenWho{}, fmt.Errorf("daemon answered %d", resp.StatusCode)
	}
	var st struct {
		Who []struct {
			Name  string `json:"name"`
			Doing string `json:"doing"`
			AgeS  int64  `json:"age_s"`
		} `json:"who"`
		WhoMore int `json:"who_more"`
		Topic   *struct {
			Setter  string `json:"setter"`
			Machine string `json:"machine"`
			Text    string `json:"text"`
		} `json:"topic"`
	}
	if err := json.NewDecoder(resp.Body).Decode(&st); err != nil {
		return screenWho{}, err
	}
	w := screenWho{more: st.WhoMore}
	for _, e := range st.Who {
		w.who = append(w.who, tools.WhoLine(core.Seen{Name: e.Name, Doing: e.Doing, Age: time.Duration(e.AgeS) * time.Second}))
	}
	if st.Topic != nil {
		topic := core.Topic{Setter: st.Topic.Setter, Machine: st.Topic.Machine, Text: st.Topic.Text}
		if topic.Machine == t.here {
			topic.Machine = ""
		}
		m := topic.Message()
		m.Room = t.room
		w.topic = m.Line()
	}
	return w, nil
}
