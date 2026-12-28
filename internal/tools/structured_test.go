package tools

import (
	"encoding/json"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

func TestStructuredResults(t *testing.T) {
	cases := []struct {
		name, args, want string
		chat             *fakeChat
	}{
		{"irc_name", `{}`, `{"name":"fox"}`, &fakeChat{name: "fox"}},
		{"irc_send", `{"text":"hello"}`, `{"outcome":"sent"}`, &fakeChat{}},
		{"irc_send", `{"text":"hello"}`, `{"outcome":"sent_demoted"}`, &fakeChat{demoted: true}},
		{"irc_send", `{"text":"hello","topic":true}`, `{"outcome":"topic_set"}`, &fakeChat{}},
		{"irc_send", `{"text":"","topic":true}`, `{"outcome":"topic_cleared"}`, &fakeChat{}},
		{"irc_read", `{}`, `{"lines":[]}`, &fakeChat{}},
		{"irc_read", `{}`, `{"lines":["pm fox: hello"]}`, &fakeChat{msgs: []core.Message{{Kind: core.KindPM, Sender: "fox", Body: "hello"}}}},
		{"irc_who", `{}`, `{"entries":[{"age_seconds":0,"doing":"busy","name":"fox"}],"lines":["fox (busy, 0m)","+2 more"],"more":2}`, &fakeChat{who: []core.Seen{{Name: "fox", Doing: "busy"}}, whoMore: 2}},
		{"irc_who", `{"prefix":"#"}`, `{"entries":[{"age_seconds":0,"doing":"","name":"#all 12"},{"age_seconds":0,"doing":"","name":"#team 3"}],"lines":["#all 12","#team 3"],"more":0,"rooms":[{"members":12,"name":"#all"},{"members":3,"name":"#team"}]}`, &fakeChat{who: []core.Seen{{Name: "#all 12"}, {Name: "#team 3"}}}},
		{"irc_who", `{"prefix":"#team"}`, `{"entries":[],"lines":["topic #team fox: goal","nobody yet"],"more":0,"topic_timestamp":"2026-01-02T03:04:05Z"}`, &fakeChat{topic: core.Topic{Text: "goal", Setter: "fox", At: time.Date(2026, 1, 2, 3, 4, 5, 0, time.UTC)}}},
	}
	for _, c := range cases {
		t.Run(c.name+"/"+c.want, func(t *testing.T) {
			result := tool(t, c.chat, c.name).Call(t.Context(), &core.Session{Name: "fox"}, []byte(c.args))
			got, err := json.Marshal(result.Structured)
			if err != nil || result.IsError || string(got) != c.want {
				t.Fatalf("%s: %+v (%v), want %s", got, result, err, c.want)
			}
		})
	}
}

func TestStructuredCooldown(t *testing.T) {
	result := fail("cooldown 42s: fox")
	if result.Structured["cooldown_seconds"] != uint64(42) || result.Structured["error"] != result.Text {
		t.Fatalf("cooldown: %+v", result)
	}
	if fail("cooldown unknown").Structured != nil {
		t.Fatal("malformed cooldown was presented as numeric")
	}
}
