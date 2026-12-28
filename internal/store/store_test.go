package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
)

// The store must satisfy the contract.
var (
	_ core.Store    = (*Store)(nil)
	_ core.Bindings = (*Store)(nil)
)

func TestHookSessionBindings(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	path := filepath.Join(t.TempDir(), "bindings.db")
	s, err := Open(ctx, path)
	must(t, err)
	if got, err := s.HookSessions(ctx); err != nil || len(got) != 0 {
		t.Fatalf("a new store has no bindings: %v %v", got, err)
	}
	must(t, s.BindHookSession(ctx, "sess-a", "fox", t0))
	must(t, s.BindHookSession(ctx, "sess-b", "dog", t0.Add(time.Hour)))
	// Binding a session again replaces its name and its last-used time.
	must(t, s.BindHookSession(ctx, "sess-a", "owl", t0.Add(2*time.Hour)))
	must(t, s.Close())

	// The bindings are in the database: a reopened store has them.
	s, err = Open(ctx, path)
	must(t, err)
	defer func() { _ = s.Close() }()
	got, err := s.HookSessions(ctx)
	must(t, err)
	if len(got) != 2 || got["sess-a"] != "owl" || got["sess-b"] != "dog" {
		t.Fatalf("bindings after reopening: %v", got)
	}
	// sess-b was last used at +1h, sess-a at +2h.
	deleted, err := s.PruneHookSessions(ctx, t0.Add(90*time.Minute))
	must(t, err)
	got, err = s.HookSessions(ctx)
	must(t, err)
	if deleted != 1 || len(got) != 1 || got["sess-a"] != "owl" {
		t.Fatalf("after pruning before +90m: deleted %d, left %v", deleted, got)
	}
}

// PrivateSince: per recipient, the sender's latest private message at or after a time. Room messages, other senders
// and older messages do not count (bead mairc-nan: the private cooldown is per recipient).
func TestPrivateSince(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	s := memory(ctx, t)
	for i, name := range []string{"alice", "bob", "carol", "dave"} {
		must(t, s.UpsertAgent(ctx, name, "seat"+string(rune('a'+i)), t0))
	}
	send := func(sender string, to []string, at time.Time) {
		t.Helper()
		_, err := s.InsertPM(ctx, sender, to, "x", at)
		must(t, err)
	}
	send("alice", []string{"bob"}, t0)
	send("alice", []string{"bob", "carol"}, t0.Add(10*time.Second))
	send("alice", []string{"dave"}, t0.Add(-time.Hour)) // before the window
	send("bob", []string{"alice", "carol"}, t0.Add(20*time.Second))
	_, err := s.InsertRoom(ctx, core.AllRoom, "alice", "room", t0.Add(30*time.Second))
	must(t, err)

	got, err := s.PrivateSince(ctx, "alice", t0.Add(-time.Minute))
	must(t, err)
	if len(got) != 2 || !got["bob"].Equal(t0.Add(10*time.Second)) || !got["carol"].Equal(t0.Add(10*time.Second)) {
		t.Fatalf("alice's recipients since -1m: %v", got)
	}
	// The bound is inclusive, and a later bound leaves out what came before it.
	got, err = s.PrivateSince(ctx, "alice", t0.Add(10*time.Second))
	must(t, err)
	if len(got) != 2 {
		t.Fatalf("since exactly the latest message: %v", got)
	}
	got, err = s.PrivateSince(ctx, "alice", t0.Add(11*time.Second))
	must(t, err)
	if len(got) != 0 {
		t.Fatalf("since after the latest message: %v", got)
	}
	got, err = s.PrivateSince(ctx, "carol", t0.Add(-time.Hour))
	must(t, err)
	if len(got) != 0 {
		t.Fatalf("carol sent nothing: %v", got)
	}
}

func TestMoveSeat(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	seatOf := func(t *testing.T, s *Store, name string) string {
		t.Helper()
		a, ok, err := s.Agent(ctx, name)
		must(t, err)
		if !ok {
			t.Fatalf("agent %s is missing", name)
		}
		return a.Seat
	}
	tests := []struct {
		name             string
		move             [3]string // name, from, to
		wantFox, wantDog string
	}{
		{"the name moves from its old seat", [3]string{"fox", "tmux:%1", "@pc/tmux:%1"}, "@pc/tmux:%1", "tmux:%2"},
		{"not bound to from: nothing changes", [3]string{"fox", "tmux:%9", "@pc/tmux:%1"}, "tmux:%1", "tmux:%2"},
		{"an unknown name: nothing changes", [3]string{"cat", "tmux:%1", "@pc/tmux:%1"}, "tmux:%1", "tmux:%2"},
		{"the new seat's other name is released", [3]string{"fox", "tmux:%1", "tmux:%2"}, "tmux:%2", ""},
		{"an empty seat: nothing changes", [3]string{"fox", "tmux:%1", ""}, "tmux:%1", "tmux:%2"},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			s := memory(ctx, t)
			must(t, s.UpsertAgent(ctx, "fox", "tmux:%1", t0))
			must(t, s.UpsertAgent(ctx, "dog", "tmux:%2", t0))
			must(t, s.MoveSeat(ctx, tc.move[0], tc.move[1], tc.move[2]))
			if fox, dog := seatOf(t, s, "fox"), seatOf(t, s, "dog"); fox != tc.wantFox || dog != tc.wantDog {
				t.Fatalf("seats: fox %q dog %q, want %q and %q", fox, dog, tc.wantFox, tc.wantDog)
			}
		})
	}
}

// start is the fixed instant every test counts from.
func start() time.Time { return time.UnixMilli(1_800_000_000_000) }

func memory(ctx context.Context, t *testing.T) *Store {
	t.Helper()
	s, err := OpenMemory(ctx)
	if err != nil {
		t.Fatalf("OpenMemory: %v", err)
	}
	t.Cleanup(func() { _ = s.Close() })
	return s
}

func must(t *testing.T, err error) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
}

func agents(ctx context.Context, t *testing.T, s *Store, names ...string) {
	t.Helper()
	for _, name := range names {
		must(t, s.UpsertAgent(ctx, name, "", start()))
	}
}

func bodies(msgs []core.Message) []string {
	out := make([]string, len(msgs))
	for i, m := range msgs {
		out[i] = m.Body
	}
	return out
}

func equal(a, b []string) bool { return slices.Equal(a, b) }

func TestUpsertAgent(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	later := t0.Add(time.Minute)
	tests := []struct {
		name     string
		steps    func(s *Store) error
		wantErr  error
		wantSeat map[string]string // agent -> seat after the steps
	}{
		{
			name:     "new name with a seat",
			steps:    func(s *Store) error { return s.UpsertAgent(ctx, "fox", "tmux:%1", t0) },
			wantSeat: map[string]string{"fox": "tmux:%1"},
		},
		{
			name:     "new name without a seat",
			steps:    func(s *Store) error { return s.UpsertAgent(ctx, "fox", "", t0) },
			wantSeat: map[string]string{"fox": ""},
		},
		{
			name: "same name, same seat: updated",
			steps: func(s *Store) error {
				_ = s.UpsertAgent(ctx, "fox", "tmux:%1", t0)
				return s.UpsertAgent(ctx, "fox", "tmux:%1", later)
			},
			wantSeat: map[string]string{"fox": "tmux:%1"},
		},
		{
			name: "name without a seat takes the seat given",
			steps: func(s *Store) error {
				_ = s.UpsertAgent(ctx, "fox", "", t0)
				return s.UpsertAgent(ctx, "fox", "tmux:%1", later)
			},
			wantSeat: map[string]string{"fox": "tmux:%1"},
		},
		{
			name: "called without a seat keeps the seat",
			steps: func(s *Store) error {
				_ = s.UpsertAgent(ctx, "fox", "tmux:%1", t0)
				return s.UpsertAgent(ctx, "fox", "", later)
			},
			wantSeat: map[string]string{"fox": "tmux:%1"},
		},
		{
			name: "name bound to another seat is taken",
			steps: func(s *Store) error {
				_ = s.UpsertAgent(ctx, "fox", "tmux:%1", t0)
				return s.UpsertAgent(ctx, "fox", "tmux:%2", later)
			},
			wantErr:  core.ErrNameTaken,
			wantSeat: map[string]string{"fox": "tmux:%1"},
		},
		{
			name: "mairc-f7w: another own seat of the same place takes the name over",
			steps: func(s *Store) error {
				_ = s.UpsertAgent(ctx, "fox", "@pc/cwd:/w#dcbe4907", t0)
				return s.UpsertAgent(ctx, "fox", "@pc/cwd:/w#2fe7c71c", later)
			},
			wantSeat: map[string]string{"fox": "@pc/cwd:/w#2fe7c71c"},
		},
		{
			name: "mairc-f7w: the place itself takes the name back from an own seat of it",
			steps: func(s *Store) error {
				_ = s.UpsertAgent(ctx, "fox", "@pc/cwd:/w#dcbe4907", t0)
				return s.UpsertAgent(ctx, "fox", "@pc/cwd:/w", later)
			},
			wantSeat: map[string]string{"fox": "@pc/cwd:/w"},
		},
		{
			name: "mairc-f7w: an own seat of another place is still refused",
			steps: func(s *Store) error {
				_ = s.UpsertAgent(ctx, "fox", "@pc/cwd:/w#dcbe4907", t0)
				return s.UpsertAgent(ctx, "fox", "@pc/cwd:/x#dcbe4907", later)
			},
			wantErr:  core.ErrNameTaken,
			wantSeat: map[string]string{"fox": "@pc/cwd:/w#dcbe4907"},
		},
		{
			name: "mairc-f7w: the same place on another machine is still refused",
			steps: func(s *Store) error {
				_ = s.UpsertAgent(ctx, "fox", "@pc/cwd:/w", t0)
				return s.UpsertAgent(ctx, "fox", "@laptop/cwd:/w", later)
			},
			wantErr:  core.ErrNameTaken,
			wantSeat: map[string]string{"fox": "@pc/cwd:/w"},
		},
		{
			name: "a new name in a seat releases the seat's old name",
			steps: func(s *Store) error {
				_ = s.UpsertAgent(ctx, "fox", "tmux:%1", t0)
				return s.UpsertAgent(ctx, "dog", "tmux:%1", later)
			},
			wantSeat: map[string]string{"fox": "", "dog": "tmux:%1"},
		},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			s := memory(ctx, t)
			err := tc.steps(s)
			if !errors.Is(err, tc.wantErr) {
				t.Fatalf("error = %v, want %v", err, tc.wantErr)
			}
			for name, seat := range tc.wantSeat {
				a, ok, err := s.Agent(ctx, name)
				must(t, err)
				if !ok || a.Seat != seat {
					t.Errorf("agent %s: ok=%v seat=%q, want seat %q", name, ok, a.Seat, seat)
				}
			}
		})
	}
}

// mairc-agent-prune-ah5: PruneAgents forgets agents seen before the cutoff, unless one has an unread private
// message or its name is kept (compared without case); a forgotten agent's bindings go with it.
// ReleaseName unbinds the seat and the hook sessions of a name (any case) and keeps the agent and its unread mail.
func TestNoticeUpgradePreservesDetachedOwner(t *testing.T) {
	ctx := t.Context()
	path := filepath.Join(t.TempDir(), "notices.db")
	s, err := Open(ctx, path)
	must(t, err)
	now := start()
	must(t, s.UpsertAgent(ctx, "owner", "desk", now))
	_, err = s.ApplyNotice(ctx, core.NoticeCommand{Action: "register", Owner: "owner-hash", Grant: "grant-hash", Issuer: "issuer", Name: "owner", Seat: "desk", Job: "check", Now: ms(now), Deadline: ms(now.Add(time.Hour))})
	must(t, err)
	_, err = s.db.ExecContext(ctx, `CREATE TRIGGER drop_notices_on_release AFTER UPDATE OF seat ON agent
	BEGIN DELETE FROM notice_route WHERE name=OLD.name; END`)
	must(t, err)
	must(t, s.Close())

	s, err = Open(ctx, path)
	must(t, err)
	defer func() { _ = s.Close() }()
	must(t, s.UpsertAgent(ctx, "other", "desk", now))
	if issuer, err := s.NoticeIssuer(ctx, "grant-hash"); err != nil || issuer != "issuer" {
		t.Fatalf("route lost during implicit seat change: %q %v", issuer, err)
	}
	must(t, s.ReleaseName(ctx, "OWNER"))
	if _, err := s.NoticeIssuer(ctx, "grant-hash"); !errors.Is(err, core.ErrNoRoute) {
		t.Fatal("explicit release did not revoke detached owner's route")
	}
}

func TestReleaseName(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	s := memory(ctx, t)
	must(t, s.UpsertAgent(ctx, "bob", "@pc/cwd:/old", t0))
	must(t, s.UpsertAgent(ctx, "owl", "@pc/cwd:/owl", t0))
	if _, err := s.InsertPM(ctx, "owl", []string{"bob"}, "unread", t0); err != nil {
		t.Fatal(err)
	}
	must(t, s.BindHookSession(ctx, "sess-bob", "bob", t0))
	must(t, s.BindHookSession(ctx, "sess-owl", "owl", t0))

	if err := s.ReleaseName(ctx, "nobody"); !errors.Is(err, core.ErrUnknown) {
		t.Fatalf("unknown name: %v", err)
	}
	must(t, s.ReleaseName(ctx, "BOB"))
	a, ok, err := s.Agent(ctx, "bob")
	must(t, err)
	if !ok || a.Seat != "" {
		t.Fatalf("bob after release: %+v, ok %v", a, ok)
	}
	sessions, err := s.HookSessions(ctx)
	must(t, err)
	if len(sessions) != 1 || sessions["sess-owl"] != "owl" {
		t.Fatalf("hook sessions after release: %v", sessions)
	}
	// Another place takes the name and finds the mail.
	must(t, s.UpsertAgent(ctx, "bob", "@pc/cwd:/new", t0))
	unread, err := s.HasUnreadPM(ctx, "bob")
	must(t, err)
	if !unread {
		t.Fatal("the unread message did not survive the release")
	}
}

func TestPruneAgents(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	s := memory(ctx, t)
	old := t0.Add(-time.Hour)
	for _, name := range []string{"gone", "Kept", "inbox", "sender"} {
		must(t, s.UpsertAgent(ctx, name, "", old))
	}
	must(t, s.UpsertAgent(ctx, "fresh", "", t0))
	if _, err := s.InsertPM(ctx, "sender", []string{"inbox"}, "unread", old); err != nil {
		t.Fatal(err)
	}
	must(t, s.BindHookSession(ctx, "sess-gone", "GONE", t0))
	must(t, s.BindHookSession(ctx, "sess-fresh", "fresh", t0))

	n, err := s.PruneAgents(ctx, t0, []string{"kept"})
	if err != nil || n != 2 {
		t.Fatalf("PruneAgents = %d %v, want 2 (gone, sender)", n, err)
	}
	for _, c := range []struct {
		name string
		want bool
	}{{"gone", false}, {"sender", false}, {"Kept", true}, {"inbox", true}, {"fresh", true}} {
		if _, ok, err := s.Agent(ctx, c.name); err != nil || ok != c.want {
			t.Errorf("agent %s kept: %v (%v), want %v", c.name, ok, err, c.want)
		}
	}
	bound, err := s.HookSessions(ctx)
	if err != nil || len(bound) != 1 || bound["sess-fresh"] != "fresh" {
		t.Fatalf("bindings after the prune: %v (%v)", bound, err)
	}
	if n, err := s.PruneAgents(ctx, t0, nil); err != nil || n != 1 {
		t.Fatalf("with nothing kept: %d %v, want 1 (Kept)", n, err)
	}
}

func TestAgentLookupsAndTimes(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	s := memory(ctx, t)
	if _, ok, err := s.Agent(ctx, "nobody"); err != nil || ok {
		t.Fatalf("missing agent: ok=%v err=%v", ok, err)
	}
	if _, ok, err := s.AgentBySeat(ctx, ""); err != nil || ok {
		t.Fatalf("empty seat: ok=%v err=%v", ok, err)
	}
	must(t, s.UpsertAgent(ctx, "fox", "tty:/dev/pts/3", t0))
	must(t, s.UpsertAgent(ctx, "dog", "", t0.Add(time.Second)))
	must(t, s.UpsertAgent(ctx, "old", "", t0.Add(-48*time.Hour)))

	a, ok, err := s.AgentBySeat(ctx, "tty:/dev/pts/3")
	must(t, err)
	if !ok || a.Name != "fox" || !a.LastSeen.Equal(t0) {
		t.Fatalf("by seat: %+v ok=%v", a, ok)
	}
	if !a.LastPublicAt.IsZero() || !a.LastPrivateAt.IsZero() {
		t.Fatalf("a new agent has sent nothing: %+v", a)
	}
	if rooms, err := s.Rooms(ctx, "fox"); err != nil || !slices.Equal(rooms, []core.RoomCursor{{Room: core.AllRoom}}) {
		t.Fatalf("a new agent hears #all from 0: %+v %v", rooms, err)
	}

	must(t, s.Touch(ctx, "fox", t0.Add(time.Minute)))
	listed, err := s.Agents(ctx, "", t0.Add(-time.Hour), "", 10)
	must(t, err)
	if len(listed) != 2 || listed[0].Name != "fox" || listed[1].Name != "dog" {
		t.Fatalf("agents since an hour ago, most recent first: %+v", listed)
	}
	limited, err := s.Agents(ctx, "", time.Time{}, "", 1)
	must(t, err)
	if len(limited) != 1 || limited[0].Name != "fox" {
		t.Fatalf("limit 1: %+v", limited)
	}
	page, err := s.AgentsPage(ctx, core.AllRoom, t0.Add(-time.Hour), 1, 1)
	must(t, err)
	if len(page) != 1 || page[0].Name != "dog" {
		t.Fatalf("room page at offset 1: %+v", page)
	}
	// A prefix matches the start of a name, ignoring case; LIKE's own characters in it match only themselves.
	must(t, s.UpsertAgent(ctx, "Fo_x9", "", t0))
	must(t, s.UpsertAgent(ctx, "foax", "", t0))
	for _, c := range []struct {
		prefix string
		want   []string
	}{
		{"FO", []string{"fox", "Fo_x9", "foax"}},
		{"fo_", []string{"Fo_x9"}},
		{"fo%", nil},
		{"d", []string{"dog"}},
		{"z", nil},
	} {
		got, err := s.Agents(ctx, "", time.Time{}, c.prefix, 10)
		must(t, err)
		gotNames := make([]string, 0, len(got))
		for _, a := range got {
			gotNames = append(gotNames, a.Name)
		}
		slices.Sort(gotNames)
		want := slices.Clone(c.want)
		slices.Sort(want)
		if !slices.Equal(gotNames, want) {
			t.Fatalf("Agents(prefix %q) = %v, want %v", c.prefix, gotNames, want)
		}
		if n, err := s.AgentCount(ctx, "", time.Time{}, c.prefix); err != nil || n != len(c.want) {
			t.Fatalf("AgentCount(prefix %q) = %d %v, want %d", c.prefix, n, err, len(c.want))
		}
	}

	if _, err := s.InsertRoom(ctx, core.AllRoom, "fox", "hello", t0.Add(2*time.Minute)); err != nil {
		t.Fatal(err)
	}
	if _, err := s.InsertPM(ctx, "fox", []string{"dog"}, "psst", t0.Add(3*time.Minute)); err != nil {
		t.Fatal(err)
	}
	a, _, err = s.Agent(ctx, "fox")
	must(t, err)
	if !a.LastPublicAt.Equal(t0.Add(2*time.Minute)) || !a.LastPrivateAt.Equal(t0.Add(3*time.Minute)) {
		t.Fatalf("send times: %+v", a)
	}
	must(t, s.SetRoomCursor(ctx, "fox", core.AllRoom, 7))
	if rooms, err := s.Rooms(ctx, "fox"); err != nil || !slices.Equal(rooms, []core.RoomCursor{{Room: core.AllRoom, Cursor: 7}}) {
		t.Fatalf("room cursor: %+v %v, want 7", rooms, err)
	}
}

func TestPrivateMessagesAreDeliveredOnce(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	s := memory(ctx, t)
	agents(ctx, t, s, "fox", "dog", "cat", "owl")

	m, err := s.InsertPM(ctx, "fox", []string{"dog", "cat", "dog", "owl"}, "meet at noon", t0)
	must(t, err)
	if m.ID == 0 || m.Kind != core.KindPM || m.Sender != "fox" || m.Line() != "pm fox: meet at noon" {
		t.Fatalf("stored message: %+v", m)
	}
	var rows int
	must(t, s.db.QueryRowContext(ctx, "SELECT count(*) FROM delivery").Scan(&rows))
	if rows != 3 {
		t.Fatalf("delivery rows = %d, want 3 (a recipient named twice gets one)", rows)
	}
	if _, err := s.InsertPM(ctx, "cat", []string{"dog"}, "second", t0.Add(time.Second)); err != nil {
		t.Fatal(err)
	}

	for _, name := range []string{"dog", "cat", "owl"} {
		has, err := s.HasUnreadPM(ctx, name)
		must(t, err)
		if !has {
			t.Errorf("%s should have an unread message", name)
		}
	}
	if has, err := s.HasUnreadPM(ctx, "fox"); err != nil || has {
		t.Fatalf("the sender has nothing unread: has=%v err=%v", has, err)
	}

	got, _, dropped, err := s.UnreadPMs(ctx, "dog", t0.Add(time.Minute), 0)
	must(t, err)
	if dropped != 0 {
		t.Fatalf("dropped = %d with nothing pruned", dropped)
	}
	if !equal(bodies(got), []string{"meet at noon", "second"}) || got[0].Sender != "fox" || !got[0].At.Equal(t0) {
		t.Fatalf("dog's unread, oldest first: %+v", got)
	}
	again, _, _, err := s.UnreadPMs(ctx, "dog", t0.Add(2*time.Minute), 0)
	must(t, err)
	if len(again) != 0 {
		t.Fatalf("a second read returned %d messages", len(again))
	}
	if has, _ := s.HasUnreadPM(ctx, "dog"); has {
		t.Fatal("dog still has unread messages after reading")
	}
	if has, _ := s.HasUnreadPM(ctx, "cat"); !has {
		t.Fatal("dog reading must not mark cat's copy")
	}
	var deliveredMS int64
	must(t, s.db.QueryRowContext(ctx,
		"SELECT delivered_ms FROM delivery WHERE recipient = 'dog' AND message_id = ?", m.ID).Scan(&deliveredMS))
	if deliveredMS != t0.Add(time.Minute).UnixMilli() {
		t.Fatalf("delivered_ms = %d", deliveredMS)
	}
}

func TestRoomReads(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	s := memory(ctx, t)
	agents(ctx, t, s, "fox", "dog")
	if id, err := s.MaxRoomID(ctx, core.AllRoom); err != nil || id != 0 {
		t.Fatalf("empty room: id=%d err=%v", id, err)
	}
	ids := make([]int64, 0, 6)
	for i := range 6 {
		sender := "fox"
		if i%2 == 1 {
			sender = "dog"
		}
		m, err := s.InsertRoom(ctx, core.AllRoom, sender, fmt.Sprintf("line %d", i), t0.Add(time.Duration(i)*time.Second))
		must(t, err)
		ids = append(ids, m.ID)
	}
	// A private message never shows in the room.
	if _, err := s.InsertPM(ctx, "fox", []string{"dog"}, "private", t0.Add(time.Minute)); err != nil {
		t.Fatal(err)
	}
	if id, err := s.MaxRoomID(ctx, core.AllRoom); err != nil || id != ids[5] {
		t.Fatalf("MaxRoomID = %d, want %d (err %v)", id, ids[5], err)
	}

	tail, err := s.RoomTail(ctx, core.AllRoom, 3, 0)
	must(t, err)
	if !equal(bodies(tail), []string{"line 3", "line 4", "line 5"}) || tail[0].Line() != "room dog: line 3" {
		t.Fatalf("tail 3, oldest first: %v", bodies(tail))
	}
	all, err := s.RoomTail(ctx, core.AllRoom, 100, 0)
	must(t, err)
	if len(all) != 6 {
		t.Fatalf("tail 100 returned %d lines", len(all))
	}
	// skip pages back from the newest; past the oldest stored line there is less, then nothing.
	for _, c := range []struct {
		limit, skip int
		want        []string
	}{
		{2, 2, []string{"line 2", "line 3"}},
		{3, 4, []string{"line 0", "line 1"}},
		{3, 6, nil},
	} {
		page, err := s.RoomTail(ctx, core.AllRoom, c.limit, c.skip)
		must(t, err)
		if !equal(bodies(page), c.want) {
			t.Fatalf("RoomTail(%d, skip %d) = %v, want %v", c.limit, c.skip, bodies(page), c.want)
		}
	}

	// More new lines than the limit: the newest ones, in ascending order, without the reader's own.
	since, err := s.RoomSince(ctx, core.AllRoom, ids[0], "dog", 2)
	must(t, err)
	if !equal(bodies(since), []string{"line 2", "line 4"}) {
		t.Fatalf("since line 0, not dog's, newest 2: %v", bodies(since))
	}
	none, err := s.RoomSince(ctx, core.AllRoom, ids[5], "dog", 10)
	must(t, err)
	if len(none) != 0 {
		t.Fatalf("nothing is newer than the newest: %v", bodies(none))
	}

	// RoomBetween returns the lines strictly between two ids, not the reader's own, newest first, at most limit.
	for _, c := range []struct {
		exclude string
		limit   int
		want    []int64
	}{
		{"dog", 10, []int64{ids[4], ids[2]}},
		{"fox", 10, []int64{ids[3]}},
		{"nobody", 2, []int64{ids[4], ids[3]}},
	} {
		got, err := s.RoomBetween(ctx, core.AllRoom, ids[1], ids[5], c.exclude, c.limit)
		must(t, err)
		gotIDs := make([]int64, 0, len(got))
		for _, m := range got {
			gotIDs = append(gotIDs, m.ID)
		}
		if !slices.Equal(gotIDs, c.want) {
			t.Fatalf("RoomBetween(line 1, line 5, not %s, %d) = %v, want %v", c.exclude, c.limit, gotIDs, c.want)
		}
	}
	// RoomCountSince counts what RoomSince would return without a limit: not the reader's own, not pruned.
	for _, c := range []struct {
		exclude string
		want    int
	}{{"dog", 2}, {"fox", 3}} {
		if n, err := s.RoomCountSince(ctx, core.AllRoom, ids[0], c.exclude); err != nil || n != c.want {
			t.Fatalf("RoomCountSince(line 0, not %s) = %d, want %d (err %v)", c.exclude, n, c.want, err)
		}
	}
	if _, err := s.Prune(ctx, t0.Add(time.Hour+2500*time.Millisecond), 1, 1000); err != nil {
		t.Fatal(err)
	}
	if n, err := s.RoomCountSince(ctx, core.AllRoom, ids[0], "dog"); err != nil || n != 1 {
		t.Fatalf("after pruning lines 0-2, RoomCountSince = %d, want 1 (err %v)", n, err)
	}
}

// UnreadPMs with a limit returns the oldest ones, marks only those delivered and says how many are left; a message
// arriving between two reads comes after the older ones.
func TestUnreadPMsLimit(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	s := memory(ctx, t)
	agents(ctx, t, s, "fox", "dog")
	send := func(from, to int) {
		for i := from; i <= to; i++ {
			if _, err := s.InsertPM(ctx, "fox", []string{"dog"}, fmt.Sprintf("p%d", i), t0); err != nil {
				t.Fatal(err)
			}
		}
	}
	send(1, 25)
	steps := []struct {
		limit       int
		first, last string
		n, more     int
	}{
		{20, "p1", "p20", 20, 5},
		{20, "p21", "p26", 6, 0}, // p26 arrived between the two reads
		{20, "", "", 0, 0},
	}
	for i, step := range steps {
		if i == 1 {
			send(26, 26)
		}
		got, more, _, err := s.UnreadPMs(ctx, "dog", t0.Add(time.Minute), step.limit)
		must(t, err)
		if len(got) != step.n || more != step.more ||
			(step.n > 0 && (got[0].Body != step.first || got[len(got)-1].Body != step.last)) {
			t.Fatalf("step %d: %v, more %d", i, bodies(got), more)
		}
	}
	send(27, 46)
	got, more, _, err := s.UnreadPMs(ctx, "dog", t0.Add(time.Minute), 20)
	must(t, err)
	if len(got) != 20 || more != 0 {
		t.Fatalf("exactly the limit: %d messages, more %d", len(got), more)
	}
	if has, err := s.HasUnreadPM(ctx, "dog"); err != nil || has {
		t.Fatalf("HasUnreadPM = %v, %v after all were taken", has, err)
	}
}

// MessagesAfter reads by id for MCP Events: private messages to the reader, room lines not its own, oldest first,
// and it marks nothing delivered. MessageIDs gives the oldest kept and the newest ever stored.
func TestMessagesAfterAndMessageIDs(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	s := memory(ctx, t)
	agents(ctx, t, s, "fox", "dog", "owl")
	if oldest, newest, err := s.MessageIDs(ctx); err != nil || oldest != 0 || newest != 0 {
		t.Fatalf("empty: %d %d %v", oldest, newest, err)
	}
	var ids []int64
	add := func(m core.Message, err error) {
		t.Helper()
		must(t, err)
		ids = append(ids, m.ID)
	}
	add(s.InsertRoom(ctx, core.AllRoom, "fox", "r0", t0))
	add(s.InsertPM(ctx, "fox", []string{"dog"}, "p1", t0.Add(time.Second)))
	add(s.InsertRoom(ctx, core.AllRoom, "dog", "r2", t0.Add(2*time.Second)))
	add(s.InsertPM(ctx, "owl", []string{"dog", "fox"}, "p3", t0.Add(3*time.Second)))
	add(s.InsertRoom(ctx, core.AllRoom, "owl", "r4", t0.Add(4*time.Second)))
	add(s.InsertPM(ctx, "dog", []string{"fox"}, "p5", t0.Add(5*time.Second)))

	cases := []struct {
		kind  core.Kind
		name  string
		after int64
		limit int
		want  []string
	}{
		{core.KindPM, "dog", 0, 10, []string{"p1", "p3"}},
		{core.KindPM, "fox", 0, 10, []string{"p3", "p5"}},
		{core.KindPM, "fox", ids[3], 10, []string{"p5"}},
		{core.KindPM, "owl", 0, 10, nil},
		{core.KindRoom, "dog", 0, 10, []string{"r0", "r4"}},
		{core.KindRoom, "", 0, 10, []string{"r0", "r2", "r4"}}, // mairc tail: every room's lines
		{core.KindRoom, "fox", 0, 1, []string{"r2"}},
		{core.KindRoom, "fox", ids[2], 10, []string{"r4"}},
		{core.KindRoom, "fox", ids[5], 10, nil},
	}
	for _, c := range cases {
		got, err := s.MessagesAfter(ctx, c.kind, c.name, c.after, c.limit)
		must(t, err)
		if !equal(bodies(got), c.want) {
			t.Errorf("%s for %s after %d limit %d: %v, want %v", c.kind, c.name, c.after, c.limit, bodies(got), c.want)
		}
	}
	// The bounded query keeps IDs for gap detection but hides every other field for invisible lines.
	for _, c := range []struct {
		kind core.Kind
		want []string
	}{
		{core.KindPM, []string{"", "", "p3", ""}},
		{core.KindRoom, []string{"", "r2", "", "r4"}},
	} {
		window, err := s.EventWindow(ctx, c.kind, "FOX", ids[0], ids[4])
		must(t, err)
		if !equal(bodies(window), c.want) {
			t.Fatalf("window for %s: %v, want %v", c.kind, bodies(window), c.want)
		}
		for i, m := range window {
			if m.ID != ids[i+1] || (c.want[i] == "" && m != (core.Message{ID: m.ID})) {
				t.Errorf("window for %s at %d: %+v", c.kind, i, m)
			}
		}
	}
	// Reading them marked nothing: dog's private messages are still unread.
	unread, _, _, err := s.UnreadPMs(ctx, "dog", t0.Add(time.Minute), 0)
	must(t, err)
	if !equal(bodies(unread), []string{"p1", "p3"}) {
		t.Fatalf("unread after MessagesAfter: %v", bodies(unread))
	}
	// fox reads too, so no message is still awaited and the count prune may take any of them.
	_, _, _, err = s.UnreadPMs(ctx, "fox", t0.Add(time.Minute), 0)
	must(t, err)
	if oldest, newest, err := s.MessageIDs(ctx); err != nil || oldest != ids[0] || newest != ids[5] {
		t.Fatalf("MessageIDs = %d %d %v, want %d %d", oldest, newest, err, ids[0], ids[5])
	}
	// After a prune the oldest moves up (keeping r2, r4 and p3, p5: room lines and private messages are counted
	// apart); after everything is gone the newest is still the newest ever stored.
	_, err = s.Prune(ctx, t0.Add(time.Hour), 24, 2)
	must(t, err)
	if oldest, newest, err := s.MessageIDs(ctx); err != nil || oldest != ids[2] || newest != ids[5] {
		t.Fatalf("after prune: %d %d %v, want %d %d", oldest, newest, err, ids[2], ids[5])
	}
	_, err = s.Prune(ctx, t0.Add(48*time.Hour), 24, 2)
	must(t, err)
	if oldest, newest, err := s.MessageIDs(ctx); err != nil || oldest != 0 || newest != ids[5] {
		t.Fatalf("all pruned: %d %d %v, want 0 %d", oldest, newest, err, ids[5])
	}
}

func TestPrune(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	fill := func(t *testing.T, s *Store) {
		t.Helper()
		agents(ctx, t, s, "fox", "dog")
		for i := range 10 {
			when := t0.Add(time.Duration(i) * time.Hour)
			if i%2 == 0 {
				_, err := s.InsertRoom(ctx, core.AllRoom, "fox", fmt.Sprintf("m%d", i), when)
				must(t, err)
			} else {
				_, err := s.InsertPM(ctx, "fox", []string{"dog"}, fmt.Sprintf("m%d", i), when)
				must(t, err)
			}
		}
	}
	count := func(t *testing.T, s *Store, table string) int {
		t.Helper()
		var n int
		must(t, s.db.QueryRowContext(ctx, "SELECT count(*) FROM "+table).Scan(&n))
		return n
	}
	// Ten messages an hour apart: room lines m0, m2, ..., m8 and private messages m1, m3, ..., m9 to dog. keepMessages
	// counts the room's lines and the private messages apart. When dog has read, both are trimmed; when not, the five
	// private ones wait and only the room lines are trimmed, while the age limit still takes everything older.
	tests := []struct {
		name                      string
		read                      bool
		now                       time.Time
		keepHours, keepMessages   int
		wantDeleted, wantMessages int
		wantDeliveries            int
	}{
		{"read: nothing to do", true, t0.Add(9 * time.Hour), 24, 1000, 0, 10, 5},
		{"read: by age, older than 4 hours at hour 9", true, t0.Add(9 * time.Hour), 4, 1000, 5, 5, 3},
		{"read: by count, newest 3 of each", true, t0.Add(9 * time.Hour), 24, 3, 4, 6, 3},
		{"read: both, age leaves 5, count leaves 2 of each", true, t0.Add(9 * time.Hour), 4, 2, 6, 4, 2},
		{"read: count 1 keeps the newest of each", true, t0.Add(9 * time.Hour), 24, 1, 8, 2, 1},
		{"unread: nothing to do", false, t0.Add(9 * time.Hour), 24, 1000, 0, 10, 5},
		{"unread: the age limit takes unread ones too", false, t0.Add(9 * time.Hour), 4, 1000, 5, 5, 3},
		{"unread: count trims room lines only", false, t0.Add(9 * time.Hour), 24, 3, 2, 8, 5},
		{"unread: both", false, t0.Add(9 * time.Hour), 4, 2, 5, 5, 3},
		{"unread: count 1 keeps the newest room line", false, t0.Add(9 * time.Hour), 24, 1, 4, 6, 5},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			s := memory(ctx, t)
			fill(t, s)
			if tc.read {
				_, _, _, err := s.UnreadPMs(ctx, "dog", t0.Add(9*time.Hour), 0)
				must(t, err)
			}
			deleted, err := s.Prune(ctx, tc.now, tc.keepHours, tc.keepMessages)
			must(t, err)
			if deleted != tc.wantDeleted {
				t.Errorf("deleted = %d, want %d", deleted, tc.wantDeleted)
			}
			if got := count(t, s, "message"); got != tc.wantMessages {
				t.Errorf("messages left = %d, want %d", got, tc.wantMessages)
			}
			if got := count(t, s, "delivery"); got != tc.wantDeliveries {
				t.Errorf("delivery rows left = %d, want %d (they follow their message)", got, tc.wantDeliveries)
			}
		})
	}
}

// keep_messages never deletes an unread private message: five wait through a count prune of 3, and once read they
// are trimmed like any other message.
func TestCountPruneWaitsForTheReader(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	s := memory(ctx, t)
	agents(ctx, t, s, "fox", "dog")
	for i := range 5 {
		_, err := s.InsertPM(ctx, "fox", []string{"dog"}, fmt.Sprintf("p%d", i), t0.Add(time.Duration(i)*time.Second))
		must(t, err)
	}
	deleted, err := s.Prune(ctx, t0.Add(time.Minute), 24, 3)
	must(t, err)
	if deleted != 0 {
		t.Fatalf("deleted %d unread private messages", deleted)
	}
	got, _, _, err := s.UnreadPMs(ctx, "dog", t0.Add(time.Minute), 0)
	must(t, err)
	if len(got) != 5 {
		t.Fatalf("dog got %d messages, want 5", len(got))
	}
	deleted, err = s.Prune(ctx, t0.Add(2*time.Minute), 24, 3)
	must(t, err)
	if deleted != 2 {
		t.Fatalf("after reading, deleted %d, want 2", deleted)
	}
}

// A message to several recipients is kept while any of them has not read it, until it is too old.
func TestGroupMessageWaitsForEveryRecipient(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	s := memory(ctx, t)
	agents(ctx, t, s, "fox", "dog", "cat")
	group, err := s.InsertPM(ctx, "fox", []string{"dog", "cat"}, "to both", t0)
	must(t, err)
	for i := range 3 {
		_, err := s.InsertRoom(ctx, core.AllRoom, "fox", fmt.Sprintf("r%d", i), t0.Add(time.Duration(i+1)*time.Second))
		must(t, err)
	}
	_, _, _, err = s.UnreadPMs(ctx, "dog", t0.Add(time.Minute), 0)
	must(t, err)
	kept := func() bool {
		t.Helper()
		oldest, _, err := s.MessageIDs(ctx)
		must(t, err)
		return oldest == group.ID
	}
	_, err = s.Prune(ctx, t0.Add(time.Minute), 24, 1)
	must(t, err)
	if !kept() {
		t.Fatal("the group message went while cat had not read it")
	}
	_, _, _, err = s.UnreadPMs(ctx, "cat", t0.Add(time.Minute), 0)
	must(t, err)
	// Private messages are counted apart from room lines: a newer one, read, is the one keep_messages 1 keeps.
	_, err = s.InsertPM(ctx, "fox", []string{"dog"}, "newer", t0.Add(4*time.Second))
	must(t, err)
	_, _, _, err = s.UnreadPMs(ctx, "dog", t0.Add(time.Minute), 0)
	must(t, err)
	_, err = s.Prune(ctx, t0.Add(time.Minute), 24, 1)
	must(t, err)
	if kept() {
		t.Fatal("the group message stayed after every recipient read it")
	}

	// Unread by cat but older than keep_hours: the age limit takes it.
	late, err := s.InsertPM(ctx, "fox", []string{"dog", "cat"}, "late", t0.Add(time.Hour))
	must(t, err)
	_, _, _, err = s.UnreadPMs(ctx, "dog", t0.Add(time.Hour), 0)
	must(t, err)
	_, err = s.Prune(ctx, t0.Add(26*time.Hour), 24, 1000)
	must(t, err)
	if got, err := s.MessagesAfter(ctx, core.KindPM, "cat", late.ID-1, 10); err != nil || len(got) != 0 {
		t.Fatalf("an unread message older than keep_hours survived: %v %v", bodies(got), err)
	}
}

// Past maxUnreadPerRecipient unread private messages, the oldest are dropped and counted, the count arrives with the
// next delivery and goes back to 0.
func TestUnreadCeilingDropsTheOldestAndCountsThem(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	s := memory(ctx, t)
	agents(ctx, t, s, "fox", "dog")
	for i := range maxUnreadPerRecipient + 1 {
		_, err := s.InsertPM(ctx, "fox", []string{"dog"}, fmt.Sprintf("p%d", i), t0.Add(time.Duration(i)*time.Millisecond))
		must(t, err)
	}
	deleted, err := s.Prune(ctx, t0.Add(time.Minute), 24, 1000)
	must(t, err)
	if deleted != 1 {
		t.Fatalf("deleted %d, want the 1 oldest", deleted)
	}
	var stored int
	must(t, s.db.QueryRowContext(ctx, "SELECT pm_dropped FROM agent WHERE name = 'dog'").Scan(&stored))
	if stored != 1 {
		t.Fatalf("pm_dropped = %d, want 1", stored)
	}
	got, _, dropped, err := s.UnreadPMs(ctx, "dog", t0.Add(time.Minute), 0)
	must(t, err)
	if dropped != 1 || len(got) != maxUnreadPerRecipient || got[0].Body != "p1" {
		t.Fatalf("delivery: dropped=%d, %d messages starting %q", dropped, len(got), got[0].Body)
	}
	_, _, dropped, err = s.UnreadPMs(ctx, "dog", t0.Add(2*time.Minute), 0)
	must(t, err)
	if dropped != 0 {
		t.Fatalf("dropped = %d after it was told", dropped)
	}
	// fox's own copy of nothing: the sender's state is untouched.
	must(t, s.db.QueryRowContext(ctx, "SELECT pm_dropped FROM agent WHERE name = 'fox'").Scan(&stored))
	if stored != 0 {
		t.Fatalf("fox pm_dropped = %d", stored)
	}
}

// A database an older version created, without agent.pm_dropped, gains the column when opened.
// A database the previous version made, with names compared in their case, opens, is rebuilt once and keeps every
// name, message, delivery and the message id sequence; afterwards names match without case.
func TestOpenMakesAnOldDatabaseCompareNamesWithoutCase(t *testing.T) {
	ctx := context.Background()
	path := filepath.Join(t.TempDir(), "old.db")
	old, err := sql.Open("sqlite", "file:"+path+"?_pragma=foreign_keys(ON)")
	must(t, err)
	_, err = old.ExecContext(ctx, `CREATE TABLE agent (
  name TEXT PRIMARY KEY, seat TEXT UNIQUE, last_seen_ms INTEGER NOT NULL,
  last_public_ms INTEGER NOT NULL DEFAULT 0, last_private_ms INTEGER NOT NULL DEFAULT 0,
  room_cursor INTEGER NOT NULL DEFAULT 0, pm_dropped INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
CREATE TABLE message (id INTEGER PRIMARY KEY AUTOINCREMENT, at_ms INTEGER NOT NULL, sender TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('room', 'pm')), body TEXT NOT NULL);
CREATE INDEX message_room ON message (id) WHERE kind = 'room';
CREATE INDEX message_at ON message (at_ms);
CREATE TABLE delivery (message_id INTEGER NOT NULL REFERENCES message (id) ON DELETE CASCADE,
  recipient TEXT NOT NULL, delivered_ms INTEGER, PRIMARY KEY (message_id, recipient)) WITHOUT ROWID;
CREATE INDEX delivery_unread ON delivery (recipient) WHERE delivered_ms IS NULL;
CREATE TABLE hook_session (session TEXT PRIMARY KEY, name TEXT NOT NULL, last_used_ms INTEGER NOT NULL) WITHOUT ROWID;
INSERT INTO agent (name, seat, last_seen_ms, room_cursor) VALUES ('fox', 's1', 1, 1), ('dog', 's2', 1, 0);
INSERT INTO message (at_ms, sender, kind, body) VALUES (1, 'fox', 'room', 'hello'), (2, 'fox', 'pm', 'psst'),
  (3, 'dog', 'pm', 'read'), (4, 'fox', 'room', 'gone');
INSERT INTO delivery (message_id, recipient, delivered_ms) VALUES (2, 'dog', NULL), (3, 'fox', 5);
DELETE FROM message WHERE id = 4;
INSERT INTO hook_session VALUES ('sess', 'dog', 1);`)
	must(t, err)
	must(t, old.Close())

	for open := 1; open <= 2; open++ { // the second open finds nothing to rebuild
		s, err := Open(ctx, path)
		if err != nil {
			t.Fatalf("open %d: %v", open, err)
		}
		var ddl string
		must(t, s.db.QueryRowContext(ctx, "SELECT sql FROM sqlite_master WHERE name = 'delivery'").Scan(&ddl))
		if !strings.Contains(ddl, "COLLATE NOCASE") {
			t.Fatalf("open %d: delivery not rebuilt: %s", open, ddl)
		}
		var agentsN, messages, deliveries int
		var indexes string
		must(t, s.db.QueryRowContext(ctx, `SELECT (SELECT COUNT(*) FROM agent), (SELECT COUNT(*) FROM message),
			(SELECT COUNT(*) FROM delivery), (SELECT group_concat(name, ',' ORDER BY name) FROM sqlite_master WHERE type = 'index' AND sql IS NOT NULL)`).
			Scan(&agentsN, &messages, &deliveries, &indexes))
		const wantIndexes = "agent_room_room,delivery_unread,message_at,message_in_room,notice_expiry," +
			"review_expiry,review_from,review_history,review_to,send_expiry"
		if agentsN != 2 || messages != 3 || deliveries != 2 || indexes != wantIndexes {
			t.Fatalf("open %d: %d agents, %d messages, %d deliveries, indexes %s", open, agentsN, messages, deliveries, indexes)
		}
		if a, ok, err := s.Agent(ctx, "FOX"); err != nil || !ok || a.Name != "fox" || a.Seat != "s1" {
			t.Fatalf("open %d: Agent(FOX) = %+v %v %v", open, a, ok, err)
		}
		// The rooms move runs before the rebuild, which would otherwise drop room_cursor unread.
		if rooms, err := s.Rooms(ctx, "FOX"); err != nil || !slices.Equal(rooms, []core.RoomCursor{{Room: core.AllRoom, Cursor: 1}}) {
			t.Fatalf("open %d: Rooms(FOX) = %+v %v", open, rooms, err)
		}
		if tail, err := s.RoomTail(ctx, core.AllRoom, 10, 0); err != nil || len(tail) != 1 || tail[0].Body != "hello" || tail[0].Room != core.AllRoom {
			t.Fatalf("open %d: #all = %+v %v", open, tail, err)
		}
		if has, err := s.HasUnreadPM(ctx, "Dog"); err != nil || !has {
			t.Fatalf("open %d: HasUnreadPM(Dog) = %v %v", open, has, err)
		}
		if open == 2 {
			m, err := s.InsertRoom(ctx, core.AllRoom, "Fox", "new", start())
			must(t, err)
			if m.ID != 5 {
				t.Fatalf("next message id %d, want 5: an id was reused", m.ID)
			}
			// Foreign keys are on again: deleting a message removes its deliveries.
			_, err = s.db.ExecContext(ctx, "DELETE FROM message WHERE id = 2")
			must(t, err)
			if has, err := s.HasUnreadPM(ctx, "dog"); err != nil || has {
				t.Fatalf("delivery outlived its message: %v %v", has, err)
			}
		}
		must(t, s.Close())
	}
}

// A database an older version made without agent.pm_dropped, doing and doing_ms gains them when opened.
func TestOpenAddsNewAgentColumnsToAnOldDatabase(t *testing.T) {
	ctx := context.Background()
	path := filepath.Join(t.TempDir(), "old.db")
	old, err := sql.Open("sqlite", "file:"+path)
	must(t, err)
	_, err = old.ExecContext(ctx, `CREATE TABLE agent (
  name TEXT PRIMARY KEY, seat TEXT UNIQUE, last_seen_ms INTEGER NOT NULL,
  last_public_ms INTEGER NOT NULL DEFAULT 0, last_private_ms INTEGER NOT NULL DEFAULT 0,
  room_cursor INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
INSERT INTO agent (name, last_seen_ms) VALUES ('fox', 1);`)
	must(t, err)
	must(t, old.Close())
	s, err := Open(ctx, path)
	must(t, err)
	defer func() { _ = s.Close() }()
	var dropped int
	must(t, s.db.QueryRowContext(ctx, "SELECT pm_dropped FROM agent WHERE name = 'fox'").Scan(&dropped))
	if dropped != 0 {
		t.Fatalf("pm_dropped = %d", dropped)
	}
	if a, ok, err := s.Agent(ctx, "fox"); err != nil || !ok || a.Doing != "" || !a.DoingAt.IsZero() {
		t.Fatalf("Agent(fox) = %+v %v %v", a, ok, err)
	}
	must(t, s.SetDoing(ctx, "fox", "store migration", start()))
	if a, _, err := s.Agent(ctx, "fox"); err != nil || a.Doing != "store migration" {
		t.Fatalf("after SetDoing: %+v %v", a, err)
	}
}

// mairc-dem: a message keeps the machine its sender's seat named when it was sent, read back by every query that
// returns messages; an agent reports its seat's machine; a topic keeps the machine it was given; an old database
// gets the columns, its rows with no machine.
func TestMessageMachine(t *testing.T) {
	ctx := t.Context()
	path := filepath.Join(t.TempDir(), "old.db")
	old, err := sql.Open("sqlite", "file:"+path)
	must(t, err)
	_, err = old.ExecContext(ctx, `CREATE TABLE message (id INTEGER PRIMARY KEY AUTOINCREMENT, at_ms INTEGER NOT NULL,
  sender TEXT NOT NULL COLLATE NOCASE, kind TEXT NOT NULL CHECK (kind IN ('room', 'pm')), body TEXT NOT NULL);
CREATE TABLE topic (id INTEGER PRIMARY KEY CHECK (id = 1), text TEXT NOT NULL, setter TEXT NOT NULL,
  at_ms INTEGER NOT NULL);
INSERT INTO message (at_ms, sender, kind, body) VALUES (1, 'gone', 'room', 'before');`)
	must(t, err)
	must(t, old.Close())
	s, err := Open(ctx, path)
	must(t, err)
	defer func() { _ = s.Close() }()
	now := start()
	must(t, s.UpsertAgent(ctx, "owl", "@spoke1/tmux:%1", now))
	must(t, s.UpsertAgent(ctx, "bob", "@hub/tmux:%1", now))
	must(t, s.UpsertAgent(ctx, "old", "tmux:%2", now))
	if a, _, err := s.Agent(ctx, "owl"); err != nil || a.Machine != "spoke1" {
		t.Fatalf("Agent(owl) = %+v %v", a, err)
	}
	m, err := s.InsertRoom(ctx, core.AllRoom, "owl", "from the spoke", now)
	if err != nil || m.Machine != "spoke1" {
		t.Fatalf("InsertRoom = %+v %v", m, err)
	}
	_, err = s.InsertRoom(ctx, core.AllRoom, "old", "no host", now)
	must(t, err)
	_, err = s.InsertPM(ctx, "owl", []string{"bob"}, "psst", now)
	must(t, err)
	_, err = s.db.ExecContext(ctx, "UPDATE agent SET seat = '@elsewhere/x' WHERE name = 'owl'")
	must(t, err) // a later move of the name leaves its lines alone
	lines := func(ms []core.Message) string {
		var b strings.Builder
		for _, m := range ms {
			b.WriteString(m.Line() + "|")
		}
		return b.String()
	}
	tail, err := s.RoomTail(ctx, core.AllRoom, 10, 0)
	if err != nil || lines(tail) != "room gone: before|room owl@spoke1: from the spoke|room old: no host|" {
		t.Fatalf("RoomTail = %q %v", lines(tail), err)
	}
	since, err := s.RoomSince(ctx, core.AllRoom, 0, "bob", 10)
	if err != nil || lines(since) != lines(tail) {
		t.Fatalf("RoomSince = %q %v", lines(since), err)
	}
	between, err := s.RoomBetween(ctx, core.AllRoom, 0, 3, "bob", 10)
	if err != nil || lines(between) != "room owl@spoke1: from the spoke|room gone: before|" {
		t.Fatalf("RoomBetween = %q %v", lines(between), err)
	}
	after, err := s.MessagesAfter(ctx, core.KindPM, "bob", 0, 10)
	if err != nil || lines(after) != "pm owl@spoke1: psst|" {
		t.Fatalf("MessagesAfter = %q %v", lines(after), err)
	}
	pms, _, _, err := s.UnreadPMs(ctx, "bob", now, 0)
	if err != nil || lines(pms) != "pm owl@spoke1: psst|" {
		t.Fatalf("UnreadPMs = %q %v", lines(pms), err)
	}
	want := core.Topic{Text: "goal", Setter: "owl", Machine: "spoke1", At: now}
	must(t, s.SetTopic(ctx, core.AllRoom, want))
	if got, err := s.Topic(ctx, core.AllRoom); err != nil || got != want {
		t.Fatalf("Topic = %+v %v", got, err)
	}
}

// mairc-84r: an agent's status is stored with its time, read back by Agent, AgentBySeat and Agents, cleared by "",
// kept across a reopen and forgotten with the agent.
func TestSetDoing(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	path := filepath.Join(t.TempDir(), "doing.db")
	s, err := Open(ctx, path)
	must(t, err)
	must(t, s.UpsertAgent(ctx, "Fox", "s1", t0))
	must(t, s.UpsertAgent(ctx, "dog", "s2", t0))
	must(t, s.SetDoing(ctx, "nobody", "x", t0)) // an unknown name changes nothing
	must(t, s.SetDoing(ctx, "fox", "store migration", t0.Add(time.Minute)))
	must(t, s.Close())

	s, err = Open(ctx, path)
	must(t, err)
	defer func() { _ = s.Close() }()
	want := t0.Add(time.Minute)
	if a, _, err := s.AgentBySeat(ctx, "s1"); err != nil || a.Doing != "store migration" || !a.DoingAt.Equal(want) {
		t.Fatalf("AgentBySeat = %+v %v", a, err)
	}
	list, err := s.Agents(ctx, "", t0, "", 10)
	must(t, err)
	if len(list) != 2 || list[0].Doing+list[1].Doing != "store migration" {
		t.Fatalf("Agents = %+v", list)
	}
	must(t, s.SetDoing(ctx, "FOX", "", t0.Add(2*time.Minute)))
	if a, _, err := s.Agent(ctx, "fox"); err != nil || a.Doing != "" || !a.DoingAt.IsZero() {
		t.Fatalf("cleared = %+v %v", a, err)
	}
	must(t, s.SetDoing(ctx, "dog", "reviews", t0))
	if n, err := s.PruneAgents(ctx, t0.Add(time.Hour), nil); err != nil || n != 2 {
		t.Fatalf("PruneAgents = %d %v", n, err)
	}
	must(t, s.UpsertAgent(ctx, "dog", "s3", t0.Add(2*time.Hour)))
	if a, _, err := s.Agent(ctx, "dog"); err != nil || a.Doing != "" {
		t.Fatalf("a pruned agent's status came back: %+v %v", a, err)
	}
}

func TestTopic(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	path := filepath.Join(t.TempDir(), "topic.db")
	s, err := Open(ctx, path)
	must(t, err)
	if got, err := s.Topic(ctx, core.AllRoom); err != nil || got != (core.Topic{}) {
		t.Fatalf("no topic yet = %+v %v", got, err)
	}
	must(t, s.SetTopic(ctx, core.AllRoom, core.Topic{Text: "goal: ship rc5", Setter: "Fox", At: t0}))
	must(t, s.SetTopic(ctx, core.AllRoom, core.Topic{Text: "goal: ship rc6", Setter: "dog", At: t0.Add(time.Minute)}))
	// Pruning every message, by age and by count, leaves the topic.
	_, err = s.Prune(ctx, t0.Add(1000*time.Hour), 1, 1)
	must(t, err)
	must(t, s.Close())

	s, err = Open(ctx, path)
	must(t, err)
	defer func() { _ = s.Close() }()
	want := core.Topic{Text: "goal: ship rc6", Setter: "dog", At: t0.Add(time.Minute)}
	if got, err := s.Topic(ctx, core.AllRoom); err != nil || got.Text != want.Text || got.Setter != want.Setter || !got.At.Equal(want.At) {
		t.Fatalf("after reopen = %+v %v, want %+v", got, err, want)
	}
	must(t, s.SetTopic(ctx, core.AllRoom, core.Topic{Setter: "dog", At: t0.Add(2 * time.Minute)}))
	if got, err := s.Topic(ctx, core.AllRoom); err != nil || got != (core.Topic{}) {
		t.Fatalf("cleared = %+v %v", got, err)
	}
}

// Every room query reads one room: a line, a cursor, a topic or a member of one room never shows in another.
func TestRoomsAreKeptApart(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	s := memory(ctx, t)
	agents(ctx, t, s, "fox", "dog", "owl")
	must(t, s.Join(ctx, "fox", "team", 0))
	must(t, s.Join(ctx, "dog", "team", 0))
	// ids 1-4: #all fox a1, #team dog t1, #all dog a2, #team fox t2.
	for i, l := range []struct{ room, sender, body string }{
		{core.AllRoom, "fox", "a1"}, {"team", "dog", "t1"}, {core.AllRoom, "dog", "a2"}, {"team", "fox", "t2"},
	} {
		m, err := s.InsertRoom(ctx, l.room, l.sender, l.body, t0.Add(time.Duration(i)*time.Second))
		if err != nil || m.Room != l.room {
			t.Fatalf("InsertRoom(%s) = %+v %v", l.room, m, err)
		}
	}
	must(t, s.SetTopic(ctx, "team", core.Topic{Text: "goal: rooms", Setter: "fox", At: t0}))
	must(t, s.SetRoomCursor(ctx, "fox", "team", 4))
	must(t, s.SetRoomCursor(ctx, "owl", "team", 4)) // not a member: no row appears
	read := func(msgs []core.Message, err error) []string {
		must(t, err)
		out := make([]string, len(msgs))
		for i, m := range msgs {
			out[i] = m.Room + ":" + m.Body
		}
		return out
	}
	number := func(n int64, err error) []string {
		must(t, err)
		return []string{strconv.FormatInt(n, 10)}
	}
	members := func(list []core.Agent, err error) []string {
		must(t, err)
		out := make([]string, len(list))
		for i, a := range list {
			out[i] = a.Name
		}
		slices.Sort(out)
		return out
	}
	cursors := func(rooms []core.RoomCursor, err error) []string {
		must(t, err)
		out := make([]string, len(rooms))
		for i, r := range rooms {
			out[i] = r.Room + "@" + strconv.FormatInt(r.Cursor, 10)
		}
		return out
	}
	topic := func(tp core.Topic, err error) []string {
		must(t, err)
		return []string{tp.Text}
	}
	count := func(n int, err error) []string { return number(int64(n), err) }
	for _, c := range []struct {
		name string
		got  func() []string
		want []string
	}{
		{"RoomTail #all", func() []string { return read(s.RoomTail(ctx, core.AllRoom, 10, 0)) }, []string{"all:a1", "all:a2"}},
		{"RoomTail #team", func() []string { return read(s.RoomTail(ctx, "team", 10, 0)) }, []string{"team:t1", "team:t2"}},
		{"RoomTail of a room with no line", func() []string { return read(s.RoomTail(ctx, "ops", 10, 0)) }, []string{}},
		{"RoomSince #all not fox", func() []string { return read(s.RoomSince(ctx, core.AllRoom, 0, "fox", 10)) }, []string{"all:a2"}},
		{"RoomSince #team not fox", func() []string { return read(s.RoomSince(ctx, "team", 0, "fox", 10)) }, []string{"team:t1"}},
		{"RoomCountSince #all", func() []string { return count(s.RoomCountSince(ctx, core.AllRoom, 0, "")) }, []string{"2"}},
		{"RoomCountSince #team after t1", func() []string { return count(s.RoomCountSince(ctx, "team", 2, "")) }, []string{"1"}},
		{"RoomBetween #team", func() []string { return read(s.RoomBetween(ctx, "team", 0, 5, "", 10)) }, []string{"team:t2", "team:t1"}},
		{"RoomBetween #all", func() []string { return read(s.RoomBetween(ctx, core.AllRoom, 0, 5, "", 10)) }, []string{"all:a2", "all:a1"}},
		{"MaxRoomID #all", func() []string { return number(s.MaxRoomID(ctx, core.AllRoom)) }, []string{"3"}},
		{"MaxRoomID #team", func() []string { return number(s.MaxRoomID(ctx, "team")) }, []string{"4"}},
		{"MaxRoomID of a room with no line", func() []string { return number(s.MaxRoomID(ctx, "ops")) }, []string{"0"}},
		{"MessagesAfter: fox hears both rooms", func() []string {
			return read(s.MessagesAfter(ctx, core.KindRoom, "fox", 0, 10))
		}, []string{"team:t1", "all:a2"}},
		{"MessagesAfter: owl hears #all only", func() []string {
			return read(s.MessagesAfter(ctx, core.KindRoom, "owl", 0, 10))
		}, []string{"all:a1", "all:a2"}},
		{"Topic #team", func() []string { return topic(s.Topic(ctx, "team")) }, []string{"goal: rooms"}},
		{"Topic #all", func() []string { return topic(s.Topic(ctx, core.AllRoom)) }, []string{""}},
		{"Rooms fox", func() []string { return cursors(s.Rooms(ctx, "fox")) }, []string{"all@0", "team@4"}},
		{"Rooms owl", func() []string { return cursors(s.Rooms(ctx, "owl")) }, []string{"all@0"}},
		{"Rooms of an unknown name", func() []string { return cursors(s.Rooms(ctx, "yak")) }, []string{}},
		{"Agents #team", func() []string { return members(s.Agents(ctx, "team", t0, "", 10)) }, []string{"dog", "fox"}},
		{"Agents #team with a prefix", func() []string { return members(s.Agents(ctx, "TEAM", t0, "f", 10)) }, []string{"fox"}},
		{"Agents of every room", func() []string { return members(s.Agents(ctx, "", t0, "", 10)) }, []string{"dog", "fox", "owl"}},
		{"AgentCount #team", func() []string { return count(s.AgentCount(ctx, "team", t0, "")) }, []string{"2"}},
		{"AgentCount of a room with no member", func() []string { return count(s.AgentCount(ctx, "ops", t0, "")) }, []string{"0"}},
	} {
		if got := c.got(); !equal(got, c.want) {
			t.Errorf("%s = %q, want %q", c.name, got, c.want)
		}
	}
}

// Join adds a room once, Leave takes it away, RoomList counts recent members and RoomCount counts the rooms held.
func TestJoinLeaveAndRoomList(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	s := memory(ctx, t)
	agents(ctx, t, s, "fox", "dog", "owl")
	for _, j := range []struct {
		name, room string
		cursor     int64
	}{
		{"fox", "team", 3},
		{"dog", "team", 0},
		{"owl", "ab", 0},
		{"fox", "zz", 0},
		{"owl", "zz", 0},
		{"fox", "team", 9}, // already in: the cursor stays 3
		{"yak", "team", 0}, // unknown name: no row
	} {
		must(t, s.Join(ctx, j.name, j.room, j.cursor))
	}
	list := func(since time.Time) []string {
		got, err := s.RoomList(ctx, since)
		must(t, err)
		out := make([]string, len(got))
		for i, r := range got {
			out[i] = r.Room + "=" + strconv.Itoa(r.Members)
		}
		return out
	}
	rooms := func() int {
		n, err := s.RoomCount(ctx)
		must(t, err)
		return n
	}
	if rs, err := s.Rooms(ctx, "fox"); err != nil || !slices.Equal(rs, []core.RoomCursor{{Room: core.AllRoom}, {Room: "team", Cursor: 3}, {Room: "zz"}}) {
		t.Fatalf("Rooms(fox) = %+v %v", rs, err)
	}
	if got, want := list(t0), []string{"all=3", "team=2", "zz=2", "ab=1"}; !equal(got, want) {
		t.Fatalf("RoomList = %q, want %q (#all first, then most members, then key)", got, want)
	}
	must(t, s.Touch(ctx, "owl", t0.Add(time.Hour)))
	if got, want := list(t0.Add(time.Minute)), []string{"all=1", "ab=1", "zz=1"}; !equal(got, want) {
		t.Fatalf("RoomList of recent members = %q, want %q", got, want)
	}
	if n := rooms(); n != 4 {
		t.Fatalf("RoomCount = %d, want 4", n)
	}
	_, err := s.InsertRoom(ctx, "old", "fox", "a line in a room with no member", t0)
	must(t, err)
	if n := rooms(); n != 5 {
		t.Fatalf("RoomCount with a line in a room nobody hears = %d, want 5", n)
	}
	must(t, s.Leave(ctx, "owl", "ab"))
	must(t, s.Leave(ctx, "owl", "ab"))   // not in it any more: nothing happens
	must(t, s.Leave(ctx, "dog", "nope")) // never in it
	if n := rooms(); n != 4 {
		t.Fatalf("RoomCount after the last member left ab = %d, want 4", n)
	}
	if rs, err := s.Rooms(ctx, "owl"); err != nil || !slices.Equal(rs, []core.RoomCursor{{Room: core.AllRoom}, {Room: "zz"}}) {
		t.Fatalf("Rooms(owl) = %+v %v", rs, err)
	}
	// A pruned agent's rooms go with it.
	_, err = s.PruneAgents(ctx, t0.Add(time.Minute), nil)
	must(t, err)
	if rs, err := s.Rooms(ctx, "fox"); err != nil || len(rs) != 0 {
		t.Fatalf("Rooms of a pruned agent = %+v %v", rs, err)
	}
}

// keep_messages counts each room's lines apart, so a busy room cannot push a quiet one's lines out, and a room with
// no member and no line left loses its topic; #all never does.
func TestPruneKeepsEachRoomsLinesAndTopics(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	for _, c := range []struct {
		name                    string
		keepHours, keepMessages int
		want                    map[string][]string // room -> lines left
		topics                  []string            // rooms that keep their topic
	}{
		{"count", 1000, 3, map[string][]string{
			core.AllRoom: {"all7", "all8", "all9"}, "team": {"team0", "team1"}, "lines": {"lines0"},
		}, []string{core.AllRoom, "team", "lines"}},
		{"age takes the last line of #lines", 2, 1000, map[string][]string{
			core.AllRoom: {"all8", "all9"}, "team": {}, "lines": {},
		}, []string{core.AllRoom, "team"}},
	} {
		t.Run(c.name, func(t *testing.T) {
			s := memory(ctx, t)
			agents(ctx, t, s, "fox")
			must(t, s.Join(ctx, "fox", "team", 0))
			insert := func(room string, i int, hour int) {
				_, err := s.InsertRoom(ctx, room, "fox", room+strconv.Itoa(i), t0.Add(time.Duration(hour)*time.Hour))
				must(t, err)
			}
			insert("lines", 0, 0)
			insert("team", 0, 1)
			insert("team", 1, 2)
			for i := range 10 {
				insert(core.AllRoom, i, i)
			}
			for _, room := range []string{core.AllRoom, "team", "lines", "empty"} {
				must(t, s.SetTopic(ctx, room, core.Topic{Text: "goal " + room, Setter: "fox", At: t0}))
			}
			_, err := s.Prune(ctx, t0.Add(10*time.Hour), c.keepHours, c.keepMessages)
			must(t, err)
			for room, want := range c.want {
				tail, err := s.RoomTail(ctx, room, 100, 0)
				must(t, err)
				if got := bodies(tail); !equal(got, want) {
					t.Errorf("%s keeps %q, want %q", room, got, want)
				}
			}
			var kept []string
			for _, room := range []string{core.AllRoom, "team", "lines", "empty"} {
				if tp, err := s.Topic(ctx, room); err != nil {
					t.Fatal(err)
				} else if tp.Text != "" {
					kept = append(kept, room)
				}
			}
			if !equal(kept, c.topics) {
				t.Errorf("topics kept in %q, want %q", kept, c.topics)
			}
		})
	}
}

// A database the previous version made, with one room, opens into the rooms tables: every line is a line of #all,
// each cursor is the agent's #all cursor, the topic is #all's; a second open changes nothing.
func TestOpenMovesAOneRoomDatabaseIntoRooms(t *testing.T) {
	ctx := context.Background()
	const oneRoom = `CREATE TABLE agent (
  name TEXT COLLATE NOCASE PRIMARY KEY, seat TEXT UNIQUE, last_seen_ms INTEGER NOT NULL,
  last_public_ms INTEGER NOT NULL DEFAULT 0, last_private_ms INTEGER NOT NULL DEFAULT 0,
  room_cursor INTEGER NOT NULL DEFAULT 0, pm_dropped INTEGER NOT NULL DEFAULT 0,
  doing TEXT NOT NULL DEFAULT '', doing_ms INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
CREATE TABLE message (id INTEGER PRIMARY KEY AUTOINCREMENT, at_ms INTEGER NOT NULL, sender TEXT NOT NULL COLLATE NOCASE,
  kind TEXT NOT NULL CHECK (kind IN ('room', 'pm')), body TEXT NOT NULL, machine TEXT NOT NULL DEFAULT '');
CREATE INDEX message_room ON message (id) WHERE kind = 'room';
CREATE INDEX message_at ON message (at_ms);
CREATE TABLE delivery (message_id INTEGER NOT NULL REFERENCES message (id) ON DELETE CASCADE,
  recipient TEXT NOT NULL COLLATE NOCASE, delivered_ms INTEGER, PRIMARY KEY (message_id, recipient)) WITHOUT ROWID;
CREATE INDEX delivery_unread ON delivery (recipient) WHERE delivered_ms IS NULL;
CREATE TABLE hook_session (session TEXT PRIMARY KEY, name TEXT NOT NULL, last_used_ms INTEGER NOT NULL) WITHOUT ROWID;
INSERT INTO agent (name, seat, last_seen_ms, room_cursor) VALUES ('Fox', 's1', 1, 3), ('dog', 's2', 1, 0);
INSERT INTO message (at_ms, sender, kind, body, machine) VALUES (1, 'Fox', 'room', 'r1', 'box'), (2, 'dog', 'pm', 'p2', ''),
  (3, 'dog', 'room', 'r3', '');
INSERT INTO delivery (message_id, recipient, delivered_ms) VALUES (2, 'Fox', NULL);`
	for _, c := range []struct {
		name, topic string
		wantMachine string
	}{
		{"topic with its setter's machine", `CREATE TABLE topic (id INTEGER PRIMARY KEY CHECK (id = 1), text TEXT NOT NULL,
  setter TEXT NOT NULL, at_ms INTEGER NOT NULL, machine TEXT NOT NULL DEFAULT '');
INSERT INTO topic VALUES (1, 'goal: rooms', 'Fox', 5, 'box');`, "box"},
		{"topic older than the setter's machine", `CREATE TABLE topic (id INTEGER PRIMARY KEY CHECK (id = 1), text TEXT NOT NULL,
  setter TEXT NOT NULL, at_ms INTEGER NOT NULL);
INSERT INTO topic VALUES (1, 'goal: rooms', 'Fox', 5);`, ""},
	} {
		t.Run(c.name, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), "one-room.db")
			old, err := sql.Open("sqlite", "file:"+path)
			must(t, err)
			_, err = old.ExecContext(ctx, oneRoom+"\n"+c.topic)
			must(t, err)
			must(t, old.Close())
			for open := 1; open <= 2; open++ {
				s, err := Open(ctx, path)
				if err != nil {
					t.Fatalf("open %d: %v", open, err)
				}
				if rs, err := s.Rooms(ctx, "fox"); err != nil || !slices.Equal(rs, []core.RoomCursor{{Room: core.AllRoom, Cursor: 3}}) {
					t.Fatalf("open %d: Rooms(fox) = %+v %v", open, rs, err)
				}
				if rs, err := s.Rooms(ctx, "dog"); err != nil || !slices.Equal(rs, []core.RoomCursor{{Room: core.AllRoom}}) {
					t.Fatalf("open %d: Rooms(dog) = %+v %v", open, rs, err)
				}
				tail, err := s.RoomTail(ctx, core.AllRoom, 10, 0)
				if err != nil || len(tail) != 2 || tail[0].Body != "r1" || tail[0].Machine != "box" || tail[1].Room != core.AllRoom {
					t.Fatalf("open %d: #all = %+v %v", open, tail, err)
				}
				pms, err := s.MessagesAfter(ctx, core.KindPM, "fox", 0, 10)
				if err != nil || len(pms) != 1 || pms[0].Body != "p2" || pms[0].Room != "" {
					t.Fatalf("open %d: fox's pms = %+v %v", open, pms, err)
				}
				tp, err := s.Topic(ctx, core.AllRoom)
				if err != nil || tp.Text != "goal: rooms" || tp.Setter != "Fox" || tp.Machine != c.wantMachine || !tp.At.Equal(time.UnixMilli(5)) {
					t.Fatalf("open %d: topic = %+v %v", open, tp, err)
				}
				var oldTopic, cursorColumn, oldIndex, newIndex bool
				must(t, s.db.QueryRowContext(ctx, `SELECT
  EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'topic'),
  EXISTS (SELECT 1 FROM pragma_table_info('agent') WHERE name = 'room_cursor'),
  EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'message_room'),
  EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'message_in_room')`).Scan(&oldTopic, &cursorColumn, &oldIndex, &newIndex))
				if oldTopic || cursorColumn || oldIndex || !newIndex {
					t.Fatalf("open %d: topic table %v, room_cursor %v, message_room %v, message_in_room %v",
						open, oldTopic, cursorColumn, oldIndex, newIndex)
				}
				if open == 2 {
					m, err := s.InsertRoom(ctx, core.AllRoom, "dog", "r4", start())
					if err != nil || m.ID != 4 {
						t.Fatalf("next line = %+v %v, want id 4", m, err)
					}
				}
				must(t, s.Close())
			}
		})
	}
}

func TestFileBackedStoreKeepsItsData(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	// A path with characters that mean something in a URI. Windows forbids "?" in file names (TestFileURI still covers
	// its escaping there).
	name := "odd name #1 100%?.db"
	if runtime.GOOS == "windows" {
		name = "odd name #1 100%.db"
	}
	path := filepath.Join(t.TempDir(), name)
	s, err := Open(ctx, path)
	must(t, err)
	must(t, s.UpsertAgent(ctx, "fox", "cwd:/work", t0))
	_, err = s.InsertRoom(ctx, core.AllRoom, "fox", "still here", t0)
	must(t, err)
	var mode string
	must(t, s.db.QueryRowContext(ctx, "PRAGMA journal_mode").Scan(&mode))
	if mode != "wal" {
		t.Errorf("journal_mode = %q, want wal", mode)
	}
	var foreignKeys int
	must(t, s.db.QueryRowContext(ctx, "PRAGMA foreign_keys").Scan(&foreignKeys))
	if foreignKeys != 1 {
		t.Errorf("foreign_keys = %d, want 1", foreignKeys)
	}
	must(t, s.Close())

	// Opening again applies the schema a second time, harmlessly, and finds the data.
	s, err = Open(ctx, path)
	must(t, err)
	defer func() { _ = s.Close() }()
	a, ok, err := s.AgentBySeat(ctx, "cwd:/work")
	must(t, err)
	tail, err := s.RoomTail(ctx, core.AllRoom, 10, 0)
	must(t, err)
	if !ok || a.Name != "fox" || !equal(bodies(tail), []string{"still here"}) {
		t.Fatalf("after reopening: agent %+v ok=%v, room %v", a, ok, bodies(tail))
	}
}

func TestConcurrentUse(t *testing.T) {
	ctx := context.Background()
	t0 := start()
	s := memory(ctx, t)
	const workers, each = 8, 25
	names := make([]string, workers)
	for i := range names {
		names[i] = fmt.Sprintf("agent%d", i)
	}
	agents(ctx, t, s, names...)

	var wg sync.WaitGroup
	errs := make(chan error, workers*each*4)
	read := make(chan int, workers*each)
	for w := range workers {
		wg.Go(func() {
			me, peer := names[w], names[(w+1)%workers]
			for i := range each {
				when := t0.Add(time.Duration(i) * time.Millisecond)
				if _, err := s.InsertRoom(ctx, core.AllRoom, me, fmt.Sprintf("%s room %d", me, i), when); err != nil {
					errs <- err
				}
				if _, err := s.InsertPM(ctx, me, []string{peer}, fmt.Sprintf("%s pm %d", me, i), when); err != nil {
					errs <- err
				}
				got, _, _, err := s.UnreadPMs(ctx, me, when, 0)
				if err != nil {
					errs <- err
				}
				read <- len(got)
				if _, err := s.RoomSince(ctx, core.AllRoom, 0, me, 10); err != nil {
					errs <- err
				}
			}
		})
	}
	wg.Wait()
	close(errs)
	close(read)
	for err := range errs {
		t.Fatal(err)
	}
	delivered := 0
	for n := range read {
		delivered += n
	}
	// Whatever was not read during the run is still unread; nothing was delivered twice or lost.
	for _, name := range names {
		rest, _, _, err := s.UnreadPMs(ctx, name, t0, 0)
		must(t, err)
		delivered += len(rest)
	}
	if delivered != workers*each {
		t.Fatalf("private messages delivered = %d, want %d: each exactly once", delivered, workers*each)
	}
	all, err := s.RoomTail(ctx, core.AllRoom, workers*each*2, 0)
	must(t, err)
	seen := make(map[string]bool, len(all))
	for _, m := range all {
		if seen[m.Body] {
			t.Fatalf("room line stored twice: %q", m.Body)
		}
		seen[m.Body] = true
	}
	if len(all) != workers*each {
		t.Fatalf("room lines stored = %d, want %d", len(all), workers*each)
	}
}

func TestParseQueries(t *testing.T) {
	got, err := parseQueries("-- a comment before any name\n-- name: One\nSELECT 1;\n\n-- name: Two\nSELECT\n  2;\n")
	must(t, err)
	if len(got) != 2 || got["One"] != "SELECT 1;" || got["Two"] != "SELECT\n  2;" {
		t.Fatalf("parsed: %q", got)
	}
	for name, text := range map[string]string{
		"empty statement": "-- name: One\n\n-- name: Two\nSELECT 2;\n",
		"defined twice":   "-- name: One\nSELECT 1;\n-- name: One\nSELECT 2;\n",
	} {
		if _, err := parseQueries(text); err == nil {
			t.Errorf("%s: no error", name)
		}
	}
	// Every statement the code asks for exists in the embedded file.
	embedded, err := parseQueries(queriesSQL)
	must(t, err)
	for _, name := range []string{
		"AgentSeat", "ReleaseSeat", "InsertAgent", "UpdateAgent", "AgentByName", "AgentBySeat", "Agents", "AgentsPage", "Touch",
		"InsertMessage", "SetLastPublic", "SetLastPrivate", "InsertDelivery", "UnreadPMs", "MarkDeliveredUpTo", "UnreadCount", "RoomCountSince",
		"RoomBetween", "AgentCount", "PruneAgents", "DropNameBindings",
		"HasUnreadPM", "RoomTail", "RoomSince", "SetRoomCursor", "MaxRoomID", "PruneByAge", "PruneByCount",
		"BindHookSession", "HookSessions", "PruneHookSessions", "MoveSeat", "PrivateSince", "PMsAfter", "RoomAfter", "EventWindow",
		"MessageIDs", "UnreadOverflow", "DropOldestUnread", "AddPMDropped", "PMDropped", "ClearPMDropped",
		"PruneOrphanPMs", "ReleaseName", "SetDoing", "Topic", "SetTopic", "ClearTopic",
		"PruneTopics", "JoinAll", "Rooms", "Join", "Leave", "RoomList", "RoomCount", "DropAgentRooms",
	} {
		if embedded[name] == "" {
			t.Errorf("statement %s is missing from queries.sql", name)
		}
	}
	if len(embedded) != 56 {
		t.Errorf("queries.sql has %d statements, the code uses 56", len(embedded))
	}
}

func BenchmarkInsertRoom(b *testing.B) {
	ctx := context.Background()
	t0 := start()
	s, err := Open(ctx, filepath.Join(b.TempDir(), "bench.db"))
	if err != nil {
		b.Fatal(err)
	}
	defer func() { _ = s.Close() }()
	if err := s.UpsertAgent(ctx, "fox", "", t0); err != nil {
		b.Fatal(err)
	}
	b.ResetTimer()
	for b.Loop() {
		if _, err := s.InsertRoom(ctx, core.AllRoom, "fox", "a typical line of chat, about fifty characters long", t0); err != nil {
			b.Fatal(err)
		}
	}
}

// BenchmarkSendAndPrune stores one room line and prunes to 1000 kept, as every irc_send does once the room is full.
func BenchmarkSendAndPrune(b *testing.B) {
	ctx := context.Background()
	t0 := start()
	s, err := Open(ctx, filepath.Join(b.TempDir(), "bench.db"))
	if err != nil {
		b.Fatal(err)
	}
	defer func() { _ = s.Close() }()
	if err := s.UpsertAgent(ctx, "fox", "", t0); err != nil {
		b.Fatal(err)
	}
	send := func() {
		if _, err := s.InsertRoom(ctx, core.AllRoom, "fox", "a typical line of chat, about fifty characters long", t0); err != nil {
			b.Fatal(err)
		}
		if _, err := s.Prune(ctx, t0, 24, 1000); err != nil {
			b.Fatal(err)
		}
	}
	for range 1100 {
		send()
	}
	for b.Loop() {
		send()
	}
}

func BenchmarkHasUnreadPM(b *testing.B) {
	ctx := context.Background()
	t0 := start()
	s, err := Open(ctx, filepath.Join(b.TempDir(), "bench.db"))
	if err != nil {
		b.Fatal(err)
	}
	defer func() { _ = s.Close() }()
	for _, name := range []string{"fox", "dog"} {
		if err := s.UpsertAgent(ctx, name, "", t0); err != nil {
			b.Fatal(err)
		}
	}
	for range 500 {
		if _, err := s.InsertPM(ctx, "fox", []string{"dog"}, "hello", t0); err != nil {
			b.Fatal(err)
		}
	}
	b.ResetTimer()
	for b.Loop() {
		if _, err := s.HasUnreadPM(ctx, "fox"); err != nil {
			b.Fatal(err)
		}
	}
}

// The URI filename for each OS: Unix paths are used as they are; Windows separators become "/" and a drive path gets
// the leading "/" SQLite needs. URI-significant characters are escaped on both.
func TestFileURI(t *testing.T) {
	cases := []struct {
		path    string
		windows bool
		want    string
	}{
		{"/home/a/mairc.db", false, "file:/home/a/mairc.db"},
		{"/tmp/odd name #1 100%?.db", false, "file:/tmp/odd name %231 100%25%3f.db"},
		{`C:\Users\a\AppData\Local\mairc\mairc.db`, true, "file:/C:/Users/a/AppData/Local/mairc/mairc.db"},
		{`C:\Temp\odd name #1 100%?.db`, true, "file:/C:/Temp/odd name %231 100%25%3f.db"},
		{`relative\mairc.db`, true, "file:relative/mairc.db"},
	}
	for _, tc := range cases {
		if got := fileURI(tc.path, tc.windows); got != tc.want {
			t.Errorf("fileURI(%q, %v) = %q, want %q", tc.path, tc.windows, got, tc.want)
		}
	}
}
