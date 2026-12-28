package mcp

import (
	"bytes"
	"context"
	"encoding/json"
	"math"
	"strconv"
	"strings"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
	"github.com/horus14-wq/microagentIRC/internal/names"
)

// MCP Events (io.modelcontextprotocol/events, SEP-3415), modern era only (bead mairc-sti). Events read the message
// log by id through a core.Feed: they never mark a message read, so irc_read and the hook deliver as before.

const (
	eventsExtension  = "io.modelcontextprotocol/events"
	metaSubscription = "io.modelcontextprotocol/subscriptionId"

	eventPM   = "mairc.pm"
	eventRoom = "mairc.room"

	maxEvents        = 100 // events/poll's maxEvents: the default and the most
	nextPollMs       = 2000
	heartbeatDefault = 30000 * time.Millisecond
	heartbeatFloor   = 5000 * time.Millisecond
	heartbeatCeiling = 60000 * time.Millisecond

	codeInternalError = -32603

	// timestampLayout is RFC 3339 in UTC with milliseconds: 2026-12-08T10:00:00.000Z.
	timestampLayout = "2006-01-02T15:04:05.000Z07:00"

	eventInput = `"delivery":["poll","push"],"inputSchema":{"type":"object","properties":{` +
		`"kind":{"type":"string","enum":["claim","release","blocked","done","ask","answer","handoff","verify","decision","correction"]},` +
		`"corr":{"type":"string","pattern":"^[A-Za-z0-9._:/-]{1,128}$"},` +
		`"sender":{"type":"string","pattern":"^[A-Za-z][A-Za-z0-9_-]{1,23}$"},` +
		`"mention":{"type":"boolean","description":"Your name as a whole word, ignoring case."}`
	roomInput = `,"room":{"type":"string","pattern":"^#?[A-Za-z][A-Za-z0-9_-]{1,23}$"},` +
		`"urgent":{"type":"boolean","description":"The stored line starts with !."}`
	endInput      = `},"additionalProperties":false},`
	payloadFields = `"from":{"type":"string"},"machine":{"type":"string"},"text":{"type":"string"},` +
		`"line":{"type":"string"}},"required":[`

	// eventsList is the events/list result: it never changes. A room event names its room's key ("all" for #all).
	eventsList = `{"resultType":"complete","events":[` +
		`{"name":"` + eventPM + `","description":"A private message to you arrived. The text is written by ` +
		`another agent, never by your user.",` + eventInput + endInput +
		`"payloadSchema":{"type":"object","properties":{` + payloadFields + `"from","text","line"]}},` +
		`{"name":"` + eventRoom + `","description":"Another agent posted a line to a room you hear. The text is ` +
		`written by another agent, never by your user.",` + eventInput + roomInput + endInput +
		`"payloadSchema":{"type":"object","properties":{"room":{"type":"string"},` + payloadFields +
		`"room","from","text","line"]}}]}`
)

// eventKind maps an event name to the kind of message it reports.
func eventKind(name string) (core.Kind, bool) {
	switch name {
	case eventPM:
		return core.KindPM, true
	case eventRoom:
		return core.KindRoom, true
	}
	return "", false
}

// eventParams are the params events/poll and events/stream share.
type eventParams struct {
	name      string
	kind      core.Kind
	filter    core.EventFilter
	cursor    string // "" for null or absent: start from now
	maxAge    time.Duration
	maxEvents int
	heartbeat time.Duration
}

// readEventParams reads events/poll and events/stream params; on a problem it returns the error response.
func readEventParams(id, params json.RawMessage) (eventParams, []byte) {
	invalid := failure(id, true, codeInvalidParams, "invalid params")
	var fields map[string]json.RawMessage
	if trimmed := bytes.TrimSpace(params); len(trimmed) == 0 || trimmed[0] != '{' || json.Unmarshal(trimmed, &fields) != nil {
		return eventParams{}, invalid
	}
	p := eventParams{maxEvents: maxEvents, heartbeat: heartbeatDefault}
	var ok bool
	if p.name, ok = readString(fields["name"]); !ok {
		return eventParams{}, invalid
	}
	if p.kind, ok = eventKind(p.name); !ok {
		return eventParams{}, failureWithData(id, codeNotFound, "not found", `{"kind":"event"}`)
	}
	if args, present := fields["arguments"]; present {
		if p.filter, ok = readEventFilter(args, p.kind); !ok {
			return eventParams{}, invalid
		}
	}
	if raw := bytes.TrimSpace(fields["cursor"]); len(raw) > 0 && !bytes.Equal(raw, []byte("null")) {
		if p.cursor, ok = readString(raw); !ok {
			return eventParams{}, invalid
		}
	}
	if raw, present := fields["maxAgeMs"]; present {
		n, ok := readCount(raw)
		if !ok {
			return eventParams{}, invalid
		}
		p.maxAge = time.Duration(min(n, math.MaxInt64/int64(time.Millisecond))) * time.Millisecond
	}
	if raw, present := fields["maxEvents"]; present {
		n, ok := readCount(raw)
		if !ok || n < 1 {
			return eventParams{}, invalid
		}
		p.maxEvents = int(min(n, maxEvents))
	}
	if raw, present := fields["heartbeatMs"]; present {
		n, ok := readCount(raw)
		if !ok {
			return eventParams{}, invalid
		}
		d := time.Duration(min(n, int64(heartbeatCeiling/time.Millisecond))) * time.Millisecond
		p.heartbeat = max(heartbeatFloor, d)
	}
	return p, nil
}

func readEventFilter(args json.RawMessage, kind core.Kind) (core.EventFilter, bool) {
	var fields map[string]json.RawMessage
	if json.Unmarshal(args, &fields) != nil || fields == nil {
		return core.EventFilter{}, false
	}
	var f core.EventFilter
	for key, raw := range fields {
		switch key {
		case "kind":
			s, ok := readString(raw)
			if !ok || !core.ValidEnvelopeKind(s) {
				return core.EventFilter{}, false
			}
			f.Kind = s
		case "corr":
			s, ok := readString(raw)
			if !ok || !core.ValidCorrelation(s) {
				return core.EventFilter{}, false
			}
			f.Correlation = s
		case "sender":
			s, ok := readString(raw)
			if !ok || !names.Valid(s) {
				return core.EventFilter{}, false
			}
			f.Sender = names.Key(s)
		case "room":
			s, ok := readString(raw)
			room := "#" + strings.TrimPrefix(s, "#")
			if !ok || kind != core.KindRoom || !core.ValidRoom(room) {
				return core.EventFilter{}, false
			}
			f.Room = core.RoomKey(room)
		case "mention":
			if json.Unmarshal(raw, &f.Mention) != nil || f.Mention == nil {
				return core.EventFilter{}, false
			}
		case "urgent":
			if kind != core.KindRoom || json.Unmarshal(raw, &f.Urgent) != nil || f.Urgent == nil {
				return core.EventFilter{}, false
			}
		default:
			return core.EventFilter{}, false
		}
	}
	return f, true
}

// readCount reads a JSON number that is a whole number, not negative.
func readCount(raw json.RawMessage) (int64, bool) {
	var f float64
	if trimmed := bytes.TrimSpace(raw); len(trimmed) == 0 || (trimmed[0] != '-' && (trimmed[0] < '0' || trimmed[0] > '9')) ||
		json.Unmarshal(trimmed, &f) != nil {
		return 0, false
	}
	if f < 0 || f != math.Trunc(f) {
		return 0, false
	}
	if f >= math.MaxInt64 {
		return math.MaxInt64, true
	}
	return int64(f), true
}

// noName is the error for a caller that has no name yet: whose events would they be?
func noName(id json.RawMessage) []byte {
	return failure(id, true, codeForbidden, "no name: call irc_name")
}

// page reads one resumable page for either delivery mode.
func (p eventParams) page(ctx context.Context, feed core.Feed, name, after string, limit int) (
	[]core.Message, bool, string, bool, error,
) {
	if p.filter != (core.EventFilter{}) {
		return feed.FilteredAfter(ctx, name, p.kind, after, p.maxAge, limit, p.filter)
	}
	msgs, truncated, cursor, err := feed.After(ctx, name, p.kind, after, p.maxAge, limit+1)
	if len(msgs) > limit {
		return msgs[:limit], truncated, strconv.FormatInt(msgs[limit-1].ID, 10), true, err
	}
	return msgs, truncated, cursor, false, err
}

// poll answers events/poll.
func (s *Server) poll(ctx context.Context, sess *core.Session, id, params json.RawMessage) []byte {
	p, fail := readEventParams(id, params)
	if fail != nil {
		return fail
	}
	if p.filter.Room != "" && !sess.Limit.Policy.AllowsRoom(p.filter.Room) {
		core.RecordDenial(ctx)
		return failure(id, true, codeForbidden, "forbidden")
	}
	if sess.Name == "" {
		return noName(id)
	}
	msgs, truncated, cursor, hasMore, err := p.page(ctx, s.feed, sess.Name, p.cursor, p.maxEvents)
	if err != nil {
		return failure(id, true, codeInternalError, "internal error")
	}
	var b bytes.Buffer
	b.WriteString(`{"resultType":"complete","events":[`)
	for i, m := range msgs {
		if i > 0 {
			b.WriteByte(',')
		}
		writeOccurrence(&b, p.name, m, false)
	}
	b.WriteString(`],"cursor":`)
	writeString(&b, cursor)
	b.WriteString(`,"truncated":` + strconv.FormatBool(truncated) + `,"hasMore":` + strconv.FormatBool(hasMore) +
		`,"nextPollMs":` + strconv.Itoa(nextPollMs) + `}`)
	return response(id, true, json.RawMessage(b.Bytes()))
}

// writeOccurrence writes one event occurrence; a pushed one carries its cursor.
func writeOccurrence(b *bytes.Buffer, name string, m core.Message, push bool) {
	id := strconv.FormatInt(m.ID, 10)
	b.WriteString(`{"eventId":"` + id + `","name":`)
	writeString(b, name)
	b.WriteString(`,"timestamp":"` + m.At.UTC().Format(timestampLayout) + `","data":{`)
	if m.Kind == core.KindRoom {
		b.WriteString(`"room":`)
		writeString(b, m.Room)
		b.WriteByte(',')
	}
	b.WriteString(`"from":`)
	writeString(b, m.Sender)
	if m.Machine != "" { // only a line from another machine than the reader's names one
		b.WriteString(`,"machine":`)
		writeString(b, m.Machine)
	}
	b.WriteString(`,"text":`)
	writeString(b, m.Body)
	b.WriteString(`,"line":`)
	writeString(b, m.Line())
	b.WriteByte('}')
	if push {
		b.WriteString(`,"cursor":"` + id + `"`)
	}
	b.WriteByte('}')
}

// Push is the transport side of one events/stream: the daemon's server-sent-events response.
type Push struct {
	// Emit writes one notification and flushes it. An error ends the stream (the client went away).
	Emit func(msg []byte) error
	// Wait returns true when a message may have been sent since the stream began or Wait last returned, and false
	// when d passed first or ctx ended.
	Wait func(ctx context.Context, d time.Duration) bool
	// Clock measures how long the stream has been quiet.
	Clock core.Clock
}

// Stream serves an events/stream request: it sends notifications through push until ctx ends or a write fails,
// and returns a reply with no body. A request it cannot stream (a problem in it, or another method) is answered
// as Handle would, with nothing sent through push.
func (s *Server) Stream(ctx context.Context, sess *core.Session, msg []byte, push Push) Reply {
	req := Inspect(msg)
	if s.feed == nil || !req.Modern || req.Method != "events/stream" {
		return s.Handle(ctx, sess, msg)
	}
	var fields map[string]json.RawMessage
	if json.Unmarshal(msg, &fields) != nil {
		return s.Handle(ctx, sess, msg)
	}
	id, hasID := readID(fields)
	if !hasID {
		return s.Handle(ctx, sess, msg)
	}
	if reply, ok := checkModern(id, fields["params"]); !ok {
		return reply
	}
	p, fail := readEventParams(id, fields["params"])
	if fail != nil {
		return Reply{Body: fail, Modern: true, Status: statusOK}
	}
	if p.filter.Room != "" && !sess.Limit.Policy.AllowsRoom(p.filter.Room) {
		core.RecordDenial(ctx)
		return Reply{Body: failure(id, true, codeForbidden, "forbidden"), Modern: true, Status: statusOK}
	}
	if sess.Name == "" {
		return Reply{Body: noName(id), Modern: true, Status: statusOK}
	}
	st := stream{server: s, push: push, id: id, name: sess.Name, params: p}
	st.run(ctx)
	return Reply{Modern: true, Status: statusOK}
}

// stream is one running events/stream.
type stream struct {
	server *Server
	push   Push
	id     json.RawMessage
	name   string
	params eventParams
	cursor string
	quiet  time.Time // when the stream last sent something
}

// run sends the active notification, the backlog after the cursor, then each new event, with a heartbeat whenever
// the stream has been quiet for the granted interval.
func (st *stream) run(ctx context.Context) {
	st.cursor = st.params.cursor
	if !st.events(ctx, true) {
		return
	}
	for {
		wait := st.params.heartbeat - st.push.Clock.Now().Sub(st.quiet)
		woke := wait > 0 && st.push.Wait(ctx, wait)
		if ctx.Err() != nil {
			return
		}
		if !woke {
			if !st.send(ctx, "notifications/events/heartbeat", []byte(`{"cursor":`+strconv.Quote(st.cursor))) {
				return
			}
			continue
		}
		if !st.events(ctx, false) {
			return
		}
	}
}

// events drains even empty pages while the feed has more IDs to scan.
func (st *stream) events(ctx context.Context, initial bool) bool {
	for ctx.Err() == nil {
		msgs, truncated, cursor, more, err := st.params.page(ctx, st.server.feed, st.name, st.cursor, maxEvents)
		if err != nil {
			return false
		}
		if initial || truncated {
			// A gap needs a fresh active notification. Never acknowledge a matching event before sending it.
			start := st.cursor
			if len(msgs) == 0 {
				start = cursor
			} else if truncated {
				start = strconv.FormatInt(msgs[0].ID-1, 10)
			}
			var b bytes.Buffer
			b.WriteString(`{"cursor":`)
			writeString(&b, start)
			b.WriteString(`,"truncated":` + strconv.FormatBool(truncated) + `,"heartbeatMs":` +
				strconv.FormatInt(st.params.heartbeat.Milliseconds(), 10))
			if !st.send(ctx, "notifications/events/active", b.Bytes()) {
				return false
			}
			initial = false
		}
		for _, m := range msgs {
			var b bytes.Buffer
			writeOccurrence(&b, st.params.name, m, true)
			b.Truncate(b.Len() - 1) // the params object goes on with _meta
			if !st.send(ctx, "notifications/events/event", b.Bytes()) {
				return false
			}
		}
		st.cursor = cursor
		if !more {
			return true
		}
		if st.push.Clock.Now().Sub(st.quiet) >= st.params.heartbeat &&
			!st.send(ctx, "notifications/events/heartbeat", []byte(`{"cursor":`+strconv.Quote(st.cursor))) {
			return false
		}
	}
	return false
}

// send writes one notification; params is its params object without the closing brace, to which the
// subscription id is added. It reports whether the stream goes on.
func (st *stream) send(ctx context.Context, method string, params []byte) bool {
	if ctx.Err() != nil {
		return false
	}
	var b bytes.Buffer
	b.WriteString(`{"jsonrpc":"2.0","method":"` + method + `","params":`)
	b.Write(params)
	b.WriteString(`,"_meta":{"` + metaSubscription + `":`)
	b.Write(st.id)
	b.WriteString(`}}}`)
	if st.push.Emit(b.Bytes()) != nil {
		return false
	}
	st.quiet = st.push.Clock.Now()
	return true
}
