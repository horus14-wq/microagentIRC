package chat

import (
	"context"
	"errors"
	"fmt"
	"maps"
	"math"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
	"github.com/horus14-wq/microagentIRC/internal/names"
)

// ---- fakes ----

type fakeClock struct {
	mu  sync.Mutex
	now time.Time
}

func (c *fakeClock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.now
}

func (c *fakeClock) add(d time.Duration) {
	c.mu.Lock()
	c.now = c.now.Add(d)
	c.mu.Unlock()
}

// fakeStore is an in-memory core.Store that counts every call. Like the real one it compares names without case:
// its maps are keyed by names.Key.
type fakeStore struct {
	mu       sync.Mutex
	calls    atomic.Int64
	touches  atomic.Int64
	nextID   int64
	agents   map[string]*core.Agent
	room     []core.Message
	pms      []core.Message
	unread   map[string][]int64      // recipient -> undelivered pm ids, oldest first
	lastPM   map[[2]string]time.Time // {sender, recipient} -> the latest private message's time
	pmTo     map[int64][]string      // pm id -> its recipients
	gone     int64                   // messages with a smaller id were removed by retention
	pruneLog int
	pruneErr error
	dropped  map[string]int // recipient -> unread private messages the ceiling dropped, not yet told
	counts   atomic.Int64   // RoomCountSince calls
	// afterUnread runs once, after UnreadPMs has taken its messages and before it returns (a send racing a read).
	afterUnread func()
	topics      map[string]core.Topic       // room key -> its topic
	rooms       map[string]map[string]int64 // agent key -> room key -> cursor
}

func (f *fakeStore) Topic(_ context.Context, room string) (core.Topic, error) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.topics[room], nil
}

func (f *fakeStore) SetTopic(_ context.Context, room string, t core.Topic) error {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	if t.Text == "" {
		delete(f.topics, room)
	} else {
		f.topics[room] = t
	}
	return nil
}

// cursor is the agent's cursor in #all, 0 when it has none.
func (f *fakeStore) cursor(name string) int64 {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.rooms[names.Key(name)][core.AllRoom]
}

func (f *fakeStore) Rooms(_ context.Context, name string) ([]core.RoomCursor, error) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	out := make([]core.RoomCursor, 0, len(f.rooms[names.Key(name)]))
	for room, cursor := range f.rooms[names.Key(name)] {
		out = append(out, core.RoomCursor{Room: room, Cursor: cursor})
	}
	slices.SortFunc(out, func(a, b core.RoomCursor) int {
		if (a.Room == core.AllRoom) != (b.Room == core.AllRoom) {
			if a.Room == core.AllRoom {
				return -1
			}
			return 1
		}
		return strings.Compare(a.Room, b.Room)
	})
	return out, nil
}

func (f *fakeStore) Join(_ context.Context, name, room string, cursor int64) error {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	if in, ok := f.rooms[names.Key(name)]; ok {
		if _, already := in[room]; !already {
			in[room] = cursor
		}
	}
	return nil
}

func (f *fakeStore) Leave(_ context.Context, name, room string) error {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	delete(f.rooms[names.Key(name)], room)
	return nil
}

func (f *fakeStore) RoomList(_ context.Context, since time.Time) ([]core.RoomCount, error) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	members := map[string]int{}
	for key, in := range f.rooms {
		if a, ok := f.agents[key]; ok && !a.LastSeen.Before(since) {
			for room := range in {
				members[room]++
			}
		}
	}
	out := make([]core.RoomCount, 0, len(members))
	for room, n := range members {
		out = append(out, core.RoomCount{Room: room, Members: n})
	}
	slices.SortFunc(out, func(a, b core.RoomCount) int {
		if (a.Room == core.AllRoom) != (b.Room == core.AllRoom) {
			if a.Room == core.AllRoom {
				return -1
			}
			return 1
		}
		if a.Members != b.Members {
			return b.Members - a.Members
		}
		return strings.Compare(a.Room, b.Room)
	})
	return out, nil
}

func (f *fakeStore) RoomCount(context.Context) (int, error) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	held := map[string]bool{core.AllRoom: true}
	for _, in := range f.rooms {
		for room := range in {
			held[room] = true
		}
	}
	for _, m := range f.room {
		held[m.Room] = true
	}
	return len(held), nil
}

func newFakeStore() *fakeStore {
	return &fakeStore{
		agents: map[string]*core.Agent{}, unread: map[string][]int64{}, dropped: map[string]int{},
		topics: map[string]core.Topic{}, rooms: map[string]map[string]int64{},
	}
}

func (f *fakeStore) hit() { f.calls.Add(1) }

func (f *fakeStore) UpsertAgent(_ context.Context, name, seat string, now time.Time) error {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	if a, ok := f.agents[names.Key(name)]; ok {
		if a.Seat != "" && seat != "" && a.Seat != seat {
			return core.ErrNameTaken
		}
		a.Name, a.Seat, a.Machine, a.LastSeen = name, seat, seatMachine(seat), now
		return nil
	}
	f.agents[names.Key(name)] = &core.Agent{Name: name, Seat: seat, Machine: seatMachine(seat), LastSeen: now}
	f.rooms[names.Key(name)] = map[string]int64{core.AllRoom: 0}
	return nil
}

// seatMachine is the host part of a seat "@<machine>/...", as the real store derives Agent.Machine.
func seatMachine(seat string) string {
	rest, ok := strings.CutPrefix(seat, "@")
	if !ok {
		return ""
	}
	host, _, ok := strings.Cut(rest, "/")
	if !ok {
		return ""
	}
	return host
}

// machineOf is the machine stored with a message from sender: its seat's, when it sends.
func (f *fakeStore) machineOf(sender string) string {
	if a, ok := f.agents[names.Key(sender)]; ok {
		return a.Machine
	}
	return ""
}

func (f *fakeStore) Agent(_ context.Context, name string) (core.Agent, bool, error) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	if a, ok := f.agents[names.Key(name)]; ok {
		return *a, true, nil
	}
	return core.Agent{}, false, nil
}

func (f *fakeStore) AgentBySeat(_ context.Context, seat string) (core.Agent, bool, error) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	var best *core.Agent
	for _, a := range f.agents {
		if a.Seat == seat && (best == nil || a.LastSeen.After(best.LastSeen)) {
			best = a
		}
	}
	if best == nil {
		return core.Agent{}, false, nil
	}
	return *best, true, nil
}

func (f *fakeStore) Agents(_ context.Context, room string, since time.Time, prefix string, limit int) (
	[]core.Agent, error,
) {
	f.hit()
	out := f.agentsSeen(room, since, prefix)
	if len(out) > limit {
		out = out[:limit]
	}
	return out, nil
}

func (f *fakeStore) AgentCount(_ context.Context, room string, since time.Time, prefix string) (int, error) {
	f.hit()
	f.counts.Add(1)
	return len(f.agentsSeen(room, since, prefix)), nil
}

// agentsSeen is every agent seen at or after since whose name starts with prefix, ignoring case, newest first; with
// a room key, only that room's members.
func (f *fakeStore) agentsSeen(room string, since time.Time, prefix string) []core.Agent {
	f.mu.Lock()
	defer f.mu.Unlock()
	var out []core.Agent
	for key, a := range f.agents {
		if _, in := f.rooms[key][room]; room != "" && !in {
			continue
		}
		if !a.LastSeen.Before(since) && strings.HasPrefix(names.Key(a.Name), names.Key(prefix)) {
			out = append(out, *a)
		}
	}
	slices.SortFunc(out, func(a, b core.Agent) int {
		if c := b.LastSeen.Compare(a.LastSeen); c != 0 {
			return c
		}
		return strings.Compare(a.Name, b.Name)
	})
	return out
}

func (f *fakeStore) Touch(_ context.Context, name string, now time.Time) error {
	f.hit()
	f.touches.Add(1)
	f.mu.Lock()
	defer f.mu.Unlock()
	if a, ok := f.agents[names.Key(name)]; ok {
		a.LastSeen = now
	}
	return nil
}

func (f *fakeStore) SetDoing(_ context.Context, name, doing string, now time.Time) error {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	if a, ok := f.agents[names.Key(name)]; ok {
		a.Doing, a.DoingAt = doing, now
		if doing == "" {
			a.DoingAt = time.Time{}
		}
	}
	return nil
}

func (f *fakeStore) InsertRoom(_ context.Context, room, sender, body string, now time.Time) (core.Message, error) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	f.nextID++
	m := core.Message{
		ID: f.nextID, At: now, Sender: sender, Machine: f.machineOf(sender), Kind: core.KindRoom, Room: room, Body: body,
	}
	f.room = append(f.room, m)
	if a, ok := f.agents[names.Key(sender)]; ok {
		a.LastPublicAt = now
	}
	return m, nil
}

func (f *fakeStore) InsertPM(_ context.Context, sender string, to []string, body string, now time.Time) (core.Message, error) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	f.nextID++
	m := core.Message{ID: f.nextID, At: now, Sender: sender, Machine: f.machineOf(sender), Kind: core.KindPM, Body: body}
	f.pms = append(f.pms, m)
	if f.lastPM == nil {
		f.lastPM = map[[2]string]time.Time{}
	}
	if f.pmTo == nil {
		f.pmTo = map[int64][]string{}
	}
	f.pmTo[m.ID] = append([]string(nil), to...)
	for _, r := range to {
		f.unread[names.Key(r)] = append(f.unread[names.Key(r)], m.ID)
		f.lastPM[[2]string{names.Key(sender), r}] = now
	}
	if a, ok := f.agents[names.Key(sender)]; ok {
		a.LastPrivateAt = now
	}
	return m, nil
}

func (f *fakeStore) PrivateSince(_ context.Context, sender string, since time.Time) (map[string]time.Time, error) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	out := map[string]time.Time{}
	for pair, last := range f.lastPM {
		if pair[0] == names.Key(sender) && !last.Before(since) {
			out[pair[1]] = last
		}
	}
	return out, nil
}

func (f *fakeStore) UnreadPMs(_ context.Context, recipient string, _ time.Time, limit int) (
	[]core.Message, int, int, error,
) {
	f.hit()
	f.mu.Lock()
	recipient = names.Key(recipient)
	dropped := f.dropped[recipient]
	delete(f.dropped, recipient)
	ids := f.unread[recipient]
	if limit > 0 && len(ids) > limit {
		ids = ids[:limit]
	}
	var out []core.Message
	for _, id := range ids {
		for _, m := range f.pms {
			if m.ID == id {
				out = append(out, m)
			}
		}
	}
	rest := slices.Clone(f.unread[recipient][len(ids):])
	if len(rest) == 0 {
		delete(f.unread, recipient)
	} else {
		f.unread[recipient] = rest
	}
	more := 0
	if limit > 0 && len(ids) == limit {
		more = len(rest)
	}
	hook := f.afterUnread
	f.afterUnread = nil
	f.mu.Unlock()
	if hook != nil {
		hook()
	}
	return out, more, dropped, nil
}

func (f *fakeStore) HasUnreadPM(_ context.Context, recipient string) (bool, error) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	return len(f.unread[names.Key(recipient)]) > 0, nil
}

// lines is the room's stored lines, oldest first. The caller holds f.mu.
func (f *fakeStore) lines(room string) []core.Message {
	var out []core.Message
	for _, m := range f.room {
		if m.Room == room {
			out = append(out, m)
		}
	}
	return out
}

func (f *fakeStore) RoomTail(_ context.Context, room string, limit, skip int) ([]core.Message, error) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	lines := f.lines(room)
	end := max(0, len(lines)-max(skip, 0))
	start := max(0, end-limit)
	return slices.Clone(lines[start:end]), nil
}

func (f *fakeStore) RoomSince(_ context.Context, room string, after int64, exclude string, limit int) (
	[]core.Message, error,
) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	var out []core.Message
	for _, m := range f.lines(room) {
		if m.ID > after && m.ID >= f.gone && names.Key(m.Sender) != names.Key(exclude) {
			out = append(out, m)
		}
	}
	if len(out) > limit {
		out = out[len(out)-limit:]
	}
	return out, nil
}

func (f *fakeStore) RoomBetween(_ context.Context, room string, after, before int64, exclude string, limit int) (
	[]core.Message, error,
) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	var out []core.Message
	lines := f.lines(room)
	for i := len(lines) - 1; i >= 0 && len(out) < limit; i-- {
		m := lines[i]
		if m.ID > after && m.ID < before && m.ID >= f.gone && names.Key(m.Sender) != names.Key(exclude) {
			out = append(out, m)
		}
	}
	return out, nil
}

func (f *fakeStore) RoomCountSince(_ context.Context, room string, after int64, exclude string) (int, error) {
	f.hit()
	f.counts.Add(1)
	f.mu.Lock()
	defer f.mu.Unlock()
	n := 0
	for _, m := range f.lines(room) {
		if m.ID > after && m.ID >= f.gone && names.Key(m.Sender) != names.Key(exclude) {
			n++
		}
	}
	return n, nil
}

func (f *fakeStore) SetRoomCursor(_ context.Context, name, room string, id int64) error {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	if in, ok := f.rooms[names.Key(name)]; ok {
		if _, member := in[room]; member {
			in[room] = id
		}
	}
	return nil
}

func (f *fakeStore) MaxRoomID(_ context.Context, room string) (int64, error) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	lines := f.lines(room)
	if len(lines) == 0 {
		return 0, nil
	}
	return lines[len(lines)-1].ID, nil
}

func (f *fakeStore) Prune(context.Context, time.Time, int, int) (int, error) {
	f.hit()
	f.mu.Lock()
	f.pruneLog++
	err := f.pruneErr
	f.mu.Unlock()
	return 0, err
}

func (f *fakeStore) MessagesAfter(_ context.Context, kind core.Kind, name string, after int64, limit int) (
	[]core.Message, error,
) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	var out []core.Message
	switch kind {
	case core.KindRoom:
		in := f.rooms[names.Key(name)]
		for _, m := range f.room {
			if _, member := in[m.Room]; (member || name == "") && m.ID > after && m.ID >= f.gone && names.Key(m.Sender) != names.Key(name) {
				out = append(out, m)
			}
		}
	case core.KindPM:
		for _, m := range f.pms {
			if m.ID > after && m.ID >= f.gone && slices.ContainsFunc(f.pmTo[m.ID], func(to string) bool { return names.Key(to) == names.Key(name) }) {
				out = append(out, m)
			}
		}
	}
	slices.SortFunc(out, func(a, b core.Message) int { return int(a.ID - b.ID) })
	if len(out) > limit {
		out = out[:limit]
	}
	return out, nil
}

func (f *fakeStore) EventWindow(ctx context.Context, kind core.Kind, name string, after, through int64) ([]core.Message, error) {
	visible, err := f.MessagesAfter(ctx, kind, name, after, int(through-after))
	if err != nil {
		return nil, err
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	byID := make(map[int64]core.Message)
	for _, m := range visible {
		byID[m.ID] = m
	}
	var out []core.Message
	for _, m := range slices.Concat(f.room, f.pms) {
		if m.ID > after && m.ID <= through && m.ID >= f.gone {
			v := byID[m.ID]
			v.ID = m.ID
			out = append(out, v)
		}
	}
	slices.SortFunc(out, func(a, b core.Message) int { return int(a.ID - b.ID) })
	return out, nil
}

func (f *fakeStore) MessageIDs(context.Context) (oldest, newest int64, err error) {
	f.hit()
	f.mu.Lock()
	defer f.mu.Unlock()
	for _, m := range append(append([]core.Message(nil), f.room...), f.pms...) {
		if m.ID >= f.gone && (oldest == 0 || m.ID < oldest) {
			oldest = m.ID
		}
	}
	return oldest, f.nextID, nil
}

func (f *fakeStore) Close() error { return nil }

// ---- helpers ----

func seqRand() func(int) int {
	var i int
	return func(n int) int { i++; return i % n }
}

func setup(t testing.TB, set core.Settings, names ...string) (*Service, *fakeStore, *fakeClock) {
	t.Helper()
	ctx := t.Context()
	st := newFakeStore()
	clk := &fakeClock{now: time.Date(2026, 11, 17, 9, 0, 0, 0, time.UTC)}
	for i, n := range names {
		if err := st.UpsertAgent(ctx, n, fmt.Sprintf("seat%d", i), clk.Now()); err != nil {
			t.Fatal(err)
		}
	}
	return New(ctx, st, clk, set, seqRand()), st, clk
}

func noCooldown() core.Settings {
	s := core.DefaultSettings()
	s.PrivateCooldownS, s.PublicCooldownS = 0, 0
	return s
}

func bodies(ms []core.Message) []string {
	out := make([]string, 0, len(ms))
	for _, m := range ms {
		out = append(out, m.Line())
	}
	return out
}

// ---- Send ----

func TestSendRulesInOrderWithExactTexts(t *testing.T) {
	long := strings.Repeat("x", 300)
	many := make([]string, 17)
	for i := range many {
		many[i] = fmt.Sprintf("a%02d", i)
	}
	off := noCooldown()
	off.PublicEnabled, off.PrivateEnabled = false, false
	cases := []struct {
		name string
		set  core.Settings
		from string
		to   []string
		text string
		want string
		is   error
	}{
		{"no name", noCooldown(), "", nil, "hi", "no name: call irc_name", core.ErrNoName},
		{"empty", noCooldown(), "alice", nil, " \n\t ", "empty", core.ErrEmpty},
		{"room off", off, "alice", nil, "hi", "room off", core.ErrRoomOff},
		{"pm off", off, "alice", []string{"bob"}, "hi", "pm off", core.ErrPMOff},
		{"empty before off", off, "alice", nil, "", "empty", core.ErrEmpty},
		{"too long", noCooldown(), "alice", nil, long, "too long 300/256", core.ErrTooLong},
		{"too many", noCooldown(), "alice", many, "hi", "too many recipients (max 16)", core.ErrTooManyRecipients},
		{"unknown", noCooldown(), "alice", []string{"bob", "dave", "carol"}, "hi", "unknown: dave,carol", core.ErrUnknown},
		{"self is unknown", noCooldown(), "alice", []string{"alice"}, "hi", "unknown: alice", core.ErrUnknown},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			s, _, _ := setup(t, c.set, "alice", "bob")
			_, err := s.Send(t.Context(), c.from, c.to, c.text)
			if err == nil || err.Error() != c.want || !errors.Is(err, c.is) {
				t.Fatalf("got %v, want %q (is %v)", err, c.want, c.is)
			}
		})
	}
}

func TestSendUnknownNamesInOrderGiven(t *testing.T) {
	ctx := t.Context()
	s, _, _ := setup(t, noCooldown(), "alice")
	_, err := s.Send(ctx, "alice", []string{"bob", "carol"}, "hi")
	if err == nil || err.Error() != "unknown: bob,carol" || !errors.Is(err, core.ErrUnknown) {
		t.Fatalf("got %v", err)
	}
}

func TestSendCleansAndCountsRunes(t *testing.T) {
	ctx := t.Context()
	s, st, _ := setup(t, noCooldown(), "alice")
	if _, err := s.Send(ctx, "alice", nil, "a\n\tb  "); err != nil {
		t.Fatal(err)
	}
	if got := st.room[0].Body; got != "a b" {
		t.Fatalf("stored %q, want %q", got, "a b")
	}
	if _, err := s.Send(ctx, "alice", nil, strings.Repeat("é", 256)); err != nil {
		t.Fatalf("256 multi-byte runes refused: %v", err)
	}
	_, err := s.Send(ctx, "alice", nil, strings.Repeat("é", 257))
	if err == nil || err.Error() != "too long 257/256" {
		t.Fatalf("257 runes: %v", err)
	}
}

func TestSendCooldown(t *testing.T) {
	ctx := t.Context()
	set := core.DefaultSettings()
	set.PrivateCooldownS, set.PublicCooldownS = 60, 60 // the times below are worked out for these
	s, st, clk := setup(t, set, "alice", "bob")
	if _, err := s.Send(ctx, "alice", nil, "one"); err != nil {
		t.Fatal(err)
	}
	clk.add(18 * time.Second)
	if _, err := s.Send(ctx, "alice", nil, "two"); err == nil || err.Error() != "cooldown 42s" || !errors.Is(err, core.ErrCooldown) {
		t.Fatalf("at 18s: %v", err)
	}
	clk.add(41 * time.Second) // 59 s after the first send
	if _, err := s.Send(ctx, "alice", nil, "two"); err == nil || err.Error() != "cooldown 1s" {
		t.Fatalf("at 59s: %v", err)
	}
	// Room and private cooldowns are independent.
	if _, err := s.Send(ctx, "alice", []string{"bob"}, "pm"); err != nil {
		t.Fatalf("pm under a room cooldown: %v", err)
	}
	for _, name := range []string{"carol", "dave"} {
		if err := st.UpsertAgent(ctx, name, "seat-"+name, clk.Now()); err != nil {
			t.Fatal(err)
		}
	}
	// The private cooldown is per recipient (bead mairc-nan; before, one private message blocked the sender from
	// writing to anyone for a minute): alice can write to carol at once, but not to bob again.
	if _, err := s.Send(ctx, "alice", []string{"carol"}, "pm2"); err != nil {
		t.Fatalf("a pm to another agent right after one to bob: %v", err)
	}
	clk.add(20 * time.Second)
	if _, err := s.Send(ctx, "alice", []string{"bob"}, "again"); err == nil || err.Error() != "cooldown 40s: bob" || !errors.Is(err, core.ErrCooldown) {
		t.Fatalf("a second pm to bob at 20s: %v", err)
	}
	// One recipient on cooldown refuses the whole message, naming the one with the longest time left (bob and carol
	// tie: the alphabetically first), and nobody gets it.
	sent := len(st.pms)
	if _, err := s.Send(ctx, "alice", []string{"dave", "carol", "bob"}, "all"); err == nil || err.Error() != "cooldown 40s: bob" {
		t.Fatalf("a multi-recipient pm with bob and carol on cooldown: %v", err)
	}
	if len(st.pms) != sent || len(st.unread["dave"]) != 0 {
		t.Fatalf("a refused message was stored or delivered: %d pms, dave %v", len(st.pms), st.unread["dave"])
	}
	// dave alone is fine, and bob's own cooldown towards alice is his own: he can answer at once.
	if _, err := s.Send(ctx, "alice", []string{"dave"}, "you"); err != nil {
		t.Fatalf("a pm to dave: %v", err)
	}
	if _, err := s.Send(ctx, "bob", []string{"alice"}, "reply"); err != nil {
		t.Fatalf("bob's reply: %v", err)
	}
	// A private message does not start the room cooldown.
	clk.add(time.Second) // 60 s after alice's first room send, 21 s after her pms
	if _, err := s.Send(ctx, "alice", nil, "two"); err != nil {
		t.Fatalf("room at 60s: %v", err)
	}
	clk.add(39 * time.Second) // 60 s after the pms to bob and carol
	if _, err := s.Send(ctx, "alice", []string{"bob", "carol"}, "now"); err != nil {
		t.Fatalf("after the cooldown: %v", err)
	}
}

func TestSendMultiRecipientIsOneSend(t *testing.T) {
	ctx := t.Context()
	s, st, _ := setup(t, core.DefaultSettings(), "alice", "bob", "carol")
	if _, err := s.Send(ctx, "alice", []string{"bob", "Carol", "bob"}, "hi"); err != nil {
		t.Fatal(err)
	}
	if len(st.pms) != 1 || len(st.unread["bob"]) != 1 || len(st.unread["carol"]) != 1 {
		t.Fatalf("pms %d bob %v carol %v", len(st.pms), st.unread["bob"], st.unread["carol"])
	}
	if st.pruneLog != 1 {
		t.Fatalf("prune ran %d times", st.pruneLog)
	}
}

func TestZeroCooldownNeverRefuses(t *testing.T) {
	ctx := t.Context()
	s, _, _ := setup(t, noCooldown(), "alice")
	for i := range 5 {
		if _, err := s.Send(ctx, "alice", nil, strconv.Itoa(i)); err != nil {
			t.Fatal(err)
		}
	}
}

// ---- SetName ----

func TestSetName(t *testing.T) {
	ctx := t.Context()
	s, st, _ := setup(t, noCooldown())
	got, in, err := s.SetName(ctx, "", "seatA", nil)
	if err != nil || !names.Valid(got) || !slices.Equal(in, []string{"#all"}) {
		t.Fatalf("generate: %q %q %v", got, in, err)
	}
	again, _, err := s.SetName(ctx, "", "seatA", nil)
	if err != nil || again != got {
		t.Fatalf("repeat: %q %v, want %q", again, err, got)
	}
	if _, _, err := s.SetName(ctx, "9bad", "seatA", nil); !errors.Is(err, core.ErrNameInvalid) {
		t.Fatalf("invalid: %v", err)
	}
	if _, _, err := s.SetName(ctx, "room", "seatA", nil); !errors.Is(err, core.ErrNameInvalid) {
		t.Fatalf("reserved: %v", err)
	}
	if err := st.UpsertAgent(ctx, "bob", "seatB", time.Now()); err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.SetName(ctx, "Bob", "seatA", nil); !errors.Is(err, core.ErrNameTaken) {
		t.Fatalf("taken: %v", err)
	}
	name, _, err := s.SetName(ctx, "  Alice ", "seatA", nil)
	if err != nil || name != "Alice" {
		t.Fatalf("rename: %q %v", name, err)
	}
	// Names keep their case; asking again in lowercase keeps the stored spelling, a capital letter replaces it.
	if name, _, err := s.SetName(ctx, "alice", "seatA", nil); err != nil || name != "Alice" {
		t.Fatalf("same name again: %q %v", name, err)
	}
	if name, _, err := s.SetName(ctx, "ALICE", "seatA", nil); err != nil || name != "ALICE" {
		t.Fatalf("respelled: %q %v", name, err)
	}
	if _, _, err := s.SetName(ctx, "alice", "seatB", nil); !errors.Is(err, core.ErrNameTaken) {
		t.Fatalf("taken without case: %v", err)
	}
}

// Addressing ignores case: a private message to BOB reaches Bob, and lines show the spelling Bob chose.
func TestSendAddressesNamesWithoutCase(t *testing.T) {
	ctx := t.Context()
	s, _, _ := setup(t, noCooldown(), "alice")
	if _, _, err := s.SetName(ctx, "Bob", "seatB", nil); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Send(ctx, "alice", []string{"BOB", "bob"}, "hi"); err != nil {
		t.Fatal(err)
	}
	got, err := s.Read(ctx, "bob", 0, 0)
	if err != nil || len(got) != 1 || got[0].Line() != "pm alice: hi" {
		t.Fatalf("Read = %v %v", got, err)
	}
	if _, err := s.Send(ctx, "Bob", []string{"ALICE"}, "back"); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Send(ctx, "bob", []string{"BOB"}, "me"); !errors.Is(err, core.ErrUnknown) || err.Error() != "unknown: BOB" {
		t.Fatalf("to self in another case: %v", err)
	}
}

// ---- Read ----

func TestReadPrivateFirstThenRoomAndMovesCursor(t *testing.T) {
	ctx := t.Context()
	s, st, _ := setup(t, noCooldown(), "alice", "bob")
	for i := range 12 {
		if _, err := s.Send(ctx, "bob", nil, fmt.Sprint("r", i)); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := s.Send(ctx, "bob", []string{"alice"}, "secret"); err != nil {
		t.Fatal(err)
	}
	got, err := s.Read(ctx, "alice", 99, 0)
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 11 || got[0].Line() != "pm bob: secret" || got[1].Body != "r2" || got[10].Body != "r11" {
		t.Fatalf("read %v", bodies(got))
	}
	if c := st.cursor("alice"); c != 12 {
		t.Fatalf("cursor %d", c)
	}
	got, _ = s.Read(ctx, "alice", 2, 0)
	if len(got) != 2 || got[0].Kind != core.KindRoom {
		t.Fatalf("second read %v", bodies(got))
	}
	if _, err := s.Read(ctx, "", 1, 0); !errors.Is(err, core.ErrNoName) {
		t.Fatalf("no name: %v", err)
	}
}

// When the store's ceiling dropped unread private messages, the next delivery, by hook or by read, starts with the
// exact notice, singular or plural, and the one after that does not repeat it.
// A hook delivers at most hookPMLimit private messages, oldest first, and ends them with "pm: N more, irc_read";
// the next private check delivers the next ones. irc_read still returns every unread one.
func TestHookPMCap(t *testing.T) {
	pmLines := func(from, to int) []string {
		var out []string
		for i := from; i <= to; i++ {
			out = append(out, fmt.Sprintf("pm bob: m%d", i))
		}
		return out
	}
	cases := []struct {
		name    string
		unread  int
		between int  // messages sent after the first delivery
		read    bool // the second delivery is irc_read, not a hook
		dropped int
		first   []string
		second  []string
	}{
		{
			"25 unread", 25, 0, false, 0,
			append(pmLines(1, 20), "pm: 5 more, irc_read"), pmLines(21, 25),
		},
		{"exactly 20", 20, 0, false, 0, pmLines(1, 20), nil},
		{"21: singular", 21, 0, false, 0, append(pmLines(1, 20), "pm: 1 more, irc_read"), pmLines(21, 21)},
		{
			"irc_read takes the rest", 25, 0, true, 0,
			append(pmLines(1, 20), "pm: 5 more, irc_read"), pmLines(21, 25),
		},
		{
			"one arriving between, in id order", 45, 1, false, 0,
			append(pmLines(1, 20), "pm: 25 more, irc_read"), append(pmLines(21, 40), "pm: 6 more, irc_read"),
		},
		{
			"dropped first, more last", 22, 0, false, 3,
			append(append([]string{"pm: 3 older messages dropped"}, pmLines(1, 20)...), "pm: 2 more, irc_read"),
			pmLines(21, 22),
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			ctx := t.Context()
			set := noCooldown()
			set.CheckPrivateEvery = 1
			s, st, _ := setup(t, set, "alice", "bob")
			send := func(from, to int) {
				for i := from; i <= to; i++ {
					if _, err := s.Send(ctx, "bob", []string{"alice"}, fmt.Sprintf("m%d", i)); err != nil {
						t.Fatal(err)
					}
				}
			}
			send(1, tc.unread)
			st.mu.Lock()
			st.dropped["alice"] = tc.dropped
			st.mu.Unlock()
			got, err := s.HookEvent(ctx, "alice", false)
			if err != nil {
				t.Fatal(err)
			}
			if !slices.Equal(bodies(got), tc.first) {
				t.Fatalf("first delivery %q, want %q", bodies(got), tc.first)
			}
			send(tc.unread+1, tc.unread+tc.between)
			if tc.read {
				got, err = s.Read(ctx, "alice", 1, 0)
			} else {
				got, err = s.HookEvent(ctx, "alice", false)
			}
			if err != nil {
				t.Fatal(err)
			}
			var pms []string
			for _, line := range bodies(got) {
				if strings.HasPrefix(line, "pm") {
					pms = append(pms, line)
				}
			}
			if !slices.Equal(pms, tc.second) {
				t.Fatalf("second delivery %q, want %q", pms, tc.second)
			}
		})
	}
}

// irc_read's skip pages back through the room: n lines before the newest skip, oldest first. Private messages
// come as always; only a read with skip <= 0 moves the room cursor.
func TestReadSkipPagesBack(t *testing.T) {
	lines := func(from, to int) []string {
		var out []string
		for i := from; i <= to; i++ {
			out = append(out, fmt.Sprintf("room bob: r%d", i))
		}
		return out
	}
	cases := []struct {
		name       string
		n, skip    int
		want       []string
		moveCursor bool
	}{
		{"11th to 20th newest", 10, 10, append([]string{"pm bob: hi"}, lines(11, 20)...), false},
		{"past the oldest: short", 10, 25, append([]string{"pm bob: hi"}, lines(1, 5)...), false},
		{"past the oldest: empty", 10, 30, []string{"pm bob: hi"}, false},
		{"no skip", 3, 0, append([]string{"pm bob: hi"}, lines(28, 30)...), true},
		{"negative acts as 0", 3, -4, append([]string{"pm bob: hi"}, lines(28, 30)...), true},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			ctx := t.Context()
			s, st, _ := setup(t, noCooldown(), "alice", "bob")
			for i := 1; i <= 30; i++ {
				if _, err := s.Send(ctx, "bob", nil, fmt.Sprintf("r%d", i)); err != nil {
					t.Fatal(err)
				}
			}
			if _, err := s.Send(ctx, "bob", []string{"alice"}, "hi"); err != nil {
				t.Fatal(err)
			}
			got, err := s.Read(ctx, "alice", tc.n, tc.skip)
			if err != nil {
				t.Fatal(err)
			}
			if !slices.Equal(bodies(got), tc.want) {
				t.Fatalf("got %q, want %q", bodies(got), tc.want)
			}
			cursor := st.cursor("alice")
			if moved := cursor != 0; moved != tc.moveCursor {
				t.Fatalf("room cursor %d: moved %v, want %v", cursor, moved, tc.moveCursor)
			}
		})
	}
}

func TestDroppedNoticeComesFirst(t *testing.T) {
	for _, tc := range []struct {
		name    string
		dropped int
		hook    bool
		want    string
	}{
		{"read, plural", 3, false, "pm: 3 older messages dropped"},
		{"read, singular", 1, false, "pm: 1 older message dropped"},
		{"hook, plural", 2, true, "pm: 2 older messages dropped"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			ctx := t.Context()
			s, st, _ := setup(t, noCooldown(), "alice", "bob")
			if _, err := s.Send(ctx, "bob", []string{"alice"}, "kept"); err != nil {
				t.Fatal(err)
			}
			st.mu.Lock()
			st.dropped["alice"] = tc.dropped
			st.mu.Unlock()
			deliver := func() []core.Message {
				var got []core.Message
				var err error
				if tc.hook {
					got, err = s.HookEvent(ctx, "alice", false)
				} else {
					got, err = s.Read(ctx, "alice", 1, 0)
				}
				if err != nil {
					t.Fatal(err)
				}
				return got
			}
			got := deliver()
			if len(got) < 2 || got[0].Line() != tc.want || got[1].Line() != "pm bob: kept" {
				t.Fatalf("first delivery %v", bodies(got))
			}
			for _, m := range deliver() {
				if m.Sender == "" {
					t.Fatalf("notice repeated: %q", m.Line())
				}
			}
		})
	}
}

func TestReadDoesNotLoseAPrivateMessageSentDuringTheRead(t *testing.T) {
	ctx := t.Context()
	s, st, _ := setup(t, noCooldown(), "alice", "bob")
	_, _ = s.HookEvent(ctx, "alice", false) // alice's hook state is in memory
	if _, err := s.Send(ctx, "bob", []string{"alice"}, "first"); err != nil {
		t.Fatal(err)
	}
	// A second message lands while Read is between taking the unread messages and finishing.
	st.mu.Lock()
	st.afterUnread = func() {
		if _, err := s.Send(ctx, "bob", []string{"alice"}, "late"); err != nil {
			t.Error(err)
		}
	}
	st.mu.Unlock()
	got, err := s.Read(ctx, "alice", 1, 0)
	if err != nil || len(got) == 0 || got[0].Body != "first" {
		t.Fatalf("read %v %v", bodies(got), err)
	}
	got, _ = s.HookEvent(ctx, "alice", false)
	if !slices.Equal(bodies(got), []string{"pm bob: late"}) {
		t.Fatalf("the message sent during the read was not delivered by the next hook: %v", bodies(got))
	}
}

func TestSendSucceedsAndUpdatesHookStateWhenPruneFails(t *testing.T) {
	ctx := t.Context()
	set := noCooldown()
	set.CheckRoomEvery = 1
	s, st, _ := setup(t, set, "alice", "bob")
	_, _ = s.HookEvent(ctx, "alice", false)
	st.pruneErr = errors.New("disk full")
	if _, err := s.Send(ctx, "bob", nil, "kept"); err != nil {
		t.Fatalf("a stored message must not be reported as failed: %v", err)
	}
	got, _ := s.HookEvent(ctx, "alice", false)
	if !slices.Equal(bodies(got), []string{"room bob: kept"}) {
		t.Fatalf("hook state not updated after a prune failure: %v", bodies(got))
	}
}

// mairc-cooldown-names-blocker-9ee: a private cooldown refusal names the recipient with the longest wait, the
// alphabetically first on a tie; the room text is unchanged.
func TestCooldownNamesTheBlockingRecipient(t *testing.T) {
	type send struct {
		at   time.Duration
		to   []string // nil for the room
		want string   // "" for success
	}
	cases := []struct {
		name  string
		sends []send
	}{
		{"one recipient blocks", []send{
			{0, []string{"b"}, ""},
			{10 * time.Second, []string{"b", "c"}, "cooldown 50s: b"},
		}},
		{"the longest wait is named", []send{
			{10 * time.Second, []string{"c"}, ""},
			{20 * time.Second, []string{"b"}, ""},
			{30 * time.Second, []string{"b", "c"}, "cooldown 50s: b"},
		}},
		{"a tie names the alphabetically first", []send{
			{0, []string{"c", "b"}, ""},
			{15 * time.Second, []string{"c", "b"}, "cooldown 45s: b"},
		}},
		{"the room text is unchanged", []send{
			{0, nil, ""},
			{20 * time.Second, nil, "cooldown 10s"},
		}},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			ctx := t.Context()
			set := core.DefaultSettings()
			set.PrivateCooldownS, set.PublicCooldownS = 60, 30
			s, _, clk := setup(t, set, "a", "b", "c")
			var elapsed time.Duration
			for _, sd := range tc.sends {
				clk.add(sd.at - elapsed)
				elapsed = sd.at
				_, err := s.Send(ctx, "a", sd.to, "hi")
				got := ""
				if err != nil {
					got = err.Error()
				}
				if got != sd.want {
					t.Fatalf("send at %v to %v: %q, want %q", sd.at, sd.to, got, sd.want)
				}
			}
		})
	}
}

// ---- Who ----

func TestWhoRecentFirst(t *testing.T) {
	ctx := t.Context()
	s, st, clk := setup(t, noCooldown(), "alice", "bob")
	clk.add(time.Minute)
	_ = st.Touch(ctx, "bob", clk.Now())
	got, more, err := s.Who(ctx, "")
	if err != nil || more != 0 || !slices.Equal(got, []core.Seen{{Name: "bob"}, {Name: "alice"}}) {
		t.Fatalf("who %v %d %v", got, more, err)
	}
}

// mairc-84r: SetDoing trims and stores a status, Who shows it with its age, "" clears it; a newline, a control
// character or more than 60 characters is refused and the stored status stays.
func TestSetDoing(t *testing.T) {
	ctx := t.Context()
	s, _, clk := setup(t, noCooldown(), "alice", "bob")
	if got, err := s.SetDoing(ctx, "bob", "  store migration "); err != nil || got != "store migration" {
		t.Fatalf("SetDoing = %q %v", got, err)
	}
	clk.add(3 * time.Minute)
	got, _, err := s.Who(ctx, "")
	want := []core.Seen{{Name: "alice"}, {Name: "bob", Doing: "store migration", Age: 3 * time.Minute}}
	if err != nil || !slices.Equal(got, want) {
		t.Fatalf("who %+v %v", got, err)
	}
	for _, c := range []struct {
		doing string
		err   error
	}{
		{"line\nbreak", core.ErrDoingInvalid},
		{"tab\there", core.ErrDoingInvalid},
		{strings.Repeat("é", 61), core.ErrTooLong},
	} {
		if _, err := s.SetDoing(ctx, "bob", c.doing); !errors.Is(err, c.err) {
			t.Errorf("SetDoing(%q) = %v, want %v", c.doing, err, c.err)
		}
	}
	if got, err := s.SetDoing(ctx, "bob", strings.Repeat("é", 60)); err != nil || got != strings.Repeat("é", 60) {
		t.Fatalf("60 characters: %q %v", got, err)
	}
	if _, err := s.SetDoing(ctx, "", "x"); !errors.Is(err, core.ErrNoName) {
		t.Fatalf("no name: %v", err)
	}
	if got, err := s.SetDoing(ctx, "bob", " "); err != nil || got != "" {
		t.Fatalf("clear: %q %v", got, err)
	}
	if got, _, err := s.Who(ctx, "b"); err != nil || !slices.Equal(got, []core.Seen{{Name: "bob"}}) {
		t.Fatalf("cleared who %+v %v", got, err)
	}
}

// topicLines returns the topic lines among delivered messages.
// mairc-58y: an urgent room line is delivered at every agent's next event with the lines before it, once per sender
// per ten minutes; a later one in the window is stored unmarked and reported demoted; private messages and other
// senders keep their own windows; an urgent line survives a cut like a mention.
func TestUrgentLines(t *testing.T) {
	ctx := t.Context()
	s, st, clk := setup(t, noCooldown(), "alice", "bob", "carol")
	event := func(name string, want ...string) {
		t.Helper()
		got, err := s.HookEvent(ctx, name, false)
		if err != nil || !slices.Equal(bodies(got), want) {
			t.Fatalf("HookEvent(%s) = %q %v, want %q", name, bodies(got), err, want)
		}
	}
	send := func(from string, to []string, text string, demoted bool) {
		t.Helper()
		if got, err := s.Send(ctx, from, to, text); err != nil || got != demoted {
			t.Fatalf("Send(%s, %q) = %v %v, want demoted %v", from, text, got, err, demoted)
		}
	}
	event("bob")
	send("alice", nil, "chatter", false)
	event("bob") // the room is checked every tenth event
	send("alice", []string{"bob"}, "!a private one", false)
	event("bob", "pm alice: !a private one")
	send("alice", nil, "!stop: main is broken, do not push", false)
	event("bob", "room alice: chatter", "room alice: !stop: main is broken, do not push")
	event("bob")
	event("carol", "room alice: chatter", "room alice: !stop: main is broken, do not push")

	clk.add(time.Minute)
	send("alice", nil, "! ! again", true)
	if last := st.room[len(st.room)-1]; last.Body != "again" {
		t.Fatalf("demoted line stored as %q", last.Body)
	}
	if _, err := s.Send(ctx, "alice", nil, " !! "); !errors.Is(err, core.ErrEmpty) {
		t.Fatalf("a demoted line with nothing left = %v", err)
	}
	event("bob") // not urgent: waits for the room check
	send("bob", nil, "!bob has his own window", false)
	event("carol", "room alice: again", "room bob: !bob has his own window")
	if topic, err := s.SetTopic(ctx, "alice", "", "!goal: green main"); err != nil || topic != "goal: green main" {
		t.Fatalf("SetTopic in the window = %q %v", topic, err)
	}

	clk.add(core.UrgentEvery - time.Minute)
	send("alice", nil, "!window over", false)

	cut := noCooldown()
	cut.MaxRoomLines = 2
	s.Reload(cut)
	for _, text := range []string{"one", "two", "three"} {
		send("carol", nil, text, false)
	}
	// bob had not had "again" nor the topic's line either
	event("bob", "topic alice: goal: green main", "room: 3 earlier lines skipped", "room alice: !window over",
		"room carol: two", "room carol: three")
}

// mairc-dem: a line from another machine than the reader's names the sender's machine, in hook output, irc_read,
// events and the topic; lines from the reader's own machine, and every line to a reader whose seat names no machine,
// are as before.
func TestMachineOnLines(t *testing.T) {
	ctx := t.Context()
	st := newFakeStore()
	clk := &fakeClock{now: time.Date(2026, 12, 8, 9, 0, 0, 0, time.UTC)}
	for name, seat := range map[string]string{
		"bob": "@hub/tmux:%1", "ann": "@hub/tmux:%2", "owl": "@spoke1/tmux:%1", "old": "tmux:%9",
	} {
		if err := st.UpsertAgent(ctx, name, seat, clk.Now()); err != nil {
			t.Fatal(err)
		}
	}
	set := noCooldown()
	set.CheckRoomEvery = 1
	s := New(ctx, st, clk, set, seqRand())
	for _, name := range []string{"bob", "owl", "old"} {
		if _, err := s.HookEvent(ctx, name, false); err != nil {
			t.Fatal(err)
		}
	}
	_, _, feedCursor, err := s.After(ctx, "bob", core.KindRoom, "", 0, 10)
	if err != nil {
		t.Fatal(err)
	}
	for _, m := range []struct{ from, to, text string }{
		{"owl", "bob", "from the spoke"},
		{"ann", "bob", "from the hub"},
		{"bob", "owl", "to the spoke"},
		{"owl", "old", "to an old client"},
	} {
		if _, err := s.Send(ctx, m.from, []string{m.to}, m.text); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := s.Send(ctx, "owl", nil, "room from the spoke"); err != nil {
		t.Fatal(err)
	}
	// The machine is for showing only: a name addressed with it is no name.
	if _, err := s.Send(ctx, "bob", []string{"owl@spoke1"}, "x"); err == nil || err.Error() != "unknown: owl@spoke1" {
		t.Fatalf("to owl@spoke1: %v", err)
	}
	if _, err := s.SetTopic(ctx, "ann", "", "goal: two machines"); err != nil {
		t.Fatal(err)
	}
	for _, c := range []struct {
		name string
		want []string
	}{
		{"bob", []string{
			"topic ann: goal: two machines", "pm owl@spoke1: from the spoke", "pm ann: from the hub",
			"room owl@spoke1: room from the spoke", "room ann: goal: two machines",
		}},
		{"owl", []string{
			"topic ann@hub: goal: two machines", "pm bob@hub: to the spoke",
			"room ann@hub: goal: two machines",
		}},
		{"old", []string{
			"topic ann: goal: two machines", "pm owl: to an old client",
			"room owl: room from the spoke", "room ann: goal: two machines",
		}},
	} {
		got, err := s.HookEvent(ctx, c.name, false)
		if err != nil || !slices.Equal(bodies(got), c.want) {
			t.Errorf("HookEvent(%s) = %q %v, want %q", c.name, bodies(got), err, c.want)
		}
	}
	if got, err := s.Read(ctx, "owl", 2, 0); err != nil || !slices.Equal(bodies(got), []string{
		"topic ann@hub: goal: two machines", "room owl: room from the spoke", "room ann@hub: goal: two machines",
	}) {
		t.Errorf("Read(owl) = %q %v", bodies(got), err)
	}
	if got, _, _, err := s.After(ctx, "bob", core.KindRoom, feedCursor, 0, 10); err != nil || !slices.Equal(bodies(got),
		[]string{"room owl@spoke1: room from the spoke", "room ann: goal: two machines"}) {
		t.Errorf("After(bob) = %q %v", bodies(got), err)
	}
	if got, _, _, err := s.After(ctx, "", core.KindRoom, feedCursor, 0, 10); err != nil || !slices.Equal(bodies(got),
		[]string{"room owl@spoke1: room from the spoke", "room ann@hub: goal: two machines"}) {
		t.Errorf("After(tail) = %q %v", bodies(got), err)
	}
	for name, want := range map[string]string{"owl": "hub", "bob": "", "old": "", "": "hub"} {
		if tp, err := s.Topic(ctx, name, ""); err != nil || tp.Machine != want {
			t.Errorf("Topic(%q) = %+v %v, want machine %q", name, tp, err, want)
		}
	}
	// A seat moved behind the chat layer (the daemon's MoveSeat) counts at the next delivery.
	st.mu.Lock()
	st.agents[names.Key("old")].Seat, st.agents[names.Key("old")].Machine = "@spoke1/tmux:%9", "spoke1"
	st.mu.Unlock()
	for _, m := range []struct{ from, text, want string }{
		{"owl", "same machine now", "pm owl: same machine now"},
		{"bob", "from the hub", "pm bob@hub: from the hub"},
	} {
		if _, err := s.Send(ctx, m.from, []string{"old"}, m.text); err != nil {
			t.Fatal(err)
		}
		if got, err := s.HookEvent(ctx, "old", false); err != nil || len(got) == 0 || got[0].Line() != m.want {
			t.Errorf("after the move: %q %v, want %q first", bodies(got), err, m.want)
		}
	}
}

func topicLines(ms []core.Message) []string {
	var out []string
	for _, m := range ms {
		if m.Kind == core.KindTopic {
			out = append(out, m.Line())
		}
	}
	return out
}

// mairc-oq2: a topic is set with a room line under the room's rules, shown first on a hook event that starts a
// session or that follows a change, not repeated otherwise, cleared without a line, and kept across a restart.
func TestSetTopic(t *testing.T) {
	ctx := t.Context()
	s, st, clk := setup(t, noCooldown(), "alice", "bob")
	mustNil := func(got []core.Message, err error) {
		t.Helper()
		if got != nil || err != nil {
			t.Fatalf("HookEvent = %+v %v, want nothing", got, err)
		}
	}
	mustNil(s.HookEvent(ctx, "alice", false))
	mustNil(s.HookEvent(ctx, "bob", true)) // no topic yet
	if got, err := s.SetTopic(ctx, "alice", "", " goal: ship rc5\n"); err != nil || got != "goal: ship rc5" {
		t.Fatalf("SetTopic = %q %v", got, err)
	}
	if last := st.room[len(st.room)-1]; last.Sender != "alice" || last.Body != "goal: ship rc5" {
		t.Fatalf("room line %+v", last)
	}
	want := []string{"topic alice: goal: ship rc5"}
	got, err := s.HookEvent(ctx, "bob", false)
	if err != nil || len(got) == 0 || got[0].Line() != want[0] {
		t.Fatalf("first event after the change = %+v %v", got, err)
	}
	before := st.calls.Load()
	mustNil(s.HookEvent(ctx, "bob", false)) // shown once
	if st.calls.Load() != before {
		t.Fatalf("a hook event with nothing due touched the store")
	}
	if got, err := s.HookEvent(ctx, "bob", true); err != nil || !slices.Equal(topicLines(got), want) || got[0].Line() != want[0] {
		t.Fatalf("session start = %+v %v", got, err)
	}
	mustNil(s.HookEvent(ctx, "alice", false)) // the setter is not shown its own topic

	s.Reload(core.DefaultSettings()) // a 60s room cooldown: alice just sent
	for _, text := range []string{"goal: ship rc6", ""} {
		if _, err := s.SetTopic(ctx, "alice", "", text); !errors.Is(err, core.ErrCooldown) {
			t.Fatalf("SetTopic(%q) in cooldown = %v", text, err)
		}
	}
	clk.add(time.Minute)
	s.Reload(noCooldown())
	if _, err := s.SetTopic(ctx, "alice", "", "goal: ship rc6"); err != nil {
		t.Fatal(err)
	}
	if got, err := s.HookEvent(ctx, "bob", false); err != nil || len(got) == 0 || got[0].Line() != "topic alice: goal: ship rc6" {
		t.Fatalf("after a change = %+v %v", got, err)
	}

	if _, err := s.SetTopic(ctx, "", "", "x"); !errors.Is(err, core.ErrNoName) {
		t.Fatalf("no name: %v", err)
	}
	if _, err := s.SetTopic(ctx, "alice", "", strings.Repeat("é", 201)); !errors.Is(err, core.ErrTooLong) || err.Error() != "too long 201/200" {
		t.Fatalf("201 characters: %v", err)
	}
	off := noCooldown()
	off.PublicEnabled = false
	s.Reload(off)
	for _, text := range []string{"x", ""} {
		if _, err := s.SetTopic(ctx, "alice", "", text); !errors.Is(err, core.ErrRoomOff) {
			t.Fatalf("SetTopic(%q) with the room off = %v", text, err)
		}
	}
	s.Reload(noCooldown())
	if tp, err := s.Topic(ctx, "bob", ""); err != nil || tp.Text != "goal: ship rc6" || tp.Setter != "alice" || !tp.At.Equal(clk.Now()) {
		t.Fatalf("Topic = %+v %v", tp, err)
	}

	lines := len(st.room)
	if got, err := s.SetTopic(ctx, "bob", "", "  "); err != nil || got != "" {
		t.Fatalf("clear = %q %v", got, err)
	}
	if tp, _ := s.Topic(ctx, "bob", ""); tp != (core.Topic{}) || len(st.topics) != 0 || len(st.room) != lines {
		t.Fatalf("cleared: %+v, stored %+v, %d room lines, want %d", tp, st.topics, len(st.room), lines)
	}
	if got, err := s.HookEvent(ctx, "bob", true); err != nil || topicLines(got) != nil {
		t.Fatalf("cleared, session start = %+v %v", got, err)
	}

	if _, err := s.SetTopic(ctx, "bob", "", "goal: ship rc7"); err != nil {
		t.Fatal(err)
	}
	restarted := New(ctx, st, clk, noCooldown(), seqRand())
	if tp, err := restarted.Topic(ctx, "bob", ""); err != nil || tp.Text != "goal: ship rc7" || tp.Setter != "bob" {
		t.Fatalf("after a restart = %+v %v", tp, err)
	}
}

// mairc-irc-who-more-7go: past 50 names Who counts the rest; a prefix filters, ignoring case. The count query runs
// only when more than 50 match.
func TestWhoMoreAndPrefix(t *testing.T) {
	cases := []struct {
		name     string
		agents   int // agents named redN for the first half and blueN for the rest, N from 1
		prefix   string
		names    int
		more     int
		counted  bool
		firstHas string // a prefix every listed name has
	}{
		{"60 seen", 60, "", 50, 10, true, ""},
		{"exactly 50", 50, "", 50, 0, false, ""},
		{"fewer", 7, "", 7, 0, false, ""},
		{"prefix", 60, "red", 30, 0, false, "red"},
		{"prefix ignores case", 120, " RED ", 50, 10, true, "red"},
		{"no match", 60, "green", 0, 0, false, ""},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			ctx := t.Context()
			s, st, _ := setup(t, noCooldown())
			for i := range tc.agents {
				colour := "red"
				if i >= tc.agents/2 {
					colour = "blue"
				}
				if _, _, err := s.SetName(ctx, fmt.Sprintf("%s%d", colour, i+1), fmt.Sprintf("seat%d", i), nil); err != nil {
					t.Fatal(err)
				}
			}
			got, more, err := s.Who(ctx, tc.prefix)
			if err != nil || len(got) != tc.names || more != tc.more {
				t.Fatalf("Who(%q) = %d names, %d more, %v; want %d, %d", tc.prefix, len(got), more, err, tc.names, tc.more)
			}
			for _, e := range got {
				if !strings.HasPrefix(e.Name, tc.firstHas) {
					t.Fatalf("Who(%q) listed %s", tc.prefix, e.Name)
				}
			}
			if counted := st.counts.Load() > 0; counted != tc.counted {
				t.Fatalf("count query ran: %v, want %v", counted, tc.counted)
			}
		})
	}
}

// ---- HookEvent ----

func TestHookDefaultsPrivateNextEventRoomEveryTenth(t *testing.T) {
	ctx := t.Context()
	s, _, _ := setup(t, noCooldown(), "alice", "bob")
	if _, err := s.Send(ctx, "bob", []string{"alice"}, "pm1"); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Send(ctx, "bob", nil, "room1"); err != nil {
		t.Fatal(err)
	}
	got, _ := s.HookEvent(ctx, "alice", false)
	if !slices.Equal(bodies(got), []string{"pm bob: pm1"}) {
		t.Fatalf("event 1: %v", bodies(got))
	}
	for i := 2; i <= 9; i++ {
		if got, _ := s.HookEvent(ctx, "alice", false); got != nil {
			t.Fatalf("event %d delivered %v", i, bodies(got))
		}
	}
	got, _ = s.HookEvent(ctx, "alice", false)
	if !slices.Equal(bodies(got), []string{"room bob: room1"}) {
		t.Fatalf("event 10: %v", bodies(got))
	}
	for i := range 20 {
		if got, _ := s.HookEvent(ctx, "alice", false); got != nil {
			t.Fatalf("redelivered at %d: %v", i, bodies(got))
		}
	}
}

// A room delivery cut by max_room_lines starts with "room: N earlier lines skipped"; one that was not cut runs no
// count query. Own lines and lines retention removed are not counted.
// mairc-room-mentions-1m2: when the hook's room delivery is cut, the skipped lines that name the reader are
// delivered too (the newest MaxRoomLines of them), in id order, and the notice counts only what was not delivered.
func TestHookRoomMentions(t *testing.T) {
	cases := []struct {
		name    string
		limit   int
		lines   int
		mention map[int]string // line number (from 1) -> its body, instead of "rN"
		want    []string
	}{
		{
			"one mention among 20 skipped", 10, 30,
			map[int]string{5: "bob: can you look"},
			append([]string{"room: 19 earlier lines skipped", "room carol: bob: can you look"}, rooms(21, 30)...),
		},
		{
			"more mentions than the limit", 3, 10,
			map[int]string{1: "bob 1", 2: "bob 2", 3: "BOB, 3", 4: "ask Bob", 6: "bobby is not bob's... wait"},
			[]string{
				"room: 4 earlier lines skipped", "room carol: BOB, 3", "room carol: ask Bob",
				"room carol: bobby is not bob's... wait", "room carol: r8", "room carol: r9", "room carol: r10",
			},
		},
		{
			"not a mention", 3, 6,
			map[int]string{1: "bobby", 2: "red-bob", 3: "bob_2"},
			[]string{"room: 3 earlier lines skipped", "room carol: r4", "room carol: r5", "room carol: r6"},
		},
		{
			"not cut: as before", 3, 3,
			map[int]string{1: "bob: hi"},
			[]string{"room carol: bob: hi", "room carol: r2", "room carol: r3"},
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			ctx := t.Context()
			set := noCooldown()
			set.CheckRoomEvery, set.MaxRoomLines = 1, tc.limit
			s, _, _ := setup(t, set, "bob", "carol")
			for i := 1; i <= tc.lines; i++ {
				body, ok := tc.mention[i]
				if !ok {
					body = fmt.Sprintf("r%d", i)
				}
				if _, err := s.Send(ctx, "carol", nil, body); err != nil {
					t.Fatal(err)
				}
			}
			got, err := s.HookEvent(ctx, "bob", false)
			if err != nil {
				t.Fatal(err)
			}
			if !slices.Equal(bodies(got), tc.want) {
				t.Fatalf("got %q,\nwant %q", bodies(got), tc.want)
			}
		})
	}
}

// rooms is carol's room lines rN for N from first to last.
func rooms(first, last int) []string {
	out := make([]string, 0, last-first+1)
	for i := first; i <= last; i++ {
		out = append(out, fmt.Sprintf("room carol: r%d", i))
	}
	return out
}

func TestMentions(t *testing.T) {
	cases := []struct {
		body, name string
		want       bool
	}{
		{"bob: can you look", "bob", true},
		{"BOB, look", "bob", true},
		{"ask Bob.", "bob", true},
		{"bob", "Bob", true},
		{"bobby says hi", "bob", false},
		{"bob_1 and x-bob", "bob", false},
		{"ping red-dog", "red-dog", true},
		{"ping red-dog", "red", false},
		{"ping red-dog", "dog", false},
		{"red, dog", "dog", true},
		{"", "bob", false},
		{"bobbob bob", "bob", true},
		{"caf\u00e9 bob", "bob", true},
	}
	for _, c := range cases {
		if got := mentions(c.body, c.name); got != c.want {
			t.Errorf("mentions(%q, %q) = %v, want %v", c.body, c.name, got, c.want)
		}
	}
}

func TestHookRoomSkippedNotice(t *testing.T) {
	cases := []struct {
		name   string
		others int // room lines from bob after alice's cursor
		own    int // room lines from alice herself, sent first
		pruned int // of bob's lines, the oldest this many are removed by retention before the hook
		want   []string
		count  bool // whether the count query runs
	}{
		{"cut", 7, 0, 0, []string{"room: 4 earlier lines skipped", "room bob: r5", "room bob: r6", "room bob: r7"}, true},
		{"exactly the limit", 3, 0, 0, []string{"room bob: r1", "room bob: r2", "room bob: r3"}, false},
		{"under the limit", 2, 0, 0, []string{"room bob: r1", "room bob: r2"}, false},
		{"own lines not counted", 4, 5, 0, []string{"room: 1 earlier line skipped", "room bob: r2", "room bob: r3", "room bob: r4"}, true},
		{"pruned lines not counted", 7, 0, 2, []string{"room: 2 earlier lines skipped", "room bob: r5", "room bob: r6", "room bob: r7"}, true},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			ctx := t.Context()
			set := noCooldown()
			set.CheckRoomEvery, set.MaxRoomLines = 1, 3
			s, st, _ := setup(t, set, "alice", "bob")
			for i := range tc.own {
				if _, err := s.Send(ctx, "alice", nil, fmt.Sprintf("a%d", i+1)); err != nil {
					t.Fatal(err)
				}
			}
			var ids []int64
			for i := range tc.others {
				if _, err := s.Send(ctx, "bob", nil, fmt.Sprintf("r%d", i+1)); err != nil {
					t.Fatal(err)
				}
				ids = append(ids, st.nextID)
			}
			if tc.pruned > 0 {
				st.mu.Lock()
				st.gone = ids[tc.pruned]
				st.mu.Unlock()
			}
			got, err := s.HookEvent(ctx, "alice", false)
			if err != nil {
				t.Fatal(err)
			}
			if !slices.Equal(bodies(got), tc.want) {
				t.Fatalf("got %q, want %q", bodies(got), tc.want)
			}
			if ran := st.counts.Load() > 0; ran != tc.count {
				t.Fatalf("count query ran: %v, want %v", ran, tc.count)
			}
		})
	}
}

func TestHookCheckPrivateEveryThree(t *testing.T) {
	ctx := t.Context()
	set := noCooldown()
	set.CheckPrivateEvery = 3
	s, _, _ := setup(t, set, "alice", "bob")
	if _, err := s.Send(ctx, "bob", []string{"alice"}, "pm1"); err != nil {
		t.Fatal(err)
	}
	for i := 1; i <= 2; i++ {
		if got, _ := s.HookEvent(ctx, "alice", false); got != nil {
			t.Fatalf("event %d: %v", i, bodies(got))
		}
	}
	if got, _ := s.HookEvent(ctx, "alice", false); len(got) != 1 {
		t.Fatalf("event 3: %v", bodies(got))
	}
}

func TestHookNeverDeliversOwnRoomLines(t *testing.T) {
	ctx := t.Context()
	set := noCooldown()
	set.CheckRoomEvery = 1
	s, _, _ := setup(t, set, "alice")
	if _, err := s.Send(ctx, "alice", nil, "mine"); err != nil {
		t.Fatal(err)
	}
	if got, _ := s.HookEvent(ctx, "alice", false); got != nil {
		t.Fatalf("own line delivered: %v", bodies(got))
	}
}

func TestReadAfterHookShowsRoomAsHistoryAndNoPrivate(t *testing.T) {
	ctx := t.Context()
	set := noCooldown()
	set.CheckRoomEvery = 1
	s, _, _ := setup(t, set, "alice", "bob")
	_, _ = s.Send(ctx, "bob", []string{"alice"}, "pm1")
	_, _ = s.Send(ctx, "bob", nil, "room1")
	if got, _ := s.HookEvent(ctx, "alice", false); len(got) != 2 {
		t.Fatalf("hook: %v", bodies(got))
	}
	got, _ := s.Read(ctx, "alice", 0, 0)
	if !slices.Equal(bodies(got), []string{"room bob: room1"}) {
		t.Fatalf("read after hook: %v", bodies(got))
	}
}

func TestReadClearsHookStateSoNothingIsRedelivered(t *testing.T) {
	ctx := t.Context()
	set := noCooldown()
	set.CheckRoomEvery = 1
	s, _, _ := setup(t, set, "alice", "bob")
	_, _ = s.HookEvent(ctx, "alice", false) // load alice's state
	_, _ = s.Send(ctx, "bob", []string{"alice"}, "pm1")
	_, _ = s.Send(ctx, "bob", nil, "room1")
	if _, err := s.Read(ctx, "alice", 0, 0); err != nil {
		t.Fatal(err)
	}
	if got, _ := s.HookEvent(ctx, "alice", false); got != nil {
		t.Fatalf("redelivered after read: %v", bodies(got))
	}
}

func TestHookUnnamedGetsNothing(t *testing.T) {
	ctx := t.Context()
	s, st, _ := setup(t, noCooldown())
	before := st.calls.Load()
	if got, err := s.HookEvent(ctx, "", true); got != nil || err != nil {
		t.Fatalf("%v %v", got, err)
	}
	if st.calls.Load() != before {
		t.Fatal("unnamed hook touched the store")
	}
}

func TestHookZeroCostWhenNothingIsDue(t *testing.T) {
	for _, rooms := range [][]string{nil, {"#all", "#team", "#ops"}} {
		ctx := t.Context()
		s, st, clk := setup(t, core.DefaultSettings(), "alice", "bob")
		if rooms != nil {
			enter(t, s, st, "alice", rooms...)
			for _, room := range rooms {
				if _, err := s.Send(ctx, "bob", []string{room}, "seen"); err != nil {
					t.Fatal(err)
				}
				clk.add(time.Minute) // past the room cooldown
			}
		}
		_, _ = s.HookEvent(ctx, "alice", true) // first sight loads state and touches
		for range core.DefaultSettings().CheckRoomEvery {
			_, _ = s.HookEvent(ctx, "alice", false) // delivers what is there
		}
		before := st.calls.Load()
		touches := st.touches.Load()
		for i := range 1000 {
			if got, err := s.HookEvent(ctx, "alice", false); got != nil || err != nil {
				t.Fatalf("%q: event %d: %v %v", rooms, i, got, err)
			}
			if i%100 == 0 {
				clk.add(30 * time.Second) // 1,000 events over ~5 minutes
			}
		}
		extra := st.calls.Load() - before
		newTouches := st.touches.Load() - touches
		if extra != newTouches || newTouches > 5 {
			t.Fatalf("%q: store calls %d (touches %d): only once-a-minute touches allowed", rooms, extra, newTouches)
		}
	}
}

// ---- Reload ----

func TestReloadChangesLimitsImmediately(t *testing.T) {
	ctx := t.Context()
	s, _, _ := setup(t, noCooldown(), "alice")
	set := noCooldown()
	set.MaxPublicLen = 3
	s.Reload(set)
	if _, err := s.Send(ctx, "alice", nil, "four"); err == nil || err.Error() != "too long 4/3" {
		t.Fatalf("after reload: %v", err)
	}
}

// ---- concurrency ----

func TestConcurrentSendReadHook(t *testing.T) {
	ctx := t.Context()
	s, _, _ := setup(t, noCooldown(), "a0", "a1", "a2", "a3", "a4", "a5", "a6", "a7")
	var wg sync.WaitGroup
	for g := range 8 {
		wg.Add(1)
		go func(g int) {
			defer wg.Done()
			me := fmt.Sprintf("a%d", g)
			peer := fmt.Sprintf("a%d", (g+1)%8)
			for i := range 200 {
				switch i % 4 {
				case 0:
					_, _ = s.Send(ctx, me, nil, "hi")
				case 1:
					_, _ = s.Send(ctx, me, []string{peer}, "pm")
				case 2:
					_, _ = s.Read(ctx, me, 3, 0)
				default:
					_, _ = s.HookEvent(ctx, me, false)
				}
			}
		}(g)
	}
	wg.Wait()
}

func BenchmarkHookEventEmpty(b *testing.B) {
	ctx := b.Context()
	s, _, _ := setup(b, core.DefaultSettings(), "alice")
	_, _ = s.HookEvent(ctx, "alice", false)
	b.ReportAllocs()
	b.ResetTimer()
	for b.Loop() {
		_, _ = s.HookEvent(ctx, "alice", false)
	}
}

// mairc-hu4: delivery is at most once per name, across sessions. A daemon restart reloads the room cursor from the
// store, so the same name is not handed the lines its earlier session already got.
func TestHookDoesNotRedeliverAfterADaemonRestart(t *testing.T) {
	ctx := t.Context()
	set := noCooldown()
	set.CheckRoomEvery = 1
	s, st, clk := setup(t, set, "alice", "bob")
	if _, err := s.Send(ctx, "bob", nil, "before restart"); err != nil {
		t.Fatal(err)
	}
	if got, _ := s.HookEvent(ctx, "alice", false); len(got) != 1 {
		t.Fatalf("first session: %v", bodies(got))
	}
	restarted := New(ctx, st, clk, set, seqRand())
	if got, _ := restarted.HookEvent(ctx, "alice", false); got != nil {
		t.Fatalf("redelivered after a daemon restart: %v", bodies(got))
	}
	if _, err := restarted.Send(ctx, "bob", nil, "after restart"); err != nil {
		t.Fatal(err)
	}
	if got, _ := restarted.HookEvent(ctx, "alice", false); !slices.Equal(bodies(got), []string{"room bob: after restart"}) {
		t.Fatalf("new line after restart: %v", bodies(got))
	}
}

// mairc-hu4: a later session that takes the same name in the same daemon continues from that name's cursor.
func TestHookDoesNotRedeliverToANewSessionOfTheSameName(t *testing.T) {
	ctx := t.Context()
	set := noCooldown()
	set.CheckRoomEvery = 1
	s, _, _ := setup(t, set, "bob")
	if _, _, err := s.SetName(ctx, "alice", "seatA", nil); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Send(ctx, "bob", nil, "seen once"); err != nil {
		t.Fatal(err)
	}
	if got, _ := s.HookEvent(ctx, "alice", false); len(got) != 1 {
		t.Fatalf("first session: %v", bodies(got))
	}
	// The same pane starts a new session and calls irc_name again.
	if name, _, err := s.SetName(ctx, "alice", "seatA", nil); err != nil || name != "alice" {
		t.Fatalf("rename: %q %v", name, err)
	}
	if got, _ := s.HookEvent(ctx, "alice", false); got != nil {
		t.Fatalf("redelivered to a new session of the same name: %v", bodies(got))
	}
}

func TestEnvelopeFilters(t *testing.T) {
	ctx := t.Context()
	svc, st, clk := setup(t, noCooldown(), "fox", "dog")
	for _, body := range []string{
		"v=1 kind=ask id=a corr=Test | First",
		"v=1 kind=ask id=b corr=test | Second",
		"v=1 kind=answer id=c corr=Test | Third",
		"v=1 kind=ask corr=Test | Missing ID",
		"ordinary message",
	} {
		if _, err := st.InsertPM(ctx, "dog", []string{"fox"}, body, clk.Now()); err != nil {
			t.Fatal(err)
		}
	}
	for _, tc := range []struct {
		filter core.EventFilter
		want   []int64
	}{
		{core.EventFilter{Kind: "ask"}, []int64{1, 2}},
		{core.EventFilter{Correlation: "Test"}, []int64{1, 3}},
		{core.EventFilter{Kind: "ask", Correlation: "Test"}, []int64{1}},
	} {
		msgs, gap, cursor, more, err := svc.FilteredAfter(ctx, "fox", core.KindPM, "0", 0, 10, tc.filter)
		got := make([]int64, len(msgs))
		for i, m := range msgs {
			got[i] = m.ID
		}
		if err != nil || gap || more || cursor != "5" || !slices.Equal(got, tc.want) {
			t.Errorf("%+v: %v gap %t cursor %s more %t err %v", tc, got, gap, cursor, more, err)
		}
	}
}

func TestFilteredAfter(t *testing.T) {
	ctx := t.Context()
	svc, st, clk := setup(t, noCooldown(), "fox", "dog", "owl")
	for i := range eventWindow {
		if _, err := st.InsertRoom(ctx, core.AllRoom, "dog", "!fox-1", clk.Now()); err != nil {
			t.Fatal(i, err)
		}
	}
	for _, row := range []struct{ room, sender, body string }{
		{"all", "dog", "!FOX,"},
		{"all", "owl", "!fox"},
		{"all", "dog", "fox"},
		{"team", "dog", "!fox"},
		{"all", "dog", "!@fox"},
		{"all", "dog", "later"},
	} {
		if _, err := st.InsertRoom(ctx, row.room, row.sender, row.body, clk.Now()); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := st.InsertPM(ctx, "dog", []string{"fox"}, "FOX?", clk.Now()); err != nil {
		t.Fatal(err)
	}
	filter := core.EventFilter{Sender: "dog", Room: "all", Mention: new(true), Urgent: new(true)}
	for _, tc := range []struct {
		after     string
		filter    core.EventFilter
		want      []string
		cursor    string
		more, gap bool
	}{
		{"", filter, nil, "507", false, false},
		{"invalid", filter, nil, "507", false, true},
		{"0", filter, nil, "500", true, false},
		{"500", filter, []string{"room dog: !FOX,"}, "504", true, false},
		{"504", filter, []string{"room dog: !@fox"}, "507", false, false},
		{"500", core.EventFilter{Urgent: new(false), Mention: new(false)}, []string{"room dog: later"}, "507", false, false},
	} {
		got, gap, cursor, more, err := svc.FilteredAfter(ctx, "fox", core.KindRoom, tc.after, 0, 1, tc.filter)
		if err != nil || !slices.Equal(bodies(got), tc.want) || gap != tc.gap || cursor != tc.cursor || more != tc.more {
			t.Errorf("after %q: %v gap %t cursor %s more %t err %v, want %+v", tc.after, bodies(got), gap, cursor, more, err, tc)
		}
	}
	// A hole inside the retained range is a gap even when no matching event remains.
	st.mu.Lock()
	st.room = slices.Delete(st.room, 501, 502)
	st.mu.Unlock()
	clk.add(time.Minute)
	got, gap, cursor, more, err := svc.FilteredAfter(ctx, "fox", core.KindRoom, "500", time.Second, 1, filter)
	if err != nil || !gap || cursor != "507" || more || len(got) != 0 {
		t.Fatalf("retention: %v %t %q %t %v", got, gap, cursor, more, err)
	}
	pms, _, _, _, err := svc.FilteredAfter(ctx, "fox", core.KindPM, "506", 0, 1, core.EventFilter{Mention: new(true)})
	if err != nil || len(pms) != 1 || pms[0].Body != "FOX?" {
		t.Fatalf("PM: %v %v", pms, err)
	}
	if read, err := svc.Read(ctx, "fox", 0, 0); err != nil || len(read) == 0 || read[0].Body != "FOX?" {
		t.Fatalf("read after events: %v %v", read, err)
	}
}

// After reads an agent's messages by cursor for MCP Events, and marks nothing read (mairc-sti).
func TestFeedAfter(t *testing.T) {
	ctx := t.Context()
	svc, st, clk := setup(t, noCooldown(), "fox", "dog", "owl")
	t0 := clk.Now()
	// ids 1..6: pm dog->fox, room owl, pm owl->fox,dog, room fox, pm dog->fox (old), room dog
	insert := []func() (core.Message, error){
		func() (core.Message, error) { return st.InsertPM(ctx, "dog", []string{"fox"}, "p1", t0) },
		func() (core.Message, error) {
			return st.InsertRoom(ctx, core.AllRoom, "owl", "r2", t0.Add(time.Minute))
		},
		func() (core.Message, error) {
			return st.InsertPM(ctx, "owl", []string{"fox", "dog"}, "p3", t0.Add(2*time.Minute))
		},
		func() (core.Message, error) {
			return st.InsertRoom(ctx, core.AllRoom, "fox", "r4", t0.Add(3*time.Minute))
		},
		func() (core.Message, error) {
			return st.InsertPM(ctx, "dog", []string{"fox"}, "p5", t0.Add(4*time.Minute))
		},
		func() (core.Message, error) {
			return st.InsertRoom(ctx, core.AllRoom, "dog", "r6", t0.Add(5*time.Minute))
		},
	}
	for _, f := range insert {
		if _, err := f(); err != nil {
			t.Fatal(err)
		}
	}
	clk.add(10 * time.Minute)
	cases := []struct {
		name      string
		kind      core.Kind
		after     string
		maxAge    time.Duration
		limit     int
		want      []string
		truncated bool
		cursor    string
	}{
		{"no cursor is now", core.KindPM, "", 0, 100, nil, false, "6"},
		{"pms from the start", core.KindPM, "0", 0, 100, []string{"p1", "p3", "p5"}, false, "6"},
		{"pms after a cursor", core.KindPM, "3", 0, 100, []string{"p5"}, false, "6"},
		{"room leaves out its own", core.KindRoom, "0", 0, 100, []string{"r2", "r6"}, false, "6"},
		{"limit stops at the last returned", core.KindPM, "0", 0, 2, []string{"p1", "p3"}, false, "3"},
		{"max age passes the old ones over", core.KindPM, "0", 7 * time.Minute, 100, []string{"p5"}, false, "6"},
		{"max age with a limit pages past old ones", core.KindPM, "0", 7 * time.Minute, 1, []string{"p5"}, false, "5"},
		{"the newest cursor has nothing", core.KindPM, "6", 0, 100, nil, false, "6"},
		{"a cursor never issued starts from now", core.KindPM, "99", 0, 100, nil, true, "6"},
		{"not a number starts from now", core.KindPM, "abc", 0, 100, nil, true, "6"},
		{"not the decimal form starts from now", core.KindPM, "03", 0, 100, nil, true, "6"},
	}
	for _, c := range cases {
		msgs, truncated, cursor, err := svc.After(ctx, "fox", c.kind, c.after, c.maxAge, c.limit)
		var got []string
		for _, m := range msgs {
			got = append(got, m.Body)
		}
		if err != nil || !slices.Equal(got, c.want) || truncated != c.truncated || cursor != c.cursor {
			t.Errorf("%s: %v truncated %v cursor %q err %v; want %v %v %q", c.name, got, truncated, cursor, err,
				c.want, c.truncated, c.cursor)
		}
	}
	// Retention removed ids 1 and 2: a cursor before them is truncated, one after them is not.
	st.mu.Lock()
	st.gone = 3
	st.mu.Unlock()
	for _, c := range []struct {
		after     string
		want      []string
		truncated bool
	}{{"0", []string{"p3", "p5"}, true}, {"1", []string{"p3", "p5"}, true}, {"2", []string{"p3", "p5"}, false}} {
		msgs, truncated, _, err := svc.After(ctx, "fox", core.KindPM, c.after, 0, 100)
		var got []string
		for _, m := range msgs {
			got = append(got, m.Body)
		}
		if err != nil || !slices.Equal(got, c.want) || truncated != c.truncated {
			t.Errorf("after %s with 1-2 gone: %v truncated %v; want %v %v", c.after, got, truncated, c.want, c.truncated)
		}
	}
	// Nothing was marked read: fox still has its three private messages to read.
	if msgs, err := svc.Read(ctx, "fox", 0, 0); err != nil || len(msgs) < 3 || msgs[0].Body != "p1" {
		t.Fatalf("Read after the feed: %v %v", msgs, err)
	}
}

// ---- rooms ----

// enter makes rooms the rooms name hears, keeping its seat, and returns the rooms in force.
func enter(t *testing.T, s *Service, st *fakeStore, name string, rooms ...string) []string {
	t.Helper()
	a, _, _ := st.Agent(t.Context(), name)
	if rooms == nil {
		rooms = []string{}
	}
	_, in, err := s.SetName(t.Context(), name, a.Seat, rooms)
	if err != nil {
		t.Fatalf("SetName(%s, %q): %v", name, rooms, err)
	}
	return in
}

// heard is the rooms name hears in the store, with their cursors.
func heard(st *fakeStore, name string) map[string]int64 {
	st.mu.Lock()
	defer st.mu.Unlock()
	return maps.Clone(st.rooms[names.Key(name)])
}

func TestLineNamesARoomOtherThanAll(t *testing.T) {
	skipped := func(room string) core.Message {
		m := core.Notice(core.KindRoom, "12 earlier lines skipped")
		m.Room = room
		return m
	}
	for _, c := range []struct {
		m    core.Message
		want string
	}{
		{core.Message{Kind: core.KindRoom, Room: core.AllRoom, Sender: "bob", Body: "hi"}, "room bob: hi"},
		{core.Message{Kind: core.KindRoom, Room: "team", Sender: "bob", Body: "hi"}, "room #team bob: hi"},
		{core.Message{Kind: core.KindRoom, Room: "team", Sender: "bob", Machine: "spoke1", Body: "hi"}, "room #team bob@spoke1: hi"},
		{core.Message{Kind: core.KindTopic, Room: "team", Sender: "bob", Body: "goal"}, "topic #team bob: goal"},
		{core.Message{Kind: core.KindTopic, Room: core.AllRoom, Sender: "bob", Body: "goal"}, "topic bob: goal"},
		{skipped("team"), "room #team: 12 earlier lines skipped"},
		{skipped(core.AllRoom), "room: 12 earlier lines skipped"},
		{core.Message{Kind: core.KindPM, Sender: "bob", Body: "hi"}, "pm bob: hi"},
	} {
		if got := c.m.Line(); got != c.want {
			t.Errorf("Line(%+v) = %q, want %q", c.m, got, c.want)
		}
	}
}

func TestSendToARoom(t *testing.T) {
	ctx := t.Context()
	set := noCooldown()
	set.MaxRooms, set.MaxRoomsPerAgent, set.CheckRoomEvery = 3, 3, 1
	s, st, _ := setup(t, set, "alice", "bob")
	for _, c := range []struct {
		to   []string
		want string
	}{
		{[]string{"#team", "bob"}, "bad recipients"},
		{[]string{"bob", "#team"}, "bad recipients"},
		{[]string{"#team", "#ops"}, "bad recipients"},
		{[]string{"#t"}, "bad room"},
		{[]string{"#9lives"}, "bad room"},
		{[]string{"#team!"}, "bad room"},
	} {
		if _, err := s.Send(ctx, "alice", c.to, "hi"); err == nil || err.Error() != c.want {
			t.Errorf("Send(to %q) = %v, want %q", c.to, err, c.want)
		}
	}
	if got := heard(st, "alice"); len(got) != 1 {
		t.Fatalf("a refused send joined: %v", got)
	}
	enter(t, s, st, "bob", "#all", "#team")
	if _, err := s.Send(ctx, "bob", []string{"#team"}, "before alice"); err != nil {
		t.Fatal(err)
	}
	// A send joins the room from its newest line: alice gets none of the backlog, bob gets her line.
	if _, err := s.Send(ctx, "alice", []string{" #Team"}, "hi team"); err != nil {
		t.Fatal(err)
	}
	if got := heard(st, "alice"); !maps.Equal(got, map[string]int64{core.AllRoom: 0, "team": 1}) {
		t.Fatalf("alice hears %v", got)
	}
	if got, err := s.HookEvent(ctx, "alice", false); err != nil || got != nil {
		t.Fatalf("alice got the backlog: %q %v", bodies(got), err)
	}
	if got, err := s.HookEvent(ctx, "bob", false); err != nil || !slices.Equal(bodies(got), []string{"room #team alice: hi team"}) {
		t.Fatalf("bob: %q %v", bodies(got), err)
	}
	// #all and #team are held: one more room, #ops, may be made, and no other.
	if _, err := s.Send(ctx, "alice", []string{"#ops"}, "ops"); err != nil {
		t.Fatal(err)
	}
	for _, c := range []struct {
		from, room, want string
	}{
		{"bob", "#dev", "too many rooms"},
		{"alice", "#dev", "too many rooms for you (3)"},
		{"alice", "#ops", ""},
		{"bob", "#ops", ""},
	} {
		_, err := s.Send(ctx, c.from, []string{c.room}, "x")
		if got := fmt.Sprint(err); (c.want == "" && err != nil) || (c.want != "" && got != c.want) {
			t.Errorf("%s to %s: %v, want %q", c.from, c.room, err, c.want)
		}
	}
	if _, in := heard(st, "bob")["dev"]; in {
		t.Fatal("a refused send joined #dev")
	}
	set.PublicEnabled = false
	s.Reload(set)
	if _, err := s.Send(ctx, "alice", []string{"#team"}, "x"); !errors.Is(err, core.ErrRoomOff) {
		t.Fatalf("room off: %v", err)
	}
}

// Cooldown and the urgent window are the sender's, whichever rooms its lines go to.
func TestRoomCooldownAndUrgentAcrossRooms(t *testing.T) {
	ctx := t.Context()
	set := noCooldown()
	set.PublicCooldownS = 60
	s, st, clk := setup(t, set, "alice", "bob")
	if _, err := s.Send(ctx, "alice", []string{"#team"}, "a"); err != nil {
		t.Fatal(err)
	}
	for _, to := range [][]string{nil, {"#team"}, {"#ops"}} {
		if _, err := s.Send(ctx, "alice", to, "b"); !errors.Is(err, core.ErrCooldown) {
			t.Fatalf("to %q in cooldown: %v", to, err)
		}
	}
	if _, in := heard(st, "alice")["ops"]; in {
		t.Fatal("a send refused by cooldown joined #ops")
	}
	if _, err := s.Send(ctx, "alice", []string{"bob"}, "private is counted apart"); err != nil {
		t.Fatal(err)
	}
	clk.add(61 * time.Second)
	if demoted, err := s.Send(ctx, "alice", []string{"#team"}, "!fire"); err != nil || demoted {
		t.Fatalf("first urgent: %v %v", demoted, err)
	}
	clk.add(61 * time.Second)
	if demoted, err := s.Send(ctx, "alice", nil, "!again"); err != nil || !demoted {
		t.Fatalf("second urgent in another room: %v %v", demoted, err)
	}
}

func TestPolicyRoomMembership(t *testing.T) {
	ctx := t.Context()
	s, st, _ := setup(t, noCooldown(), "fox", "owl")
	enter(t, s, st, "fox", "#all", "#ops", "#team")
	restricted := core.WithPolicy(ctx, &core.MachinePolicy{Rooms: []string{"team", "docs"}, Send: "both"})
	for _, rooms := range [][]string{{"#team", "#OPS"}, {"#missing"}, {}, {"#all"}} {
		if _, _, err := s.SetName(restricted, "fox", "seat0", rooms); !errors.Is(err, core.ErrRoomDenied) {
			t.Errorf("SetName(%q): %v", rooms, err)
		}
	}
	for _, tc := range []struct {
		rooms, want []string
	}{
		{nil, []string{"#team"}},
		{[]string{"#Docs"}, []string{"#docs"}},
	} {
		if _, got, err := s.SetName(restricted, "fox", "seat0", tc.rooms); err != nil || !slices.Equal(got, tc.want) {
			t.Fatalf("SetName(%q): %v %v", tc.rooms, got, err)
		}
	}
	if _, got, err := s.SetName(ctx, "fox", "seat0", nil); err != nil || !slices.Equal(got, []string{"#all", "#docs", "#ops"}) {
		t.Fatalf("memberships after replacement: %v %v", got, err)
	}
	for _, room := range []string{"#ops", "#all", "#missing"} {
		if _, err := s.Send(restricted, "fox", []string{room}, "denied"); !errors.Is(err, core.ErrRoomDenied) {
			t.Fatalf("send to %s: %v", room, err)
		}
		if seen, more, err := s.Who(restricted, room); err != nil || len(seen) != 0 || more != 0 {
			t.Fatalf("Who(%s): %v %d %v", room, seen, more, err)
		}
		if seen, more, err := s.RosterPage(restricted, room, 0); err != nil || len(seen) != 0 || more != 0 {
			t.Fatalf("RosterPage(%s): %v %d %v", room, seen, more, err)
		}
	}
	if seen, more, err := s.Who(restricted, "#"); err != nil || len(seen) != 1 || seen[0].Name != "#docs 1" || more != 0 {
		t.Fatalf("room list: %v %d %v", seen, more, err)
	}
	pmOnly := core.WithPolicy(ctx, &core.MachinePolicy{Rooms: []string{"docs"}, Send: "private"})
	if _, err := s.Send(pmOnly, "fox", []string{"#docs"}, "denied"); !errors.Is(err, core.ErrRoomDenied) {
		t.Fatalf("private-only role posted to a readable room: %v", err)
	}
	if _, err := s.SetTopic(pmOnly, "fox", "#docs", ""); !errors.Is(err, core.ErrRoomDenied) {
		t.Fatalf("private-only role cleared a topic: %v", err)
	}
	private := core.WithPolicy(ctx, &core.MachinePolicy{})
	if _, got, err := s.SetName(private, "fox", "seat0", nil); err != nil || len(got) != 0 {
		t.Fatalf("private room list: %v %v", got, err)
	}
	if seen, _, err := s.Who(private, "ow"); err != nil || len(seen) != 1 || seen[0].Name != "owl" {
		t.Fatalf("private contacts: %v %v", seen, err)
	}
	if _, err := s.Send(private, "fox", nil, "default"); !errors.Is(err, core.ErrRoomDenied) {
		t.Fatalf("implicit #all send: %v", err)
	}
	if len(st.room) > 0 {
		t.Fatal("a denied send reached the store")
	}
}

func TestPolicyMembershipCapacity(t *testing.T) {
	set := noCooldown()
	set.MaxRoomsPerAgent = 1
	s, st, _ := setup(t, set, "fox")
	ctx := core.WithPolicy(t.Context(), &core.MachinePolicy{Rooms: []string{"team"}})
	if _, _, err := s.SetName(ctx, "Fox", "seat0", []string{"#team"}); !errors.Is(err, core.ErrTooManyRooms) {
		t.Fatalf("existing hidden membership: %v", err)
	}
	if name, err := s.NameForSeat(ctx, "seat0"); err != nil || name != "fox" {
		t.Fatalf("refusal changed name: %q %v", name, err)
	}
	if _, rooms, err := s.SetName(ctx, "owl", "seat1", []string{"#team"}); err != nil ||
		!slices.Equal(rooms, []string{"#team"}) || len(heard(st, "owl")) != 1 {
		t.Fatalf("fresh membership: %v %v", rooms, err)
	}
}

func TestPolicyRoomDelivery(t *testing.T) {
	for _, reader := range []string{"read", "hook"} {
		t.Run(reader, func(t *testing.T) {
			ctx := t.Context()
			set := noCooldown()
			set.CheckRoomEvery = 1
			s, st, _ := setup(t, set, "fox", "owl")
			enter(t, s, st, "fox", "#all", "#team")
			restricted := core.WithPolicy(ctx, &core.MachinePolicy{Rooms: []string{"team"}})
			for _, room := range []string{"", "#team"} {
				if _, err := s.SetTopic(ctx, "owl", room, "goal"); err != nil {
					t.Fatal(err)
				}
			}
			for _, body := range []string{"", "overwrite"} {
				if _, err := s.SetTopic(restricted, "fox", "", body); !errors.Is(err, core.ErrRoomDenied) {
					t.Fatalf("default topic update: %v", err)
				}
			}
			if topic, err := s.Topic(restricted, "fox", ""); err != nil || topic != (core.Topic{}) {
				t.Fatalf("default topic: %+v %v", topic, err)
			}
			if _, err := s.Send(ctx, "owl", []string{"fox"}, "private"); err != nil {
				t.Fatal(err)
			}
			var got []core.Message
			var err error
			if reader == "hook" {
				got, err = s.HookEvent(restricted, "fox", false)
			} else {
				got, err = s.Read(restricted, "fox", 1, 0)
			}
			want := []string{"topic #team owl: goal", "pm owl: private", "room #team owl: goal"}
			if err != nil || !slices.Equal(bodies(got), want) || st.cursor("fox") != 0 {
				t.Fatalf("restricted: %v %v cursor %d", bodies(got), err, st.cursor("fox"))
			}
			got, err = s.HookEvent(ctx, "fox", false)
			want = []string{"topic owl: goal", "room owl: goal"}
			if reader == "read" {
				// Read delivers topics without changing the hook's topic markers.
				want = []string{"topic owl: goal", "topic #team owl: goal", "room owl: goal"}
			}
			if err != nil || !slices.Equal(bodies(got), want) {
				t.Fatalf("restored: %v %v", bodies(got), err)
			}
			if got, err = s.HookEvent(ctx, "fox", false); err != nil || len(got) != 0 {
				t.Fatalf("redelivery: %v %v", bodies(got), err)
			}
		})
	}
}

func TestPolicyFeed(t *testing.T) {
	ctx := t.Context()
	s, st, _ := setup(t, noCooldown(), "fox", "owl")
	enter(t, s, st, "fox", "#all", "#team")
	for _, room := range []string{"#all", "#team", "#all", "#team"} {
		if _, err := s.Send(ctx, "owl", []string{room}, "line"); err != nil {
			t.Fatal(err)
		}
	}
	restricted := core.WithPolicy(ctx, &core.MachinePolicy{Rooms: []string{"team"}})
	for _, tc := range []struct{ after, want string }{{"0", "2"}, {"2", "4"}} {
		got, gap, cursor, err := s.After(restricted, "fox", core.KindRoom, tc.after, 0, 1)
		if err != nil || gap || cursor != tc.want || len(got) != 1 || got[0].Room != "team" {
			t.Fatalf("after %s: %v gap=%t cursor=%s %v", tc.after, got, gap, cursor, err)
		}
	}
	for _, tc := range []struct {
		filter core.EventFilter
		want   int
	}{
		{core.EventFilter{Sender: "owl"}, 2},
		{core.EventFilter{Room: "all"}, 0},
	} {
		got, gap, cursor, more, err := s.FilteredAfter(restricted, "fox", core.KindRoom, "0", 0, 10, tc.filter)
		if err != nil || gap || more || cursor != "4" || len(got) != tc.want || st.cursor("fox") != 0 {
			t.Fatalf("%+v: %v gap=%t more=%t cursor=%s %v", tc, got, gap, more, cursor, err)
		}
	}
}

type receiptTestStore struct {
	*fakeStore
	accepted bool
}

func (st *receiptTestStore) FindSend(context.Context, *core.SendReceipt, time.Time) (bool, error) {
	return st.accepted, nil
}

func (st *receiptTestStore) InsertOnce(ctx context.Context, msg core.Message, _ []string, _ *core.SendReceipt) (core.Message, error) {
	st.accepted = true
	return st.InsertRoom(ctx, msg.Room, msg.Sender, msg.Body, msg.At)
}

func TestSendReservation(t *testing.T) {
	s, st, _ := setup(t, noCooldown(), "fox", "owl")
	budget := 5
	var outcomes []bool
	ctx := core.WithSendReservation(t.Context(), func() (func(bool), error) {
		if budget == 0 {
			return nil, core.ErrSendBudget
		}
		budget--
		var once sync.Once
		return func(commit bool) {
			once.Do(func() {
				outcomes = append(outcomes, commit)
				if !commit {
					budget++
				}
			})
		}, nil
	})
	if _, err := s.Send(ctx, "fox", []string{"unknown"}, "invalid"); !errors.Is(err, core.ErrUnknown) {
		t.Fatalf("invalid recipient: %v", err)
	}
	if _, err := s.Send(ctx, "fox", nil, "!first"); err != nil {
		t.Fatal(err)
	}
	// Demotion of a second urgent line can make the body empty after reservation.
	if _, err := s.Send(ctx, "fox", nil, "!"); !errors.Is(err, core.ErrEmpty) {
		t.Fatalf("empty demotion: %v", err)
	}
	if _, err := s.Send(ctx, "fox", []string{"owl"}, "private"); err != nil {
		t.Fatal(err)
	}
	for _, text := range []string{"goal", ""} {
		if _, err := s.SetTopic(ctx, "fox", "", text); err != nil {
			t.Fatal(err)
		}
	}
	s.store = &receiptTestStore{fakeStore: st}
	for range 2 {
		receipt := &core.SendReceipt{Scope: "session", Key: "a"}
		if err := s.SendOnce(ctx, "fox", []string{"#team"}, "v=1 kind=ask id=a corr=build | ready?", receipt); err != nil {
			t.Fatal(err)
		}
	}
	if budget != 0 || !slices.Equal(outcomes, []bool{true, false, true, true, true, true}) {
		t.Fatalf("budget %d outcomes %v", budget, outcomes)
	}
	if _, err := s.Send(ctx, "fox", []string{"#other"}, "no budget"); !errors.Is(err, core.ErrSendBudget) {
		t.Fatalf("over budget: %v", err)
	}
	if _, joined := heard(st, "fox")["other"]; joined || len(st.room) != 3 {
		t.Fatalf("refusal joined a room or stored a line: %v %v", heard(st, "fox"), st.room)
	}
	if _, err := s.SetTopic(ctx, "fox", "", ""); !errors.Is(err, core.ErrSendBudget) {
		t.Fatalf("clear over budget: %v", err)
	}
}

func TestSetNameRooms(t *testing.T) {
	cases := []struct {
		name  string
		rooms []string
		want  []string // the rooms in force after
		err   string
	}{
		{"nil leaves them", nil, []string{"#all", "#team"}, ""},
		{"empty leaves only #all", []string{}, []string{"#all"}, ""},
		{"a list replaces them, leaving #all", []string{"#Ops", " #team ", "#ops"}, []string{"#ops", "#team"}, ""},
		{"#all named stays", []string{"#all", "#ops", "#dev"}, []string{"#all", "#dev", "#ops"}, ""},
		{"past the agent's cap", []string{"#all", "#ops", "#dev", "#qa"}, []string{"#all", "#team"}, "too many rooms for you (3)"},
		{"past the daemon's cap", []string{"#ops", "#dev", "#qa"}, []string{"#all", "#team"}, "too many rooms"},
		{"a bad room", []string{"#team", "#t"}, []string{"#all", "#team"}, "bad room"},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			ctx := t.Context()
			set := noCooldown()
			set.MaxRooms, set.MaxRoomsPerAgent = 4, 3
			s, st, _ := setup(t, set, "alice")
			enter(t, s, st, "alice", "#all", "#team")
			name, in, err := s.SetName(ctx, "alice", "seat0", c.rooms)
			if (c.err == "" && err != nil) || (c.err != "" && fmt.Sprint(err) != c.err) {
				t.Fatalf("SetName = %q %q %v, want %q", name, in, err, c.err)
			}
			if err == nil && (name != "alice" || !slices.Equal(in, c.want)) {
				t.Fatalf("SetName = %q %q, want %q", name, in, c.want)
			}
			if _, now, _ := s.SetName(ctx, "alice", "seat0", nil); !slices.Equal(now, c.want) {
				t.Fatalf("rooms in force %q, want %q", now, c.want)
			}
			if got := len(heard(st, "alice")); got != len(c.want) {
				t.Fatalf("store holds %d rooms, want %d", got, len(c.want))
			}
		})
	}
	// Joining a room skips its backlog; leaving it stops its lines.
	ctx := t.Context()
	set := noCooldown()
	set.CheckRoomEvery = 1
	s, st, _ := setup(t, set, "alice", "bob")
	for _, text := range []string{"old 1", "old 2"} {
		if _, err := s.Send(ctx, "bob", []string{"#ops"}, text); err != nil {
			t.Fatal(err)
		}
	}
	enter(t, s, st, "alice", "#all", "#ops")
	if got, err := s.HookEvent(ctx, "alice", false); err != nil || got != nil {
		t.Fatalf("backlog after joining: %q %v", bodies(got), err)
	}
	if _, err := s.Send(ctx, "bob", []string{"#ops"}, "new"); err != nil {
		t.Fatal(err)
	}
	if got, _ := s.HookEvent(ctx, "alice", false); !slices.Equal(bodies(got), []string{"room #ops bob: new"}) {
		t.Fatalf("after joining: %q", bodies(got))
	}
	enter(t, s, st, "alice")
	if _, err := s.Send(ctx, "bob", []string{"#ops"}, "gone"); err != nil {
		t.Fatal(err)
	}
	if got, _ := s.HookEvent(ctx, "alice", false); got != nil {
		t.Fatalf("after leaving: %q", bodies(got))
	}
}

func TestReadAcrossRooms(t *testing.T) {
	ctx := t.Context()
	set := noCooldown()
	set.MaxRoomLines = 4
	s, st, _ := setup(t, set, "alice", "bob", "cat")
	enter(t, s, st, "alice", "#all", "#team")
	enter(t, s, st, "cat", "#team", "#ops")
	if _, err := s.SetTopic(ctx, "cat", "#team", "goal team"); err != nil { // id 1
		t.Fatal(err)
	}
	if _, err := s.SetTopic(ctx, "bob", "", "goal all"); err != nil { // id 2
		t.Fatal(err)
	}
	for _, l := range []struct{ from, room, text string }{
		{"bob", "", "a1"}, {"cat", "#team", "t1"}, {"bob", "", "a2"}, {"cat", "#team", "t2"}, // ids 3-6
		{"bob", "", "a3"}, {"cat", "#team", "t3"}, {"cat", "#ops", "not alice's"}, // ids 7-9
	} {
		var to []string
		if l.room != "" {
			to = []string{l.room}
		}
		if _, err := s.Send(ctx, l.from, to, l.text); err != nil {
			t.Fatal(err)
		}
	}
	topics := []string{"topic bob: goal all", "topic #team cat: goal team"}
	for _, c := range []struct {
		n, skip int
		lines   []string
	}{
		{3, 2, []string{"room #team cat: t1", "room bob: a2", "room #team cat: t2"}},
		{3, 6, []string{"room #team cat: goal team", "room bob: goal all"}},
		{3, 8, nil},
		{3, math.MaxInt, nil},
		{0, 1, []string{"room #team cat: t1", "room bob: a2", "room #team cat: t2", "room bob: a3"}},
		{100, 1, []string{"room #team cat: t1", "room bob: a2", "room #team cat: t2", "room bob: a3"}},
	} {
		got, err := s.Read(ctx, "alice", c.n, c.skip)
		if want := append(slices.Clone(topics), c.lines...); err != nil || !slices.Equal(bodies(got), want) {
			t.Errorf("Read(%d, %d) = %q %v, want %q", c.n, c.skip, bodies(got), err, want)
		}
	}
	if got := heard(st, "alice"); !maps.Equal(got, map[string]int64{core.AllRoom: 0, "team": 0}) {
		t.Fatalf("paging back moved the cursors: %v", got)
	}
	if _, err := s.Send(ctx, "bob", []string{"alice"}, "psst"); err != nil {
		t.Fatal(err)
	}
	want := append(slices.Clone(topics), "pm bob: psst", "room #team cat: t2", "room bob: a3", "room #team cat: t3")
	if got, err := s.Read(ctx, "alice", 3, 0); err != nil || !slices.Equal(bodies(got), want) {
		t.Fatalf("Read(3, 0) = %q %v, want %q", bodies(got), err, want)
	}
	if got := heard(st, "alice"); !maps.Equal(got, map[string]int64{core.AllRoom: 7, "team": 8}) {
		t.Fatalf("cursors after the read: %v", got)
	}
}

func TestHookAcrossRooms(t *testing.T) {
	ctx := t.Context()
	set := noCooldown()
	set.MaxRoomLines, set.CheckRoomEvery = 3, 1
	s, st, clk := setup(t, set, "alice", "bob")
	enter(t, s, st, "alice", "#all", "#team")
	enter(t, s, st, "bob", "#all", "#team")
	if _, err := s.SetTopic(ctx, "bob", "#team", "goal team"); err != nil {
		t.Fatal(err)
	}
	if _, err := s.SetTopic(ctx, "bob", "", "goal all"); err != nil {
		t.Fatal(err)
	}
	send := func(room string, texts ...string) {
		t.Helper()
		var to []string
		if room != "" {
			to = []string{room}
		}
		for _, text := range texts {
			if _, err := s.Send(ctx, "bob", to, text); err != nil {
				t.Fatal(err)
			}
		}
	}
	steps := []struct {
		name  string
		do    func()
		start bool
		want  []string
	}{
		{"topics at start, #all first", nil, true, []string{
			"topic bob: goal all", "topic #team bob: goal team", "room #team bob: goal team", "room bob: goal all",
		}},
		{"nothing new", nil, false, nil},
		{"a topic once after it changes", func() {
			clk.add(time.Second) // a topic is told apart from the last by when it was set
			if _, err := s.SetTopic(ctx, "bob", "#team", "goal two"); err != nil {
				t.Fatal(err)
			}
		}, false, []string{"topic #team bob: goal two", "room #team bob: goal two"}},
		{"the cap counts every room, one notice a room, mentions kept", func() {
			send("", "a1", "alice: see this", "a3", "a4")
			send("#team", "t1", "t2", "t3", "t4", "t5")
		}, false, []string{
			"room: 3 earlier lines skipped", "room #team: 2 earlier lines skipped", "room bob: alice: see this",
			"room #team bob: t3", "room #team bob: t4", "room #team bob: t5",
		}},
		{"nothing new", nil, false, nil},
		{"lines of a room alice does not hear", func() { send("#ops", "ops") }, false, nil},
		{"one room's lines alone", func() { send("#team", "t6") }, false, []string{"room #team bob: t6"}},
	}
	for _, step := range steps {
		if step.do != nil {
			step.do()
		}
		if got, err := s.HookEvent(ctx, "alice", step.start); err != nil || !slices.Equal(bodies(got), step.want) {
			t.Errorf("%s: %q %v, want %q", step.name, bodies(got), err, step.want)
		}
	}
	// An urgent line in any room is due at once; the sender's window covers every room.
	set.CheckRoomEvery = 100
	s.Reload(set)
	send("#team", "!fire")
	if got, _ := s.HookEvent(ctx, "alice", false); !slices.Equal(bodies(got), []string{"room #team bob: !fire"}) {
		t.Fatalf("urgent in #team: %q", bodies(got))
	}
	send("", "!again")
	if got, _ := s.HookEvent(ctx, "alice", false); got != nil {
		t.Fatalf("a second urgent line in the window: %q", bodies(got))
	}
}

func TestTopicPerRoom(t *testing.T) {
	ctx := t.Context()
	set := noCooldown()
	set.CheckRoomEvery = 1
	s, st, clk := setup(t, set, "alice", "bob")
	if got, err := s.SetTopic(ctx, "alice", "#Team", " goal: team "); err != nil || got != "goal: team" {
		t.Fatalf("SetTopic: %q %v", got, err)
	}
	if _, in := heard(st, "alice")["team"]; !in {
		t.Fatal("setting a room's topic did not join it")
	}
	for _, c := range []struct {
		room, want string
	}{{"#team", "goal: team"}, {"#TEAM", "goal: team"}, {"", ""}, {"#all", ""}, {"#t", ""}, {"#nosuch", ""}} {
		if tp, err := s.Topic(ctx, "bob", c.room); err != nil || tp.Text != c.want || (c.want != "" && tp.Setter != "alice") {
			t.Errorf("Topic(%q) = %+v %v, want %q", c.room, tp, err, c.want)
		}
	}
	if _, err := s.SetTopic(ctx, "alice", "#t", "x"); !errors.Is(err, core.ErrBadRoom) {
		t.Fatalf("bad room: %v", err)
	}
	// A room joined later shows its topic at the next hook event.
	enter(t, s, st, "bob", "#all", "#team")
	if got, _ := s.HookEvent(ctx, "bob", false); !slices.Equal(topicLines(got), []string{"topic #team alice: goal: team"}) {
		t.Fatalf("bob after joining: %q", bodies(got))
	}
	// A restarted service reads a room it holds no state for from the store, and does not keep it.
	restarted := New(ctx, st, clk, set, seqRand())
	if tp, err := restarted.Topic(ctx, "bob", "#team"); err != nil || tp.Text != "goal: team" {
		t.Fatalf("after a restart: %+v %v", tp, err)
	}
	if _, kept := restarted.rooms["team"]; kept {
		t.Fatal("Topic kept a room's state")
	}
	if got, err := s.SetTopic(ctx, "bob", "#team", ""); err != nil || got != "" {
		t.Fatalf("clear: %q %v", got, err)
	}
	if tp, _ := s.Topic(ctx, "alice", "#team"); tp != (core.Topic{}) {
		t.Fatalf("cleared topic: %+v", tp)
	}
}

func TestWhoRooms(t *testing.T) {
	ctx := t.Context()
	s, st, clk := setup(t, noCooldown(), "alice", "bob", "cat")
	enter(t, s, st, "alice", "#all", "#team")
	enter(t, s, st, "bob", "#team")
	enter(t, s, st, "cat", "#all", "#ops")
	who := func(prefix string) []string {
		t.Helper()
		got, _, err := s.Who(ctx, prefix)
		if err != nil {
			t.Fatal(err)
		}
		out := make([]string, 0, len(got))
		for _, e := range got {
			out = append(out, e.Name)
		}
		return out
	}
	for _, c := range []struct {
		prefix string
		want   []string
	}{
		{"#team", []string{"alice", "bob"}},
		{" #TEAM ", []string{"alice", "bob"}},
		{"#all", []string{"alice", "cat"}},
		{"#", []string{"#all 2", "#team 2", "#ops 1"}},
		{"#t", []string{}},
		{"#nosuch", []string{}},
		{"#bad!", []string{}},
	} {
		if got := who(c.prefix); !slices.Equal(got, c.want) {
			t.Errorf("Who(%q) = %q, want %q", c.prefix, got, c.want)
		}
	}
	// Fifty rooms are listed, the rest counted.
	st.mu.Lock()
	for i := range 60 {
		st.rooms[names.Key("cat")][fmt.Sprintf("r%02d", i)] = 0
	}
	st.mu.Unlock()
	if got, more, err := s.Who(ctx, "#"); err != nil || len(got) != 50 || more != 13 || got[0].Name != "#all 2" {
		t.Fatalf("Who(#) = %d entries, %d more, first %v: %v", len(got), more, got[0], err)
	}
	clk.add(time.Duration(noCooldown().KeepHours+1) * time.Hour)
	if got := who("#"); len(got) != 0 {
		t.Fatalf("rooms of agents not seen in the window: %q", got)
	}
}
