package main

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"slices"
	"strings"
	"time"
	"unicode"

	"github.com/horus14-wq/microagentIRC/internal/core"
	"github.com/horus14-wq/microagentIRC/internal/names"
)

// quietHours compares local wall minutes so both occurrences of a repeated hour are quiet.
type quietHours struct{ start, end int }

func parseQuietHours(value string) (quietHours, bool) {
	if value == "" {
		return quietHours{}, true
	}
	start, end, ok := strings.Cut(value, "-")
	a, errA := time.Parse("15:04", start)
	b, errB := time.Parse("15:04", end)
	if !ok || len(start) != 5 || len(end) != 5 || errA != nil || errB != nil || a.Equal(b) {
		return quietHours{}, false
	}
	return quietHours{a.Hour()*60 + a.Minute(), b.Hour()*60 + b.Minute()}, true
}

func (q quietHours) contains(now time.Time) bool {
	minute := now.Hour()*60 + now.Minute()
	if q.start > q.end {
		return minute >= q.start || minute < q.end
	}
	return minute >= q.start && minute < q.end
}

type attentionKey struct{ room, corr, sender, machine, id string }

type attentionItem struct {
	key             attentionKey
	kind, text, ref string
	at, expires     time.Time
}

// attentionView keeps the latest unresolved reports in arrival order, independent of chat read state.
type attentionView []attentionItem

func (v *attentionView) apply(raw []byte, room string) bool {
	var line struct {
		AtMS                        int64 `json:"at_ms"`
		Room, Sender, Machine, Body string
	}
	if json.Unmarshal(raw, &line) != nil || !names.Valid(line.Sender) || !core.ValidRoom("#"+line.Room) ||
		(room != "" && line.Room != room) || strings.IndexFunc(line.Machine, func(r rune) bool { return !unicode.IsPrint(r) }) >= 0 {
		return false
	}
	e, text, ok := core.ParseEnvelope(line.Body)
	if !ok {
		return false
	}
	key := attentionKey{line.Room, e.Correlation, names.Key(line.Sender), line.Machine, e.ID}
	switch e.Kind {
	case "done", "answer", "correction":
		if e.ReplyTo == "" {
			return false
		}
		key.id = e.ReplyTo
		before := len(*v)
		*v = slices.DeleteFunc(*v, func(item attentionItem) bool { return item.key == key })
		return len(*v) != before
	case "verify":
		if e.State != "failed" {
			return false
		}
		e.Kind = "verify failed"
	case "decision", "blocked", "handoff", "ask":
	default:
		return false
	}
	at := time.UnixMilli(line.AtMS)
	item := attentionItem{key: key, kind: e.Kind, text: text, ref: e.Ref, at: at}
	if e.TTL > 0 {
		item.expires = at.Add(time.Duration(e.TTL) * time.Second)
	}
	if slices.Contains(*v, item) {
		return false
	}
	*v = slices.DeleteFunc(*v, func(old attentionItem) bool { return old.key == key })
	if len(*v) >= screenKeep {
		*v = slices.Delete(*v, 0, 1)
	}
	*v = append(*v, item)
	return true
}

func (v *attentionView) expire(now time.Time) bool {
	before := len(*v)
	*v = slices.DeleteFunc(*v, func(item attentionItem) bool {
		return !item.expires.IsZero() && !item.expires.After(now)
	})
	return before != len(*v)
}

func (v attentionView) frame(now time.Time, here string) []string {
	type group struct{ room, corr string }
	var order []group
	items := make(map[group][]string)
	for _, item := range slices.Backward(v) {
		key := item.key
		g := group{key.room, key.corr}
		if items[g] == nil {
			order = append(order, g)
		}
		author := key.sender
		if key.machine != "" && key.machine != here {
			author += "@" + key.machine
		}
		age := max(now.Sub(item.at), 0).Truncate(time.Second)
		if age >= time.Minute {
			age = age.Truncate(time.Minute)
		}
		line := fmt.Sprintf("  %s  %s  %s ago  id=%s  %s", item.kind, author, age, key.id, item.text)
		if item.ref != "" {
			line += "  ref=" + item.ref
		}
		items[g] = append(items[g], line)
	}
	out := []string{fmt.Sprintf("mairc  %d open reports  ·  peer messages only", len(v))}
	for _, g := range order {
		out = append(out, "#"+g.room+"  "+g.corr)
		out = append(out, items[g]...)
	}
	return out
}

// runHuman reads only the existing room tail. A pipe gets one snapshot per changed digest.
func runHuman(ctx context.Context, out io.Writer, body io.Reader, t target, digest time.Duration, quiet quietHours) {
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	term, _ := out.(*os.File)
	if term != nil {
		if _, _, ok := termSize(term); !ok {
			term = nil
		} else {
			enableVT(term)
			_, _ = io.WriteString(term, screenEnter)
			defer func() { _, _ = io.WriteString(term, screenLeave) }()
		}
	}
	lines := make(chan []byte)
	go func() {
		defer close(lines)
		scan := bufio.NewScanner(body)
		for scan.Scan() {
			select {
			case lines <- slices.Clone(scan.Bytes()):
			case <-ctx.Done():
				return
			}
		}
	}()
	if digest == 0 {
		digest = time.Second
	}
	tick := time.NewTicker(max(digest, time.Millisecond))
	defer tick.Stop()
	var view attentionView
	dirty := term != nil
	draw := func(now time.Time) {
		dirty = view.expire(now) || dirty
		if quiet.contains(now) || (!dirty && term == nil) {
			return
		}
		frame := view.frame(now, t.here)
		if term != nil {
			cols, rows, ok := termSize(term)
			if !ok || cols < 1 || rows < 1 {
				return
			}
			frame = frame[:min(rows, len(frame))]
			for i := range frame {
				frame[i] = cut(frame[i], cols)
			}
			_, _ = io.WriteString(out, paint(frame))
		} else {
			_, _ = fmt.Fprintln(out, strings.Join(frame, "\n"))
		}
		dirty = false
	}
	for {
		select {
		case <-ctx.Done():
			return
		case raw, ok := <-lines:
			if !ok {
				draw(time.Now())
				return
			}
			dirty = view.apply(raw, t.room) || dirty
		case now := <-tick.C:
			draw(now)
		}
	}
}
