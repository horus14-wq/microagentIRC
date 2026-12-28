package mcp

import (
	"encoding/json"
	"strings"
	"testing"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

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
