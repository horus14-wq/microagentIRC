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
			Description: `Set your chat name, or omit name to get one; doing: your one-line status; rooms: "#a,#b" you hear.`,
			InputSchema: `{"type":"object","properties":{"name":{"type":"string"},"doing":{"type":"string"},` +
				`"rooms":{"type":"string"}}}`,
			Call: func(ctx context.Context, s *core.Session, args []byte) core.ToolResult {
				var in struct {
					Name  *string `json:"name"`
					Doing *string `json:"doing"`
					Rooms *string `json:"rooms"`
				}
				if !parse(args, &in) {
					return fail(badArguments)
				}
				var rooms []string // nil: the rooms stay as they are; empty: #all only
				if in.Rooms != nil {
					rooms = recipients(*in.Rooms)
					if rooms == nil {
						rooms = []string{}
					}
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
				name, heard, res, named := takeName(ctx, chat, s, in.Name, in.Doing != nil, rooms)
				if !named {
					return res
				}
				you := "you are " + name
				fields := map[string]any{"name": name}
				if len(heard) > 1 || (len(heard) == 1 && heard[0] != "#"+core.AllRoom) {
					you += " in " + strings.Join(heard, " ")
				}
				if in.Doing == nil {
					return structured(you, fields)
				}
				if _, err := chat.SetDoing(ctx, name, doing); err != nil {
					return fail(err.Error())
				}
				if doing == "" {
					return structured(you, fields)
				}
				return structured(you+", doing: "+doing, fields)
			},
		},
		{
			Name:        "irc_send",
			Description: `Send to the room, to="#team" (joins it), or privately: to="a,b"; topic:true also sets the room topic.`,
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
				if refused := policyLimited(s.Limit.Policy, to, in.Topic); refused != "" {
					core.RecordDenial(ctx)
					return fail(refused)
				}
				if envelope := s.Envelope; envelope != nil {
					sender, supported := chat.(core.StructuredSender)
					line, err := envelope.Render(text)
					if !supported || in.Topic || err != nil || s.SendScope == "" {
						return fail(core.ErrEnvelope.Error())
					}
					receipt := core.SendReceipt{Scope: s.SendScope, Key: envelope.ID}
					if err = sender.SendOnce(ctx, s.Name, to, line, &receipt); err != nil {
						return fail(err.Error())
					}
					return structured(sent, map[string]any{"outcome": "sent", "message": envelope, "messageId": receipt.MessageID, "acceptedAt": receipt.Accepted.UnixMilli()})
				}
				if in.Topic {
					room := ""
					switch {
					case len(to) == 1 && strings.HasPrefix(to[0], "#"):
						room = to[0]
					case len(to) > 0:
						return fail(topicForRoom)
					}
					topic, err := chat.SetTopic(ctx, s.Name, room, text)
					if err != nil {
						return fail(err.Error())
					}
					if topic == "" {
						return structured(topicCleared, map[string]any{"outcome": "topic_cleared"})
					}
					return structured(topicSet, map[string]any{"outcome": "topic_set"})
				}
				demoted, err := chat.Send(ctx, s.Name, to, text)
				if err != nil {
					return fail(err.Error())
				}
				if demoted {
					return structured(sentDemoted, map[string]any{"outcome": "sent_demoted"})
				}
				return structured(sent, map[string]any{"outcome": "sent"})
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
				if len(msgs) == 0 {
					return structured(nothingNew, map[string]any{"lines": []string{}})
				}
				lines := make([]string, 0, len(msgs))
				for _, m := range msgs {
					lines = append(lines, m.Line())
				}
				return structured(strings.Join(lines, "\n"), map[string]any{"lines": lines})
			},
		},
		{
			Name:        "irc_who",
			Description: `Names seen recently, one per line, with status; prefix filters; "#team" lists a room, "#" the rooms.`,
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
				// A room's members come under that room's topic; "#" (the rooms) has none.
				room := ""
				if strings.HasPrefix(in.Prefix, "#") {
					room = in.Prefix
				}
				topic, err := chat.Topic(ctx, s.Name, room)
				if err != nil {
					return fail(err.Error())
				}
				lines := make([]string, 0, len(seen)+2)
				if topic.Text != "" {
					m := topic.Message()
					m.Room = core.RoomKey(room)
					lines = append(lines, m.Line())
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
				entries := make([]map[string]any, 0, len(seen))
				for _, e := range seen {
					entries = append(entries, map[string]any{"name": e.Name, "doing": e.Doing, "age_seconds": int64(max(e.Age, 0) / time.Second)})
				}
				fields := map[string]any{"lines": lines, "entries": entries, "more": more}
				if topic.Text != "" && !topic.At.IsZero() {
					fields["topic_timestamp"] = topic.At.UTC().Format(time.RFC3339Nano)
				}
				if strings.TrimSpace(in.Prefix) == "#" {
					rooms := make([]map[string]any, 0, len(seen))
					for _, e := range seen {
						name, count, ok := strings.Cut(e.Name, " ")
						n, err := strconv.Atoi(count)
						if ok && err == nil && n >= 0 && core.ValidRoom(name) {
							rooms = append(rooms, map[string]any{"name": name, "members": n})
						}
					}
					fields["rooms"] = rooms
				}
				return structured(strings.Join(lines, "\n"), fields)
			},
		},
	}
}

// takeName is irc_name's naming step: it returns the name in force and the rooms the agent hears, or named=false
// and the error result. rooms nil leaves the rooms as they are; heard is then nil when the store was not asked.
// With only a status given (keepName) a session that has a name keeps it without asking the store, unless its
// rooms change.
func takeName(ctx context.Context, chat core.Chat, s *core.Session, wantName *string, keepName bool, rooms []string) (
	name string, heard []string, res core.ToolResult, named bool,
) {
	want := ""
	if wantName != nil {
		want = *wantName
	}
	if s.Acting {
		// A code-mode client shares its agent's name: it may confirm it, never change it. It may change the
		// agent's rooms; the seat ("") stays as it is.
		if t := strings.TrimSpace(want); t != "" && !strings.EqualFold(t, s.Name) {
			return "", nil, fail(core.ErrNameTaken.Error()), false
		}
		if rooms == nil {
			return s.Name, nil, core.ToolResult{}, true
		}
		_, heard, err := chat.SetName(ctx, s.Name, "", rooms)
		if err != nil {
			return "", nil, fail(err.Error()), false
		}
		return s.Name, heard, core.ToolResult{}, true
	}
	// A name a live agent holds stays with it, even when the place is the same (mairc-f7w).
	if t := strings.TrimSpace(want); t != "" && s.HeldByOther != nil && s.HeldByOther(t) {
		return "", nil, fail(core.ErrNameTaken.Error()), false
	}
	if wantName == nil && keepName && s.Name != "" {
		if rooms == nil {
			return s.Name, nil, core.ToolResult{}, true
		}
		want = s.Name
	}
	name, heard, err := chat.SetName(ctx, want, s.Seat, rooms)
	if err != nil {
		return "", nil, fail(err.Error()), false
	}
	s.Name = name
	return name, heard, core.ToolResult{}, true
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
	// Match chat's target normalization before checking send permissions.
	// Keep an invalid blank recipient distinct from the implicit room.
	for i, part := range parts {
		parts[i] = strings.TrimSpace(part)
	}
	return parts
}

// limited returns why a send to these recipients (none: the room) is refused under the session's limit, or "".
// It is checked before anything else about the send, so a refused send stores nothing.
func limited(limit core.SendLimit, to []string, topic bool) string {
	if limit.ReadOnly {
		return readOnly
	}
	if len(limit.To) != 0 {
		if topic || len(to) == 0 || slices.ContainsFunc(to, func(r string) bool { return strings.HasPrefix(r, "#") }) {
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
	}
	return ""
}

func policyLimited(p *core.MachinePolicy, to []string, topic bool) string {
	if p == nil {
		return ""
	}
	isRoom := len(to) == 0 || (len(to) == 1 && strings.HasPrefix(to[0], "#"))
	if isRoom || topic {
		room := core.AllRoom
		if len(to) == 1 && strings.HasPrefix(to[0], "#") {
			room = core.RoomKey(to[0])
		}
		if !p.CanSendRooms() || !p.AllowsRoom(room) {
			return roomNotAllowed
		}
		return ""
	}
	if !p.CanSendPrivate() {
		return "pm off"
	}
	seen := make(map[string]bool, len(to))
	var refused []string
	for _, name := range to {
		key := strings.ToLower(name)
		if seen[key] {
			continue
		}
		seen[key] = true
		if p.Recipients != nil && !slices.ContainsFunc(p.Recipients, func(allowed string) bool { return strings.EqualFold(allowed, name) }) {
			refused = append(refused, name)
		}
	}
	maxRecipients := p.MaxRecipients
	if maxRecipients <= 0 || maxRecipients > core.MaxRecipients {
		maxRecipients = core.MaxRecipients
	}
	if len(seen) > maxRecipients {
		return "too many recipients (max " + strconv.Itoa(maxRecipients) + ")"
	}
	if len(refused) > 0 {
		return notAllowed + strings.Join(refused, ",")
	}
	return ""
}

func structured(text string, fields map[string]any) core.ToolResult {
	return core.ToolResult{Text: text, Structured: fields}
}

func fail(text string) core.ToolResult {
	if text == "" {
		text = "error"
	}
	result := core.ToolResult{Text: text, IsError: true}
	if rest, ok := strings.CutPrefix(text, "cooldown "); ok {
		field, _, _ := strings.Cut(rest, ":")
		if seconds, err := strconv.ParseUint(strings.TrimSuffix(field, "s"), 10, 63); err == nil && strings.HasSuffix(field, "s") {
			result.Structured = map[string]any{"error": text, "cooldown_seconds": seconds}
		}
	}
	return result
}
