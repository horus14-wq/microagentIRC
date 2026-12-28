package mcp

import (
	"context"
	"encoding/json"
	"strings"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

type policyChat struct {
	core.Chat
	topicCalls int
}

type policyFeed struct{ core.Feed }

func (policyFeed) FilteredAfter(_ context.Context, _ string, _ core.Kind, _ string, _ time.Duration, _ int, _ core.EventFilter) ([]core.Message, bool, string, bool, error) {
	return nil, false, "0", false, nil
}

func (c *policyChat) Topic(_ context.Context, _, _ string) (core.Topic, error) {
	c.topicCalls++
	return core.Topic{}, nil
}

func TestEffectiveLimitsHonorTokenRestrictions(t *testing.T) {
	for _, tc := range []struct {
		limit                       core.SendLimit
		public, private, restricted bool
	}{
		{core.SendLimit{}, true, true, false},
		{core.SendLimit{ReadOnly: true}, false, false, false},
		{core.SendLimit{To: []string{"recipient"}}, false, true, true},
	} {
		got := effectiveLimits(core.DefaultSettings(), tc.limit)
		data, err := json.Marshal(got)
		if err != nil || got["public_enabled"] != tc.public || got["private_enabled"] != tc.private || got["recipient_restricted"] != tc.restricted || strings.Contains(string(data), "recipient\"") {
			t.Fatalf("limits %v: %s (%v)", tc.limit, data, err)
		}
	}
}

func TestPolicyLimitsAndRoomResources(t *testing.T) {
	policy := &core.MachinePolicy{Role: "reader", Rooms: []string{"team"}, Send: "private", Recipients: []string{}, MaxRecipients: 2, SendsPerMinute: 4}
	limit := core.SendLimit{Policy: policy}
	got := effectiveLimits(core.DefaultSettings(), limit)
	if got["role"] != "reader" || got["public_enabled"] != false || got["private_enabled"] != false || got["recipient_restricted"] != true || got["sends_per_minute"] != 4 || got["max_recipients"] != 2 {
		t.Fatalf("effective limits: %v", got)
	}
	for _, uri := range []string{"mairc://rooms/other/topic", "mairc://rooms/other/members"} {
		response := (&Server{}).resourceRequest(context.Background(), &core.Session{Limit: limit}, json.RawMessage("1"), "resources/read", json.RawMessage(`{"uri":"`+uri+`"}`))
		if !strings.Contains(string(response), `"code":-32024`) {
			t.Fatalf("%s: %s", uri, response)
		}
	}
	chat := &policyChat{}
	server := (&Server{}).WithResources(chat, core.DefaultSettings, time.Now)
	response := server.resourceRequest(context.Background(), &core.Session{Limit: limit}, json.RawMessage("1"), "resources/read", json.RawMessage(`{"uri":"mairc://rooms/TEAM/topic"}`))
	if chat.topicCalls != 1 || strings.Contains(string(response), `"error"`) {
		t.Fatalf("allowed room: %s", response)
	}
}

func TestPolicyRejectsDisallowedEventFilters(t *testing.T) {
	server := eventServer(policyFeed{})
	sess := &core.Session{Name: "agent", Limit: core.SendLimit{Policy: &core.MachinePolicy{Rooms: []string{"team"}}}}
	for _, method := range []string{"events/poll", "events/stream"} {
		msg := `{"jsonrpc":"2.0","id":1,"method":"` + method + `","params":{"name":"mairc.room","arguments":{"room":"#other"},` + eventMeta + `}}`
		var reply Reply
		if method == "events/stream" {
			reply = server.Stream(context.Background(), sess, []byte(msg), Push{})
		} else {
			reply = server.Handle(context.Background(), sess, []byte(msg))
		}
		if !strings.Contains(string(reply.Body), `"code":-32024`) {
			t.Fatalf("%s: %s", method, reply.Body)
		}
	}
	msg := `{"jsonrpc":"2.0","id":1,"method":"events/poll","params":{"name":"mairc.room","arguments":{"room":"#TEAM"},` + eventMeta + `}}`
	if reply := server.Handle(context.Background(), sess, []byte(msg)); strings.Contains(string(reply.Body), `"error"`) {
		t.Fatalf("allowed event: %s", reply.Body)
	}
}

func TestPolicyDenialsAreAudited(t *testing.T) {
	denials := 0
	ctx := core.WithDenialRecorder(context.Background(), func() { denials++ })
	sess := &core.Session{Name: "agent", Limit: core.SendLimit{Policy: &core.MachinePolicy{Rooms: []string{"team"}}}}
	(&Server{}).resourceRequest(ctx, sess, json.RawMessage("1"), "resources/read", json.RawMessage(`{"uri":"mairc://rooms/other/topic"}`))
	msg := `{"jsonrpc":"2.0","id":1,"method":"events/poll","params":{"name":"mairc.room","arguments":{"room":"#other"},` + eventMeta + `}}`
	eventServer(newFakeFeed()).Handle(ctx, sess, []byte(msg))
	if denials != 2 {
		t.Fatalf("got %d denials", denials)
	}
}
