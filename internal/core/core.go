// Package core is the contract between the packages of microagentIRC: the shared types and the interfaces each
// package implements or consumes. Packages depend on core and on the standard library, never on each other's
// concrete types, so they can be built and tested in parallel against fakes.
//
// Change this file only together with plan.md, and say so in the commit message.
package core

import (
	"context"
	"errors"
	"strings"
	"time"
	"unicode"
)

// Settings are the daemon's settings (plan.md §4). Field names in JSON are the snake_case keys of that table.
type Settings struct {
	MaxPrivateLen     int    `json:"max_private_len"`
	MaxPublicLen      int    `json:"max_public_len"`
	MaxRoomLines      int    `json:"max_room_lines"`
	PrivateEnabled    bool   `json:"private_enabled"`
	PublicEnabled     bool   `json:"public_enabled"`
	PrivateCooldownS  int    `json:"private_cooldown_s"`
	PublicCooldownS   int    `json:"public_cooldown_s"`
	KeepMessages      int    `json:"keep_messages"`
	KeepHours         int    `json:"keep_hours"`
	CheckPrivateEvery int    `json:"check_private_every"`
	CheckRoomEvery    int    `json:"check_room_every"`
	MaxRooms          int    `json:"max_rooms"`
	MaxRoomsPerAgent  int    `json:"max_rooms_per_agent"`
	Listen            string `json:"listen"`
	HookTimeoutMS     int    `json:"hook_timeout_ms"`
	// Hub is the hub's daemon for a spoke that reaches it over HTTPS (https://host[:port]); "" means this machine's
	// own daemon at Listen (plan.md §1, second batch).
	Hub string `json:"hub"`
}

// DefaultSettings returns the defaults of plan.md §4.
func DefaultSettings() Settings {
	return Settings{
		MaxPrivateLen:     512,
		MaxPublicLen:      256,
		MaxRoomLines:      10,
		PrivateEnabled:    true,
		PublicEnabled:     true,
		PrivateCooldownS:  10,
		PublicCooldownS:   60,
		KeepMessages:      1000,
		KeepHours:         24,
		CheckPrivateEvery: 1,
		CheckRoomEvery:    10,
		MaxRooms:          64,
		MaxRoomsPerAgent:  8,
		Listen:            "127.0.0.1:4747",
		HookTimeoutMS:     1000,
	}
}

// Kind says where a message went.
type Kind string

// The two kinds of message, and the kind of the room's topic line.
const (
	// KindRoom is a message to the public room.
	KindRoom Kind = "room"
	// KindPM is a private message to one or more agents.
	KindPM Kind = "pm"
	// KindTopic marks the room's topic as delivered: "topic <setter>: <text>". It is never a stored message.
	KindTopic Kind = "topic"
)

// AllRoom is the key of the room every agent starts in, shown as "#all". A room key is a room's name without its
// "#", in lower case (RoomKey); the store and the chat layer pass keys, tools and lines show "#" + key.
const AllRoom = "all"

// ValidRoom reports whether s is a room name: "#" and then 2 to 24 characters matching
// ^[A-Za-z][A-Za-z0-9_-]{1,23}$, the shape of an agent name. Case is kept but not compared (RoomKey).
func ValidRoom(s string) bool {
	name, ok := strings.CutPrefix(s, "#")
	if !ok || len(name) < 2 || len(name) > 24 || !asciiLetter(name[0]) {
		return false
	}
	for i := 1; i < len(name); i++ {
		if c := name[i]; !asciiLetter(c) && (c < '0' || c > '9') && c != '_' && c != '-' {
			return false
		}
	}
	return true
}

func asciiLetter(c byte) bool { return c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' }

// RoomKey is the form a room is stored and compared in: the name without its leading "#", lowercased ("#Team" is
// "team"). It does not validate; call ValidRoom first.
func RoomKey(s string) string {
	return strings.ToLower(strings.TrimPrefix(s, "#"))
}

// RoomCursor is one room an agent hears, with the id of the newest line of it already delivered to the agent.
type RoomCursor struct {
	Room   string // the room key
	Cursor int64
}

// RoomCount is one room with how many agents in it were seen recently.
type RoomCount struct {
	Room    string // the room key
	Members int
}

// Topic is a room's one line of shared state, set by an agent and shown first to agents that join.
type Topic struct {
	Text    string // "" when the room has no topic
	Setter  string
	Machine string // the setter's machine, as Message.Machine
	At      time.Time
}

// Message returns the topic as a delivered line; its Line() is "topic <setter>: <text>", or with the setter's
// machine "topic <setter>@<machine>: <text>".
func (t Topic) Message() Message {
	return Message{At: t.At, Sender: t.Setter, Machine: t.Machine, Kind: KindTopic, Body: t.Text}
}

// MaxTopicLen is the most characters (Unicode code points) a topic may hold.
const MaxTopicLen = 200

// UrgentMark starts an urgent room line: the hook delivers it to every agent at its next event, whatever
// CheckRoomEvery says. A sender has one urgent line per UrgentEvery; a later one inside that window is sent with
// the leading marks removed, as an ordinary line.
const UrgentMark = "!"

// UrgentEvery is how often one sender may send an urgent room line.
const UrgentEvery = 10 * time.Minute

// Urgent reports whether a room line's body is marked urgent.
func Urgent(body string) bool { return strings.HasPrefix(body, UrgentMark) }

// Message is one stored message. ID grows with time; Body is single-line, trimmed text. A notice from mairc itself
// (for example "pm: 2 older messages dropped") is a Message with ID 0 and no Sender.
type Message struct {
	ID     int64
	At     time.Time
	Sender string
	// Machine is the machine the sender's seat was on when it sent (the host part of a seat "@<machine>/..."), ""
	// when the seat names none. The store fills it; the chat layer clears it for a reader on the same machine, so
	// only a line from another machine carries it.
	Machine string
	Kind    Kind
	// Room is the room key of a room line, a topic or a room notice (AllRoom for #all), "" for a private message
	// or a notice about private messages.
	Room string
	Body string
}

// Line renders a message the way tools and hooks show it: "pm greenfox1: text" or "room reddog7: text", with the
// sender's machine when it is set ("pm owl@spoke1: text"), and a notice as "pm: text". A line, topic or notice of
// a room other than #all names the room after its kind: "room #team bob: text", "topic #team bob: text",
// "room #team: 12 earlier lines skipped". A name cannot contain ':', '@' or '#', so none of them can be mistaken
// for part of a name.
func (m Message) Line() string {
	kind := string(m.Kind)
	if m.Room != "" && m.Room != AllRoom {
		kind += " #" + m.Room
	}
	if m.Sender == "" {
		return kind + ": " + m.Body
	}
	if m.Machine != "" {
		return kind + " " + m.Sender + "@" + m.Machine + ": " + m.Body
	}
	return kind + " " + m.Sender + ": " + m.Body
}

// Notice is a line from mairc itself about the given kind of delivery.
func Notice(kind Kind, body string) Message {
	return Message{Kind: kind, Body: body}
}

// Agent is a named participant.
type Agent struct {
	Name          string
	Seat          string // "" when the name is not bound to a seat
	Machine       string // the host part of Seat ("@<machine>/..."), "" when it names none; derived, not stored
	LastSeen      time.Time
	LastPublicAt  time.Time // zero when it never sent to the room
	LastPrivateAt time.Time // zero when it never sent privately
	Doing         string    // its one-line status, "" when it has none (irc_name doing=...)
	DoingAt       time.Time // when Doing was set; zero when it has none
}

// Seen is one agent as irc_who lists it.
type Seen struct {
	Name  string
	Doing string        // "" when it has no status
	Age   time.Duration // how long ago Doing was set; 0 when it has none
}

// RosterPager returns one bounded page of a room's visible roster in most-recent-first order.
type RosterPager interface {
	RosterPage(ctx context.Context, room string, offset int) ([]Seen, int, error)
}

// AgentPager retrieves a bounded page of agents after an offset in the normal roster order.
type AgentPager interface {
	AgentsPage(ctx context.Context, room string, since time.Time, offset, limit int) ([]Agent, error)
}

// MaxDoingLen is the most characters (Unicode code points) a status may hold.
const MaxDoingLen = 60

// CheckDoing returns the status as stored: trimmed of surrounding whitespace. "" clears it. A control character
// (a newline among them) is ErrDoingInvalid; more than MaxDoingLen characters after trimming is ErrTooLong.
func CheckDoing(doing string) (string, error) {
	doing = strings.TrimSpace(doing)
	n := 0
	for _, r := range doing {
		if unicode.IsControl(r) {
			return "", ErrDoingInvalid
		}
		n++
	}
	if n > MaxDoingLen {
		return "", ErrTooLong
	}
	return doing, nil
}

// The errors an agent can see. Their text is served verbatim (plan.md §6); wrap them with detail using the
// constructors below, and test for them with errors.Is.
var (
	ErrNoName            = errors.New("no name: call irc_name")
	ErrEmpty             = errors.New("empty")
	ErrPMOff             = errors.New("pm off")
	ErrRoomOff           = errors.New("room off")
	ErrTooManyRecipients = errors.New("too many recipients (max 16)")
	ErrNameInvalid       = errors.New("bad name: use letters, 0-9, _ or -, 2-24 chars, letter first")
	ErrNameTaken         = errors.New("name taken")
	ErrDoingInvalid      = errors.New("bad doing")
	ErrCooldown          = errors.New("cooldown")
	ErrTooLong           = errors.New("too long")
	ErrUnknown           = errors.New("unknown")
	// ErrBadRecipients is a send to a room and names together, or to two rooms.
	ErrBadRecipients = errors.New("bad recipients")
	// ErrBadRoom is a room name ValidRoom refuses.
	ErrBadRoom = errors.New("bad room")
	// ErrTooManyRooms refuses a new room past max_rooms; past max_rooms_per_agent it is wrapped with detail,
	// "too many rooms for you (8)".
	ErrTooManyRooms = errors.New("too many rooms")
)

// MaxRecipients is the most agents one private message may name.
const MaxRecipients = 16

// Clock is the time source. Production uses the wall clock; tests use a fake.
type Clock interface {
	Now() time.Time
}

// Store is the database (implemented by internal/store). Every method is safe for concurrent use.
// A method that finds nothing returns a zero value and a nil error unless stated otherwise.
type Store interface {
	// UpsertAgent creates the agent or updates its seat and last-seen time. A new agent hears AllRoom, with cursor
	// 0. It returns ErrNameTaken when the name exists and is bound to a non-empty seat of another place; a seat of
	// the same place (identity.SharedSeat equal, such as a restarted agent's) takes the name over.
	UpsertAgent(ctx context.Context, name, seat string, now time.Time) error
	// Agent returns the agent, or ok=false.
	Agent(ctx context.Context, name string) (a Agent, ok bool, err error)
	// AgentBySeat returns the agent bound to the seat, or ok=false.
	AgentBySeat(ctx context.Context, seat string) (a Agent, ok bool, err error)
	// Agents lists agents seen at or after since whose names start with prefix, ignoring case ("" for all), most
	// recently seen first, at most limit. A non-empty room key lists only that room's members.
	Agents(ctx context.Context, room string, since time.Time, prefix string, limit int) ([]Agent, error)
	// AgentCount counts the agents Agents would list without a limit.
	AgentCount(ctx context.Context, room string, since time.Time, prefix string) (int, error)
	// Touch sets the agent's last-seen time.
	Touch(ctx context.Context, name string, now time.Time) error
	// SetDoing stores the agent's status and when it was set; "" clears it (and its time). An unknown name changes
	// nothing and is not an error.
	SetDoing(ctx context.Context, name, doing string, now time.Time) error
	// Topic returns the room's topic; a zero Topic when it has none. Pruning removes it only with its room (Prune).
	Topic(ctx context.Context, room string) (Topic, error)
	// SetTopic replaces the room's topic; a Topic with empty Text clears it.
	SetTopic(ctx context.Context, room string, t Topic) error

	// Rooms returns the rooms the agent hears with their cursors, AllRoom first, then by key; none for an unknown
	// name.
	Rooms(ctx context.Context, name string) ([]RoomCursor, error)
	// Join adds the room to the agent's rooms with the given cursor; it changes nothing when the agent is in it.
	Join(ctx context.Context, name, room string, cursor int64) error
	// Leave removes the room from the agent's rooms; it changes nothing when the agent is not in it.
	Leave(ctx context.Context, name, room string) error
	// RoomList returns each room with its members seen at or after since, AllRoom first, then by members (most
	// first) and key. A room none of whose members was seen since is not listed.
	RoomList(ctx context.Context, since time.Time) ([]RoomCount, error)
	// RoomCount counts the rooms held: AllRoom and every room with a member or a stored line.
	RoomCount(ctx context.Context) (int, error)

	// InsertRoom stores a line of the room, with the machine of the sender's seat at that moment, and sets the
	// sender's last public send time. Messages read back carry that machine and the room.
	InsertRoom(ctx context.Context, room, sender, body string, now time.Time) (Message, error)
	// InsertPM stores one private message with one delivery row per recipient and sets the sender's last private
	// send time. The sender's machine is stored as with InsertRoom.
	InsertPM(ctx context.Context, sender string, recipients []string, body string, now time.Time) (Message, error)

	// UnreadPMs returns the recipient's oldest limit undelivered private messages (all when limit <= 0), oldest
	// first, and marks those delivered. more is how many stay undelivered after them (0 when fewer than limit were
	// returned). dropped is how many older unread ones Prune deleted since the last delivery (the per-recipient
	// ceiling); it goes back to 0 in the same transaction.
	UnreadPMs(ctx context.Context, recipient string, now time.Time, limit int) (
		msgs []Message, more, dropped int, err error)
	// HasUnreadPM reports whether the recipient has an undelivered private message.
	HasUnreadPM(ctx context.Context, recipient string) (bool, error)
	// RoomTail returns the room's limit lines before its newest skip (skip <= 0: the newest limit), oldest first.
	RoomTail(ctx context.Context, room string, limit, skip int) ([]Message, error)
	// RoomSince returns the room's newest limit lines with id > after that were not sent by exclude, oldest first.
	RoomSince(ctx context.Context, room string, after int64, exclude string, limit int) ([]Message, error)
	// RoomCountSince counts the room's stored lines with id > after that were not sent by exclude.
	RoomCountSince(ctx context.Context, room string, after int64, exclude string) (int, error)
	// RoomBetween returns at most limit of the room's lines with after < id < before that were not sent by
	// exclude, newest first: the lines a hook skipped, scanned for mentions of the reader.
	RoomBetween(ctx context.Context, room string, after, before int64, exclude string, limit int) ([]Message, error)
	// SetRoomCursor records the newest line of the room delivered to the agent by a hook; it changes nothing when
	// the agent is not in the room.
	SetRoomCursor(ctx context.Context, name, room string, id int64) error
	// MaxRoomID returns the id of the room's newest line, or 0.
	MaxRoomID(ctx context.Context, room string) (int64, error)

	// MessagesAfter returns messages with id > after, oldest first, at most limit: for KindPM the private messages
	// to name, for KindRoom the lines of name's rooms not sent by name, or with name "" (mairc tail) every room's
	// lines. It marks nothing delivered (MCP Events, plan.md §1).
	MessagesAfter(ctx context.Context, kind Kind, name string, after int64, limit int) ([]Message, error)
	// EventWindow reads retained ids in (after, through], oldest first, without marking delivery. Only messages
	// of kind visible to name have content. All others contain just their ID so filtering can detect gaps.
	EventWindow(ctx context.Context, kind Kind, name string, after, through int64) ([]Message, error)
	// MessageIDs returns the id of the oldest message kept (0 when none is) and of the newest ever stored (0 when
	// none ever was).
	MessageIDs(ctx context.Context) (oldest, newest int64, err error)

	// PrivateSince returns, for each recipient the sender has sent a private message to at or after since, the
	// time of the latest one. The private cooldown is per recipient (bead mairc-nan), and this is what it reads.
	PrivateSince(ctx context.Context, sender string, since time.Time) (map[string]time.Time, error)

	// Prune deletes messages older than keepHours, read or not; a recipient's oldest unread private messages
	// beyond a fixed ceiling, counted for UnreadPMs' dropped; and all but the newest keepMessages of each room's
	// lines, and of the private messages no recipient is still waiting for, counted apart, so a busy room cannot
	// push another's lines out. A room other than AllRoom left with no member and no line loses its topic. It
	// deletes delivery rows with their messages and returns how many messages it deleted.
	Prune(ctx context.Context, now time.Time, keepHours, keepMessages int) (int, error)
	Close() error
}

// Bindings is what the daemon remembers across restarts about who a hook runs for (implemented by
// internal/store): which name each agent CLI session resolved to, and the move of a remembered name from an
// old-form seat to its host-qualified form. It is separate from Store so that packages which fake Store are not
// touched. Every method is safe for concurrent use.
type Bindings interface {
	// BindHookSession records that the hook session belongs to the name, replacing any earlier name, and sets its
	// last-used time.
	BindHookSession(ctx context.Context, session, name string, now time.Time) error
	// HookSessions returns every stored binding, session to name.
	HookSessions(ctx context.Context) (map[string]string, error)
	// PruneHookSessions deletes bindings last used before the given time and returns how many it deleted.
	PruneHookSessions(ctx context.Context, before time.Time) (int, error)
	// PruneAgents forgets the agents last seen before the given time that have no unread private message and whose
	// names are not in keep (compared without case), with their bindings, so their names can be taken again. It
	// returns how many agents it deleted.
	PruneAgents(ctx context.Context, before time.Time, keep []string) (int, error)
	// MoveSeat rebinds the name from one seat to another. It changes nothing unless the name is bound to from.
	MoveSeat(ctx context.Context, name, from, to string) error
	// SeatOf returns the seat the name is bound to, or "" when the name is unknown or has no seat. The daemon uses
	// it to check that a hook asking with a machine's token is asking for a name on that machine.
	SeatOf(ctx context.Context, name string) (string, error)
	// ReleaseName unbinds the name (compared without case) from its seat and drops its hook-session bindings, so
	// the next irc_name from any place takes it (`mairc release`). The agent's unread messages and cursors stay
	// with the name. ErrUnknown: no agent has the name.
	ReleaseName(ctx context.Context, name string) error
}

// EventFilter narrows a reader's visible events by all supplied conditions.
// Sender and Room are lowercase keys. Empty keys and nil flags impose no condition.
type EventFilter struct {
	Kind        string
	Correlation string
	Sender      string
	Room        string
	Mention     *bool // the body names the reader as a whole word, as for hook delivery
	Urgent      *bool // the stored room line begins with UrgentMark
}

// Feed reads an agent's messages by id for MCP Events, without marking anything read: what irc_read and the hook
// deliver does not change (implemented by internal/chat).
type Feed interface {
	// After returns name's messages of kind after the cursor, oldest first, at most limit, none older than maxAge
	// (0: any age). An empty cursor means now: no messages. truncated is true when messages after the cursor were
	// already removed, or when the cursor is not one the feed issued (it then starts from now). cursor is the one to
	// ask with next: the id of the newest message considered, in decimal. An empty name with KindRoom reads every
	// room line, whoever sent it (`mairc tail`), each with its sender's machine; for a name, Machine is cleared on
	// lines from the reader's own machine.
	After(ctx context.Context, name string, kind Kind, after string, maxAge time.Duration, limit int) (
		msgs []Message, truncated bool, cursor string, err error)
	// FilteredAfter applies filter to a bounded window of IDs for a named reader, with After's cursor rules.
	// A gap anywhere in the scanned IDs sets truncated. More IDs can remain even after an empty page.
	FilteredAfter(ctx context.Context, name string, kind Kind, after string, maxAge time.Duration, limit int, filter EventFilter) (
		msgs []Message, truncated bool, cursor string, more bool, err error)
}

// Chat is the rule layer (implemented by internal/chat) that tools, the hook endpoint and the daemon call.
// Methods taking a name return ErrNoName when it is empty. Messages returned to an agent carry the sender's
// Machine only when it differs from the agent's own.
type Chat interface {
	// SetName binds a name to the seat. An empty want generates one. It returns the name in force and the rooms
	// the agent hears ("#all" first, then by name). rooms nil leaves them as they are; otherwise the list ("#a",
	// "#b") replaces them, and an empty list leaves every room but #all. A room joined starts at its newest line.
	// It fails with ErrBadRoom, ErrTooManyRooms (with detail past max_rooms_per_agent) before binding anything.
	SetName(ctx context.Context, want, seat string, rooms []string) (name string, in []string, err error)
	// NameForSeat returns the name remembered for the seat, or "".
	NameForSeat(ctx context.Context, seat string) (string, error)
	// Send posts to #all when to is empty, to the room when to is exactly one room ("#team"), otherwise privately
	// to every name in to. A room and names together, or two rooms, are ErrBadRecipients; a bad room name is
	// ErrBadRoom. Sending to a room joins it first, from its newest line, and makes it when it is new: past
	// max_rooms that is ErrTooManyRooms, past max_rooms_per_agent ErrTooManyRooms with detail. A room text marked
	// urgent (Urgent) inside the sender's UrgentEvery window, counted across rooms, is sent without its marks, and
	// demoted is true.
	Send(ctx context.Context, from string, to []string, text string) (demoted bool, err error)
	// Read returns the topics of the agent's rooms (#all first), its unread private messages (now read), and the n
	// lines before the newest skip across its rooms, oldest first; n <= 0 means the configured maximum, skip <= 0
	// the newest lines. Only a read with skip <= 0 moves the room cursors, each to its room's newest line.
	Read(ctx context.Context, name string, n, skip int) ([]Message, error)
	// SetDoing sets the agent's one-line status, checked with CheckDoing; "" clears it. It returns the status
	// stored, or ErrDoingInvalid or ErrTooLong.
	SetDoing(ctx context.Context, name, doing string) (string, error)
	// SetTopic makes text the topic of room ("#team", or "" for #all) and posts it as a line of that room from the
	// agent, under the same rules and cooldown as Send. An empty text clears the topic and posts nothing. It
	// returns the topic stored, or the errors Send gives, or ErrTooLong past MaxTopicLen.
	SetTopic(ctx context.Context, from, room, text string) (string, error)
	// Topic returns the topic of room ("#team", or "" for #all) as name sees it (Machine cleared when the setter
	// is on name's machine, kept for no name); a zero Topic when it has none or the room name is bad.
	Topic(ctx context.Context, name, room string) (Topic, error)
	// Who lists agents seen within the retention window whose names start with prefix, ignoring case ("" for all),
	// most recent first, at most 50, each with its status; more is how many others match. A prefix naming a room
	// ("#team") lists its members the same way; "#" alone lists the rooms with recent members, #all first, each
	// as a Seen whose Name is the room and its count ("#team 7"). A room prefix that names no room lists nobody.
	Who(ctx context.Context, prefix string) (seen []Seen, more int, err error)
	// HookEvent counts one hook event for the agent and returns what is due for delivery now, already marked
	// delivered: the newest lines of all its rooms together, at most max_room_lines, after one skip notice per
	// room that had more; an urgent line is due at the agent's next event. The topic of each of its rooms comes
	// first (#all first) when start is true (the agent's session is starting) or when it changed since the agent
	// was last shown it. It returns nil when nothing is due; that path must not touch the database.
	HookEvent(ctx context.Context, name string, start bool) ([]Message, error)
	// Reload replaces the settings in force.
	Reload(s Settings)
}

// Session is what the daemon knows about one caller of a tool.
type Session struct {
	// SendScope is a non-secret server-side namespace. Empty means no persistent session.
	SendScope string
	// Envelope exists only during an explicitly structured send.
	Envelope *Envelope
	Name     string // "" until the agent has a name
	Seat     string
	// Acting is true for a code-mode client that acts as the agent whose process started it (X-Mairc-Pids,
	// docs/protocol.md): it has that agent's name and may not change it.
	Acting bool
	// HeldByOther reports whether another live session has the name (compared without case); irc_name then
	// refuses it with ErrNameTaken. nil means no session is known to hold it. The daemon sets it; it is safe to
	// call from the tool call that received the session.
	HeldByOther func(name string) bool
	// Limit is what this session may send, from the mode of the machine token it came with. The daemon sets it on
	// every request, so a changed mode counts from the next one; the zero value limits nothing.
	Limit SendLimit
}

// SendLimit combines the token's send restrictions with optional machine policy.
// Policy can also restrict room reads. The zero value limits nothing.
type SendLimit struct {
	// Policy further restricts a machine's authority. Nil keeps the existing token mode.
	Policy *MachinePolicy
	// ReadOnly refuses every send, to the room and private.
	ReadOnly bool
	// To, when not empty, lets private messages go to these names only (compared without case) and refuses the
	// room, the topic included.
	To []string
}

// ToolResult is the outcome of one tool call: the text served and whether it is an error.
type ToolResult struct {
	Text    string
	IsError bool
	// Structured contains only fields the tool deliberately exposes to modern clients.
	Structured map[string]any
}

// Tool is one MCP tool (implemented by internal/tools, served by internal/mcp).
type Tool struct {
	Name        string
	Description string
	// InputSchema is the tool's JSON Schema as compact JSON.
	InputSchema string
	// Call runs the tool. args is the raw JSON object of arguments. It may change s.Name (irc_name does).
	Call func(ctx context.Context, s *Session, args []byte) ToolResult
}
