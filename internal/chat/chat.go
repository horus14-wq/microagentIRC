// Package chat is the rule layer of microagentIRC: naming, sending, reading and hook delivery (core.Chat) on top of
// a core.Store.
package chat

import (
	"cmp"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"math"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/horus14-wq/microagentIRC/internal/core"
	"github.com/horus14-wq/microagentIRC/internal/names"
)

// whoLimit is the most names Who returns; the rest are counted.
const whoLimit = 50

// hookPMLimit is the most private messages one hook delivery injects; the rest wait for the next one or irc_read.
const hookPMLimit = 20

// touchEvery is how often a hook event may record an agent as seen.
const touchEvery = time.Minute

// nameAttempts bounds the search for a free generated name.
const nameAttempts = 64

// detailError is an agent-visible error with detail: its text is served verbatim and errors.Is matches its base.
type detailError struct {
	base error
	text string
}

func (e *detailError) Error() string { return e.text }
func (e *detailError) Unwrap() error { return e.base }

// agentState is what the hot path keeps in memory for one agent.
type agentState struct {
	privateEvents int
	roomEvents    int
	hasUnreadPM   bool
	cursors       map[string]int64     // the rooms the agent hears, by room key, each with its newest line delivered
	topicAt       map[string]time.Time // by room key, the At of the topic a hook last showed it
	lastTouch     time.Time
}

// roomState is what the service keeps in memory for one room. The service is the database's only writer, so it
// stays true while the daemon runs; a restart reads it again, except urgentID, which starts at 0.
type roomState struct {
	maxID    int64      // the newest line's id
	urgentID int64      // the newest urgent line's id
	topic    core.Topic // as stored
}

// roomOrder sorts room keys #all first, then by key.
func roomOrder(a, b string) int {
	switch {
	case a == b:
		return 0
	case a == core.AllRoom:
		return -1
	case b == core.AllRoom:
		return 1
	}
	return strings.Compare(a, b)
}

// ordered returns the agent's visible room keys in roomOrder without changing shared delivery state.
func ordered(ctx context.Context, cursors map[string]int64) []string {
	policy := core.PolicyFrom(ctx)
	keys := make([]string, 0, len(cursors))
	for k := range cursors {
		if policy.AllowsRoom(k) {
			keys = append(keys, k)
		}
	}
	slices.SortFunc(keys, roomOrder)
	return keys
}

// byID sorts messages oldest first.
func byID(a, b core.Message) int { return cmp.Compare(a.ID, b.ID) }

// local clears the sender's machine on lines from the reader's own machine, so that only a line from another
// machine says where it came from. A reader whose seat names no machine cannot tell, and sees none.
func local(msgs []core.Message, machine string) []core.Message {
	for i := range msgs {
		if machine == "" || msgs[i].Machine == machine {
			msgs[i].Machine = ""
		}
	}
	return msgs
}

// machineOf returns the machine of name's seat, "" when it has none or is unknown.
func (s *Service) machineOf(ctx context.Context, name string) (string, error) {
	a, _, err := s.store.Agent(ctx, name)
	return a.Machine, err
}

// Service implements core.Chat.
type Service struct {
	receipts sync.Mutex
	store    core.Store
	clock    core.Clock
	rnd      func(n int) int

	mu       sync.Mutex
	settings core.Settings
	agents   map[string]*agentState // by names.Key
	rooms    map[string]*roomState  // by room key: #all and every room an agent known here hears
	// urgentAt is when each sender (by names.Key) last sent an urgent line, in any room. A restart forgets it, and
	// the window starts again.
	urgentAt map[string]time.Time
}

var (
	_ core.Chat = (*Service)(nil)
	_ core.Feed = (*Service)(nil)
)

// New returns the rule layer. rnd(n) returns a number in [0, n) and feeds name generation.
func New(ctx context.Context, store core.Store, clock core.Clock, settings core.Settings, rnd func(n int) int) *Service {
	s := &Service{
		store:    store,
		clock:    clock,
		rnd:      rnd,
		settings: settings,
		agents:   make(map[string]*agentState),
		rooms:    make(map[string]*roomState),
		urgentAt: make(map[string]time.Time),
	}
	all := s.roomOf(core.AllRoom)
	// A failed read leaves 0: the next send to #all raises it again.
	if id, err := store.MaxRoomID(ctx, core.AllRoom); err == nil {
		all.maxID = id
	}
	// A failed read leaves no topic until one is set.
	if t, err := store.Topic(ctx, core.AllRoom); err == nil {
		all.topic = t
	}
	return s
}

// roomOf returns the room's state, a zero one if it was never read. The caller holds s.mu.
func (s *Service) roomOf(key string) *roomState {
	r := s.rooms[key]
	if r == nil {
		r = &roomState{}
		s.rooms[key] = r
	}
	return r
}

// readRoom reads the room's newest line and topic from the store into its state, keeping its urgent line. A join
// reads it again: a room left empty may have lost its topic to retention since it was last read. The caller holds
// s.mu.
func (s *Service) readRoom(ctx context.Context, key string) (*roomState, error) {
	id, err := s.store.MaxRoomID(ctx, key)
	if err != nil {
		return nil, err
	}
	t, err := s.store.Topic(ctx, key)
	if err != nil {
		return nil, err
	}
	r := s.roomOf(key)
	r.maxID, r.topic = max(r.maxID, id), t
	return r, nil
}

// state returns the agent's hot-path state, read from the store the first time the agent is seen, with the state
// of each room it hears. The caller holds s.mu.
func (s *Service) state(ctx context.Context, name string) (*agentState, error) {
	key := names.Key(name)
	if st := s.agents[key]; st != nil {
		return st, nil
	}
	unread, err := s.store.HasUnreadPM(ctx, name)
	if err != nil {
		return nil, err
	}
	rooms, err := s.store.Rooms(ctx, name)
	if err != nil {
		return nil, err
	}
	st := &agentState{
		hasUnreadPM: unread,
		cursors:     make(map[string]int64, len(rooms)),
		topicAt:     make(map[string]time.Time, len(rooms)),
	}
	for _, r := range rooms {
		st.cursors[r.Room] = r.Cursor
		if _, known := s.rooms[r.Room]; !known {
			if _, err := s.readRoom(ctx, r.Room); err != nil {
				return nil, err
			}
		}
	}
	s.agents[key] = st
	return st, nil
}

// join adds the room to the agent's rooms from its newest line, so the agent does not get its backlog. The caller
// holds s.mu.
func (s *Service) join(ctx context.Context, name string, st *agentState, room string) error {
	r, err := s.readRoom(ctx, room)
	if err != nil {
		return err
	}
	if err := s.store.Join(ctx, name, room, r.maxID); err != nil {
		return err
	}
	st.cursors[room] = r.maxID
	return nil
}

// tooManyForYou is the refusal of a join past max_rooms_per_agent.
func tooManyForYou(set core.Settings) error {
	return &detailError{core.ErrTooManyRooms, "too many rooms for you (" + strconv.Itoa(set.MaxRoomsPerAgent) + ")"}
}

// roomsFree refuses, with core.ErrTooManyRooms, rooms that do not exist yet when making them would take the daemon
// past max_rooms. A room exists while it has a member or a line; #all always does.
func (s *Service) roomsFree(ctx context.Context, rooms []string, set core.Settings) error {
	held, err := s.store.RoomCount(ctx)
	if err != nil {
		return err
	}
	if held+len(rooms) <= set.MaxRooms {
		return nil
	}
	for _, room := range rooms {
		if room == core.AllRoom {
			continue
		}
		members, err := s.store.AgentCount(ctx, room, time.Time{}, "")
		if err != nil {
			return err
		}
		newest, err := s.store.MaxRoomID(ctx, room)
		if err != nil {
			return err
		}
		if members == 0 && newest == 0 {
			if held++; held > set.MaxRooms {
				return core.ErrTooManyRooms
			}
		}
	}
	return nil
}

// target splits a send's recipients into a room key, #all when there are none, or names. A room must be the only
// recipient (core.ErrBadRecipients) and pass core.ValidRoom (core.ErrBadRoom).
func target(to []string) (room string, recipients []string, err error) {
	if len(to) == 0 {
		return core.AllRoom, nil, nil
	}
	if !slices.ContainsFunc(to, func(r string) bool { return strings.HasPrefix(strings.TrimSpace(r), "#") }) {
		return "", to, nil
	}
	if len(to) != 1 {
		return "", nil, core.ErrBadRecipients
	}
	name := strings.TrimSpace(to[0])
	if !core.ValidRoom(name) {
		return "", nil, core.ErrBadRoom
	}
	return core.RoomKey(name), nil, nil
}

// roomKey reads the room argument of SetTopic and Topic: "" is #all.
func roomKey(room string) (string, error) {
	if room = strings.TrimSpace(room); room == "" {
		return core.AllRoom, nil
	}
	if !core.ValidRoom(room) {
		return "", core.ErrBadRoom
	}
	return core.RoomKey(room), nil
}

// Reload replaces the settings in force. Counters keep their values.
func (s *Service) Reload(settings core.Settings) {
	s.mu.Lock()
	s.settings = settings
	s.mu.Unlock()
}

func (s *Service) current() core.Settings {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.settings
}

// clean turns every run of control characters into one space and trims surrounding whitespace.
func clean(text string) string {
	var b strings.Builder
	b.Grow(len(text))
	inRun := false
	for _, r := range text {
		if unicode.IsControl(r) {
			if !inRun {
				b.WriteByte(' ')
				inRun = true
			}
			continue
		}
		inRun = false
		b.WriteRune(r)
	}
	return strings.TrimSpace(b.String())
}

// SetName binds a name to the seat and optionally replaces the agent's visible memberships.
// An empty list requests #all. A denied room returns ErrRoomDenied before binding.
// It returns the name and the visible rooms in force, "#all" first. An empty want keeps the
// seat's name or generates a free one. Names keep their case and are unique without it: an all-lowercase want keeps
// the spelling already stored for that name, and a want with a capital letter replaces it. The rooms are checked
// before the name is bound.
func (s *Service) SetName(ctx context.Context, want, seat string, rooms []string) (string, []string, error) {
	policy := core.PolicyFrom(ctx)
	var keys []string
	if rooms != nil {
		set := s.current()
		seen := make(map[string]bool, len(rooms))
		for _, raw := range rooms {
			room := strings.TrimSpace(raw)
			if !core.ValidRoom(room) {
				return "", nil, core.ErrBadRoom
			}
			if key := core.RoomKey(room); !seen[key] {
				seen[key] = true
				keys = append(keys, key)
			}
		}
		if len(keys) == 0 {
			keys = []string{core.AllRoom}
		}
		for _, key := range keys {
			if !policy.AllowsRoom(key) {
				core.RecordDenial(ctx)
				return "", nil, core.ErrRoomDenied
			}
		}
		if len(keys) > set.MaxRoomsPerAgent {
			return "", nil, tooManyForYou(set)
		}
		if err := s.roomsFree(ctx, keys, set); err != nil {
			return "", nil, err
		}
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	// A restricted request keeps existing hidden memberships. Count those before binding so an
	// over-limit replacement cannot release the caller's previous name. A new name has no hidden
	// memberships to preserve, even though UpsertAgent adds #all as an initial default.
	preserveHidden := false
	if policy != nil && keys != nil {
		member := strings.TrimSpace(want)
		if want == "" {
			current, err := s.NameForSeat(ctx, seat)
			if err != nil {
				return "", nil, err
			}
			member = current
		}
		if member != "" {
			prior, err := s.store.Rooms(ctx, member)
			if err != nil {
				return "", nil, err
			}
			preserveHidden = len(prior) > 0
			total := len(keys)
			for _, r := range prior {
				if !policy.AllowsRoom(r.Room) {
					total++
				}
			}
			if total > s.settings.MaxRoomsPerAgent {
				return "", nil, tooManyForYou(s.settings)
			}
		}
	}
	name, err := s.bind(ctx, want, seat)
	if err != nil {
		return "", nil, err
	}
	st, err := s.state(ctx, name)
	if err != nil {
		return "", nil, err
	}
	if keys != nil {
		for room := range st.cursors {
			if (!preserveHidden || policy.AllowsRoom(room)) && !slices.Contains(keys, room) {
				if err := s.store.Leave(ctx, name, room); err != nil {
					return "", nil, err
				}
				delete(st.cursors, room)
				delete(st.topicAt, room)
			}
		}
		for _, room := range keys {
			if _, in := st.cursors[room]; !in {
				if err := s.join(ctx, name, st, room); err != nil {
					return "", nil, err
				}
			}
		}
	}
	in := ordered(ctx, st.cursors)
	for i, room := range in {
		in[i] = "#" + room
	}
	return name, in, nil
}

// bind is SetName's naming step: it binds a name to the seat and returns it.
func (s *Service) bind(ctx context.Context, want, seat string) (string, error) {
	now := s.clock.Now()
	if want == "" {
		if a, ok, err := s.store.AgentBySeat(ctx, seat); err != nil {
			return "", err
		} else if ok {
			return a.Name, nil
		}
		taken := func(name string) (bool, error) {
			_, ok, err := s.store.Agent(ctx, name)
			return ok, err
		}
		// A name can be taken between the check and the bind; generate again then.
		for range nameAttempts {
			name, err := names.Generate(s.rnd, taken)
			if err != nil {
				return "", err
			}
			if err := s.store.UpsertAgent(ctx, name, seat, now); err != nil {
				if errors.Is(err, core.ErrNameTaken) {
					continue
				}
				return "", err
			}
			return name, nil
		}
		return "", core.ErrNameTaken
	}
	name := strings.TrimSpace(want)
	if err := names.Check(name); err != nil {
		return "", err
	}
	if name == names.Key(name) {
		if a, ok, err := s.store.Agent(ctx, name); err != nil {
			return "", err
		} else if ok {
			name = a.Name
		}
	}
	if err := s.store.UpsertAgent(ctx, name, seat, now); err != nil {
		return "", err
	}
	return name, nil
}

// NameForSeat returns the name remembered for the seat, or "".
func (s *Service) NameForSeat(ctx context.Context, seat string) (string, error) {
	a, ok, err := s.store.AgentBySeat(ctx, seat)
	if err != nil || !ok {
		return "", err
	}
	return a.Name, nil
}

// Send posts to #all when to is empty, to the room when to is one room ("#team"), otherwise privately to every name
// in to. A send to a room the sender is not in joins it first, after every other check passed. A room text marked
// urgent is urgent once per sender per core.UrgentEvery, across rooms; inside that window it is sent unmarked and
// demoted is true.
func (s *Service) Send(ctx context.Context, from string, to []string, text string) (demoted bool, err error) {
	return s.send(ctx, from, to, text, nil)
}

// SendOnce serializes retry checks across connections, using the normal send validation and cooldown rules.
func (s *Service) SendOnce(ctx context.Context, from string, to []string, text string, receipt *core.SendReceipt) error {
	if receipt == nil || receipt.Scope == "" || receipt.Key == "" || !strings.HasPrefix(text, "v=1 ") {
		return core.ErrEnvelope
	}
	s.receipts.Lock()
	defer s.receipts.Unlock()
	_, err := s.send(ctx, from, to, text, receipt)
	return err
}

func (s *Service) send(ctx context.Context, from string, to []string, text string, receipt *core.SendReceipt) (demoted bool, err error) {
	if from == "" {
		return false, core.ErrNoName
	}
	body := clean(text)
	if body == "" {
		return false, core.ErrEmpty
	}
	key, to, err := target(to)
	if err != nil {
		return false, err
	}
	set := s.current()
	room := key != ""
	policy := core.PolicyFrom(ctx)
	if room && (!policy.CanSendRooms() || !policy.AllowsRoom(key)) {
		return false, core.ErrRoomDenied
	}
	if room && !set.PublicEnabled {
		return false, core.ErrRoomOff
	}
	if !room && (!set.PrivateEnabled || !policy.CanSendPrivate()) {
		return false, core.ErrPMOff
	}
	limit := set.MaxPrivateLen
	if room {
		limit = set.MaxPublicLen
	}
	if n := utf8.RuneCountInString(body); n > limit {
		return false, &detailError{core.ErrTooLong, "too long " + strconv.Itoa(n) + "/" + strconv.Itoa(limit)}
	}
	var recipients []string
	if !room {
		seen := make(map[string]bool, len(to))
		for _, raw := range to {
			name := strings.TrimSpace(raw)
			if !seen[names.Key(name)] {
				seen[names.Key(name)] = true
				recipients = append(recipients, name)
			}
		}
		if len(recipients) > core.MaxRecipients {
			return false, core.ErrTooManyRecipients
		}
		// Recipients are addressed without case and stored in the spelling their holder chose.
		var unknown []string
		for i, name := range recipients {
			if names.Key(name) == names.Key(from) {
				unknown = append(unknown, name)
				continue
			}
			if a, ok, err := s.store.Agent(ctx, name); err != nil {
				return false, err
			} else if !ok {
				unknown = append(unknown, name)
			} else {
				recipients[i] = a.Name
			}
		}
		if len(unknown) > 0 {
			return false, &detailError{core.ErrUnknown, "unknown: " + strings.Join(unknown, ",")}
		}
	}
	now := s.clock.Now()
	var storage core.ReceiptStore
	if receipt != nil {
		var supported bool
		storage, supported = s.store.(core.ReceiptStore)
		if !supported {
			return false, core.ErrEnvelope
		}
		namespaces := make([]string, len(recipients))
		for i, name := range recipients {
			namespaces[i] = names.Key(name)
		}
		slices.Sort(namespaces)
		receipt.Destination = "#" + key
		if !room {
			receipt.Destination = strings.Join(namespaces, ",")
		}
		fingerprint := sha256.Sum256([]byte(body))
		receipt.Fingerprint = hex.EncodeToString(fingerprint[:])
		if found, lookupErr := storage.FindSend(ctx, receipt, now); lookupErr != nil || found {
			return false, lookupErr
		}
	}
	joining := false
	if room {
		if joining, err = s.mustJoin(ctx, from, key, set); err != nil {
			return false, err
		}
	}
	if err := s.checkCooldown(ctx, from, room, recipients, set, now); err != nil {
		return false, err
	}
	finish, err := core.ReserveSend(ctx)
	if err != nil {
		return false, err
	}
	defer finish(false)
	if room && core.Urgent(body) {
		if demoted = !s.takeUrgent(from, now); demoted {
			if body = unmark(body); body == "" {
				return false, core.ErrEmpty
			}
		}
	}
	if joining {
		s.mu.Lock()
		st, err := s.state(ctx, from)
		if err == nil {
			if _, in := st.cursors[key]; !in {
				err = s.join(ctx, from, st, key)
			}
		}
		s.mu.Unlock()
		if err != nil {
			return false, err
		}
	}
	var msg core.Message
	switch {
	case receipt != nil:
		kind := core.KindPM
		if room {
			kind = core.KindRoom
		}
		msg, err = storage.InsertOnce(ctx, core.Message{At: now, Sender: from, Kind: kind, Room: key, Body: body}, recipients, receipt)
	case room:
		msg, err = s.store.InsertRoom(ctx, key, from, body, now)
	default:
		msg, err = s.store.InsertPM(ctx, from, recipients, body, now)
	}
	if err != nil {
		return false, err
	}
	finish(true)
	// Pruning is housekeeping (the daemon also prunes every minute): a failure must not report a stored message as
	// failed (a retry would duplicate it) nor skip the hook state below.
	_, _ = s.store.Prune(ctx, now, set.KeepHours, set.KeepMessages)
	s.mu.Lock()
	if room {
		r := s.roomOf(key)
		r.maxID = max(r.maxID, msg.ID)
		if core.Urgent(body) {
			r.urgentID = max(r.urgentID, msg.ID)
		}
	} else {
		for _, name := range recipients {
			if st, ok := s.agents[names.Key(name)]; ok {
				st.hasUnreadPM = true
			}
		}
	}
	s.mu.Unlock()
	return demoted, nil
}

// mustJoin reports whether from has to join room to send to it, refusing the join past max_rooms_per_agent, or past
// max_rooms when the room is new. It joins nothing.
func (s *Service) mustJoin(ctx context.Context, from, room string, set core.Settings) (bool, error) {
	s.mu.Lock()
	st, err := s.state(ctx, from)
	if err != nil {
		s.mu.Unlock()
		return false, err
	}
	_, in := st.cursors[room]
	hears := len(st.cursors)
	s.mu.Unlock()
	if in {
		return false, nil
	}
	if hears >= set.MaxRoomsPerAgent {
		return false, tooManyForYou(set)
	}
	return true, s.roomsFree(ctx, []string{room}, set)
}

// takeUrgent reports whether from may send an urgent line now and, if so, starts its window. Windows that have
// run out are dropped, so the map holds only the senders of the last core.UrgentEvery. A send that then fails to
// store still uses the window.
func (s *Service) takeUrgent(from string, now time.Time) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	key := names.Key(from)
	if at, ok := s.urgentAt[key]; ok && now.Sub(at) < core.UrgentEvery {
		return false
	}
	for k, at := range s.urgentAt {
		if now.Sub(at) >= core.UrgentEvery {
			delete(s.urgentAt, k)
		}
	}
	s.urgentAt[key] = now
	return true
}

// unmark removes the urgent marks, and the spaces after them, from the start of body.
func unmark(body string) string {
	for core.Urgent(body) {
		body = strings.TrimSpace(strings.TrimPrefix(body, core.UrgentMark))
	}
	return body
}

// checkCooldown refuses a send that comes too soon after the sender's last one of the same kind. The two kinds are
// counted apart:
//   - a room: one message per PublicCooldownS per sender, whichever rooms the two went to;
//   - private: one message per PrivateCooldownS per sender AND recipient. Writing to one agent does not stop the
//     sender from writing to another. A message to several recipients is refused when any of them is still on
//     cooldown, because a message goes to all of its recipients or to none. The refusal names the recipient with
//     the longest time left (on a tie the alphabetically first), so the sender can drop that one and send to the
//     rest: "cooldown 25s: dave".
func (s *Service) checkCooldown(ctx context.Context, from string, room bool, recipients []string, set core.Settings,
	now time.Time,
) error {
	cooldown := time.Duration(set.PrivateCooldownS) * time.Second
	if room {
		cooldown = time.Duration(set.PublicCooldownS) * time.Second
	}
	if cooldown <= 0 {
		return nil
	}
	var left time.Duration
	blocker := "" // the private recipient with the longest wait
	if room {
		a, ok, err := s.store.Agent(ctx, from)
		if err != nil || !ok {
			return err
		}
		if !a.LastPublicAt.IsZero() {
			left = cooldown - now.Sub(a.LastPublicAt)
		}
	} else {
		// One second of slack on the window: stored times are whole milliseconds.
		last, err := s.store.PrivateSince(ctx, from, now.Add(-cooldown-time.Second))
		if err != nil {
			return err
		}
		for to, at := range last { // keyed by the spelling stored with each message: compare without case
			for _, name := range recipients {
				if names.Key(to) != names.Key(name) {
					continue
				}
				wait := cooldown - now.Sub(at)
				if wait > left || (wait == left && names.Key(name) < names.Key(blocker)) {
					left, blocker = wait, name
				}
			}
		}
	}
	if left <= 0 {
		return nil
	}
	secs := int((left + time.Second - 1) / time.Second)
	if secs < 1 {
		secs = 1
	}
	text := "cooldown " + strconv.Itoa(secs) + "s"
	if blocker != "" {
		text += ": " + blocker
	}
	return &detailError{core.ErrCooldown, text}
}

// Read returns the topics of the agent's rooms, its unread private messages (now read), then the last n lines of
// its rooms together, ending skip lines before the newest.
func (s *Service) Read(ctx context.Context, name string, n, skip int) ([]core.Message, error) {
	if name == "" {
		return nil, core.ErrNoName
	}
	set := s.current()
	if n <= 0 || n > set.MaxRoomLines {
		n = set.MaxRoomLines
	}
	skip = min(max(skip, 0), math.MaxInt-n)
	now := s.clock.Now()
	machine, err := s.machineOf(ctx, name) // before any message is marked read
	if err != nil {
		return nil, err
	}
	// Clear the unread flag BEFORE taking the messages: a private message sent while the read runs sets it again, so
	// the next hook delivers it. Clearing it afterwards would lose that message for the hook (a spurious true only
	// costs one empty UnreadPMs).
	s.mu.Lock()
	st, err := s.state(ctx, name)
	if err != nil {
		s.mu.Unlock()
		return nil, err
	}
	st.hasUnreadPM = false
	rooms := ordered(ctx, st.cursors)
	var out []core.Message
	for _, room := range rooms {
		if t := s.roomOf(room).topic; t.Text != "" {
			m := t.Message()
			m.Room = room
			out = append(out, m)
		}
	}
	s.mu.Unlock()
	pms, _, err := s.unreadPMs(ctx, name, now, 0)
	if err != nil {
		return nil, err
	}
	out = append(out, pms...)
	var tail []core.Message
	if len(rooms) == 1 {
		if tail, err = s.store.RoomTail(ctx, rooms[0], n, skip); err != nil {
			return nil, err
		}
	} else {
		// The last n+skip lines of each room hold the last n+skip of them all.
		for _, room := range rooms {
			lines, err := s.store.RoomTail(ctx, room, n+skip, 0)
			if err != nil {
				return nil, err
			}
			tail = append(tail, lines...)
		}
		slices.SortFunc(tail, byID)
		end := max(len(tail)-skip, 0)
		tail = tail[max(end-n, 0):end]
	}
	out = local(append(out, tail...), machine)
	if skip > 0 {
		return out, nil // paging back through history leaves the room cursors alone
	}
	// Each cursor moves to its room's newest line: the lines shown, and the older ones the read passed over.
	s.mu.Lock()
	for _, m := range tail {
		r := s.roomOf(m.Room)
		r.maxID = max(r.maxID, m.ID)
	}
	moved := make(map[string]int64, len(rooms))
	for _, room := range rooms {
		cursor, in := st.cursors[room]
		if newest := s.roomOf(room).maxID; in && newest > cursor {
			st.cursors[room] = newest
			moved[room] = newest
		}
	}
	s.mu.Unlock()
	for _, room := range rooms {
		if id, ok := moved[room]; ok {
			if err := s.store.SetRoomCursor(ctx, name, room, id); err != nil {
				return nil, err
			}
		}
	}
	return out, nil
}

// unreadPMs takes the agent's oldest limit unread private messages from the store (all when limit <= 0), after the
// notice "pm: N older messages dropped" when the store's per-recipient ceiling dropped some since the last delivery,
// and before "pm: N more, irc_read" when the limit left some unread. more says whether some were left.
func (s *Service) unreadPMs(ctx context.Context, name string, now time.Time, limit int) ([]core.Message, bool, error) {
	pms, more, dropped, err := s.store.UnreadPMs(ctx, name, now, limit)
	if err != nil {
		return nil, false, err
	}
	if dropped > 0 {
		notice := core.Notice(core.KindPM, count(dropped, "older message", "older messages")+" dropped")
		pms = append([]core.Message{notice}, pms...)
	}
	if more > 0 {
		pms = append(pms, core.Notice(core.KindPM, strconv.Itoa(more)+" more, irc_read"))
	}
	return pms, more > 0, nil
}

// roomSince reads the newest max_room_lines lines, of all the rooms in due together, after the agent's cursors
// that name did not send, oldest first. Each room is asked for one line more, so a delivery the limit did not cut
// costs one query a room; a room whose lines it cut is counted, and its notice "room: N earlier lines skipped"
// ("room #team: ...") comes first, one per room in roomOrder. The caller holds s.mu.
func (s *Service) roomSince(ctx context.Context, name string, due []string, cursors map[string]int64) ([]core.Message,
	error,
) {
	limit := s.settings.MaxRoomLines
	var lines []core.Message
	read := make(map[string]int, len(due))
	for _, room := range due {
		got, err := s.store.RoomSince(ctx, room, cursors[room], name, limit+1)
		if err != nil {
			return nil, err
		}
		read[room] = len(got)
		lines = append(lines, got...)
	}
	if len(due) > 1 {
		slices.SortFunc(lines, byID)
	}
	if len(lines) <= limit {
		return lines, nil
	}
	lines = lines[len(lines)-limit:]
	kept := make(map[string]int, len(due))
	oldest := make(map[string]int64, len(due)) // each room's oldest line kept
	for _, m := range lines {
		if kept[m.Room] == 0 {
			oldest[m.Room] = m.ID
		}
		kept[m.Room]++
	}
	// The lines addressed to the reader, and urgent lines, are the ones it must not miss: of each room's skipped
	// lines (the newest mentionScan of them), the newest limit of all that name the reader or are urgent are
	// delivered too.
	skipped := make(map[string]int, len(due))
	var named []core.Message
	for _, room := range due {
		if read[room] == kept[room] {
			continue // nothing of this room was cut
		}
		total := read[room] // all its lines, unless the room filled its own read too
		if total > limit {
			var err error
			if total, err = s.store.RoomCountSince(ctx, room, cursors[room], name); err != nil {
				return nil, err
			}
		}
		if skipped[room] = total - kept[room]; skipped[room] <= 0 {
			continue
		}
		before := int64(math.MaxInt64)
		if kept[room] > 0 {
			before = oldest[room]
		}
		older, err := s.store.RoomBetween(ctx, room, cursors[room], before, name, mentionScan)
		if err != nil {
			return nil, err
		}
		for _, m := range older {
			if mentions(m.Body, name) || core.Urgent(m.Body) {
				named = append(named, m)
			}
		}
	}
	slices.SortFunc(named, byID)
	named = named[max(len(named)-limit, 0):]
	for _, m := range named {
		skipped[m.Room]--
	}
	out := make([]core.Message, 0, len(due)+len(named)+len(lines))
	for _, room := range due {
		if skipped[room] > 0 {
			notice := core.Notice(core.KindRoom, count(skipped[room], "earlier line", "earlier lines")+" skipped")
			notice.Room = room
			out = append(out, notice)
		}
	}
	return append(append(out, named...), lines...), nil
}

// mentionScan is how many skipped room lines a hook scans for mentions of the reader, newest first.
const mentionScan = 500

// mentions reports whether body names name as a whole word, ignoring case. Word characters are those of a name:
// letters, digits, '_' and '-'; so "bobby" does not mention bob, "BOB," does, and "red-dog" mentions red-dog but
// not red.
func mentions(body, name string) bool {
	body, name = names.Key(body), names.Key(name) // ASCII-only lowercasing keeps every byte offset
	for i := 0; i+len(name) <= len(body); {
		j := strings.Index(body[i:], name)
		if j < 0 {
			return false
		}
		start, end := i+j, i+j+len(name)
		if (start == 0 || !nameByte(body[start-1])) && (end == len(body) || !nameByte(body[end])) {
			return true
		}
		i = start + 1
	}
	return false
}

// nameByte reports whether c may appear in a name.
func nameByte(c byte) bool {
	return c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9' || c == '_' || c == '-'
}

// count renders n with the singular or plural noun: "1 older message", "3 older messages".
func count(n int, one, many string) string {
	if n == 1 {
		return "1 " + one
	}
	return strconv.Itoa(n) + " " + many
}

// parseCursor reads a cursor After issued: the decimal form of an id no newer than newest.
func parseCursor(cursor string, newest int64) (int64, bool) {
	id, err := strconv.ParseInt(cursor, 10, 64)
	if err != nil || id < 0 || id > newest || strconv.FormatInt(id, 10) != cursor {
		return 0, false
	}
	return id, true
}

// After reads name's messages of kind after the cursor for MCP Events (core.Feed). It reads the message log by
// id and marks nothing read. Messages older than maxAge are passed over, not returned.
func (s *Service) After(ctx context.Context, name string, kind core.Kind, after string, maxAge time.Duration,
	limit int,
) ([]core.Message, bool, string, error) {
	// newest is read before the messages: every message up to it is in the pages below, so a cursor past the
	// last one returned can safely be newest when the pages run out.
	oldest, newest, err := s.store.MessageIDs(ctx)
	if err != nil {
		return nil, false, "", err
	}
	now := strconv.FormatInt(newest, 10)
	if after == "" {
		return nil, false, now, nil
	}
	from, ok := parseCursor(after, newest)
	if !ok {
		return nil, true, now, nil // not a cursor this feed issued: start from now
	}
	// Ids are never reused and only retention removes messages, so some after the cursor are gone exactly when the
	// first id after it is no longer kept.
	truncated := from < newest && (oldest == 0 || from+1 < oldest)
	var cutoff time.Time
	if maxAge > 0 {
		cutoff = s.clock.Now().Add(-maxAge)
	}
	cursor := from
	policy := core.PolicyFrom(ctx)
	out := make([]core.Message, 0, min(limit, 16))
	exhausted := false
	for len(out) < limit {
		n := limit - len(out)
		if kind == core.KindRoom && policy != nil {
			// Avoid a query per denied line when the caller needs just one more match.
			n = max(n, 100)
		}
		page, err := s.store.MessagesAfter(ctx, kind, name, cursor, n)
		if err != nil {
			return nil, false, "", err
		}
		for _, m := range page {
			cursor = m.ID
			if (kind != core.KindRoom || policy.AllowsRoom(m.Room)) && (cutoff.IsZero() || !m.At.Before(cutoff)) {
				out = append(out, m)
				if len(out) == limit {
					break
				}
			}
		}
		if len(out) == limit || cursor >= newest {
			break
		}
		if len(page) < n {
			exhausted = true
			break
		}
	}
	if exhausted && newest > cursor {
		cursor = newest
	}
	if name != "" { // `mairc tail` (no name) gets every machine and compares with its own
		machine, err := s.machineOf(ctx, name)
		if err != nil {
			return nil, false, "", err
		}
		local(out, machine)
	}
	return out, truncated, strconv.FormatInt(cursor, 10), nil
}

// eventWindow bounds the work of a filtered poll even when no events match.
const eventWindow = 500

// FilteredAfter reads at most one window of IDs without consuming messages or changing room cursors.
// A page with more set can be empty. The next call resumes after its last considered ID.
func (s *Service) FilteredAfter(ctx context.Context, name string, kind core.Kind, after string, maxAge time.Duration,
	limit int, filter core.EventFilter,
) ([]core.Message, bool, string, bool, error) {
	if name == "" {
		return nil, false, "", false, core.ErrNoName
	}
	oldest, newest, err := s.store.MessageIDs(ctx)
	if err != nil {
		return nil, false, "", false, err
	}
	from, ok := parseCursor(after, newest)
	if !ok || from == newest || oldest == 0 {
		return nil, after != "" && (!ok || from < newest), strconv.FormatInt(newest, 10), false, nil
	}
	// Skip a deleted prefix in one step, even after a long absence. Keep invisible IDs in the window so
	// pruning within it is distinguishable from another reader's traffic.
	start := max(from, oldest-1)
	end := start + min(newest-start, eventWindow)
	page, err := s.store.EventWindow(ctx, kind, name, start, end)
	if err != nil {
		return nil, false, "", false, err
	}
	cutoff := s.clock.Now().Add(-maxAge)
	out := make([]core.Message, 0, min(limit, len(page)))
	prev, truncated := start, start != from
	policy := core.PolicyFrom(ctx)
	for _, m := range page {
		if m.Kind == kind && (kind != core.KindRoom || policy.AllowsRoom(m.Room)) &&
			(maxAge == 0 || !m.At.Before(cutoff)) && matchesEvent(filter, name, m) {
			if len(out) == limit {
				// Leave this match and any gap immediately before it for the next page.
				end = prev
				break
			}
			out = append(out, m)
		}
		truncated = truncated || m.ID != prev+1
		prev = m.ID
	}
	if len(out) > 0 {
		machine, err := s.machineOf(ctx, name)
		if err != nil {
			return nil, false, "", false, err
		}
		local(out, machine)
	}
	return out, truncated || prev < end, strconv.FormatInt(end, 10), end < newest, nil
}

func matchesEvent(f core.EventFilter, name string, m core.Message) bool {
	if f.Kind != "" || f.Correlation != "" {
		e, _, ok := core.ParseEnvelope(m.Body)
		if !ok || (f.Kind != "" && e.Kind != f.Kind) || (f.Correlation != "" && e.Correlation != f.Correlation) {
			return false
		}
	}
	return (f.Sender == "" || f.Sender == names.Key(m.Sender)) &&
		(f.Room == "" || f.Room == m.Room) &&
		(f.Mention == nil || *f.Mention == mentions(m.Body, name)) &&
		(f.Urgent == nil || *f.Urgent == core.Urgent(m.Body))
}

// SetDoing checks the status with core.CheckDoing and stores it on the agent with the time now; "" clears it.
func (s *Service) SetDoing(ctx context.Context, name, doing string) (string, error) {
	if name == "" {
		return "", core.ErrNoName
	}
	doing, err := core.CheckDoing(doing)
	if err != nil {
		return "", err
	}
	if err := s.store.SetDoing(ctx, name, doing, s.clock.Now()); err != nil {
		return "", err
	}
	return doing, nil
}

// SetTopic makes text (control characters turned into spaces, trimmed) the topic of room ("" for #all) and posts
// it as a line of that room through Send, so the room's switch, length limit, cooldown and joining apply; past
// core.MaxTopicLen it is ErrTooLong. An empty text clears the topic after the same switch and cooldown checks and
// posts nothing.
func (s *Service) SetTopic(ctx context.Context, from, room, text string) (string, error) {
	if from == "" {
		return "", core.ErrNoName
	}
	key, err := roomKey(room)
	if err != nil {
		return "", err
	}
	policy := core.PolicyFrom(ctx)
	if !policy.CanSendRooms() || !policy.AllowsRoom(key) {
		return "", core.ErrRoomDenied
	}
	body := clean(text)
	if n := utf8.RuneCountInString(body); n > core.MaxTopicLen {
		return "", &detailError{core.ErrTooLong, "too long " + strconv.Itoa(n) + "/" + strconv.Itoa(core.MaxTopicLen)}
	}
	now := s.clock.Now()
	// A nonempty topic already spends one reservation when Send stores the room line.
	var finishClear func(bool)
	if body != "" {
		var to []string
		if key != core.AllRoom {
			to = []string{"#" + key}
		}
		demoted, err := s.Send(ctx, from, to, body)
		if err != nil {
			return "", err
		}
		if demoted { // the topic is what the room line says
			body = unmark(body)
		}
	} else {
		set := s.current()
		if !set.PublicEnabled {
			return "", core.ErrRoomOff
		}
		if err := s.checkCooldown(ctx, from, true, nil, set, now); err != nil {
			return "", err
		}
		finishClear, err = core.ReserveSend(ctx)
		if err != nil {
			return "", err
		}
		defer finishClear(false)
	}
	t := core.Topic{}
	if body != "" {
		machine, err := s.machineOf(ctx, from)
		if err != nil {
			return "", err
		}
		t = core.Topic{Text: body, Setter: from, Machine: machine, At: now}
	}
	s.mu.Lock()
	if err := s.store.SetTopic(ctx, key, t); err != nil {
		s.mu.Unlock()
		return "", err
	}
	s.roomOf(key).topic = t
	// The setter knows its own topic. Its state is loaded now if no hook has run for it yet, as HookEvent would.
	if st, err := s.state(ctx, from); err == nil {
		st.topicAt[key] = t.At
	}
	s.mu.Unlock()
	if finishClear != nil {
		finishClear(true)
	}
	return body, nil
}

// Topic returns the topic of room ("" for #all) as name sees it, without the setter's machine when that is name's
// own (with it, as stored, for no name); a zero Topic when it has none or the room name is bad. A room this
// service holds no state for is read from the store and not kept, so asking about rooms does not grow memory.
func (s *Service) Topic(ctx context.Context, name, room string) (core.Topic, error) {
	room = strings.TrimSpace(room)
	if room != "" && !core.ValidRoom(room) {
		return core.Topic{}, nil // names no room, so no topic
	}
	key, _ := roomKey(room) // valid by now
	if !core.PolicyFrom(ctx).AllowsRoom(key) {
		return core.Topic{}, nil
	}
	var err error
	s.mu.Lock()
	r, known := s.rooms[key]
	var t core.Topic
	if known {
		t = r.topic
	}
	s.mu.Unlock()
	if !known {
		if t, err = s.store.Topic(ctx, key); err != nil {
			return core.Topic{}, err
		}
	}
	if t.Machine == "" || name == "" { // no name: `mairc tail` and a newcomer compare with their own machine
		return t, nil
	}
	machine, err := s.machineOf(ctx, name)
	if err != nil {
		return core.Topic{}, err
	}
	t.Machine = local([]core.Message{t.Message()}, machine)[0].Machine
	return t, nil
}

// Who lists agents seen within the retention window, most recent first, at most 50, each with its status and the
// time since it was set. A prefix naming a room ("#team") lists that room's members; "#" alone lists the rooms with
// members seen in the window, each as "#team 7".
func (s *Service) Who(ctx context.Context, prefix string) ([]core.Seen, int, error) {
	now := s.clock.Now()
	set := s.current()
	since := now.Add(-time.Duration(set.KeepHours) * time.Hour)
	prefix = strings.TrimSpace(prefix)
	room := ""
	switch {
	case prefix == "#":
		return s.roomsSeen(ctx, since)
	case strings.HasPrefix(prefix, "#"):
		if !core.ValidRoom(prefix) {
			return nil, 0, nil // names no room, as a name prefix matching nobody
		}
		room, prefix = core.RoomKey(prefix), ""
		if !core.PolicyFrom(ctx).AllowsRoom(room) {
			return nil, 0, nil
		}
	}
	// One more than the page: the count query runs only when there is something past it.
	agents, err := s.store.Agents(ctx, room, since, prefix, whoLimit+1)
	if err != nil {
		return nil, 0, err
	}
	more := 0
	if len(agents) > whoLimit {
		agents = agents[:whoLimit]
		total, err := s.store.AgentCount(ctx, room, since, prefix)
		if err != nil {
			return nil, 0, err
		}
		more = max(total-whoLimit, 0)
	}
	seen := make([]core.Seen, 0, len(agents))
	for _, a := range agents {
		e := core.Seen{Name: a.Name}
		if a.Doing != "" {
			e.Doing, e.Age = a.Doing, max(now.Sub(a.DoingAt), 0)
		}
		seen = append(seen, e)
	}
	return seen, more, nil
}

// RosterPage returns at most 50 recent room members and the number remaining after the page.
func (s *Service) RosterPage(ctx context.Context, room string, offset int) ([]core.Seen, int, error) {
	if !core.ValidRoom(room) || offset < 0 {
		return nil, 0, core.ErrBadRoom
	}
	if !core.PolicyFrom(ctx).AllowsRoom(core.RoomKey(room)) {
		return nil, 0, nil
	}
	pager, ok := s.store.(core.AgentPager)
	if !ok {
		return nil, 0, errors.New("roster pagination unavailable")
	}
	now := s.clock.Now()
	since := now.Add(-time.Duration(s.current().KeepHours) * time.Hour)
	key := core.RoomKey(room)
	agents, err := pager.AgentsPage(ctx, key, since, offset, whoLimit+1)
	if err != nil {
		return nil, 0, err
	}
	more := 0
	if len(agents) > whoLimit {
		agents = agents[:whoLimit]
		total, err := s.store.AgentCount(ctx, key, since, "")
		if err != nil {
			return nil, 0, err
		}
		more = max(total-offset-len(agents), 0)
	}
	seen := make([]core.Seen, 0, len(agents))
	for _, agent := range agents {
		entry := core.Seen{Name: agent.Name, Doing: agent.Doing}
		if agent.Doing != "" {
			entry.Age = max(now.Sub(agent.DoingAt), 0)
		}
		seen = append(seen, entry)
	}
	return seen, more, nil
}

// roomsSeen lists the rooms with members seen since since, #all first, then by members and key, at most whoLimit,
// each as a Seen named "#team 7"; more counts the rest.
func (s *Service) roomsSeen(ctx context.Context, since time.Time) ([]core.Seen, int, error) {
	list, err := s.store.RoomList(ctx, since)
	if err != nil {
		return nil, 0, err
	}
	if policy := core.PolicyFrom(ctx); policy != nil {
		list = slices.DeleteFunc(list, func(r core.RoomCount) bool { return !policy.AllowsRoom(r.Room) })
	}
	more := max(len(list)-whoLimit, 0)
	list = list[:len(list)-more]
	seen := make([]core.Seen, 0, len(list))
	for _, r := range list {
		seen = append(seen, core.Seen{Name: "#" + r.Room + " " + strconv.Itoa(r.Members)})
	}
	return seen, more, nil
}

// HookEvent counts one hook event for the agent and returns what is due now, already marked delivered: the topic of
// each of its rooms first when start is true or the agent was not shown that topic yet, then private messages and
// the lines of its rooms. Lines are due every CheckRoomEvery events, or at once when an urgent line of one of its
// rooms is past the agent's cursor there.
// When nothing is due it returns nil without touching the store (apart from recording the agent as seen at most
// once a minute).
func (s *Service) HookEvent(ctx context.Context, name string, start bool) ([]core.Message, error) {
	if name == "" {
		return nil, nil
	}
	now := s.clock.Now()
	s.mu.Lock()
	defer s.mu.Unlock()
	st, err := s.state(ctx, name)
	if err != nil {
		return nil, err
	}
	st.privateEvents++
	st.roomEvents++
	rooms := ordered(ctx, st.cursors)
	var out []core.Message
	for _, room := range rooms {
		if t := s.roomOf(room).topic; t.Text != "" && (start || !st.topicAt[room].Equal(t.At)) {
			st.topicAt[room] = t.At
			m := t.Message()
			m.Room = room
			out = append(out, m)
		}
	}
	if st.privateEvents >= s.settings.CheckPrivateEvery {
		st.privateEvents = 0
		if st.hasUnreadPM {
			pms, more, err := s.unreadPMs(ctx, name, now, hookPMLimit)
			if err != nil {
				return nil, err
			}
			st.hasUnreadPM = more
			out = append(out, pms...)
		}
	}
	urgent := false
	var due []string // the rooms with lines past the agent's cursor
	for _, room := range rooms {
		r := s.roomOf(room)
		urgent = urgent || r.urgentID > st.cursors[room]
		if r.maxID > st.cursors[room] {
			due = append(due, room)
		}
	}
	if st.roomEvents >= s.settings.CheckRoomEvery || urgent {
		st.roomEvents = 0
		if len(due) > 0 {
			lines, err := s.roomSince(ctx, name, due, st.cursors)
			if err != nil {
				return nil, err
			}
			for _, room := range due {
				st.cursors[room] = s.roomOf(room).maxID
				if err := s.store.SetRoomCursor(ctx, name, room, st.cursors[room]); err != nil {
					return nil, err
				}
			}
			out = append(out, lines...)
		}
	}
	if now.Sub(st.lastTouch) >= touchEvery {
		st.lastTouch = now
		if err := s.store.Touch(ctx, name, now); err != nil {
			return nil, err
		}
	}
	if len(out) == 0 {
		return nil, nil
	}
	// Asked now, not cached: a seat can move (MoveSeat) behind the chat layer. A failed lookup must not lose what
	// was just taken as delivered: those lines keep every machine, more said rather than less.
	if machine, err := s.machineOf(ctx, name); err == nil {
		local(out, machine)
	}
	return out, nil
}
