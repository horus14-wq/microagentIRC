package config

import (
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

func TestMachineTokens(t *testing.T) {
	dir := t.TempDir()
	path := MachinesPath(filepath.Join(dir, "token"))
	if path != filepath.Join(dir, "machines.json") {
		t.Fatalf("MachinesPath = %q", path)
	}
	if got, err := LoadMachines(path); err != nil || len(got) != 0 {
		t.Fatalf("no file yet: %v %v", got, err)
	}
	when := time.Date(2026, 11, 17, 9, 0, 0, 0, time.UTC)
	token, err := AddMachine(path, "pc2", "", when)
	if err != nil || len(token) != 64 {
		t.Fatalf("AddMachine: %q %v", token, err)
	}
	raw, err := os.ReadFile(path) // #nosec G304 -- a file this test wrote in t.TempDir
	if err != nil {
		t.Fatal(err)
	}
	// The hub keeps the hash and never the token.
	if strings.Contains(string(raw), token) || !strings.Contains(string(raw), HashToken(token)) {
		t.Fatalf("machines.json holds the token, or not its hash:\n%s", raw)
	}
	if runtime.GOOS != "windows" {
		if info, _ := os.Stat(path); info.Mode().Perm() != 0o600 {
			t.Fatalf("machines.json mode %v, want 0600", info.Mode().Perm())
		}
	}
	got, err := LoadMachines(path)
	if err != nil || got["pc2"].SHA256 != HashToken(token) || got["pc2"].Created != "2026-11-17T09:00:00Z" {
		t.Fatalf("LoadMachines: %+v %v", got, err)
	}
	if _, err := AddMachine(path, "pc2", "", when); err == nil {
		t.Fatal("a second token for the same machine was made")
	}
	for _, bad := range []string{"", "PC2", "pc 2", "unknown", "pc_2", strings.Repeat("a", 64)} {
		if _, err := AddMachine(path, bad, "", when); err == nil {
			t.Errorf("AddMachine(%q) accepted", bad)
		}
	}
	if _, err := AddMachine(path, "build-box.example", "", when); err != nil {
		t.Fatalf("a dotted host name: %v", err)
	}
	if had, err := RevokeMachine(path, "pc2"); err != nil || !had {
		t.Fatalf("RevokeMachine: %v %v", had, err)
	}
	if had, err := RevokeMachine(path, "pc2"); err != nil || had {
		t.Fatalf("a second revoke: %v %v", had, err)
	}
	got, _ = LoadMachines(path)
	if len(got) != 1 || got["build-box.example"].SHA256 == "" {
		t.Fatalf("after the revoke: %+v", got)
	}
	if err := os.WriteFile(path, []byte("{broken"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := LoadMachines(path); err == nil {
		t.Fatal("a broken machines.json was read as a list")
	}
}

// mairc-kpq: a machine token's mode is parsed, stored beside its hash, changed in place and read back as a limit.
func TestMachineModes(t *testing.T) {
	for _, tc := range []struct {
		mode, stored string
		limit        core.SendLimit
		err          string
	}{
		{"", "", core.SendLimit{}, ""},
		{"full", "", core.SendLimit{}, ""},
		{"read", "read", core.SendLimit{ReadOnly: true}, ""},
		{"pm:alice", "pm:alice", core.SendLimit{To: []string{"alice"}}, ""},
		{"pm:alice, Bob", "pm:alice,Bob", core.SendLimit{To: []string{"alice", "Bob"}}, ""},
		{"pm:", "", core.SendLimit{}, "mode: full, read or send-to <names>"},
		{"write", "", core.SendLimit{}, "mode: full, read or send-to <names>"},
		{"pm:alice,room", "", core.SendLimit{}, "bad name: use letters, 0-9, _ or -, 2-24 chars, letter first: room"},
	} {
		stored, limit, err := ParseMode(tc.mode)
		gotErr := ""
		if err != nil {
			gotErr = err.Error()
		}
		same := limit.ReadOnly == tc.limit.ReadOnly && slices.Equal(limit.To, tc.limit.To)
		if stored != tc.stored || !same || gotErr != tc.err {
			t.Errorf("ParseMode(%q) = %q %+v %q, want %q %+v %q", tc.mode, stored, limit, gotErr, tc.stored, tc.limit, tc.err)
		}
	}

	path := MachinesPath(filepath.Join(t.TempDir(), "token"))
	when := time.Date(2026, 12, 8, 9, 0, 0, 0, time.UTC)
	if _, err := AddMachine(path, "pc2", "nonsense", when); err == nil {
		t.Fatal("a token was made with a mode that does not parse")
	}
	if got, _ := LoadMachines(path); len(got) != 0 {
		t.Fatalf("a refused add wrote %+v", got)
	}
	if _, err := AddMachine(path, "pc2", "read", when); err != nil {
		t.Fatal(err)
	}
	if _, err := AddMachine(path, "pc3", "", when); err != nil {
		t.Fatal(err)
	}
	raw, _ := os.ReadFile(path) // #nosec G304 -- a file this test wrote in t.TempDir
	if !strings.Contains(string(raw), `"mode":"read"`) || strings.Count(string(raw), `"mode"`) != 1 {
		t.Fatalf("machines.json: want a mode on pc2 only:\n%s", raw)
	}
	got, _ := LoadMachines(path)
	before := got["pc2"].SHA256
	if limit, err := got["pc2"].Limit(); err != nil || !limit.ReadOnly {
		t.Fatalf("pc2 read back as %+v %v", limit, err)
	}
	if had, err := SetMode(path, "pc2", "pm:alice,bob"); err != nil || !had {
		t.Fatalf("SetMode: %v %v", had, err)
	}
	got, _ = LoadMachines(path)
	if got["pc2"].Mode != "pm:alice,bob" || got["pc2"].SHA256 != before {
		t.Fatalf("after SetMode: %+v", got["pc2"])
	}
	if had, err := SetMode(path, "pc2", "full"); err != nil || !had {
		t.Fatalf("SetMode full: %v %v", had, err)
	}
	if got, _ = LoadMachines(path); got["pc2"].Mode != "" {
		t.Fatalf("full is stored as no mode: %+v", got["pc2"])
	}
	if had, err := SetMode(path, "pc9", "read"); err != nil || had {
		t.Fatalf("SetMode on a machine without a token: %v %v", had, err)
	}
	if _, err := SetMode(path, "pc2", "pm:"); err == nil {
		t.Fatal("SetMode took a mode that does not parse")
	}
	if limit, err := (Machine{Mode: "everything"}).Limit(); err == nil {
		t.Fatalf("a hand-edited mode read as %+v", limit)
	}
}

// mairc-5hs: the daemon's record of machine tokens' last use sits beside machines.json, private, and reads back.
func TestUsedRoundTrip(t *testing.T) {
	dir := t.TempDir()
	path := UsedPath(filepath.Join(dir, "token"))
	if path != filepath.Join(dir, "machines-used.json") {
		t.Fatalf("UsedPath = %q", path)
	}
	if got, err := LoadUsed(path); err != nil || len(got) != 0 {
		t.Fatalf("no file yet: %v %v", got, err)
	}
	want := map[string]Use{"pc2": {SHA256: HashToken("a"), At: "2026-12-08T09:00:00Z"}}
	if err := SaveUsed(path, want); err != nil {
		t.Fatal(err)
	}
	if got, err := LoadUsed(path); err != nil || len(got) != 1 || got["pc2"] != want["pc2"] {
		t.Fatalf("read back: %+v %v", got, err)
	}
	if runtime.GOOS != "windows" {
		if info, _ := os.Stat(path); info.Mode().Perm() != 0o600 {
			t.Fatalf("mode %v, want 0600", info.Mode().Perm())
		}
	}
	if err := os.WriteFile(path, []byte("{"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := LoadUsed(path); err == nil {
		t.Fatal("a broken file was read")
	}
}

func TestWriteTokenReplacesTheFileAndKeepsItPrivate(t *testing.T) {
	path := filepath.Join(t.TempDir(), "token")
	first, err := NewToken()
	if err != nil || len(first) != 64 {
		t.Fatalf("NewToken: %q %v", first, err)
	}
	second, _ := NewToken()
	if first == second {
		t.Fatal("two tokens are equal")
	}
	for _, token := range []string{first, second} {
		if err := WriteToken(path, token); err != nil {
			t.Fatal(err)
		}
		if got, err := ReadToken(path); err != nil || got != token {
			t.Fatalf("ReadToken = %q %v", got, err)
		}
	}
	if runtime.GOOS != "windows" {
		if info, _ := os.Stat(path); info.Mode().Perm() != 0o600 {
			t.Fatalf("token mode %v, want 0600", info.Mode().Perm())
		}
	}
	if _, err := os.Stat(path + ".new"); err == nil {
		t.Fatal("the temporary file was left behind")
	}
}

// A rotated hub token is kept as a machine token of the hub's own machine with an end (mairc-edl): it is live
// before the end and not after, replaces an earlier kept token, and stores a hash, never the token.
func TestKeepPreviousHasAnEnd(t *testing.T) {
	path := MachinesPath(filepath.Join(t.TempDir(), "token"))
	now := time.Date(2026, 11, 17, 18, 0, 0, 0, time.UTC)
	old, _ := NewToken()
	if err := KeepPrevious(path, "hubbox", old, now, now.Add(24*time.Hour)); err != nil {
		t.Fatal(err)
	}
	got, err := LoadMachines(path)
	if err != nil || got["hubbox"].SHA256 != HashToken(old) || got["hubbox"].Until != "2026-11-18T18:00:00Z" {
		t.Fatalf("kept: %+v %v", got, err)
	}
	raw, _ := os.ReadFile(path) // #nosec G304 -- a file this test wrote in t.TempDir
	if strings.Contains(string(raw), old) {
		t.Fatal("machines.json holds the old token itself")
	}
	m := got["hubbox"]
	for _, tc := range []struct {
		at   time.Time
		want bool
	}{
		{now, true},
		{now.Add(24*time.Hour - time.Second), true},
		{now.Add(24 * time.Hour), false},
		{now.Add(48 * time.Hour), false},
	} {
		if m.Live(tc.at) != tc.want {
			t.Errorf("Live at %s = %v, want %v", tc.at.Format(time.RFC3339), !tc.want, tc.want)
		}
	}
	if !(Machine{SHA256: "x"}).Live(now.Add(1000 * time.Hour)) {
		t.Error("a token without an end is not live")
	}
	if (Machine{Until: "not a time"}).Live(now) {
		t.Error("an unreadable end counts as live")
	}
	// A second rotation inside the day replaces the kept token.
	newer, _ := NewToken()
	if err := KeepPrevious(path, "hubbox", newer, now, now.Add(time.Hour)); err != nil {
		t.Fatal(err)
	}
	if got, _ := LoadMachines(path); len(got) != 1 || got["hubbox"].SHA256 != HashToken(newer) {
		t.Fatalf("after a second rotation: %+v", got)
	}
	if err := KeepPrevious(path, "Not A Host", old, now, now); err == nil {
		t.Fatal("an invalid machine name was accepted")
	}
}
