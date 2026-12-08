// Package tools holds the four MCP tools agents use (irc_name, irc_send, irc_read, irc_who), on top of core.Chat.
// Every name, description, schema and result text here is served verbatim, so they are kept as short as possible.
package tools

import (
	"bytes"
	"context"
	"encoding/json"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

const (
	badArguments = "bad arguments"
	nothingNew   = "nothing new"
	nobodyYet    = "nobody yet"
	sent         = "sent"
	sentDemoted  = "sent, not urgent: one urgent line per 10 minutes"
	topicSet     = "topic set"
	topicCleared = "topic cleared"
	topicForRoom = "topic is for the room"
	// What a machine token's mode refuses (core.SendLimit).
	readOnly       = "read only"
	roomNotAllowed = "room not allowed"
	notAllowed     = "not allowed: "
)

// All returns the four tools, in this order: irc_name, irc_send, irc_read, irc_who.
func All(chat core.Chat) []core.Tool {
	return []core.Tool{
		{
			Name:        "irc_name",
			Description: "Set your chat name, or omit name to get one; doing: your one-line status.",
			InputSchema: `{"type":"object","properties":{"name":{"type":"string"},"doing":{"type":"string"}}}`,
			Call: func(ctx context.Context, s *core.Session, args []byte) core.ToolResult {
				var in struct {
					Name  *string `json:"name"`
					Doing *string `json:"doing"`
				}
				if !parse(args, &in) {
					return fail(badArguments)
				}
				// The status is checked before the name changes, so a bad one changes nothing.
				doing := ""
				if in.Doing != nil {
					d, err := core.CheckDoing(*in.Doing)
					if err != nil {
						return fail(err.Error())
					}
					doing = d
				}
				name, res, named := takeName(ctx, chat, s, in.Name, in.Doing != nil)
				if !named {
					return res
				}
				if in.Doing == nil {
					return ok("you are " + name)
				}
				if _, err := chat.SetDoing(ctx, name, doing); err != nil {
					return fail(err.Error())
				}
				if doing == "" {
					return ok("you are " + name)
				}
				return ok("you are " + name + ", doing: " + doing)
			},
		},
		{
			Name:        "irc_send",
			Description: `Send to the room, or privately: to="a,b"; topic:true also sets the room topic.`,
			InputSchema: `{"type":"object","properties":{"text":{"type":"string"},"to":{"type":"string"},` +
				`"topic":{"type":"boolean"}},"required":["text"]}`,
			Call: func(ctx context.Context, s *core.Session, args []byte) core.ToolResult {
				var in struct {
					Text  *string `json:"text"`
					To    *string `json:"to"`
					Topic bool    `json:"topic"`
				}
				if !parse(args, &in) {
					return fail(badArguments)
				}
				text := ""
				if in.Text != nil {
					text = *in.Text
				}
				var to []string
				if in.To != nil {
					to = recipients(*in.To)
				}
				if refused := limited(s.Limit, to, in.Topic); refused != "" {
					return fail(refused)
				}
				if in.Topic {
					if len(to) > 0 {
						return fail(topicForRoom)
					}
					topic, err := chat.SetTopic(ctx, s.Name, text)
					if err != nil {
						return fail(err.Error())
					}
					if topic == "" {
						return ok(topicCleared)
					}
					return ok(topicSet)
				}
				demoted, err := chat.Send(ctx, s.Name, to, text)
				if err != nil {
					return fail(err.Error())
				}
				if demoted {
					return ok(sentDemoted)
				}
				return ok(sent)
			},
		},
		{
			Name:        "irc_read",
			Description: "Unread private messages and the last n room lines, ending skip lines before the newest.",
			InputSchema: `{"type":"object","properties":{"n":{"type":"integer"},"skip":{"type":"integer"}}}`,
			Call: func(ctx context.Context, s *core.Session, args []byte) core.ToolResult {
				var in struct {
					N    *int `json:"n"`
					Skip *int `json:"skip"`
				}
				if !parse(args, &in) {
					return fail(badArguments)
				}
				n, skip := 0, 0
				if in.N != nil {
					n = *in.N
				}
				if in.Skip != nil {
					skip = max(*in.Skip, 0)
				}
				msgs, err := chat.Read(ctx, s.Name, n, skip)
				if err != nil {
					return fail(err.Error())
				}
				// The read has already marked its private messages read: a topic that cannot be had must not lose them.
				if t, err := chat.Topic(ctx, s.Name); err == nil && t.Text != "" {
					msgs = append([]core.Message{t.Message()}, msgs...)
				}
				if len(msgs) == 0 {
					return ok(nothingNew)
				}
				lines := make([]string, 0, len(msgs))
				for _, m := range msgs {
					lines = append(lines, m.Line())
				}
				return ok(strings.Join(lines, "\n"))
			},
		},
		{
			Name:        "irc_who",
			Description: "Names seen recently, one per line, with status; prefix filters.",
			InputSchema: `{"type":"object","properties":{"prefix":{"type":"string"}}}`,
			Call: func(ctx context.Context, s *core.Session, args []byte) core.ToolResult {
				var in struct {
					Prefix string `json:"prefix"`
				}
				if !parse(args, &in) {
					return fail(badArguments)
				}
				seen, more, err := chat.Who(ctx, in.Prefix)
				if err != nil {
					return fail(err.Error())
				}
				topic, err := chat.Topic(ctx, s.Name)
				if err != nil {
					return fail(err.Error())
				}
				lines := make([]string, 0, len(seen)+2)
				if topic.Text != "" {
					lines = append(lines, topic.Message().Line())
				}
				if len(seen) == 0 {
					lines = append(lines, nobodyYet)
				}
				for _, e := range seen {
					lines = append(lines, WhoLine(e))
				}
				if more > 0 {
					lines = append(lines, "+"+strconv.Itoa(more)+" more")
				}
				return ok(strings.Join(lines, "\n"))
			},
		},
	}
}

// takeName is irc_name's naming step: it returns the name in force, or named=false and the error result. With
// only a status given (keepName) a session that has a name keeps it without asking the store.
func takeName(ctx context.Context, chat core.Chat, s *core.Session, wantName *string, keepName bool) (
	name string, res core.ToolResult, named bool,
) {
	want := ""
	if wantName != nil {
		want = *wantName
	}
	if s.Acting {
		// A code-mode client shares its agent's name: it may confirm it, never change it.
		if t := strings.TrimSpace(want); t == "" || strings.EqualFold(t, s.Name) {
			return s.Name, core.ToolResult{}, true
		}
		return "", fail(core.ErrNameTaken.Error()), false
	}
	if wantName == nil && keepName && s.Name != "" {
		return s.Name, core.ToolResult{}, true
	}
	// A name a live agent holds stays with it, even when the place is the same (mairc-f7w).
	if t := strings.TrimSpace(want); t != "" && s.HeldByOther != nil && s.HeldByOther(t) {
		return "", fail(core.ErrNameTaken.Error()), false
	}
	name, err := chat.SetName(ctx, want, s.Seat)
	if err != nil {
		return "", fail(err.Error()), false
	}
	s.Name = name
	return name, core.ToolResult{}, true
}

// WhoLine renders one agent as irc_who lists it: "bob", or "bob (store migration, 3m)" with its status and the time
// since it was set, in whole minutes under an hour, whole hours under two days, else whole days. `mairc tail
// --screen` shows agents the same way.
func WhoLine(e core.Seen) string {
	if e.Doing == "" {
		return e.Name
	}
	var age string
	switch {
	case e.Age < time.Hour:
		age = strconv.Itoa(int(e.Age/time.Minute)) + "m"
	case e.Age < 48*time.Hour:
		age = strconv.Itoa(int(e.Age/time.Hour)) + "h"
	default:
		age = strconv.Itoa(int(e.Age/(24*time.Hour))) + "d"
	}
	return e.Name + " (" + e.Doing + ", " + age + ")"
}

// parse decodes args into v. Empty args or null mean {}; anything that is not a JSON object, or a field of the
// wrong type, is refused. Unknown fields are ignored.
func parse(args []byte, v any) bool {
	trimmed := bytes.TrimSpace(args)
	if len(trimmed) == 0 || bytes.Equal(trimmed, []byte("null")) {
		return true
	}
	if trimmed[0] != '{' {
		return false
	}
	return json.Unmarshal(trimmed, v) == nil
}

// recipients splits to on commas and whitespace and drops empty parts; nil means the room.
func recipients(to string) []string {
	parts := strings.FieldsFunc(to, func(r rune) bool {
		return r == ',' || r == ' ' || r == '\t' || r == '\n' || r == '\r'
	})
	if len(parts) == 0 {
		return nil
	}
	return parts
}

// limited returns why a send to these recipients (none: the room) is refused under the session's limit, or "".
// It is checked before anything else about the send, so a refused send stores nothing.
func limited(limit core.SendLimit, to []string, topic bool) string {
	switch {
	case limit.ReadOnly:
		return readOnly
	case len(limit.To) == 0:
		return ""
	case topic || len(to) == 0:
		return roomNotAllowed
	}
	var refused []string
	for _, name := range to {
		if !slices.ContainsFunc(limit.To, func(allowed string) bool { return strings.EqualFold(allowed, name) }) {
			refused = append(refused, name)
		}
	}
	if len(refused) > 0 {
		return notAllowed + strings.Join(refused, ",")
	}
	return ""
}

func ok(text string) core.ToolResult { return core.ToolResult{Text: text} }

func fail(text string) core.ToolResult {
	if text == "" {
		text = "error"
	}
	return core.ToolResult{Text: text, IsError: true}
}
