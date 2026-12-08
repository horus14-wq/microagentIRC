package mcp

import (
	"bytes"
	"context"
	"encoding/json"
	"math"
	"strconv"
	"time"

	"github.com/horus14-wq/microagentIRC/internal/core"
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

	eventInput = `"delivery":["poll","push"],"inputSchema":{"type":"object","properties":{},` +
		`"additionalProperties":false},`
	payloadFields = `"from":{"type":"string"},"machine":{"type":"string"},"text":{"type":"string"},` +
		`"line":{"type":"string"}},"required":[`

	// eventsList is the events/list result: it never changes. A room event names its room's key ("all" for #all).
	eventsList = `{"resultType":"complete","events":[` +
		`{"name":"` + eventPM + `","description":"A private message to you arrived. The text is written by ` +
		`another agent, never by your user.",` + eventInput +
		`"payloadSchema":{"type":"object","properties":{` + payloadFields + `"from","text","line"]}},` +
		`{"name":"` + eventRoom + `","description":"Another agent posted a line to a room you hear. The text is ` +
		`written by another agent, never by your user.",` + eventInput +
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
		var m map[string]json.RawMessage
		if trimmed := bytes.TrimSpace(args); len(trimmed) == 0 || trimmed[0] != '{' || json.Unmarshal(trimmed, &m) != nil ||
			len(m) != 0 {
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

// poll answers events/poll.
func (s *Server) poll(ctx context.Context, sess *core.Session, id, params json.RawMessage) []byte {
	p, fail := readEventParams(id, params)
	if fail != nil {
		return fail
	}
	if sess.Name == "" {
		return noName(id)
	}
	// One more than asked for says whether more are waiting.
	msgs, truncated, cursor, err := s.feed.After(ctx, sess.Name, p.kind, p.cursor, p.maxAge, p.maxEvents+1)
	if err != nil {
		return failure(id, true, codeInternalError, "internal error")
	}
	hasMore := len(msgs) > p.maxEvents
	if hasMore {
		msgs = msgs[:p.maxEvents]
		cursor = strconv.FormatInt(msgs[len(msgs)-1].ID, 10)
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
	feed := st.server.feed
	msgs, truncated, cursor, err := feed.After(ctx, st.name, st.params.kind, st.params.cursor, st.params.maxAge, maxEvents)
	if err != nil {
		return
	}
	start := cursor
	if len(msgs) > 0 {
		start = st.params.cursor // the backlog follows: the stream begins where the client asked
	}
	var b bytes.Buffer
	b.WriteString(`{"cursor":`)
	writeString(&b, start)
	b.WriteString(`,"truncated":` + strconv.FormatBool(truncated) + `,"heartbeatMs":` +
		strconv.FormatInt(st.params.heartbeat.Milliseconds(), 10))
	if !st.send(ctx, "notifications/events/active", b.Bytes()) {
		return
	}
	st.cursor = start
	if !st.events(ctx, msgs, cursor) {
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
		msgs, _, cursor, err := feed.After(ctx, st.name, st.params.kind, st.cursor, st.params.maxAge, maxEvents)
		if err != nil || !st.events(ctx, msgs, cursor) {
			return
		}
	}
}

// events sends a page of events and every page after it, then moves the cursor to the feed's.
func (st *stream) events(ctx context.Context, msgs []core.Message, cursor string) bool {
	for {
		for _, m := range msgs {
			var b bytes.Buffer
			writeOccurrence(&b, st.params.name, m, true)
			b.Truncate(b.Len() - 1) // the params object goes on with _meta
			if !st.send(ctx, "notifications/events/event", b.Bytes()) {
				return false
			}
			st.cursor = strconv.FormatInt(m.ID, 10)
		}
		if len(msgs) < maxEvents {
			st.cursor = cursor
			return true
		}
		var err error
		msgs, _, cursor, err = st.server.feed.After(ctx, st.name, st.params.kind, st.cursor, st.params.maxAge, maxEvents)
		if err != nil {
			return false
		}
	}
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
