// Package chat is the rule layer of microagentIRC: naming, sending, reading and hook delivery (core.Chat) on top of
// a core.Store.
package chat

import (
	"context"
	"errors"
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
	roomCursor    int64
	lastTouch     time.Time
	topicAt       time.Time // the At of the topic a hook last showed it; zero when none was
}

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
	store core.Store
	clock core.Clock
	rnd   func(n int) int

	mu        sync.Mutex
	settings  core.Settings
	agents    map[string]*agentState // by names.Key
	maxRoomID int64
	topic     core.Topic // the room's topic as stored; this service is the database's only writer
	// urgentID is the newest urgent room line's id and urgentAt when each sender (by names.Key) last sent one. A
	// restart forgets both: an urgent line waits for the usual room check, and the window starts again.
	urgentID int64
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
		urgentAt: make(map[string]time.Time),
	}
	// A failed read leaves 0: the next room send raises it again.
	if id, err := store.MaxRoomID(ctx, core.AllRoom); err == nil {
		s.maxRoomID = id
	}
	// A failed read leaves no topic until one is set.
	if t, err := store.Topic(ctx, core.AllRoom); err == nil {
		s.topic = t
	}
	return s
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

// SetName binds a name to the seat. An empty want keeps the seat's name or generates a free one. Names keep their
// case and are unique without it: an all-lowercase want keeps the spelling already stored for that name, and a want
// with a capital letter replaces it.
func (s *Service) SetName(ctx context.Context, want, seat string) (string, error) {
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

// Send posts to the room when to is empty, otherwise privately to every name in to. A room text marked urgent is
// urgent once per sender per core.UrgentEvery; inside that window it is sent unmarked and demoted is true.
func (s *Service) Send(ctx context.Context, from string, to []string, text string) (demoted bool, err error) {
	if from == "" {
		return false, core.ErrNoName
	}
	body := clean(text)
	if body == "" {
		return false, core.ErrEmpty
	}
	set := s.current()
	room := len(to) == 0
	if room && !set.PublicEnabled {
		return false, core.ErrRoomOff
	}
	if !room && !set.PrivateEnabled {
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
	if err := s.checkCooldown(ctx, from, recipients, set, now); err != nil {
		return false, err
	}
	if room && core.Urgent(body) {
		if demoted = !s.takeUrgent(from, now); demoted {
			if body = unmark(body); body == "" {
				return false, core.ErrEmpty
			}
		}
	}
	var msg core.Message
	if room {
		msg, err = s.store.InsertRoom(ctx, core.AllRoom, from, body, now)
	} else {
		msg, err = s.store.InsertPM(ctx, from, recipients, body, now)
	}
	if err != nil {
		return false, err
	}
	// Pruning is housekeeping (the daemon also prunes every minute): a failure must not report a stored message as
	// failed (a retry would duplicate it) nor skip the hook state below.
	_, _ = s.store.Prune(ctx, now, set.KeepHours, set.KeepMessages)
	s.mu.Lock()
	if room {
		if msg.ID > s.maxRoomID {
			s.maxRoomID = msg.ID
		}
		if core.Urgent(body) && msg.ID > s.urgentID {
			s.urgentID = msg.ID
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
//   - the room (no recipients): one message per PublicCooldownS per sender;
//   - private: one message per PrivateCooldownS per sender AND recipient. Writing to one agent does not stop the
//     sender from writing to another. A message to several recipients is refused when any of them is still on
//     cooldown, because a message goes to all of its recipients or to none. The refusal names the recipient with
//     the longest time left (on a tie the alphabetically first), so the sender can drop that one and send to the
//     rest: "cooldown 25s: dave".
func (s *Service) checkCooldown(ctx context.Context, from string, recipients []string, set core.Settings, now time.Time) error {
	room := len(recipients) == 0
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

// Read returns the agent's unread private messages (now read), then the last n room lines.
func (s *Service) Read(ctx context.Context, name string, n, skip int) ([]core.Message, error) {
	if name == "" {
		return nil, core.ErrNoName
	}
	set := s.current()
	if n <= 0 || n > set.MaxRoomLines {
		n = set.MaxRoomLines
	}
	now := s.clock.Now()
	machine, err := s.machineOf(ctx, name) // before any message is marked read
	if err != nil {
		return nil, err
	}
	// Clear the unread flag BEFORE taking the messages: a private message sent while the read runs sets it again, so
	// the next hook delivers it. Clearing it afterwards would lose that message for the hook (a spurious true only
	// costs one empty UnreadPMs).
	s.mu.Lock()
	if st := s.agents[names.Key(name)]; st != nil {
		st.hasUnreadPM = false
	}
	s.mu.Unlock()
	pms, _, err := s.unreadPMs(ctx, name, now, 0)
	if err != nil {
		return nil, err
	}
	tail, err := s.store.RoomTail(ctx, core.AllRoom, n, skip)
	if err != nil {
		return nil, err
	}
	if skip > 0 {
		return local(append(pms, tail...), machine), nil // paging back through history leaves the room cursor alone
	}
	s.mu.Lock()
	cursor := s.maxRoomID
	if len(tail) > 0 && tail[len(tail)-1].ID > cursor {
		cursor = tail[len(tail)-1].ID
		s.maxRoomID = cursor
	}
	if st := s.agents[names.Key(name)]; st != nil {
		st.roomCursor = cursor
	}
	s.mu.Unlock()
	if err := s.store.SetRoomCursor(ctx, name, core.AllRoom, cursor); err != nil {
		return nil, err
	}
	return local(append(pms, tail...), machine), nil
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

// roomSince reads the newest max_room_lines room lines after cursor that name did not send. It asks for one line
// more, so a delivery the limit did not cut costs one query; when it did, the lines are counted and the notice
// "room: N earlier lines skipped" comes first.
func (s *Service) roomSince(ctx context.Context, name string, cursor int64) ([]core.Message, error) {
	limit := s.settings.MaxRoomLines
	lines, err := s.store.RoomSince(ctx, core.AllRoom, cursor, name, limit+1)
	if err != nil || len(lines) <= limit {
		return lines, err
	}
	lines = lines[1:]
	total, err := s.store.RoomCountSince(ctx, core.AllRoom, cursor, name)
	if err != nil {
		return nil, err
	}
	skipped := total - len(lines)
	if skipped <= 0 {
		return lines, nil
	}
	// The lines addressed to the reader, and urgent lines, are the ones it must not miss: of the skipped lines (the
	// newest mentionScan of them), the newest limit that name the reader or are urgent are delivered too.
	older, err := s.store.RoomBetween(ctx, core.AllRoom, cursor, lines[0].ID, name, mentionScan)
	if err != nil {
		return nil, err
	}
	var named []core.Message
	for _, m := range older {
		if len(named) == limit {
			break
		}
		if mentions(m.Body, name) || core.Urgent(m.Body) {
			named = append(named, m)
		}
	}
	slices.Reverse(named)
	skipped -= len(named)
	out := make([]core.Message, 0, 1+len(named)+len(lines))
	if skipped > 0 {
		out = append(out, core.Notice(core.KindRoom, count(skipped, "earlier line", "earlier lines")+" skipped"))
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
	out := make([]core.Message, 0, min(limit, 16))
	exhausted := false
	for len(out) < limit {
		n := limit - len(out)
		page, err := s.store.MessagesAfter(ctx, kind, name, cursor, n)
		if err != nil {
			return nil, false, "", err
		}
		for _, m := range page {
			cursor = m.ID
			if cutoff.IsZero() || !m.At.Before(cutoff) {
				out = append(out, m)
			}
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

// SetTopic makes text (control characters turned into spaces, trimmed) the room's topic and posts it as a room
// line through Send, so the room's switch, length limit and cooldown apply; past core.MaxTopicLen it is
// ErrTooLong. An empty text clears the topic after the same switch and cooldown checks and posts nothing.
func (s *Service) SetTopic(ctx context.Context, from, text string) (string, error) {
	if from == "" {
		return "", core.ErrNoName
	}
	body := clean(text)
	if n := utf8.RuneCountInString(body); n > core.MaxTopicLen {
		return "", &detailError{core.ErrTooLong, "too long " + strconv.Itoa(n) + "/" + strconv.Itoa(core.MaxTopicLen)}
	}
	now := s.clock.Now()
	if body != "" {
		demoted, err := s.Send(ctx, from, nil, body)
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
		if err := s.checkCooldown(ctx, from, nil, set, now); err != nil {
			return "", err
		}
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
	defer s.mu.Unlock()
	if err := s.store.SetTopic(ctx, core.AllRoom, t); err != nil {
		return "", err
	}
	s.topic = t
	// The setter knows its own topic. Its state is loaded now if no hook has run for it yet, as HookEvent would.
	key := names.Key(from)
	if s.agents[key] == nil {
		if st, err := s.load(ctx, from); err == nil {
			s.agents[key] = st
		}
	}
	if st := s.agents[key]; st != nil {
		st.topicAt = t.At
	}
	return body, nil
}

// Topic returns the room's topic as name sees it, without the setter's machine when that is name's own (with it,
// as stored, for no name); a zero Topic when it has none.
func (s *Service) Topic(ctx context.Context, name string) (core.Topic, error) {
	s.mu.Lock()
	t := s.topic
	s.mu.Unlock()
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
// time since it was set.
func (s *Service) Who(ctx context.Context, prefix string) ([]core.Seen, int, error) {
	now := s.clock.Now()
	set := s.current()
	since := now.Add(-time.Duration(set.KeepHours) * time.Hour)
	prefix = strings.TrimSpace(prefix)
	// One more than the page: the count query runs only when there is something past it.
	agents, err := s.store.Agents(ctx, "", since, prefix, whoLimit+1)
	if err != nil {
		return nil, 0, err
	}
	more := 0
	if len(agents) > whoLimit {
		agents = agents[:whoLimit]
		total, err := s.store.AgentCount(ctx, "", since, prefix)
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

// HookEvent counts one hook event for the agent and returns what is due now, already marked delivered: the room's
// topic first when start is true or the agent was not shown this topic yet, then private messages and room lines.
// Room lines are due every CheckRoomEvery events, or at once when an urgent line is past the agent's cursor.
// When nothing is due it returns nil without touching the store (apart from recording the agent as seen at most
// once a minute).
func (s *Service) HookEvent(ctx context.Context, name string, start bool) ([]core.Message, error) {
	if name == "" {
		return nil, nil
	}
	now := s.clock.Now()
	s.mu.Lock()
	defer s.mu.Unlock()
	key := names.Key(name)
	st := s.agents[key]
	if st == nil {
		var err error
		if st, err = s.load(ctx, name); err != nil {
			return nil, err
		}
		s.agents[key] = st
	}
	st.privateEvents++
	st.roomEvents++
	var out []core.Message
	if s.topic.Text != "" && (start || !st.topicAt.Equal(s.topic.At)) {
		st.topicAt = s.topic.At
		out = append(out, s.topic.Message())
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
	if st.roomEvents >= s.settings.CheckRoomEvery || s.urgentID > st.roomCursor {
		st.roomEvents = 0
		if s.maxRoomID > st.roomCursor {
			lines, err := s.roomSince(ctx, name, st.roomCursor)
			if err != nil {
				return nil, err
			}
			st.roomCursor = s.maxRoomID
			if err := s.store.SetRoomCursor(ctx, name, core.AllRoom, st.roomCursor); err != nil {
				return nil, err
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

// load reads an agent's hot-path state from the store the first time it is seen.
func (s *Service) load(ctx context.Context, name string) (*agentState, error) {
	unread, err := s.store.HasUnreadPM(ctx, name)
	if err != nil {
		return nil, err
	}
	rooms, err := s.store.Rooms(ctx, name)
	if err != nil {
		return nil, err
	}
	st := &agentState{hasUnreadPM: unread}
	for _, r := range rooms {
		if r.Room == core.AllRoom {
			st.roomCursor = r.Cursor
		}
	}
	return st, nil
}
