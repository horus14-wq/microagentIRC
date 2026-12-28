package tools

import (
	"context"
	"testing"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

type structuredPolicyChat struct {
	*fakeChat
	sent bool
}

func (c *structuredPolicyChat) SendOnce(_ context.Context, _ string, _ []string, _ string, _ *core.SendReceipt) error {
	c.sent = true
	return nil
}

func TestMachinePolicySendRestrictions(t *testing.T) {
	policy := &core.MachinePolicy{Rooms: []string{"team"}, Send: "both", Recipients: []string{"fox", "bee"}, MaxRecipients: 2}
	cases := []struct {
		args, want string
		permitted  bool
	}{
		{`{"text":"hi"}`, "room not allowed", false},
		{`{"text":"hi","to":"#TEAM"}`, "sent", true},
		{`{"text":"hi","to":"#other","topic":true}`, "room not allowed", false},
		{`{"text":"hi","to":"FOX,fox,bee"}`, "sent", true},
		{`{"text":"hi","to":"fox,owl"}`, "not allowed: owl", false},
		{`{"text":"hi","to":"fox,bee,owl"}`, "too many recipients (max 2)", false},
	}
	for _, c := range cases {
		f := &fakeChat{}
		result := tool(t, f, "irc_send").Call(t.Context(), &core.Session{Name: "agent", Limit: core.SendLimit{Policy: policy}}, []byte(c.args))
		if result.Text != c.want || result.IsError == c.permitted || f.sendSeen != c.permitted {
			t.Errorf("%s: %+v, sent %v", c.args, result, f.sendSeen)
		}
	}
	privateOff := &core.MachinePolicy{Rooms: []string{"team"}, Send: "rooms"}
	if got := policyLimited(privateOff, []string{"fox"}, false); got != "pm off" {
		t.Fatal(got)
	}
	if got := policyLimited(&core.MachinePolicy{Send: "none"}, []string{"#team"}, false); got != "room not allowed" {
		t.Fatal(got)
	}
	if got := policyLimited(nil, []string{"fox"}, false); got != "" {
		t.Fatal(got)
	}
	pmOnly := &core.MachinePolicy{Rooms: []string{"team"}, Send: "private"}
	if got := policyLimited(pmOnly, recipients("\u00a0#team"), false); got != "room not allowed" {
		t.Fatalf("room with leading whitespace classified as a private recipient: %q", got)
	}

	chat := &structuredPolicyChat{fakeChat: &fakeChat{}}
	sess := &core.Session{Name: "agent", Limit: core.SendLimit{Policy: policy}, SendScope: "session", Envelope: &core.Envelope{Version: 1, Kind: "ask", ID: "a", Correlation: "b"}}
	result := tool(t, chat, "irc_send").Call(t.Context(), sess, []byte(`{"text":"hello","to":"owl"}`))
	if !result.IsError || chat.sent {
		t.Fatalf("structured send bypassed policy: %+v", result)
	}
	denials := 0
	ctx := core.WithDenialRecorder(t.Context(), func() { denials++ })
	tool(t, chat, "irc_send").Call(ctx, sess, []byte(`{"text":"hello","to":"owl"}`))
	tool(t, chat, "irc_send").Call(ctx, &core.Session{Limit: core.SendLimit{ReadOnly: true, Policy: policy}}, []byte(`{"text":"hello"}`))
	if denials != 1 {
		t.Fatalf("policy audit counted %d refusals", denials)
	}
}
