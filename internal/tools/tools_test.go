package tools

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

// fakeChat records the calls it receives and answers what the test sets.
type fakeChat struct {
	err       error
	name      string
	msgs      []core.Message
	who       []core.Seen
	whoMore   int
	gotDoing  *string // the last status SetDoing stored, nil when it was not called
	gotPrefix string
	gotWant   string
	gotSeat   string
	gotFrom   string
	gotTo     []string
	gotText   string
	gotN      int
	gotSkip   int
	sendSeen  bool
	demoted   bool // what Send reports
	topic     core.Topic
	topicSeen bool     // SetTopic was called
	gotRoom   string   // the room SetTopic or Topic was given
	gotRooms  []string // the rooms SetName was given
	setName   bool     // SetName was called
	heard     []string // the rooms SetName reports; nil means #all only
}

func (f *fakeChat) SetTopic(_ context.Context, from, room, text string) (string, error) {
	f.topicSeen, f.gotFrom, f.gotRoom, f.gotText = true, from, room, text
	if f.err != nil {
		return "", f.err
	}
	return strings.TrimSpace(text), nil
}

func (f *fakeChat) Topic(_ context.Context, name, room string) (core.Topic, error) {
	f.gotFrom, f.gotRoom = name, room
	return f.topic, nil
}

func (f *fakeChat) SetName(_ context.Context, want, seat string, rooms []string) (string, []string, error) {
	f.setName, f.gotWant, f.gotSeat, f.gotRooms = true, want, seat, rooms
	if f.err != nil {
		return "", nil, f.err
	}
	if f.heard == nil {
		return f.name, []string{"#all"}, nil
	}
	return f.name, f.heard, nil
}

func (f *fakeChat) NameForSeat(context.Context, string) (string, error) { return f.name, nil }

func (f *fakeChat) Send(_ context.Context, from string, to []string, text string) (bool, error) {
	f.sendSeen, f.gotFrom, f.gotTo, f.gotText = true, from, to, text
	if f.err != nil {
		return false, f.err
	}
	return f.demoted, nil
}

func (f *fakeChat) Read(_ context.Context, name string, n, skip int) ([]core.Message, error) {
	f.gotFrom, f.gotN, f.gotSkip = name, n, skip
	if f.err != nil {
		return nil, f.err
	}
	if f.topic.Text != "" { // chat.Read heads its result with the topic, as here
		return append([]core.Message{f.topic.Message()}, f.msgs...), nil
	}
	return f.msgs, nil
}

func (f *fakeChat) SetDoing(_ context.Context, _, doing string) (string, error) {
	if f.err != nil {
		return "", f.err
	}
	f.gotDoing = &doing
	return doing, nil
}

func (f *fakeChat) Who(_ context.Context, prefix string) ([]core.Seen, int, error) {
	f.gotPrefix = prefix
	if f.err != nil {
		return nil, 0, f.err
	}
	return f.who, f.whoMore, nil
}

func (f *fakeChat) HookEvent(context.Context, string, bool) ([]core.Message, error) { return nil, nil }
func (f *fakeChat) Reload(core.Settings)                                            {}

func tool(t *testing.T, chat core.Chat, name string) core.Tool {
	t.Helper()
	for _, tl := range All(chat) {
		if tl.Name == name {
			return tl
		}
	}
	t.Fatalf("no tool %s", name)
	return core.Tool{}
}

func TestToolsVerbatimAndOrdered(t *testing.T) {
	want := []struct{ name, desc, schema string }{
		{"irc_name", `Set your chat name, or omit name to get one; doing: your one-line status; rooms: "#a,#b" you hear.`, `{"type":"object","properties":{"name":{"type":"string"},"doing":{"type":"string"},"rooms":{"type":"string"}}}`},
		{"irc_send", `Send to the room, to="#team" (joins it), or privately: to="a,b"; topic:true also sets the room topic.`, `{"type":"object","properties":{"text":{"type":"string"},"to":{"type":"string"},"topic":{"type":"boolean"}},"required":["text"]}`},
		{"irc_read", "Unread private messages and the last n room lines, ending skip lines before the newest.", `{"type":"object","properties":{"n":{"type":"integer"},"skip":{"type":"integer"}}}`},
		{"irc_who", `Names seen recently, one per line, with status; prefix filters; "#team" lists a room, "#" the rooms.`, `{"type":"object","properties":{"prefix":{"type":"string"}}}`},
	}
	got := All(&fakeChat{})
	if len(got) != len(want) {
		t.Fatalf("%d tools", len(got))
	}
	for i, w := range want {
		if got[i].Name != w.name || got[i].Description != w.desc || got[i].InputSchema != w.schema {
			t.Errorf("tool %d = %q %q %q", i, got[i].Name, got[i].Description, got[i].InputSchema)
		}
		if !json.Valid([]byte(got[i].InputSchema)) {
			t.Errorf("%s schema is not JSON", w.name)
		}
	}
}

// chatErrors are the chat-layer texts every tool passes through unchanged.
func chatErrors() []error {
	return []error{
		core.ErrNoName, core.ErrEmpty, core.ErrPMOff, core.ErrRoomOff, core.ErrTooManyRecipients,
		core.ErrNameInvalid, core.ErrNameTaken, core.ErrBadRecipients, core.ErrBadRoom, core.ErrTooManyRooms,
		fmt.Errorf("%w for you (8)", core.ErrTooManyRooms),
		fmt.Errorf("%w", errors.New("cooldown 42s")), errors.New("too long 300/256"), errors.New("unknown: bob,carol"),
	}
}

func TestErrorsPassThroughVerbatim(t *testing.T) {
	for _, name := range []string{"irc_name", "irc_send", "irc_read", "irc_who"} {
		for _, e := range chatErrors() {
			s := &core.Session{Name: "alice", Seat: "s1"}
			res := tool(t, &fakeChat{err: e}, name).Call(t.Context(), s, []byte(`{"text":"hi"}`))
			if !res.IsError || res.Text != e.Error() {
				t.Errorf("%s with %q: %+v", name, e, res)
			}
		}
	}
}

func TestBadArguments(t *testing.T) {
	cases := []struct{ tool, args string }{
		{"irc_name", `[]`},
		{"irc_name", `"x"`},
		{"irc_name", `{"name":3}`},
		{"irc_name", `{`},
		{"irc_send", `{"text":5}`},
		{"irc_send", `{"text":"hi","to":["a"]}`},
		{"irc_send", `7`},
		{"irc_read", `{"n":"3"}`},
		{"irc_read", `{"n":1.5}`},
		{"irc_read", `true`},
		{"irc_read", `{"skip":"2"}`},
		{"irc_read", `{"skip":0.5}`},
		{"irc_who", `[1]`},
		{"irc_who", `{"prefix":3}`},
	}
	for _, c := range cases {
		f := &fakeChat{}
		res := tool(t, f, c.tool).Call(t.Context(), &core.Session{Name: "alice"}, []byte(c.args))
		if !res.IsError || res.Text != "bad arguments" {
			t.Errorf("%s %s: %+v", c.tool, c.args, res)
		}
		if f.sendSeen {
			t.Errorf("%s %s reached the chat layer", c.tool, c.args)
		}
	}
}

func TestEmptyAndNullArgsMeanEmptyObjectAndUnknownFieldsAreIgnored(t *testing.T) {
	for _, args := range []string{"", "null", " ", `{"extra":1}`} {
		res := tool(t, &fakeChat{who: []core.Seen{{Name: "a"}}}, "irc_who").Call(t.Context(), &core.Session{}, []byte(args))
		if res.IsError || res.Text != "a" {
			t.Errorf("irc_who %q: %+v", args, res)
		}
	}
}

func TestIrcName(t *testing.T) {
	f := &fakeChat{name: "greenfox1"}
	s := &core.Session{Seat: "seatA"}
	res := tool(t, f, "irc_name").Call(t.Context(), s, nil)
	if res.IsError || res.Text != "you are greenfox1" || s.Name != "greenfox1" || f.gotWant != "" || f.gotSeat != "seatA" {
		t.Fatalf("generate: %+v %+v %+v", res, s, f)
	}
	f.name = "alice"
	res = tool(t, f, "irc_name").Call(t.Context(), s, []byte(`{"name":"Alice"}`))
	if res.Text != "you are alice" || s.Name != "alice" || f.gotWant != "Alice" {
		t.Fatalf("set: %+v %+v", res, s)
	}
	f.err = core.ErrNameTaken
	res = tool(t, f, "irc_name").Call(t.Context(), s, []byte(`{"name":"bob"}`))
	if !res.IsError || res.Text != "name taken" || s.Name != "alice" {
		t.Fatalf("failed rename changed the session: %+v %+v", res, s)
	}
}

// mairc-f7w: a name another live session holds is refused before the store is asked; an empty name (keep or
// generate) never asks.
func TestIrcNameHeldByAnother(t *testing.T) {
	cases := []struct {
		args    string
		text    string
		isError bool
		asked   bool // the held check saw the name
	}{
		{`{"name":"Fox"}`, "name taken", true, true},
		{`{"name":" fox "}`, "name taken", true, true},
		{`{"name":"wolf"}`, "you are wolf", false, true},
		{`{}`, "you are wolf", false, false},
	}
	for _, c := range cases {
		f := &fakeChat{name: "wolf"}
		var asked []string
		s := &core.Session{Seat: "seatA", HeldByOther: func(name string) bool {
			asked = append(asked, name)
			return strings.EqualFold(name, "fox")
		}}
		res := tool(t, f, "irc_name").Call(t.Context(), s, []byte(c.args))
		if res.Text != c.text || res.IsError != c.isError || (len(asked) > 0) != c.asked {
			t.Errorf("args %q: %+v, held asked %q", c.args, res, asked)
		}
		if c.isError && (f.gotSeat != "" || s.Name != "") {
			t.Errorf("args %q: a refused name reached the store (seat %q) or the session (%q)", c.args, f.gotSeat, s.Name)
		}
	}
}

// A code-mode client acting as its agent confirms the agent's name and never changes it; the store is not asked.
func TestIrcNameActing(t *testing.T) {
	cases := []struct {
		args    string
		text    string
		isError bool
	}{
		{``, "you are fox", false},
		{`{}`, "you are fox", false},
		{`{"name":"fox"}`, "you are fox", false},
		{`{"name":" FOX "}`, "you are fox", false},
		{`{"name":"wolf"}`, "name taken", true},
	}
	for _, c := range cases {
		f := &fakeChat{name: "wolf"}
		s := &core.Session{Name: "fox", Seat: "seatA", Acting: true}
		res := tool(t, f, "irc_name").Call(t.Context(), s, []byte(c.args))
		if res.Text != c.text || res.IsError != c.isError || s.Name != "fox" || f.gotSeat != "" {
			t.Errorf("args %q: %+v, session %+v, store asked for seat %q", c.args, res, s, f.gotSeat)
		}
	}
}

// mairc-ai1: irc_name's rooms replace the rooms the agent hears; the result names them unless it hears #all only.
// Without rooms the rooms stay (nil reaches the chat layer); "" means #all only (an empty list).
func TestIrcNameRooms(t *testing.T) {
	team := []string{"#all", "#team"}
	cases := []struct {
		name    string
		sess    core.Session
		args    string
		heard   []string
		text    string
		isError bool
		err     error
		asked   bool     // SetName was called
		want    string   // the name SetName was asked for
		rooms   []string // the rooms SetName was given
	}{
		{"no rooms, #all only", core.Session{Seat: "s"}, `{}`, nil, "you are greenfox1", false, nil, true, "", nil},
		{"no rooms, in #team", core.Session{Seat: "s"}, `{}`, team, "you are greenfox1 in #all #team", false, nil, true, "", nil},
		{"rooms given", core.Session{Seat: "s"}, `{"rooms":"#all,#team"}`, team, "you are greenfox1 in #all #team", false, nil, true, "", team},
		{"rooms split on spaces", core.Session{Seat: "s"}, `{"rooms":" #team  #infra "}`, []string{"#all", "#infra", "#team"}, "you are greenfox1 in #all #infra #team", false, nil, true, "", []string{"#team", "#infra"}},
		{"empty rooms: #all only", core.Session{Seat: "s"}, `{"rooms":" , "}`, nil, "you are greenfox1", false, nil, true, "", []string{}},
		{"with doing", core.Session{Seat: "s"}, `{"rooms":"#team","doing":"parser bead"}`, team, "you are greenfox1 in #all #team, doing: parser bead", false, nil, true, "", []string{"#team"}},
		{"only doing keeps the name and asks nothing", core.Session{Name: "fox", Seat: "s"}, `{"doing":"x"}`, team, "you are fox, doing: x", false, nil, false, "", nil},
		{"doing and rooms keep the name", core.Session{Name: "fox", Seat: "s"}, `{"doing":"x","rooms":"#team"}`, team, "you are greenfox1 in #all #team, doing: x", false, nil, true, "fox", []string{"#team"}},
		{"bad room", core.Session{Seat: "s"}, `{"rooms":"team"}`, nil, "bad room", true, core.ErrBadRoom, true, "", []string{"team"}},
		{"too many", core.Session{Seat: "s"}, `{"rooms":"#a"}`, nil, "too many rooms for you (8)", true, fmt.Errorf("%w for you (8)", core.ErrTooManyRooms), true, "", []string{"#a"}},
		{"rooms not a string", core.Session{Seat: "s"}, `{"rooms":["#a"]}`, nil, "bad arguments", true, nil, false, "", nil},
		{"acting changes its rooms, not its seat", core.Session{Name: "fox", Seat: "s", Acting: true}, `{"rooms":"#team"}`, team, "you are fox in #all #team", false, nil, true, "fox", []string{"#team"}},
		{"acting without rooms asks nothing", core.Session{Name: "fox", Seat: "s", Acting: true}, `{}`, team, "you are fox", false, nil, false, "", nil},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			f := &fakeChat{name: "greenfox1", heard: c.heard, err: c.err}
			s := c.sess
			res := tool(t, f, "irc_name").Call(t.Context(), &s, []byte(c.args))
			if res.Text != c.text || res.IsError != c.isError {
				t.Fatalf("%+v", res)
			}
			if f.setName != c.asked || f.gotWant != c.want || (f.gotRooms == nil) != (c.rooms == nil) ||
				!slices.Equal(f.gotRooms, c.rooms) {
				t.Fatalf("SetName called %v with want %q rooms %#v", f.setName, f.gotWant, f.gotRooms)
			}
			if c.sess.Acting && f.gotSeat != "" {
				t.Fatalf("acting asked for seat %q", f.gotSeat)
			}
			if c.isError && f.gotDoing != nil {
				t.Fatalf("a refused name set the status %q", *f.gotDoing)
			}
		})
	}
}

func TestIrcSendRecipients(t *testing.T) {
	cases := []struct {
		to   string
		want []string
	}{
		{"a,b", []string{"a", "b"}},
		{"a, b", []string{"a", "b"}},
		{"a b", []string{"a", "b"}},
		{" a ,, b ", []string{"a", "b"}},
		{"", nil},
		{" , ", nil},
	}
	for _, c := range cases {
		f := &fakeChat{}
		args, _ := json.Marshal(map[string]string{"text": "hi", "to": c.to})
		res := tool(t, f, "irc_send").Call(t.Context(), &core.Session{Name: "alice"}, args)
		if res.IsError || res.Text != "sent" || !slices.Equal(f.gotTo, c.want) || f.gotFrom != "alice" || f.gotText != "hi" {
			t.Errorf("to %q: %+v to=%q", c.to, res, f.gotTo)
		}
	}
	f := &fakeChat{}
	tool(t, f, "irc_send").Call(t.Context(), &core.Session{Name: "alice"}, []byte(`{"text":"hi"}`))
	if f.gotTo != nil {
		t.Errorf("no to: %q", f.gotTo)
	}
}

// mairc-kpq: a session's send limit refuses with its exact text before the chat is asked, so nothing is stored.
func TestIrcSendLimit(t *testing.T) {
	read := core.SendLimit{ReadOnly: true}
	pm := core.SendLimit{To: []string{"fox", "Bee"}}
	cases := []struct {
		name  string
		limit core.SendLimit
		args  string
		want  string
		fails bool
	}{
		{"none: the room", core.SendLimit{}, `{"text":"hi"}`, "sent", false},
		{"read: the room", read, `{"text":"hi"}`, "read only", true},
		{"read: private", read, `{"text":"hi","to":"fox"}`, "read only", true},
		{"read: the topic", read, `{"text":"hi","topic":true}`, "read only", true},
		{"pm: the room", pm, `{"text":"hi"}`, "room not allowed", true},
		{"pm: an empty to is the room", pm, `{"text":"hi","to":" , "}`, "room not allowed", true},
		{"pm: the topic", pm, `{"text":"hi","topic":true}`, "room not allowed", true},
		{"pm: a room", pm, `{"text":"hi","to":" #team"}`, "room not allowed", true},
		{"pm: a room among names", pm, `{"text":"hi","to":"fox,#team"}`, "room not allowed", true},
		{"pm: others", pm, `{"text":"hi","to":"owl,fox,cat"}`, "not allowed: owl,cat", true},
		{"pm: listed, any case", pm, `{"text":"hi","to":"FOX,bee"}`, "sent", false},
	}
	for _, c := range cases {
		f := &fakeChat{}
		res := tool(t, f, "irc_send").Call(t.Context(), &core.Session{Name: "alice", Limit: c.limit}, []byte(c.args))
		if res.Text != c.want || res.IsError != c.fails {
			t.Errorf("%s: %+v, want %q", c.name, res, c.want)
		}
		if c.fails && (f.sendSeen || f.topicSeen) {
			t.Errorf("%s: refused, yet the chat was asked", c.name)
		}
	}
}

// TestIdleReadReplyIsTwoTokens pins the idle irc_read reply that CLIs without a hook pay for on every read
// (mairc-hd5). "nothing new" measured 2 tokens in o200k_base and cl100k_base (docs/compat.md, "Idle read reply");
// the standard library has no tokenizer, so the test pins the exact text and a byte and word bound around it.
func TestIdleReadReplyIsTwoTokens(t *testing.T) {
	res := tool(t, &fakeChat{}, "irc_read").Call(t.Context(), &core.Session{Name: "alice"}, nil)
	if res.IsError || res.Text != "nothing new" {
		t.Fatalf("idle reply %+v", res)
	}
	words := 1
	for _, c := range res.Text {
		if c == ' ' {
			words++
		}
	}
	if len(res.Text) > 16 || words > 2 {
		t.Fatalf("idle reply %q grew to %d bytes / %d words; re-measure tokens in docs/compat.md", res.Text, len(res.Text), words)
	}
}

func TestIrcReadFormatting(t *testing.T) {
	at := time.Date(2026, 11, 17, 9, 0, 0, 0, time.UTC)
	f := &fakeChat{msgs: []core.Message{
		{ID: 9, At: at, Sender: "greenfox1", Kind: core.KindPM, Body: "hello"},
		{ID: 3, At: at, Sender: "reddog7", Kind: core.KindRoom, Body: "hello"},
	}}
	res := tool(t, f, "irc_read").Call(t.Context(), &core.Session{Name: "alice"}, []byte(`{"n":5}`))
	if res.IsError || res.Text != "pm greenfox1: hello\nroom reddog7: hello" || f.gotN != 5 || f.gotFrom != "alice" {
		t.Fatalf("%+v n=%d", res, f.gotN)
	}
	res = tool(t, &fakeChat{}, "irc_read").Call(t.Context(), &core.Session{Name: "alice"}, nil)
	if res.IsError || res.Text != "nothing new" {
		t.Fatalf("empty: %+v", res)
	}
	// mairc-oq2: the room's topic heads every read.
	f.topic = core.Topic{Text: "goal: ship rc5", Setter: "bob", At: at}
	res = tool(t, f, "irc_read").Call(t.Context(), &core.Session{Name: "alice"}, nil)
	if res.IsError || res.Text != "topic bob: goal: ship rc5\npm greenfox1: hello\nroom reddog7: hello" {
		t.Fatalf("topic: %+v", res)
	}
	res = tool(t, &fakeChat{topic: f.topic}, "irc_read").Call(t.Context(), &core.Session{Name: "alice"}, nil)
	if res.IsError || res.Text != "topic bob: goal: ship rc5" {
		t.Fatalf("only the topic: %+v", res)
	}
	for _, c := range []struct {
		args string
		skip int
	}{{`{"n":5,"skip":10}`, 10}, {`{"skip":-3}`, 0}, {`{"n":5}`, 0}} {
		f := &fakeChat{}
		if res := tool(t, f, "irc_read").Call(t.Context(), &core.Session{Name: "alice"}, []byte(c.args)); res.IsError ||
			f.gotSkip != c.skip {
			t.Fatalf("%s: %+v skip=%d, want %d", c.args, res, f.gotSkip, c.skip)
		}
	}
}

func TestIrcWho(t *testing.T) {
	seen := []core.Seen{
		{Name: "greenfox1", Doing: "store migration", Age: 3*time.Minute + 59*time.Second},
		{Name: "reddog7"},
		{Name: "bluecat3", Doing: "reviews, then (maybe) docs", Age: 47*time.Hour + 59*time.Minute},
		{Name: "owl", Doing: "idle", Age: 50 * time.Hour},
		{Name: "elk", Doing: "just now", Age: 0},
	}
	res := tool(t, &fakeChat{who: seen}, "irc_who").Call(t.Context(), &core.Session{}, nil)
	want := "greenfox1 (store migration, 3m)\nreddog7\nbluecat3 (reviews, then (maybe) docs, 47h)\nowl (idle, 2d)\nelk (just now, 0m)"
	if res.IsError || res.Text != want {
		t.Fatalf("%+v", res)
	}
	res = tool(t, &fakeChat{}, "irc_who").Call(t.Context(), &core.Session{}, nil)
	if res.IsError || res.Text != "nobody yet" {
		t.Fatalf("empty: %+v", res)
	}
	f := &fakeChat{who: []core.Seen{{Name: "reddog7"}, {Name: "redfox2"}}, whoMore: 10}
	res = tool(t, f, "irc_who").Call(t.Context(), &core.Session{}, []byte(`{"prefix":"red"}`))
	if res.IsError || res.Text != "reddog7\nredfox2\n+10 more" || f.gotPrefix != "red" {
		t.Fatalf("prefix and more: %+v, prefix %q", res, f.gotPrefix)
	}
	// mairc-oq2: the room's topic comes first.
	f.topic = core.Topic{Text: "goal: ship rc5", Setter: "bob"}
	res = tool(t, f, "irc_who").Call(t.Context(), &core.Session{}, nil)
	if res.IsError || res.Text != "topic bob: goal: ship rc5\nreddog7\nredfox2\n+10 more" {
		t.Fatalf("topic: %+v", res)
	}
	res = tool(t, &fakeChat{topic: f.topic}, "irc_who").Call(t.Context(), &core.Session{}, nil)
	if res.IsError || res.Text != "topic bob: goal: ship rc5\nnobody yet" {
		t.Fatalf("topic, nobody: %+v", res)
	}
	// mairc-ai1: a room's prefix lists its members under that room's topic; other prefixes ask for #all's.
	for _, c := range []struct{ prefix, room, want string }{
		{"#Team", "#Team", "topic #team bob: goal: ship rc5\nreddog7"},
		{"#all", "#all", "topic bob: goal: ship rc5\nreddog7"},
		{"#", "#", "topic bob: goal: ship rc5\nreddog7"},
		{"red", "", "topic bob: goal: ship rc5\nreddog7"},
	} {
		f := &fakeChat{who: []core.Seen{{Name: "reddog7"}}, topic: core.Topic{Text: "goal: ship rc5", Setter: "bob"}}
		res := tool(t, f, "irc_who").Call(t.Context(), &core.Session{Name: "fox"}, []byte(`{"prefix":"`+c.prefix+`"}`))
		if res.IsError || res.Text != c.want || f.gotPrefix != c.prefix || f.gotRoom != c.room || f.gotFrom != "fox" {
			t.Errorf("prefix %q: %+v, Who %q, Topic %q for %q", c.prefix, res, f.gotPrefix, f.gotRoom, f.gotFrom)
		}
	}
}

// mairc-oq2: irc_send with topic sets or clears the room's topic through chat.SetTopic, never through Send, and
// refuses a private send.
func TestIrcSendTopic(t *testing.T) {
	for _, c := range []struct {
		args, want string
		isErr      bool
		err        error
		setTopic   bool
		room       string // the room SetTopic was given
	}{
		{`{"text":"goal: ship rc5","topic":true}`, "topic set", false, nil, true, ""},
		{`{"text":"  ","topic":true}`, "topic cleared", false, nil, true, ""},
		{`{"text":"x","to":"bob","topic":true}`, "topic is for the room", true, nil, false, ""},
		{`{"text":"x","to":" , ","topic":true}`, "topic set", false, nil, true, ""},
		{`{"text":"x","topic":true}`, "cooldown 42s", true, errors.New("cooldown 42s"), true, ""},
		{`{"text":"x","topic":false}`, "sent", false, nil, false, ""},
		{`{"text":"x","topic":"yes"}`, "bad arguments", true, nil, false, ""},
		// mairc-ai1: to one room sets that room's topic; a room with names is the chat layer's to refuse.
		{`{"text":"x","to":" #team ","topic":true}`, "topic set", false, nil, true, "#team"},
		{`{"text":"x","to":"#bad!","topic":true}`, "bad room", true, core.ErrBadRoom, true, "#bad!"},
		{`{"text":"x","to":"#team,bob","topic":true}`, "topic is for the room", true, nil, false, ""},
	} {
		f := &fakeChat{err: c.err}
		res := tool(t, f, "irc_send").Call(t.Context(), &core.Session{Name: "alice"}, []byte(c.args))
		if res.Text != c.want || res.IsError != c.isErr || f.topicSeen != c.setTopic || f.gotRoom != c.room {
			t.Errorf("%s: %+v, SetTopic called %v for room %q", c.args, res, f.topicSeen, f.gotRoom)
			continue
		}
		if c.setTopic && (f.sendSeen || f.gotFrom != "alice") {
			t.Errorf("%s: Send called %v, from %q", c.args, f.sendSeen, f.gotFrom)
		}
	}
}

// mairc-58y: a room text Send demoted from urgent answers so; the text reaches Send as written.
func TestIrcSendDemoted(t *testing.T) {
	for _, c := range []struct {
		args, want string
		demoted    bool
	}{
		{`{"text":"!stop: main is broken"}`, "sent", false},
		{`{"text":"!again"}`, "sent, not urgent: one urgent line per 10 minutes", true},
	} {
		f := &fakeChat{demoted: c.demoted}
		res := tool(t, f, "irc_send").Call(t.Context(), &core.Session{Name: "alice"}, []byte(c.args))
		if res.Text != c.want || res.IsError || f.gotText[0] != '!' {
			t.Errorf("%s: %+v, Send got %q", c.args, res, f.gotText)
		}
	}
}

// mairc-84r: irc_name's doing sets, clears and reports a status; with only doing a named session keeps its name; a
// bad status is refused before the name changes.
func TestIrcNameDoing(t *testing.T) {
	cases := []struct {
		name    string
		session core.Session
		args    string
		text    string
		isError bool
		doing   string // the status stored; "-" when SetDoing must not run
		asked   bool   // SetName ran
	}{
		{"set with a name", core.Session{Seat: "s"}, `{"name":"bob","doing":" store migration "}`, "you are bob, doing: store migration", false, "store migration", true},
		{"only doing keeps the name", core.Session{Name: "fox", Seat: "s"}, `{"doing":"reviews"}`, "you are fox, doing: reviews", false, "reviews", false},
		{"only doing, no name yet", core.Session{Seat: "s"}, `{"doing":"reviews"}`, "you are bob, doing: reviews", false, "reviews", true},
		{"clear", core.Session{Name: "fox", Seat: "s"}, `{"doing":""}`, "you are fox", false, "", false},
		{"no doing leaves it", core.Session{Name: "fox", Seat: "s"}, `{"name":"bob"}`, "you are bob", false, "-", true},
		{"newline", core.Session{Name: "fox", Seat: "s"}, `{"name":"bob","doing":"a\nb"}`, "bad doing", true, "-", false},
		{"too long", core.Session{Name: "fox", Seat: "s"}, `{"doing":"` + strings.Repeat("x", 61) + `"}`, "too long", true, "-", false},
		{"acting", core.Session{Name: "fox", Seat: "s", Acting: true}, `{"doing":"tests"}`, "you are fox, doing: tests", false, "tests", false},
		{"wrong type", core.Session{Name: "fox", Seat: "s"}, `{"doing":3}`, "bad arguments", true, "-", false},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			f := &fakeChat{name: "bob"}
			s := c.session
			res := tool(t, f, "irc_name").Call(t.Context(), &s, []byte(c.args))
			if res.Text != c.text || res.IsError != c.isError {
				t.Fatalf("%+v", res)
			}
			if f.gotDoing != nil {
				if *f.gotDoing != c.doing {
					t.Fatalf("stored %q, want %q", *f.gotDoing, c.doing)
				}
			} else if c.doing != "-" {
				t.Fatalf("SetDoing did not run, want %q", c.doing)
			}
			if asked := f.gotSeat != ""; asked != c.asked {
				t.Fatalf("SetName ran: %v, want %v", asked, c.asked)
			}
		})
	}
}

func TestResultsAreBareText(t *testing.T) {
	f := &fakeChat{name: "a", who: []core.Seen{{Name: "a"}}, msgs: []core.Message{{Kind: core.KindRoom, Sender: "a", Body: "b"}}}
	for _, tl := range All(f) {
		res := tl.Call(t.Context(), &core.Session{Name: "a"}, []byte(`{"text":"x"}`))
		if res.Text == "" || res.Text[len(res.Text)-1] == '\n' || res.Text[0] == '{' || res.Text[0] == '#' {
			t.Errorf("%s: %q", tl.Name, res.Text)
		}
	}
}

// toolsList builds the tools/list result object exactly as MCP serves it.
func toolsList(t *testing.T) []byte {
	t.Helper()
	type entry struct {
		Name        string          `json:"name"`
		Description string          `json:"description"`
		InputSchema json.RawMessage `json:"inputSchema"`
	}
	var list struct {
		Tools []entry `json:"tools"`
	}
	for _, tl := range All(&fakeChat{}) {
		list.Tools = append(list.Tools, entry{tl.Name, tl.Description, json.RawMessage(tl.InputSchema)})
	}
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	if err := enc.Encode(list); err != nil {
		t.Fatal(err)
	}
	return bytes.TrimSuffix(buf.Bytes(), []byte("\n"))
}

func TestToolsListSizeAndGolden(t *testing.T) {
	got := toolsList(t)
	if len(got) > 1200 {
		t.Fatalf("tools/list is %d bytes, budget 1200", len(got))
	}
	path := filepath.Join("..", "..", "testdata", "vectors", "tools", "tools-list.json")
	if os.Getenv("MAIRC_UPDATE_GOLDEN") == "1" {
		if err := os.MkdirAll(filepath.Dir(path), 0o750); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(path, got, 0o600); err != nil {
			t.Fatal(err)
		}
	}
	want, err := os.ReadFile(filepath.Clean(path))
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(got, want) {
		t.Fatalf("tools/list changed (%d bytes):\n%s\nwant:\n%s", len(got), got, want)
	}
}
