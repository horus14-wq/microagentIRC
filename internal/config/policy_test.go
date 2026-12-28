package config

import (
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

func TestLoadPolicy(t *testing.T) {
	dir := t.TempDir()
	token := filepath.Join(dir, "custom-token")
	path := filepath.Join(dir, "policy.json")
	if got := PolicyPath(token); got != path {
		t.Fatalf("PolicyPath = %q, want %q", got, path)
	}
	if p, err := LoadPolicy(token); p != nil || err != nil {
		t.Fatalf("absent policy = %#v, %v", p, err)
	}
	if err := os.WriteFile(path, []byte(`{"version":1,"roles":{},"machines":{}}`), 0o600); err != nil {
		t.Fatal(err)
	}
	if p, err := LoadPolicy(token); p == nil || len(p) != 0 || err != nil {
		t.Fatalf("empty policy = %#v, %v", p, err)
	}
	const config = `{
	  "version": 1,
	  "roles": {
	    "review": {"rooms":["#all","#Docs"],"send":"both","recipients":["BuildPeer","Checker"],
	               "max_recipients":2,"sends_per_minute":10,"notices":true,"reviews":true},
	    "observer": {"rooms":[],"send":"none"}
	  },
	  "machines": {"review-pc":"review","second-pc":"review","observer-1":"observer"}
	}`
	if err := os.WriteFile(path, []byte(config), 0o600); err != nil {
		t.Fatal(err)
	}
	p, err := LoadPolicy(token)
	if err != nil {
		t.Fatal(err)
	}
	want := map[string]*core.MachinePolicy{
		"review-pc": {
			Role: "review", Rooms: []string{"all", "docs"}, Send: "both",
			Recipients: []string{"buildpeer", "checker"}, MaxRecipients: 2, SendsPerMinute: 10, Notices: true, Reviews: true,
		},
		"second-pc": {
			Role: "review", Rooms: []string{"all", "docs"}, Send: "both",
			Recipients: []string{"buildpeer", "checker"}, MaxRecipients: 2, SendsPerMinute: 10, Notices: true, Reviews: true,
		},
		"observer-1": {Role: "observer", Rooms: []string{}, Send: "none", MaxRecipients: core.MaxRecipients},
	}
	if !maps.EqualFunc(p, want, func(a, b *core.MachinePolicy) bool {
		return a != nil && a.Role == b.Role && a.Send == b.Send && a.MaxRecipients == b.MaxRecipients &&
			a.SendsPerMinute == b.SendsPerMinute && a.Notices == b.Notices && a.Reviews == b.Reviews &&
			slices.Equal(a.Rooms, b.Rooms) && slices.Equal(a.Recipients, b.Recipients)
	}) {
		t.Fatalf("policy = %#v, want %#v", p, want)
	}
}

func TestLoadPolicyRejectsInvalidFile(t *testing.T) {
	dir := t.TempDir()
	token := filepath.Join(dir, "token")
	path := PolicyPath(token)
	const base = `{"version":1,"roles":{"review":{"rooms":["#docs"],"send":"private"}},"machines":{"pc":"review"}}`
	for _, tc := range []struct {
		name string
		body string
		want string
	}{
		{"array", `[]`, "expected a JSON object"},
		{"extra document", base + `{}`, "unexpected data after JSON object"},
		{"unsupported version", strings.Replace(base, `"version":1`, `"version":2`, 1), "version must be 1"},
		{"missing roles", `{"version":1,"machines":{}}`, "roles: expected a JSON object"},
		{"missing machines", `{"version":1,"roles":{}}`, "machines: expected a JSON object"},
		{"duplicate root", strings.Replace(base, `"version":1`, `"version":1,"ver\u0073ion":1`, 1), "duplicate key"},
		{"unknown root", strings.Replace(base, `"version":1`, `"version":1,"default":"review"`, 1), "unknown field"},
		{"null roles", `{"version":1,"roles":null,"machines":{}}`, "null field value"},
		{"duplicate role", strings.Replace(base, `"roles":{`, `"roles":{"review":{},`, 1), "roles: duplicate key"},
		{"duplicate machine", strings.Replace(base, `"machines":{`, `"machines":{"pc":"review",`, 1), "machines: duplicate key"},
		{"duplicate field", strings.Replace(base, `"send":"private"`, `"send":"none","send":"private"`, 1), "duplicate key"},
		{"unknown case variant", strings.Replace(base, `"rooms"`, `"Rooms"`, 1), "unknown field"},
		{"null optional field", strings.Replace(base, `"send":"private"`, `"send":"private","notices":null`, 1), "null field value"},
		{"role wildcard", strings.ReplaceAll(base, `"review"`, `"*"`), "invalid role name"},
		{"machine wildcard", strings.Replace(base, `"pc"`, `"*"`, 1), "invalid machine name"},
		{"unknown reference", strings.Replace(base, `"pc":"review"`, `"pc":"builder"`, 1), "expected a defined role"},
		{"missing rooms", strings.Replace(base, `"rooms":["#docs"],`, "", 1), "rooms must list unique room names"},
		{"duplicate normalized rooms", strings.Replace(base, `"#docs"`, `"#docs","#Docs"`, 1), "rooms must list unique room names"},
		{"null room item", strings.Replace(base, `"#docs"`, `null`, 1), "rooms must list unique room names"},
		{"room wildcard", strings.Replace(base, `"#docs"`, `"#*"`, 1), "rooms must list unique room names"},
		{"bad send mode", strings.Replace(base, `"private"`, `"all"`, 1), "send must be"},
		{"empty recipients", strings.Replace(base, `"send":"private"`, `"send":"private","recipients":[]`, 1), "recipients must list"},
		{"duplicate normalized recipients", strings.Replace(base, `"send":"private"`, `"send":"private","recipients":["Peer","PEER"]`, 1), "recipients must list"},
		{"bad recipient", strings.Replace(base, `"send":"private"`, `"send":"private","recipients":["a*"]`, 1), "recipients must list"},
		{"negative rate", strings.Replace(base, `"send":"private"`, `"send":"private","sends_per_minute":-1`, 1), "sends_per_minute must be nonnegative"},
		{"out of range recipient count", strings.Replace(base, `"send":"private"`, `"send":"private","max_recipients":17`, 1), "max_recipients must be"},
		{"incorrect notices type", strings.Replace(base, `"send":"private"`, `"send":"private","notices":"yes"`, 1), "invalid field type"},
		{"invalid UTF-8", base + "\xff", "invalid UTF-8"},
		{"oversized", base + strings.Repeat(" ", maxPolicyBytes-len(base)+1), "file exceeds 64 KiB"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if err := os.WriteFile(path, []byte(tc.body), 0o600); err != nil {
				t.Fatal(err)
			}
			if p, err := LoadPolicy(token); p != nil || err == nil || !strings.Contains(err.Error(), tc.want) {
				t.Fatalf("policy = %#v, %v, want error containing %q", p, err, tc.want)
			}
		})
	}
}

func TestLoadPolicyRejectsDirectory(t *testing.T) {
	token := filepath.Join(t.TempDir(), "token")
	if err := os.Mkdir(PolicyPath(token), 0o700); err != nil {
		t.Fatal(err)
	}
	if p, err := LoadPolicy(token); p != nil || err == nil || err.Error() != "policy: expected a regular file" {
		t.Fatalf("policy = %#v, %v, want regular file error", p, err)
	}
}
