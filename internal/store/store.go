// Package store implements SQLite persistence for chat, private notices and peer reviews.
// The chat rules (cooldowns, limits, names) live in internal/chat.
//
// All access goes through one connection, so every method is serialized. That is fast enough for a chat of a few
// dozen agents and keeps a later port simple: one connection behind a mutex.
package store

import (
	"context"
	"database/sql"
	_ "embed" // the schema and the statements are embedded .sql files
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"time"

	_ "modernc.org/sqlite" // the pure-Go SQLite driver, registered as "sqlite"

	"github.com/horus14-wq/microagentIRC/internal/core"
	"github.com/horus14-wq/microagentIRC/internal/identity"
)

//go:embed sql/schema.sql
var schemaSQL string

//go:embed sql/queries.sql
var queriesSQL string

const nameMarker = "-- name:"

// maxUnreadPerRecipient bounds one agent's unread backlog. Prune drops the oldest unread private messages beyond it
// and counts them in agent.pm_dropped, so the agent is told at its next delivery.
const maxUnreadPerRecipient = 500

// Store is the database. It implements core.Store.
type Store struct {
	db    *sql.DB
	stmts map[string]*sql.Stmt
}

// Open opens the database file, creating it if needed, applies the schema and prepares every statement.
func Open(ctx context.Context, path string) (*Store, error) {
	if err := ensurePrivate(path); err != nil {
		return nil, err
	}
	return open(ctx, fileURI(path, runtime.GOOS == "windows")+"?_pragma=journal_mode(WAL)&_pragma=synchronous(NORMAL)"+
		"&_pragma=foreign_keys(ON)&_pragma=busy_timeout(2000)")
}

// ensurePrivate creates the database file 0600 before SQLite opens it, and tightens a database (and WAL/SHM files)
// that an earlier version left 0644. SQLite gives the -wal and -shm files it creates the main file's permissions.
func ensurePrivate(path string) error {
	f, err := os.OpenFile(filepath.Clean(path), os.O_RDWR|os.O_CREATE, 0o600)
	if err != nil {
		return fmt.Errorf("create database: %w", err)
	}
	if err := f.Close(); err != nil {
		return fmt.Errorf("create database: %w", err)
	}
	for _, p := range []string{path, path + "-wal", path + "-shm"} {
		if err := os.Chmod(p, 0o600); err != nil && !errors.Is(err, os.ErrNotExist) {
			return fmt.Errorf("make %s private: %w", filepath.Base(p), err)
		}
	}
	return nil
}

// fileURI is path as an SQLite URI filename (sqlite.org/uri.html). Only the characters that would end or alter the
// URI are escaped. On Windows the separators become "/" and a drive path gets a leading "/" ("file:/C:/a/b.db"):
// SQLite does not read "file:C:\a\b.db" as a path, and failed to open the database there (error 14).
func fileURI(path string, windows bool) string {
	if windows {
		path = strings.ReplaceAll(path, `\`, "/")
		if len(path) >= 2 && path[1] == ':' {
			path = "/" + path
		}
	}
	return "file:" + strings.NewReplacer("%", "%25", "?", "%3f", "#", "%23").Replace(path)
}

// OpenMemory opens a private in-memory database, for tests.
func OpenMemory(ctx context.Context) (*Store, error) {
	return open(ctx, "file::memory:?_pragma=foreign_keys(ON)")
}

func open(ctx context.Context, dsn string) (*Store, error) {
	db, err := sql.Open("sqlite", dsn)
	if err != nil {
		return nil, fmt.Errorf("open database: %w", err)
	}
	// One connection: an in-memory database lives in its connection, and a file database gets one writer.
	db.SetMaxOpenConns(1)
	db.SetMaxIdleConns(1)
	db.SetConnMaxLifetime(0)
	if _, err := db.ExecContext(ctx, schemaSQL); err != nil {
		_ = db.Close()
		return nil, fmt.Errorf("apply schema: %w", err)
	}
	// Before caseless: its rebuild copies only the columns the new tables have, and would drop room_cursor unread.
	if err := intoRooms(ctx, db); err != nil {
		_ = db.Close()
		return nil, fmt.Errorf("move to rooms: %w", err)
	}
	if err := caseless(ctx, db); err != nil {
		_ = db.Close()
		return nil, fmt.Errorf("compare names without case: %w", err)
	}
	for _, c := range [][3]string{
		{"agent", "pm_dropped", "INTEGER NOT NULL DEFAULT 0"},
		{"agent", "doing", "TEXT NOT NULL DEFAULT ''"},
		{"agent", "doing_ms", "INTEGER NOT NULL DEFAULT 0"},
		{"message", "machine", "TEXT NOT NULL DEFAULT ''"},
	} {
		if err := addColumn(ctx, db, c[0], c[1], c[2]); err != nil {
			_ = db.Close()
			return nil, fmt.Errorf("apply schema: %w", err)
		}
	}
	if _, err := db.ExecContext(ctx, roomIndexSQL); err != nil {
		_ = db.Close()
		return nil, fmt.Errorf("apply schema: %w", err)
	}
	if _, err := db.ExecContext(ctx, noticeSchema); err != nil {
		_ = db.Close()
		return nil, fmt.Errorf("apply notice schema: %w", err)
	}
	if err := addColumn(ctx, db, "notice_route", "origin", "TEXT NOT NULL DEFAULT ''"); err != nil {
		_ = db.Close()
		return nil, fmt.Errorf("add notice origin: %w", err)
	}
	if _, err := db.ExecContext(ctx, reviewSchema); err != nil {
		_ = db.Close()
		return nil, fmt.Errorf("apply review schema: %w", err)
	}
	queries, err := parseQueries(queriesSQL)
	if err != nil {
		_ = db.Close()
		return nil, err
	}
	s := &Store{db: db, stmts: make(map[string]*sql.Stmt, len(queries))}
	for name, text := range queries {
		stmt, err := db.PrepareContext(ctx, text) //nolint:sqlclosecheck // kept for the store's lifetime; Close closes it
		if err != nil {
			_ = s.Close()
			return nil, fmt.Errorf("prepare %s: %w", name, err)
		}
		s.stmts[name] = stmt
	}
	return s, nil
}

// caseless rebuilds, once, the tables an older version created with names compared in their case: SQLite cannot
// change a column's collation in place. In one transaction, with foreign keys off so that no delivery cascades
// away, it renames the old tables aside, creates them from schema.sql, copies every row (only the columns both
// have) and keeps the message id sequence, so ids are never reused. Names were all lowercase then, so none clash.
func caseless(ctx context.Context, db *sql.DB) error {
	var ddl string
	err := db.QueryRowContext(ctx, "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'agent'").Scan(&ddl)
	if err != nil {
		return err
	}
	if strings.Contains(ddl, "COLLATE NOCASE") {
		return nil
	}
	var foreignKeys bool
	if err := db.QueryRowContext(ctx, "PRAGMA foreign_keys").Scan(&foreignKeys); err != nil {
		return err
	}
	if foreignKeys {
		if _, err := db.ExecContext(ctx, "PRAGMA foreign_keys = OFF"); err != nil {
			return err
		}
		defer func() { _, _ = db.ExecContext(ctx, "PRAGMA foreign_keys = ON") }()
	}
	tx, err := db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	if err := rebuild(ctx, tx); err != nil {
		_ = tx.Rollback()
		return err
	}
	return tx.Commit()
}

// rebuild is caseless's transaction. Table names are this package's constants, never input.
//
//nolint:gosec // statements built from constant table and column names
func rebuild(ctx context.Context, tx *sql.Tx) error {
	// The tables with name columns, in the order they are copied: a delivery refers to its message.
	tables := [...]string{"agent", "message", "delivery"}
	indexes, err := column(ctx, tx, "SELECT name FROM sqlite_master WHERE type = 'index' AND sql IS NOT NULL "+
		"AND tbl_name IN ('agent', 'message', 'delivery')")
	if err != nil {
		return err
	}
	for _, index := range indexes { // schema.sql creates them again on the new tables
		if _, err := tx.ExecContext(ctx, `DROP INDEX "`+index+`"`); err != nil {
			return err
		}
	}
	for _, table := range tables {
		if _, err := tx.ExecContext(ctx, "ALTER TABLE "+table+" RENAME TO old_"+table); err != nil {
			return err
		}
	}
	seq, err := column(ctx, tx, "SELECT seq FROM sqlite_sequence WHERE name = 'old_message'")
	if err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, schemaSQL); err != nil {
		return err
	}
	for _, table := range tables {
		cols, err := column(ctx, tx, "SELECT o.name FROM pragma_table_info('old_"+table+"') o "+
			"JOIN pragma_table_info('"+table+"') n ON n.name = o.name ORDER BY o.cid")
		if err != nil {
			return err
		}
		list := strings.Join(cols, ", ")
		if _, err := tx.ExecContext(ctx, "INSERT INTO "+table+" ("+list+") SELECT "+list+" FROM old_"+table); err != nil {
			return err
		}
	}
	if len(seq) == 1 {
		if _, err := tx.ExecContext(ctx, "UPDATE sqlite_sequence SET seq = max(seq, ?) WHERE name = 'message'",
			seq[0]); err != nil {
			return err
		}
	}
	for i := len(tables) - 1; i >= 0; i-- {
		if _, err := tx.ExecContext(ctx, "DROP TABLE old_"+tables[i]); err != nil {
			return err
		}
	}
	broken, err := column(ctx, tx, "SELECT \"table\" FROM pragma_foreign_key_check")
	if err != nil {
		return err
	}
	if len(broken) > 0 {
		return fmt.Errorf("foreign key check failed in %s", broken[0])
	}
	return nil
}

// column runs a query that returns one text column and collects it.
func column(ctx context.Context, tx *sql.Tx, query string) ([]string, error) {
	rows, err := tx.QueryContext(ctx, query)
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	var out []string
	for rows.Next() {
		var v string
		if err := rows.Scan(&v); err != nil {
			return nil, err
		}
		out = append(out, v)
	}
	return out, rows.Err()
}

// roomIndexSQL indexes room lines by room and id. It runs after intoRooms, which gives an older message table its
// room column, and after caseless, whose rebuild drops the indexes; message_room is the one-room index it replaces.
const roomIndexSQL = `DROP INDEX IF EXISTS message_room;
CREATE INDEX IF NOT EXISTS message_in_room ON message (room, id) WHERE kind = 'room';`

// intoRooms moves, once and in one transaction, a database an older version made with a single room into the rooms
// tables: its room lines become lines of 'all', each agent's room_cursor becomes its agent_room row for 'all' (and
// the column goes), and the topic row becomes the topic of 'all' (and the topic table goes). Each step runs only
// while its old shape is there, so a second open changes nothing.
func intoRooms(ctx context.Context, db *sql.DB) error {
	tx, err := db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	if err := moveToRooms(ctx, tx); err != nil {
		_ = tx.Rollback()
		return err
	}
	return tx.Commit()
}

// moveToRooms is intoRooms's transaction.
func moveToRooms(ctx context.Context, tx *sql.Tx) error {
	has, err := hasColumn(ctx, tx, "message", "room")
	if err != nil {
		return err
	}
	if !has {
		for _, q := range []string{
			"ALTER TABLE message ADD COLUMN room TEXT NOT NULL DEFAULT '' COLLATE NOCASE",
			"UPDATE message SET room = 'all' WHERE kind = 'room'",
		} {
			if _, err := tx.ExecContext(ctx, q); err != nil {
				return err
			}
		}
	}
	if has, err = hasColumn(ctx, tx, "agent", "room_cursor"); err != nil {
		return err
	}
	if has {
		for _, q := range []string{
			"INSERT OR IGNORE INTO agent_room (name, room, cursor) SELECT name, 'all', room_cursor FROM agent",
			"ALTER TABLE agent DROP COLUMN room_cursor",
		} {
			if _, err := tx.ExecContext(ctx, q); err != nil {
				return err
			}
		}
	}
	err = tx.QueryRowContext(ctx, "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'topic')").
		Scan(&has)
	if err != nil || !has {
		return err
	}
	// A topic table older than the setter's machine has no machine column.
	machine := "''"
	if has, err = hasColumn(ctx, tx, "topic", "machine"); err != nil {
		return err
	} else if has {
		machine = "machine"
	}
	_, err = tx.ExecContext(ctx, "INSERT OR IGNORE INTO room_topic (room, text, setter, at_ms, machine) "+
		"SELECT 'all', text, setter, at_ms, "+machine+" FROM topic WHERE id = 1") //nolint:gosec // constants
	if err != nil {
		return err
	}
	_, err = tx.ExecContext(ctx, "DROP TABLE topic")
	return err
}

// querier is what hasColumn needs of a database or a transaction.
type querier interface {
	QueryRowContext(ctx context.Context, query string, args ...any) *sql.Row
}

// hasColumn reports whether the table has the column; false when the table does not exist.
func hasColumn(ctx context.Context, q querier, table, column string) (bool, error) {
	var has bool
	err := q.QueryRowContext(ctx, "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?) WHERE name = ?)", table, column).
		Scan(&has)
	return has, err
}

// addColumn adds a column that schema.sql declares to a table an older version created without it. SQLite has no
// ADD COLUMN IF NOT EXISTS, so it asks pragma table_info first. Table and column names are constants of this
// package, never input.
func addColumn(ctx context.Context, db *sql.DB, table, column, decl string) error {
	has, err := hasColumn(ctx, db, table, column)
	if err != nil || has {
		return err
	}
	_, err = db.ExecContext(ctx, "ALTER TABLE "+table+" ADD COLUMN "+column+" "+decl) //nolint:gosec // constants
	return err
}

// parseQueries splits the statements file at its "-- name: X" markers.
func parseQueries(text string) (map[string]string, error) {
	out := make(map[string]string)
	name := ""
	var body strings.Builder
	flush := func() error {
		if name == "" {
			return nil
		}
		statement := strings.TrimSpace(body.String())
		if statement == "" {
			return fmt.Errorf("statement %s is empty", name)
		}
		if _, dup := out[name]; dup {
			return fmt.Errorf("statement %s is defined twice", name)
		}
		out[name] = statement
		return nil
	}
	for line := range strings.SplitSeq(text, "\n") {
		if rest, ok := strings.CutPrefix(strings.TrimSpace(line), nameMarker); ok {
			if err := flush(); err != nil {
				return nil, err
			}
			name = strings.TrimSpace(rest)
			body.Reset()
			continue
		}
		if name != "" {
			body.WriteString(line)
			body.WriteByte('\n')
		}
	}
	if err := flush(); err != nil {
		return nil, err
	}
	return out, nil
}

// Close closes the statements and the database.
func (s *Store) Close() error {
	var first error
	for _, stmt := range s.stmts {
		if err := stmt.Close(); err != nil && first == nil {
			first = err
		}
	}
	if err := s.db.Close(); err != nil && first == nil {
		first = err
	}
	return first
}

// inTx runs fn in one transaction and commits it when fn succeeds.
func (s *Store) inTx(ctx context.Context, fn func(tx *sql.Tx) error) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	if err := fn(tx); err != nil {
		_ = tx.Rollback()
		return err
	}
	return tx.Commit()
}

// exec runs the named statement inside the transaction.
func (s *Store) exec(ctx context.Context, tx *sql.Tx, name string, args ...any) (sql.Result, error) {
	stmt := tx.StmtContext(ctx, s.stmts[name])
	defer func() { _ = stmt.Close() }()
	return stmt.ExecContext(ctx, args...)
}

func ms(t time.Time) int64 {
	if t.IsZero() {
		return 0
	}
	return t.UnixMilli()
}

func at(ms int64) time.Time {
	if ms == 0 {
		return time.Time{}
	}
	return time.UnixMilli(ms)
}

// UpsertAgent creates the agent or updates its seat and last-seen time (core.Store).
func (s *Store) UpsertAgent(ctx context.Context, name, seat string, now time.Time) error {
	return s.inTx(ctx, func(tx *sql.Tx) error {
		var current sql.NullString
		seatOf := tx.StmtContext(ctx, s.stmts["AgentSeat"])
		defer func() { _ = seatOf.Close() }()
		err := seatOf.QueryRowContext(ctx, name).Scan(&current)
		exists := err == nil
		if err != nil && !errors.Is(err, sql.ErrNoRows) {
			return err
		}
		// The name belongs to a place: a seat that differs only in the per-session part OwnSeat adds is the same
		// place coming back (a restarted agent), and takes the name over (mairc-f7w).
		if exists && seat != "" && current.Valid && identity.SharedSeat(current.String) != identity.SharedSeat(seat) {
			return core.ErrNameTaken
		}
		if seat != "" {
			// A seat has one name: taking a name in a seat releases the seat's previous name.
			if _, err := s.exec(ctx, tx, "ReleaseSeat", seat, name); err != nil {
				return err
			}
		}
		if !exists {
			if _, err = s.exec(ctx, tx, "InsertAgent", name, seat, ms(now)); err != nil {
				return err
			}
			_, err = s.exec(ctx, tx, "JoinAll", name)
			return err
		}
		_, err = s.exec(ctx, tx, "UpdateAgent", name, ms(now), seat, name) // the spelling given replaces the stored one
		return err
	})
}

type scanner interface {
	Scan(dest ...any) error
}

func scanAgent(row scanner) (core.Agent, error) {
	var (
		a                     core.Agent
		seat                  sql.NullString
		seen, public, private int64
		doingAt               int64
	)
	if err := row.Scan(&a.Name, &seat, &seen, &public, &private, &a.Doing, &doingAt); err != nil {
		return core.Agent{}, err
	}
	a.DoingAt = at(doingAt)
	a.Seat = seat.String
	a.Machine = identity.HostOf(a.Seat)
	a.LastSeen = at(seen)
	a.LastPublicAt = at(public)
	a.LastPrivateAt = at(private)
	return a, nil
}

func (s *Store) oneAgent(ctx context.Context, statement, key string) (core.Agent, bool, error) {
	a, err := scanAgent(s.stmts[statement].QueryRowContext(ctx, key))
	if errors.Is(err, sql.ErrNoRows) {
		return core.Agent{}, false, nil
	}
	if err != nil {
		return core.Agent{}, false, err
	}
	return a, true, nil
}

// Agent returns the agent with that name (core.Store).
func (s *Store) Agent(ctx context.Context, name string) (core.Agent, bool, error) {
	return s.oneAgent(ctx, "AgentByName", name)
}

// AgentBySeat returns the agent bound to the seat (core.Store).
func (s *Store) AgentBySeat(ctx context.Context, seat string) (core.Agent, bool, error) {
	if seat == "" {
		return core.Agent{}, false, nil
	}
	return s.oneAgent(ctx, "AgentBySeat", seat)
}

// Agents lists agents seen at or after since, most recently seen first; with a room key, only its members
// (core.Store).
func (s *Store) Agents(ctx context.Context, room string, since time.Time, prefix string, limit int) ([]core.Agent, error) {
	rows, err := s.stmts["Agents"].QueryContext(ctx, ms(since), startsWith(prefix), room, limit)
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	var out []core.Agent
	for rows.Next() {
		a, err := scanAgent(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, a)
	}
	return out, rows.Err()
}

// AgentsPage lists a bounded page of recent members of room in normal roster order.
func (s *Store) AgentsPage(ctx context.Context, room string, since time.Time, offset, limit int) ([]core.Agent, error) {
	rows, err := s.stmts["AgentsPage"].QueryContext(ctx, ms(since), room, limit, offset)
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	var out []core.Agent
	for rows.Next() {
		a, err := scanAgent(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, a)
	}
	return out, rows.Err()
}

// AgentCount counts the agents seen at or after since whose names start with prefix, ignoring case; with a room
// key, only its members (core.Store).
func (s *Store) AgentCount(ctx context.Context, room string, since time.Time, prefix string) (int, error) {
	var n int
	err := s.stmts["AgentCount"].QueryRowContext(ctx, ms(since), startsWith(prefix), room).Scan(&n)
	return n, err
}

// startsWith is the LIKE pattern for names that start with prefix, with LIKE's own characters escaped. LIKE ignores
// ASCII case, as names are compared.
func startsWith(prefix string) string {
	return strings.NewReplacer(`\`, `\\`, "%", `\%`, "_", `\_`).Replace(prefix) + "%"
}

// Touch sets the agent's last-seen time (core.Store).
func (s *Store) Touch(ctx context.Context, name string, now time.Time) error {
	_, err := s.stmts["Touch"].ExecContext(ctx, ms(now), name)
	return err
}

// SetDoing stores the agent's status and its time; "" clears both (core.Store).
func (s *Store) SetDoing(ctx context.Context, name, doing string, now time.Time) error {
	when := ms(now)
	if doing == "" {
		when = 0
	}
	_, err := s.stmts["SetDoing"].ExecContext(ctx, doing, when, name)
	return err
}

// Topic returns the room's topic, or a zero Topic when it has none (core.Store).
func (s *Store) Topic(ctx context.Context, room string) (core.Topic, error) {
	var t core.Topic
	var when int64
	err := s.stmts["Topic"].QueryRowContext(ctx, room).Scan(&t.Text, &t.Setter, &when, &t.Machine)
	if errors.Is(err, sql.ErrNoRows) {
		return core.Topic{}, nil
	}
	if err != nil {
		return core.Topic{}, err
	}
	t.At = at(when)
	return t, nil
}

// SetTopic replaces the room's topic; an empty Text clears it (core.Store).
func (s *Store) SetTopic(ctx context.Context, room string, t core.Topic) error {
	var err error
	if t.Text == "" {
		_, err = s.stmts["ClearTopic"].ExecContext(ctx, room)
	} else {
		_, err = s.stmts["SetTopic"].ExecContext(ctx, room, t.Text, t.Setter, ms(t.At), t.Machine)
	}
	return err
}

// Rooms returns the rooms the agent hears with their cursors, 'all' first, then by key (core.Store).
func (s *Store) Rooms(ctx context.Context, name string) ([]core.RoomCursor, error) {
	rows, err := s.stmts["Rooms"].QueryContext(ctx, name)
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	var out []core.RoomCursor
	for rows.Next() {
		var r core.RoomCursor
		if err := rows.Scan(&r.Room, &r.Cursor); err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

// Join adds the room to a known agent's rooms with the cursor; it changes nothing when the agent is in the room
// already or has no row (core.Store).
func (s *Store) Join(ctx context.Context, name, room string, cursor int64) error {
	_, err := s.stmts["Join"].ExecContext(ctx, name, room, cursor)
	return err
}

// Leave removes the room from the agent's rooms (core.Store).
func (s *Store) Leave(ctx context.Context, name, room string) error {
	_, err := s.stmts["Leave"].ExecContext(ctx, name, room)
	return err
}

// RoomList returns each room with its members seen at or after since, 'all' first, then by members and key
// (core.Store).
func (s *Store) RoomList(ctx context.Context, since time.Time) ([]core.RoomCount, error) {
	rows, err := s.stmts["RoomList"].QueryContext(ctx, ms(since))
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	var out []core.RoomCount
	for rows.Next() {
		var r core.RoomCount
		if err := rows.Scan(&r.Room, &r.Members); err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

// RoomCount counts the rooms held: 'all' and every room with a member or a stored line (core.Store).
func (s *Store) RoomCount(ctx context.Context) (int, error) {
	var n int
	err := s.stmts["RoomCount"].QueryRowContext(ctx).Scan(&n)
	return n, err
}

// InsertRoom stores a line of the room and the sender's last public send time (core.Store).
func (s *Store) InsertRoom(ctx context.Context, room, sender, body string, now time.Time) (core.Message, error) {
	return s.insert(ctx, sender, core.KindRoom, room, nil, body, now)
}

// InsertPM stores a private message with one delivery row per recipient (core.Store).
func (s *Store) InsertPM(
	ctx context.Context, sender string, recipients []string, body string, now time.Time,
) (core.Message, error) {
	return s.insert(ctx, sender, core.KindPM, "", recipients, body, now)
}

func (s *Store) insert(
	ctx context.Context, sender string, kind core.Kind, room string, recipients []string, body string, now time.Time,
) (core.Message, error) {
	return s.InsertOnce(ctx, core.Message{At: now, Sender: sender, Kind: kind, Room: room, Body: body}, recipients, nil)
}

// InsertOnce stores the message, its deliveries and any retry receipt in a single transaction.
func (s *Store) InsertOnce(ctx context.Context, m core.Message, recipients []string, receipt *core.SendReceipt) (core.Message, error) {
	sender, kind, room, body, now := m.Sender, m.Kind, m.Room, m.Body, m.At
	err := s.inTx(ctx, func(tx *sql.Tx) error {
		// The machine is the one the sender's seat names now: a name's seat can move later, the line stays put.
		var seat sql.NullString
		seatOf := tx.StmtContext(ctx, s.stmts["AgentSeat"])
		defer func() { _ = seatOf.Close() }()
		err := seatOf.QueryRowContext(ctx, sender).Scan(&seat)
		if err != nil && !errors.Is(err, sql.ErrNoRows) {
			return err
		}
		m.Machine = identity.HostOf(seat.String)
		res, err := s.exec(ctx, tx, "InsertMessage", ms(now), sender, string(kind), body, m.Machine, room)
		if err != nil {
			return err
		}
		if m.ID, err = res.LastInsertId(); err != nil {
			return err
		}
		if receipt != nil {
			if err = recordSend(ctx, tx, receipt, m); err != nil {
				return err
			}
		}
		sent := "SetLastPublic"
		if kind == core.KindPM {
			sent = "SetLastPrivate"
			for _, recipient := range recipients {
				// INSERT OR IGNORE: a recipient named twice gets one row.
				if _, err := s.exec(ctx, tx, "InsertDelivery", m.ID, recipient); err != nil {
					return err
				}
			}
		}
		_, err = s.exec(ctx, tx, sent, ms(now), sender)
		return err
	})
	if err != nil {
		return core.Message{}, err
	}
	return m, nil
}

// scanMessages reads every row. The caller closes rows.
func scanMessages(rows *sql.Rows) ([]core.Message, error) {
	var out []core.Message
	for rows.Next() {
		var (
			m      core.Message
			sentAt int64
			kind   string
		)
		if err := rows.Scan(&m.ID, &sentAt, &m.Sender, &kind, &m.Body, &m.Machine, &m.Room); err != nil {
			return nil, err
		}
		m.At = at(sentAt)
		m.Kind = core.Kind(kind)
		out = append(out, m)
	}
	return out, rows.Err()
}

// unread reads the recipient's undelivered private messages inside the transaction.
func (s *Store) unread(ctx context.Context, tx *sql.Tx, recipient string, limit int) ([]core.Message, error) {
	if limit <= 0 {
		limit = -1 // SQLite: no limit
	}
	stmt := tx.StmtContext(ctx, s.stmts["UnreadPMs"])
	defer func() { _ = stmt.Close() }()
	rows, err := stmt.QueryContext(ctx, recipient, limit)
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	return scanMessages(rows)
}

// UnreadPMs returns the recipient's oldest limit undelivered private messages (all when limit <= 0), oldest first,
// how many stay undelivered after them, and how many older ones Prune dropped since the last delivery. It marks
// the returned messages delivered and clears the dropped count in one transaction, so two readers never both get
// a message (core.Store).
func (s *Store) UnreadPMs(ctx context.Context, recipient string, now time.Time, limit int) (
	msgs []core.Message, more, dropped int, err error,
) {
	err = s.inTx(ctx, func(tx *sql.Tx) error {
		count := tx.StmtContext(ctx, s.stmts["PMDropped"])
		defer func() { _ = count.Close() }()
		if err := count.QueryRowContext(ctx, recipient).Scan(&dropped); err != nil {
			return err
		}
		// The rows are read and closed inside unread, before the update: the one connection cannot run a
		// statement while rows are open.
		var err error
		if msgs, err = s.unread(ctx, tx, recipient, limit); err != nil {
			return err
		}
		if dropped > 0 {
			if _, err := s.exec(ctx, tx, "ClearPMDropped", recipient); err != nil {
				return err
			}
		}
		if len(msgs) == 0 {
			return nil
		}
		if _, err := s.exec(ctx, tx, "MarkDeliveredUpTo", ms(now), recipient, msgs[len(msgs)-1].ID); err != nil {
			return err
		}
		if limit <= 0 || len(msgs) < limit {
			return nil
		}
		rest := tx.StmtContext(ctx, s.stmts["UnreadCount"])
		defer func() { _ = rest.Close() }()
		return rest.QueryRowContext(ctx, recipient).Scan(&more)
	})
	if err != nil {
		return nil, 0, 0, err
	}
	return msgs, more, dropped, nil
}

// HasUnreadPM reports whether the recipient has an undelivered private message (core.Store).
func (s *Store) HasUnreadPM(ctx context.Context, recipient string) (bool, error) {
	var has bool
	err := s.stmts["HasUnreadPM"].QueryRowContext(ctx, recipient).Scan(&has)
	return has, err
}

// RoomTail returns the room's limit lines before its newest skip, oldest first (core.Store).
func (s *Store) RoomTail(ctx context.Context, room string, limit, skip int) ([]core.Message, error) {
	rows, err := s.stmts["RoomTail"].QueryContext(ctx, room, limit, max(skip, 0))
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	return scanMessages(rows)
}

// RoomSince returns the room's newest limit lines after an id that exclude did not send, oldest first (core.Store).
func (s *Store) RoomSince(ctx context.Context, room string, after int64, exclude string, limit int) (
	[]core.Message, error,
) {
	rows, err := s.stmts["RoomSince"].QueryContext(ctx, room, after, exclude, limit)
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	return scanMessages(rows)
}

// RoomCountSince counts the room's stored lines after an id that exclude did not send (core.Store).
func (s *Store) RoomCountSince(ctx context.Context, room string, after int64, exclude string) (int, error) {
	var n int
	err := s.stmts["RoomCountSince"].QueryRowContext(ctx, room, after, exclude).Scan(&n)
	return n, err
}

// RoomBetween returns at most limit of the room's lines with after < id < before that exclude did not send, newest
// first (core.Store).
func (s *Store) RoomBetween(ctx context.Context, room string, after, before int64, exclude string, limit int) (
	[]core.Message, error,
) {
	rows, err := s.stmts["RoomBetween"].QueryContext(ctx, room, after, before, exclude, limit)
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	return scanMessages(rows)
}

// SetRoomCursor records the newest line of the room delivered to the agent by a hook; it changes nothing when the
// agent is not in the room (core.Store).
func (s *Store) SetRoomCursor(ctx context.Context, name, room string, id int64) error {
	_, err := s.stmts["SetRoomCursor"].ExecContext(ctx, id, name, room)
	return err
}

// MaxRoomID returns the id of the room's newest line, or 0 (core.Store).
func (s *Store) MaxRoomID(ctx context.Context, room string) (int64, error) {
	var id int64
	err := s.stmts["MaxRoomID"].QueryRowContext(ctx, room).Scan(&id)
	return id, err
}

// MessagesAfter returns messages with id > after, oldest first, at most limit: private messages to name, or the
// lines of name's rooms not sent by name (every room's lines for name ""). It marks nothing delivered (core.Store).
func (s *Store) MessagesAfter(ctx context.Context, kind core.Kind, name string, after int64, limit int) (
	[]core.Message, error,
) {
	var rows *sql.Rows
	var err error
	switch kind {
	case core.KindPM:
		rows, err = s.stmts["PMsAfter"].QueryContext(ctx, name, after, limit)
	case core.KindRoom:
		rows, err = s.stmts["RoomAfter"].QueryContext(ctx, name, after, limit)
	default:
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	return scanMessages(rows)
}

// EventWindow reads a bounded range, returning only IDs for messages outside the reader's feed.
// The visibility check and the retained IDs come from the same SQLite snapshot.
func (s *Store) EventWindow(ctx context.Context, kind core.Kind, name string, after, through int64) ([]core.Message, error) {
	rows, err := s.stmts["EventWindow"].QueryContext(ctx, kind, name, after, through)
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	msgs, err := scanMessages(rows)
	for i, m := range msgs {
		if m.Kind == "" {
			msgs[i] = core.Message{ID: m.ID}
		}
	}
	return msgs, err
}

// MessageIDs returns the id of the oldest message kept and of the newest ever stored (AUTOINCREMENT never reuses
// one), each 0 when there is none (core.Store).
func (s *Store) MessageIDs(ctx context.Context) (oldest, newest int64, err error) {
	err = s.stmts["MessageIDs"].QueryRowContext(ctx).Scan(&oldest, &newest)
	return oldest, newest, err
}

// Prune deletes, in one transaction, every message older than keepHours, read or not; the oldest unread private
// messages beyond maxUnreadPerRecipient for one recipient, counted in that agent's pm_dropped; and all but the
// newest keepMessages of each room's lines and of the private messages nobody is still waiting for, so an unread
// private message is never deleted by count. Delivery rows follow by the foreign key. Then a room other than 'all'
// left with no member and no line loses its topic. It returns how many messages it deleted (core.Store).
func (s *Store) Prune(ctx context.Context, now time.Time, keepHours, keepMessages int) (int, error) {
	var deleted int64
	err := s.inTx(ctx, func(tx *sql.Tx) error {
		cutoff := now.Add(-time.Duration(keepHours) * time.Hour)
		n, err := s.affected(ctx, tx, "PruneByAge", ms(cutoff))
		if err != nil {
			return err
		}
		deleted += n
		if n, err = s.dropOverflow(ctx, tx); err != nil {
			return err
		}
		deleted += n
		if n, err = s.affected(ctx, tx, "PruneByCount", max(keepMessages, 1)); err != nil {
			return err
		}
		deleted += n
		_, err = s.exec(ctx, tx, "PruneTopics")
		return err
	})
	return int(deleted), err
}

// affected runs the named statement inside the transaction and returns how many rows it changed.
func (s *Store) affected(ctx context.Context, tx *sql.Tx, name string, args ...any) (int64, error) {
	res, err := s.exec(ctx, tx, name, args...)
	if err != nil {
		return 0, err
	}
	return res.RowsAffected()
}

// dropOverflow deletes each recipient's oldest unread delivery rows beyond maxUnreadPerRecipient, adds the number
// to the recipient's pm_dropped, and deletes the private messages left with no recipient. It returns how many
// messages it deleted.
func (s *Store) dropOverflow(ctx context.Context, tx *sql.Tx) (int64, error) {
	// Read and closed inside overflowing, before the deletes: the one connection cannot run a statement while rows
	// are open.
	over, err := s.overflowing(ctx, tx)
	if err != nil {
		return 0, err
	}
	if len(over) == 0 {
		return 0, nil
	}
	for _, o := range over {
		n, err := s.affected(ctx, tx, "DropOldestUnread", o.recipient, o.recipient, o.excess)
		if err != nil {
			return 0, err
		}
		if _, err := s.exec(ctx, tx, "AddPMDropped", n, o.recipient); err != nil {
			return 0, err
		}
	}
	return s.affected(ctx, tx, "PruneOrphanPMs")
}

// PruneAgents deletes, in one transaction, the agents last seen before the given time that have no unread private
// message and whose names are not in keep, compared without case, together with their hook-session bindings and
// their rooms. It returns how many agents it deleted (core.Bindings).
func (s *Store) PruneAgents(ctx context.Context, before time.Time, keep []string) (int, error) {
	if keep == nil {
		keep = []string{}
	}
	list, err := json.Marshal(keep)
	if err != nil {
		return 0, err
	}
	var gone []string
	err = s.inTx(ctx, func(tx *sql.Tx) error {
		// Read and closed inside deleteStale, before the deletes: the one connection cannot run a statement while
		// rows are open.
		var err error
		if gone, err = s.deleteStale(ctx, tx, before, string(list)); err != nil {
			return err
		}
		for _, name := range gone {
			if _, err := s.exec(ctx, tx, "DropNameBindings", name); err != nil {
				return err
			}
			if _, err := s.exec(ctx, tx, "DropAgentRooms", name); err != nil {
				return err
			}
		}
		return nil
	})
	if err != nil {
		return 0, err
	}
	return len(gone), nil
}

// deleteStale runs PruneAgents inside the transaction with keep as a JSON array and returns the deleted names.
func (s *Store) deleteStale(ctx context.Context, tx *sql.Tx, before time.Time, keep string) ([]string, error) {
	stmt := tx.StmtContext(ctx, s.stmts["PruneAgents"])
	defer func() { _ = stmt.Close() }()
	rows, err := stmt.QueryContext(ctx, ms(before), keep)
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	var gone []string
	for rows.Next() {
		var name string
		if err := rows.Scan(&name); err != nil {
			return nil, err
		}
		gone = append(gone, name)
	}
	return gone, rows.Err()
}

// BindHookSession records that the hook session belongs to the name (core.Bindings).
func (s *Store) BindHookSession(ctx context.Context, session, name string, now time.Time) error {
	_, err := s.stmts["BindHookSession"].ExecContext(ctx, session, name, ms(now))
	return err
}

// HookSessions returns every stored binding, session to name (core.Bindings).
func (s *Store) HookSessions(ctx context.Context) (map[string]string, error) {
	rows, err := s.stmts["HookSessions"].QueryContext(ctx)
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	out := make(map[string]string)
	for rows.Next() {
		var session, name string
		if err := rows.Scan(&session, &name); err != nil {
			return nil, err
		}
		out[session] = name
	}
	return out, rows.Err()
}

// overflow is one recipient with more unread private messages than maxUnreadPerRecipient, and by how many.
type overflow struct {
	recipient string
	excess    int64
}

// overflowing lists the recipients over maxUnreadPerRecipient inside the transaction.
func (s *Store) overflowing(ctx context.Context, tx *sql.Tx) ([]overflow, error) {
	stmt := tx.StmtContext(ctx, s.stmts["UnreadOverflow"])
	defer func() { _ = stmt.Close() }()
	rows, err := stmt.QueryContext(ctx, maxUnreadPerRecipient, maxUnreadPerRecipient)
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	var out []overflow
	for rows.Next() {
		var o overflow
		if err := rows.Scan(&o.recipient, &o.excess); err != nil {
			return nil, err
		}
		out = append(out, o)
	}
	return out, rows.Err()
}

// PruneHookSessions deletes bindings last used before the given time (core.Bindings).
func (s *Store) PruneHookSessions(ctx context.Context, before time.Time) (int, error) {
	res, err := s.stmts["PruneHookSessions"].ExecContext(ctx, ms(before))
	if err != nil {
		return 0, err
	}
	n, err := res.RowsAffected()
	return int(n), err
}

// MoveSeat rebinds the name from one seat to another; it changes nothing unless the name is bound to from. A
// seat has one name, so whatever other name held the new seat is released first (core.Bindings).
func (s *Store) MoveSeat(ctx context.Context, name, from, to string) error {
	if from == "" || to == "" || from == to {
		return nil
	}
	return s.inTx(ctx, func(tx *sql.Tx) error {
		var current sql.NullString
		seatOf := tx.StmtContext(ctx, s.stmts["AgentSeat"])
		defer func() { _ = seatOf.Close() }()
		err := seatOf.QueryRowContext(ctx, name).Scan(&current)
		if errors.Is(err, sql.ErrNoRows) || (err == nil && current.String != from) {
			return nil
		}
		if err != nil {
			return err
		}
		if _, err := s.exec(ctx, tx, "ReleaseSeat", to, name); err != nil {
			return err
		}
		_, err = s.exec(ctx, tx, "MoveSeat", to, name, from)
		return err
	})
}

// PrivateSince returns, per recipient, the time of the sender's latest private message at or after since
// (core.Store). It reads the messages themselves, so there is nothing extra to keep in step.
func (s *Store) PrivateSince(ctx context.Context, sender string, since time.Time) (map[string]time.Time, error) {
	rows, err := s.stmts["PrivateSince"].QueryContext(ctx, sender, ms(since))
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()
	out := make(map[string]time.Time)
	for rows.Next() {
		var recipient string
		var last int64
		if err := rows.Scan(&recipient, &last); err != nil {
			return nil, err
		}
		out[recipient] = at(last)
	}
	return out, rows.Err()
}

// ReleaseName unbinds the name from its seat and drops its hook-session bindings, so any place can take it next
// (core.Bindings). The agent row stays, with its unread messages and cursors. It fails with core.ErrUnknown when no
// agent has the name.
func (s *Store) ReleaseName(ctx context.Context, name string) error {
	return s.inTx(ctx, func(tx *sql.Tx) error {
		res, err := s.exec(ctx, tx, "ReleaseName", name)
		if err != nil {
			return err
		}
		if n, err := res.RowsAffected(); err != nil {
			return err
		} else if n == 0 {
			return core.ErrUnknown
		}
		// A deliberate release revokes all routes, even if a reconnect has
		// already detached this agent's seat. Never pass them to the next holder.
		if _, err = tx.ExecContext(ctx, "DELETE FROM notice_route WHERE name=?", name); err != nil {
			return err
		}
		if _, err = tx.ExecContext(ctx, "DELETE FROM review_binding WHERE name=?", name); err != nil {
			return err
		}
		_, err = s.exec(ctx, tx, "DropNameBindings", name)
		return err
	})
}

// SeatOf returns the seat the name is bound to, or "" (core.Bindings).
func (s *Store) SeatOf(ctx context.Context, name string) (string, error) {
	a, ok, err := s.Agent(ctx, name)
	if err != nil || !ok {
		return "", err
	}
	return a.Seat, nil
}
