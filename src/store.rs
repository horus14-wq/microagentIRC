//! SQLite persistence, schema migration, message retention, bindings and send receipts.

use crate::core::{Agent, FederationOrigin, Hub, Message, SendReceipt, Settings, Topic};
use crate::identity::{host_of, shared_seat};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

const SCHEMA_SQL: &str = include_str!("../assets/sql/schema.sql");
const QUERIES_SQL: &str = include_str!("../assets/sql/queries.sql");
const NAME_MARKER: &str = "-- name:";
const MAX_UNREAD_PER_RECIPIENT: i64 = 500;
const RETRY_WINDOW_MS: i64 = 60 * 60 * 1000;

fn sql_error(error: rusqlite::Error) -> String {
    error.to_string()
}

fn parse_queries(text: &str) -> Result<HashMap<String, String>, String> {
    let mut out = HashMap::new();
    let mut name = String::new();
    let mut body = String::new();
    let mut flush = |name: &mut String, body: &mut String| -> Result<(), String> {
        if name.is_empty() {
            return Ok(());
        }
        let statement = body.trim().to_string();
        if statement.is_empty() {
            return Err(format!("statement {name} is empty"));
        }
        if out.insert(name.clone(), statement).is_some() {
            return Err(format!("statement {name} is defined twice"));
        }
        Ok(())
    };
    for line in text.lines() {
        if let Some(rest) = line.trim_start().strip_prefix(NAME_MARKER) {
            flush(&mut name, &mut body)?;
            name = rest.trim().to_string();
            body.clear();
            continue;
        }
        if !name.is_empty() {
            body.push_str(line);
            body.push('\n');
        }
    }
    flush(&mut name, &mut body)?;
    Ok(out)
}

fn queries() -> &'static HashMap<String, String> {
    static QUERIES: OnceLock<HashMap<String, String>> = OnceLock::new();
    QUERIES.get_or_init(|| parse_queries(QUERIES_SQL).expect("embedded queries.sql must parse"))
}

fn statement(name: &str) -> Result<&'static str, String> {
    queries()
        .get(name)
        .map(String::as_str)
        .ok_or_else(|| format!("statement {name} is missing"))
}

// Send and retention statements recur on every accepted line. The connection
// owns the bounded cache, and each handle returns to it before the next commit.
fn cached<'a>(db: &'a Connection, name: &str) -> Result<rusqlite::CachedStatement<'a>, String> {
    db.prepare_cached(statement(name)?).map_err(sql_error)
}

/// Restrict SQLite files and create a new plaintext file when needed.
pub(crate) fn ensure_private(path: &Path) -> Result<(), String> {
    let mut open = std::fs::OpenOptions::new();
    open.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let file = open
        .open(path)
        .map_err(|e| format!("create database: {e}"))?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for extra in ["", "-wal", "-shm"] {
            let mut sidecar = path.as_os_str().to_os_string();
            sidecar.push(extra);
            let p = Path::new(&sidecar);
            match std::fs::metadata(p) {
                Ok(_) => std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600))
                    .map_err(|e| format!("make {} private: {e}", p.display()))?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("make {} private: {e}", p.display())),
            }
        }
    }
    Ok(())
}

fn configure_file_database(db: &Connection) -> Result<(), String> {
    db.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))
        .map_err(sql_error)?;
    db.pragma_update(None, "synchronous", "NORMAL")
        .map_err(sql_error)?;
    db.pragma_update(None, "foreign_keys", true)
        .map_err(sql_error)?;
    db.pragma_update(None, "busy_timeout", 2000)
        .map_err(sql_error)?;
    Ok(())
}

fn open_connection(path: &Path) -> Result<Connection, String> {
    // Keep relative names beginning with "file:" literal even when SQLite accepts URIs.
    let path = std::path::absolute(path).map_err(|e| format!("open database: {e}"))?;
    let db = crate::database::open(&path)?;
    configure_file_database(&db)?;
    Ok(db)
}

#[cfg(test)]
fn memory_connection() -> Result<Connection, String> {
    let db = Connection::open_in_memory().map_err(|e| format!("open database: {e}"))?;
    db.pragma_update(None, "foreign_keys", true)
        .map_err(sql_error)?;
    Ok(db)
}

fn has_column<Q>(q: &Q, table: &str, column: &str) -> Result<bool, String>
where
    Q: HasRow,
{
    q.query_row_value(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?) WHERE name = ?)",
        params![table, column],
    )
}

trait HasRow {
    fn query_row_value<T>(&self, sql: &str, params: impl rusqlite::Params) -> Result<T, String>
    where
        T: rusqlite::types::FromSql;
}

impl HasRow for Connection {
    fn query_row_value<T>(&self, sql: &str, params: impl rusqlite::Params) -> Result<T, String>
    where
        T: rusqlite::types::FromSql,
    {
        self.query_row(sql, params, |row| row.get::<_, T>(0))
            .map_err(sql_error)
    }
}

impl HasRow for Transaction<'_> {
    fn query_row_value<T>(&self, sql: &str, params: impl rusqlite::Params) -> Result<T, String>
    where
        T: rusqlite::types::FromSql,
    {
        self.query_row(sql, params, |row| row.get::<_, T>(0))
            .map_err(sql_error)
    }
}

fn add_column(db: &Connection, table: &str, column: &str, decl: &str) -> Result<(), String> {
    if has_column(db, table, column)? {
        return Ok(());
    }
    db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"))
        .map_err(sql_error)
}

fn column_values(tx: &Transaction<'_>, query: &str) -> Result<Vec<String>, String> {
    let mut stmt = tx.prepare(query).map_err(sql_error)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(sql_error)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(sql_error)?);
    }
    Ok(out)
}

fn rebuild_caseless(tx: &Transaction<'_>) -> Result<(), String> {
    for table in ["agent", "message", "delivery"] {
        tx.execute_batch(&format!("ALTER TABLE {table} RENAME TO old_{table}"))
            .map_err(sql_error)?;
    }
    let seq = tx
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = 'old_message'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(sql_error)?;
    tx.execute_batch(SCHEMA_SQL).map_err(sql_error)?;
    for table in ["agent", "message", "delivery"] {
        let mut stmt = tx
            .prepare(
                "SELECT o.name FROM pragma_table_info(?) o JOIN pragma_table_info(?) n ON n.name = o.name ORDER BY o.cid",
            )
            .map_err(sql_error)?;
        let rows = stmt
            .query_map(params![format!("old_{table}"), table], |row| {
                row.get::<_, String>(0)
            })
            .map_err(sql_error)?;
        let mut cols = Vec::new();
        for row in rows {
            cols.push(row.map_err(sql_error)?);
        }
        drop(stmt);
        let list = cols.join(", ");
        tx.execute_batch(&format!(
            "INSERT INTO {table} ({list}) SELECT {list} FROM old_{table}"
        ))
        .map_err(sql_error)?;
    }
    if let Some(seq) = seq {
        tx.execute(
            "UPDATE sqlite_sequence SET seq = max(seq, ?) WHERE name = 'message'",
            params![seq],
        )
        .map_err(sql_error)?;
    }
    for table in ["delivery", "message", "agent"] {
        tx.execute_batch(&format!("DROP TABLE old_{table}"))
            .map_err(sql_error)?;
    }
    let broken = column_values(tx, "SELECT \"table\" FROM pragma_foreign_key_check")?;
    if let Some(first) = broken.first() {
        return Err(format!("foreign key check failed in {first}"));
    }
    Ok(())
}

fn caseless(db: &mut Connection) -> Result<(), String> {
    let ddl: String = db
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'agent'",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if ddl.contains("COLLATE NOCASE") {
        return Ok(());
    }
    let foreign_keys: bool = db
        .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
        .map_err(sql_error)?;
    if foreign_keys {
        db.execute_batch("PRAGMA foreign_keys = OFF")
            .map_err(sql_error)?;
    }
    let result = (|| -> Result<(), String> {
        let tx = db.transaction().map_err(sql_error)?;
        let indexes = column_values(
            &tx,
            "SELECT name FROM sqlite_master WHERE type = 'index' AND sql IS NOT NULL AND tbl_name IN ('agent', 'message', 'delivery')",
        )?;
        for index in indexes {
            tx.execute_batch(&format!("DROP INDEX \"{index}\""))
                .map_err(sql_error)?;
        }
        rebuild_caseless(&tx)?;
        tx.commit().map_err(sql_error)
    })();
    if foreign_keys {
        let _ = db.execute_batch("PRAGMA foreign_keys = ON");
    }
    result
}

fn move_to_rooms(tx: &Transaction<'_>) -> Result<(), String> {
    if !has_column(tx, "message", "room")? {
        tx.execute_batch(
            "ALTER TABLE message ADD COLUMN room TEXT NOT NULL DEFAULT '' COLLATE NOCASE;
             UPDATE message SET room = 'all' WHERE kind = 'room'",
        )
        .map_err(sql_error)?;
    }
    if has_column(tx, "agent", "room_cursor")? {
        tx.execute_batch(
            "INSERT OR IGNORE INTO agent_room (name, room, cursor) SELECT name, 'all', room_cursor FROM agent;
             ALTER TABLE agent DROP COLUMN room_cursor",
        )
        .map_err(sql_error)?;
    }
    let has_topic: bool = tx
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'topic')",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if !has_topic {
        return Ok(());
    }
    let machine = if has_column(tx, "topic", "machine")? {
        "machine"
    } else {
        "''"
    };
    tx.execute_batch(&format!(
        "INSERT OR IGNORE INTO room_topic (room, text, setter, at_ms, machine) SELECT 'all', text, setter, at_ms, {machine} FROM topic WHERE id = 1;
         DROP TABLE topic"
    ))
    .map_err(sql_error)
}

fn into_rooms(db: &mut Connection) -> Result<(), String> {
    let tx = db.transaction().map_err(sql_error)?;
    move_to_rooms(&tx)?;
    tx.commit().map_err(sql_error)
}

const ROOM_INDEX_SQL: &str = "DROP INDEX IF EXISTS message_room;
CREATE INDEX IF NOT EXISTS message_in_room ON message (room, id) WHERE kind = 'room';";

fn migrate_chat(db: &mut Connection) -> Result<(), String> {
    db.execute_batch(SCHEMA_SQL)
        .map_err(|e| format!("apply schema: {e}"))?;
    into_rooms(db).map_err(|e| format!("move to rooms: {e}"))?;
    caseless(db).map_err(|e| format!("compare names without case: {e}"))?;
    for (table, column, decl) in [
        ("agent", "pm_dropped", "INTEGER NOT NULL DEFAULT 0"),
        ("agent", "doing", "TEXT NOT NULL DEFAULT ''"),
        ("agent", "doing_ms", "INTEGER NOT NULL DEFAULT 0"),
        ("message", "machine", "TEXT NOT NULL DEFAULT ''"),
    ] {
        add_column(db, table, column, decl).map_err(|e| format!("apply schema: {e}"))?;
    }
    db.execute_batch(ROOM_INDEX_SQL)
        .map_err(|e| format!("apply schema: {e}"))?;
    // Install the reader schema after legacy table rebuilds. Existing remote
    // deliveries retain their origin and expiry even with networking disabled.
    crate::federation::inbox::migrate(db)?;
    crate::coord::migrate(db).map_err(|e| format!("apply coordination schema: {e}"))?;
    Ok(())
}

fn scan_message(row: &Row<'_>) -> rusqlite::Result<Message> {
    Ok(Message {
        id: row.get(0)?,
        at: row.get(1)?,
        sender: row.get(2)?,
        kind: row.get(3)?,
        body: row.get(4)?,
        machine: row.get(5)?,
        room: row.get(6)?,
        origin: if row.as_ref().column_count() > 7 {
            match row.get::<_, Option<String>>(7)? {
                Some(hub_id) => Some(FederationOrigin {
                    hub_id,
                    handle: row.get(8)?,
                }),
                None => None,
            }
        } else {
            None
        },
    })
}

fn scan_agent(row: &Row<'_>) -> rusqlite::Result<Agent> {
    let seat: Option<String> = row.get(1)?;
    let seat = seat.unwrap_or_default();
    Ok(Agent {
        name: row.get(0)?,
        machine: host_of(&seat).to_string(),
        seat,
        last_seen: row.get(2)?,
        last_public_at: row.get(3)?,
        last_private_at: row.get(4)?,
        doing: row.get(5)?,
        doing_at: row.get(6)?,
    })
}

pub(crate) fn agent_by_name_in(db: &Connection, name: &str) -> Result<(Agent, bool), String> {
    one_agent(db, "AgentByName", name)
}

fn query_messages(
    db: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<Message>, String> {
    let mut stmt = db.prepare(sql).map_err(sql_error)?;
    let rows = stmt.query_map(params, scan_message).map_err(sql_error)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(sql_error)?);
    }
    Ok(out)
}

fn query_agents(
    db: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<Agent>, String> {
    let mut stmt = db.prepare(sql).map_err(sql_error)?;
    let rows = stmt.query_map(params, scan_agent).map_err(sql_error)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(sql_error)?);
    }
    Ok(out)
}

fn starts_with(prefix: &str) -> String {
    let mut out = String::new();
    for c in prefix.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

fn one_agent(db: &Connection, statement_name: &str, key: &str) -> Result<(Agent, bool), String> {
    let found = cached(db, statement_name)?
        .query_row(params![key], scan_agent)
        .optional()
        .map_err(sql_error)?;
    Ok(match found {
        Some(agent) => (agent, true),
        None => (Agent::default(), false),
    })
}

fn record_send(
    tx: &Transaction<'_>,
    receipt: &mut SendReceipt,
    message: &Message,
) -> Result<(), String> {
    tx.execute(
        "DELETE FROM send_receipt WHERE accepted_ms<=?",
        params![message.at - RETRY_WINDOW_MS],
    )
    .map_err(sql_error)?;
    let count: i64 = tx
        .query_row("SELECT count(*) FROM send_receipt", [], |row| row.get(0))
        .map_err(sql_error)?;
    if count >= 10000 {
        return Err("quota reached".into());
    }
    tx.execute(
        "INSERT INTO send_receipt(scope,destination,client_id,fingerprint,message_id,accepted_ms) VALUES(?,?,?,?,?,?)",
        params![
            receipt.scope,
            receipt.destination,
            receipt.key,
            receipt.fingerprint,
            message.id,
            message.at
        ],
    )
    .map_err(sql_error)?;
    receipt.message_id = message.id;
    receipt.accepted = message.at;
    Ok(())
}

fn insert_once_tx(
    tx: &Transaction<'_>,
    mut message: Message,
    recipients: &[String],
    receipt: Option<&mut SendReceipt>,
) -> Result<Message, String> {
    let seat: Option<String> = cached(tx, "AgentSeat")?
        .query_row(params![message.sender], |row| row.get(0))
        .optional()
        .map_err(sql_error)?
        .flatten();
    let seat = seat.unwrap_or_default();
    message.machine = host_of(&seat).to_string();
    cached(tx, "InsertMessage")?
        .execute(params![
            message.at,
            message.sender,
            message.kind,
            message.body,
            message.machine,
            message.room
        ])
        .map_err(sql_error)?;
    message.id = tx.last_insert_rowid();
    if let Some(receipt) = receipt {
        record_send(tx, receipt, &message)?;
    }
    let sent = if message.kind == "pm" {
        let mut insert = cached(tx, "InsertDelivery")?;
        for recipient in recipients {
            insert
                .execute(params![message.id, recipient])
                .map_err(sql_error)?;
        }
        "SetLastPrivate"
    } else {
        "SetLastPublic"
    };
    cached(tx, sent)?
        .execute(params![message.at, message.sender])
        .map_err(sql_error)?;
    Ok(message)
}

fn drop_overflow(tx: &Transaction<'_>) -> Result<i64, String> {
    let mut stmt = cached(tx, "UnreadOverflow")?;
    let rows = stmt
        .query_map(
            params![MAX_UNREAD_PER_RECIPIENT, MAX_UNREAD_PER_RECIPIENT],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .map_err(sql_error)?;
    let mut over = Vec::new();
    for row in rows {
        over.push(row.map_err(sql_error)?);
    }
    drop(stmt);
    if over.is_empty() {
        return Ok(0);
    }
    for (recipient, excess) in over {
        let n = tx
            .execute(
                statement("DropOldestUnread")?,
                params![recipient, recipient, excess],
            )
            .map_err(sql_error)? as i64;
        tx.execute(statement("AddPMDropped")?, params![n, recipient])
            .map_err(sql_error)?;
    }
    tx.execute(statement("PruneOrphanPMs")?, [])
        .map_err(sql_error)
        .map(|n| n as i64)
}

/// Constructors and persistence operations supplied by the SQLite store.
impl Hub {
    /// Opens a file-backed hub database and applies every chat migration.
    ///
    /// The database file and WAL side files are private on Unix. The connection
    /// uses WAL, synchronous NORMAL, foreign keys and a two-second busy timeout.
    /// Coordination tables are migrated through `coord::migrate`; this function
    /// does not start network or daemon state.
    pub(crate) fn open(path: &Path, settings: Settings) -> Result<Self, String> {
        let mut db = open_connection(path)?;
        migrate_chat(&mut db)?;
        Ok(Hub::new(db, settings))
    }

    /// Opens a private in-memory hub database for tests and isolated fixtures.
    #[cfg(test)]
    pub(crate) fn open_memory(settings: Settings) -> Result<Self, String> {
        let mut db = memory_connection()?;
        migrate_chat(&mut db)?;
        Ok(Hub::new(db, settings))
    }

    pub(crate) fn db_upsert_agent(
        &mut self,
        name: &str,
        seat: &str,
        now: i64,
    ) -> Result<(), String> {
        let tx = self.db.transaction().map_err(sql_error)?;
        let current: Option<Option<String>> = tx
            .query_row(statement("AgentSeat")?, params![name], |row| row.get(0))
            .optional()
            .map_err(sql_error)?;
        let exists = current.is_some();
        let current = current.flatten().unwrap_or_default();
        if crate::federation::bindings::is_scoped_seat(&current) && current != seat {
            return Err("name taken".into());
        }
        if exists
            && !seat.is_empty()
            && !current.is_empty()
            && shared_seat(&current) != shared_seat(seat)
        {
            return Err("name taken".into());
        }
        let rebound = !seat.is_empty() && exists && current.is_empty();
        if !seat.is_empty() {
            // Unwatched clients sharing one seat can retain distinct names
            // and hooks. A later assignment of the unbound name must never
            // deliver the new owner's PMs to those old hooks after restart.
            if rebound {
                tx.execute(statement("DropNameBindings")?, [name])
                    .map_err(sql_error)?;
            }
            tx.execute(statement("ReleaseSeat")?, params![seat, name])
                .map_err(sql_error)?;
        }
        if !exists {
            tx.execute(statement("InsertAgent")?, params![name, seat, now])
                .map_err(sql_error)?;
            tx.execute(statement("JoinAll")?, params![name])
                .map_err(sql_error)?;
        } else {
            tx.execute(statement("UpdateAgent")?, params![name, now, seat, name])
                .map_err(sql_error)?;
        }
        tx.commit().map_err(sql_error)?;
        if rebound {
            self.chat.rebound_name = Some(name.to_owned());
        }
        Ok(())
    }

    pub(crate) fn db_agent(&self, name: &str) -> Result<(Agent, bool), String> {
        one_agent(&self.db, "AgentByName", name)
    }

    pub(crate) fn db_agent_by_seat(&self, seat: &str) -> Result<(Agent, bool), String> {
        if seat.is_empty() {
            return Ok((Agent::default(), false));
        }
        one_agent(&self.db, "AgentBySeat", seat)
    }

    pub(crate) fn db_agents(
        &self,
        room: &str,
        since: i64,
        prefix: &str,
        limit: i64,
    ) -> Result<Vec<Agent>, String> {
        query_agents(
            &self.db,
            statement("Agents")?,
            params![since, starts_with(prefix), room, limit],
        )
    }

    pub(crate) fn db_agents_page(
        &self,
        room: &str,
        since: i64,
        offset: i64,
        limit: i64,
    ) -> Result<Vec<Agent>, String> {
        query_agents(
            &self.db,
            statement("AgentsPage")?,
            params![since, room, limit, offset],
        )
    }

    pub(crate) fn db_agent_count(
        &self,
        room: &str,
        since: i64,
        prefix: &str,
    ) -> Result<i64, String> {
        self.db
            .query_row(
                statement("AgentCount")?,
                params![since, starts_with(prefix), room],
                |row| row.get(0),
            )
            .map_err(sql_error)
    }

    pub(crate) fn db_touch(&mut self, name: &str, now: i64) -> Result<(), String> {
        self.db
            .execute(statement("Touch")?, params![now, name])
            .map_err(sql_error)?;
        Ok(())
    }

    pub(crate) fn db_set_doing(&mut self, name: &str, doing: &str, now: i64) -> Result<(), String> {
        let when = if doing.is_empty() { 0 } else { now };
        self.db
            .execute(statement("SetDoing")?, params![doing, when, name])
            .map_err(sql_error)?;
        Ok(())
    }

    pub(crate) fn db_topic(&self, room: &str) -> Result<Topic, String> {
        let topic = self
            .db
            .query_row(statement("Topic")?, params![room], |row| {
                Ok(Topic {
                    text: row.get(0)?,
                    setter: row.get(1)?,
                    at: row.get(2)?,
                    machine: row.get(3)?,
                })
            })
            .optional()
            .map_err(sql_error)?;
        Ok(topic.unwrap_or_default())
    }

    pub(crate) fn db_set_topic(&mut self, room: &str, topic: &Topic) -> Result<(), String> {
        if topic.text.is_empty() {
            self.db
                .execute(statement("ClearTopic")?, params![room])
                .map_err(sql_error)?;
        } else {
            self.db
                .execute(
                    statement("SetTopic")?,
                    params![room, topic.text, topic.setter, topic.at, topic.machine],
                )
                .map_err(sql_error)?;
        }
        Ok(())
    }

    pub(crate) fn db_rooms(&self, name: &str) -> Result<Vec<(String, i64)>, String> {
        let mut stmt = self.db.prepare(statement("Rooms")?).map_err(sql_error)?;
        let rows = stmt
            .query_map(params![name], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(sql_error)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(sql_error)?);
        }
        Ok(out)
    }

    pub(crate) fn db_join(&mut self, name: &str, room: &str, cursor: i64) -> Result<(), String> {
        self.db
            .execute(statement("Join")?, params![name, room, cursor])
            .map_err(sql_error)?;
        Ok(())
    }

    pub(crate) fn db_leave(&mut self, name: &str, room: &str) -> Result<(), String> {
        self.db
            .execute(statement("Leave")?, params![name, room])
            .map_err(sql_error)?;
        Ok(())
    }

    pub(crate) fn db_room_list(&self, since: i64) -> Result<Vec<(String, i64)>, String> {
        let mut stmt = self.db.prepare(statement("RoomList")?).map_err(sql_error)?;
        let rows = stmt
            .query_map(params![since], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(sql_error)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(sql_error)?);
        }
        Ok(out)
    }

    pub(crate) fn db_room_count(&self) -> Result<i64, String> {
        self.db
            .query_row(statement("RoomCount")?, [], |row| row.get(0))
            .map_err(sql_error)
    }

    pub(crate) fn db_insert_room(
        &mut self,
        room: &str,
        sender: &str,
        body: &str,
        now: i64,
    ) -> Result<Message, String> {
        self.db_insert_once(
            Message {
                at: now,
                sender: sender.into(),
                kind: "room".into(),
                room: room.into(),
                body: body.into(),
                ..Default::default()
            },
            &[],
            None,
        )
    }

    pub(crate) fn db_insert_pm(
        &mut self,
        sender: &str,
        recipients: &[String],
        body: &str,
        now: i64,
    ) -> Result<Message, String> {
        self.db_insert_once(
            Message {
                at: now,
                sender: sender.into(),
                kind: "pm".into(),
                body: body.into(),
                ..Default::default()
            },
            recipients,
            None,
        )
    }

    pub(crate) fn db_insert_once(
        &mut self,
        message: Message,
        recipients: &[String],
        receipt: Option<&mut SendReceipt>,
    ) -> Result<Message, String> {
        let tx = self.db.transaction().map_err(sql_error)?;
        let message = insert_once_tx(&tx, message, recipients, receipt)?;
        tx.commit().map_err(sql_error)?;
        Ok(message)
    }

    pub(crate) fn db_find_send(&self, receipt: &mut SendReceipt, now: i64) -> Result<bool, String> {
        let row = self
            .db
            .query_row(
                "SELECT fingerprint,message_id,accepted_ms FROM send_receipt WHERE scope=? AND destination=? AND client_id=? AND accepted_ms>?",
                params![receipt.scope, receipt.destination, receipt.key, now - RETRY_WINDOW_MS],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?;
        let Some((fingerprint, message_id, accepted)) = row else {
            return Ok(false);
        };
        if fingerprint != receipt.fingerprint {
            return Err("conflicting update".into());
        }
        receipt.message_id = message_id;
        receipt.accepted = accepted;
        Ok(true)
    }

    pub(crate) fn db_unread_pms(
        &mut self,
        recipient: &str,
        now: i64,
        limit: i64,
    ) -> Result<(Vec<Message>, i64, i64), String> {
        let tx = self.db.transaction().map_err(sql_error)?;
        let dropped: i64 = tx
            .query_row(statement("PMDropped")?, params![recipient], |row| {
                row.get(0)
            })
            .map_err(sql_error)?;
        let mut stmt = tx.prepare(statement("UnreadPMs")?).map_err(sql_error)?;
        let rows = stmt
            .query_map(params![recipient, now], scan_message)
            .map_err(sql_error)?;
        let mut messages = Vec::new();
        let mut budget = crate::chat::HookBudget::new(&self.settings);
        let mut skipped = false;
        for row in rows {
            let message = row.map_err(sql_error)?;
            if limit > 0 && message.origin.is_some() && (skipped || !budget.accept(&message)) {
                // Keep remote FIFO while allowing later local mail through.
                skipped = true;
                continue;
            }
            messages.push(message);
            if limit > 0 && messages.len() as i64 == limit {
                break;
            }
        }
        drop(stmt);
        if dropped > 0 {
            tx.execute(statement("ClearPMDropped")?, params![recipient])
                .map_err(sql_error)?;
        }
        {
            let mut mark = cached(&tx, "MarkDelivered")?;
            for message in &messages {
                mark.execute(params![now, recipient, message.id])
                    .map_err(sql_error)?;
            }
        }
        let more = if skipped || (limit > 0 && messages.len() as i64 == limit) {
            tx.query_row(statement("UnreadCount")?, params![recipient, now], |row| {
                row.get(0)
            })
            .map_err(sql_error)?
        } else {
            0
        };
        tx.commit().map_err(sql_error)?;
        Ok((messages, more, dropped))
    }

    pub(crate) fn db_has_unread_pm(&self, recipient: &str) -> Result<bool, String> {
        self.db
            .query_row(
                statement("HasUnreadPM")?,
                params![recipient, self.now],
                |row| row.get(0),
            )
            .map_err(sql_error)
    }

    pub(crate) fn db_room_tail(
        &self,
        room: &str,
        limit: i64,
        skip: i64,
    ) -> Result<Vec<Message>, String> {
        query_messages(
            &self.db,
            statement("RoomTail")?,
            params![room, limit, skip.max(0)],
        )
    }

    pub(crate) fn db_room_since(
        &self,
        room: &str,
        after: i64,
        exclude: &str,
        limit: i64,
    ) -> Result<Vec<Message>, String> {
        query_messages(
            &self.db,
            statement("RoomSince")?,
            params![room, after, exclude, limit],
        )
    }

    pub(crate) fn db_room_count_since(
        &self,
        room: &str,
        after: i64,
        exclude: &str,
    ) -> Result<i64, String> {
        self.db
            .query_row(
                statement("RoomCountSince")?,
                params![room, after, exclude],
                |row| row.get(0),
            )
            .map_err(sql_error)
    }

    pub(crate) fn db_room_between(
        &self,
        room: &str,
        after: i64,
        before: i64,
        exclude: &str,
        limit: i64,
    ) -> Result<Vec<Message>, String> {
        query_messages(
            &self.db,
            statement("RoomBetween")?,
            params![room, after, before, exclude, limit],
        )
    }

    pub(crate) fn db_set_room_cursor(
        &mut self,
        name: &str,
        room: &str,
        id: i64,
    ) -> Result<(), String> {
        self.db
            .execute(statement("SetRoomCursor")?, params![id, name, room])
            .map_err(sql_error)?;
        Ok(())
    }

    pub(crate) fn db_max_room_id(&self, room: &str) -> Result<i64, String> {
        self.db
            .query_row(statement("MaxRoomID")?, params![room], |row| row.get(0))
            .map_err(sql_error)
    }

    pub(crate) fn db_messages_after(
        &self,
        kind: &str,
        name: &str,
        after: i64,
        limit: i64,
    ) -> Result<Vec<Message>, String> {
        match kind {
            "pm" => query_messages(
                &self.db,
                statement("PMsAfter")?,
                params![name, after, self.now, limit],
            ),
            "room" => query_messages(
                &self.db,
                statement("RoomAfter")?,
                params![name, after, limit],
            ),
            _ => Ok(Vec::new()),
        }
    }

    pub(crate) fn db_event_window(
        &self,
        kind: &str,
        name: &str,
        after: i64,
        through: i64,
    ) -> Result<Vec<Message>, String> {
        let mut messages = query_messages(
            &self.db,
            statement("EventWindow")?,
            params![kind, name, after, through, self.now],
        )?;
        for message in &mut messages {
            if message.kind.is_empty() {
                *message = Message {
                    id: message.id,
                    ..Default::default()
                };
            }
        }
        Ok(messages)
    }

    pub(crate) fn db_message_ids(&self) -> Result<(i64, i64), String> {
        self.db
            .query_row(statement("MessageIDs")?, [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .map_err(sql_error)
    }

    pub(crate) fn db_private_since(
        &self,
        sender: &str,
        since: i64,
    ) -> Result<HashMap<String, i64>, String> {
        let mut stmt = self
            .db
            .prepare(statement("PrivateSince")?)
            .map_err(sql_error)?;
        let rows = stmt
            .query_map(params![sender, since], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(sql_error)?;
        let mut out = HashMap::new();
        for row in rows {
            let (recipient, at) = row.map_err(sql_error)?;
            out.insert(recipient, at);
        }
        Ok(out)
    }

    /// Deletes old and excess messages while preserving unread delivery rules.
    ///
    /// Age retention deletes read and unread messages. Count retention applies
    /// separately to each room and to settled private mail, never to unread
    /// private mail. Overflow beyond 500 unread private messages per recipient
    /// is counted in that agent's dropped notice.
    pub(crate) fn prune(&mut self) -> Result<(), String> {
        let now = self.now;
        let keep_hours = self.settings.keep_hours;
        let keep_messages = self.settings.keep_messages;
        self.prune_at(now, keep_hours, keep_messages)?;
        Ok(())
    }

    pub(crate) fn prune_at(
        &mut self,
        now: i64,
        keep_hours: i64,
        keep_messages: i64,
    ) -> Result<i64, String> {
        let tx = self.db.transaction().map_err(sql_error)?;
        let cutoff = now - keep_hours * 3_600_000;
        let mut deleted = cached(&tx, "PruneByAge")?
            .execute(params![cutoff])
            .map_err(sql_error)? as i64;
        deleted += tx.execute(
            "DELETE FROM message WHERE id IN (SELECT message_id FROM federation_message WHERE expires_ms <= ?)",
            [now],
        ).map_err(sql_error)? as i64;
        deleted += drop_overflow(&tx)?;
        deleted += cached(&tx, "PruneByCount")?
            .execute(params![keep_messages.max(1)])
            .map_err(sql_error)? as i64;
        cached(&tx, "PruneTopics")?.execute([]).map_err(sql_error)?;
        tx.commit().map_err(sql_error)?;
        Ok(deleted)
    }

    /// Records which agent name one hook session resolved to.
    ///
    /// Rebinding the same session replaces its earlier name and uses the hub's
    /// current time as its last-use time.
    pub(crate) fn bind_hook_session(&mut self, session: &str, name: &str) -> Result<(), String> {
        let now = self.now;
        self.db
            .execute(statement("BindHookSession")?, params![session, name, now])
            .map_err(sql_error)?;
        Ok(())
    }

    /// Returns every remembered hook-session binding as session to name.
    pub(crate) fn hook_sessions(&self) -> Result<HashMap<String, String>, String> {
        let mut stmt = self
            .db
            .prepare(statement("HookSessions")?)
            .map_err(sql_error)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(sql_error)?;
        let mut out = HashMap::new();
        for row in rows {
            let (session, name) = row.map_err(sql_error)?;
            out.insert(session, name);
        }
        Ok(out)
    }

    /// Deletes hook-session bindings last used before `before` milliseconds.
    pub(crate) fn prune_hook_sessions(&mut self, before: i64) -> Result<i64, String> {
        self.db
            .execute(statement("PruneHookSessions")?, params![before])
            .map_err(sql_error)
            .map(|n| n as i64)
    }

    /// Forgets stale agents without unread private mail unless their names are kept.
    ///
    /// Hook-session bindings and room memberships go with each forgotten agent.
    /// `keep` is compared without ASCII case through the same SQLite collation
    /// rules as agent names. Returns how many agents were deleted.
    pub(crate) fn prune_agents(&mut self, before: i64, keep: &[String]) -> Result<i64, String> {
        let keep_json = serde_json::to_string(keep).map_err(|e| e.to_string())?;
        let tx = self.db.transaction().map_err(sql_error)?;
        let mut stmt = tx.prepare(statement("PruneAgents")?).map_err(sql_error)?;
        let rows = stmt
            .query_map(params![before, keep_json], |row| row.get::<_, String>(0))
            .map_err(sql_error)?;
        let mut gone = Vec::new();
        for row in rows {
            gone.push(row.map_err(sql_error)?);
        }
        drop(stmt);
        for name in &gone {
            tx.execute(statement("DropNameBindings")?, params![name])
                .map_err(sql_error)?;
            tx.execute(statement("DropAgentRooms")?, params![name])
                .map_err(sql_error)?;
        }
        tx.commit().map_err(sql_error)?;
        Ok(gone.len() as i64)
    }

    /// Rebinds `name` from `from` to `to` when it is currently bound to `from`.
    ///
    /// Empty or equal seats change nothing. Because a seat holds at most one
    /// name, the previous holder of `to` is released first.
    pub(crate) fn move_seat(&mut self, name: &str, from: &str, to: &str) -> Result<(), String> {
        if from.is_empty() || to.is_empty() || from == to {
            return Ok(());
        }
        let tx = self.db.transaction().map_err(sql_error)?;
        let current: Option<Option<String>> = tx
            .query_row(statement("AgentSeat")?, params![name], |row| row.get(0))
            .optional()
            .map_err(sql_error)?;
        let Some(current) = current else {
            return Ok(());
        };
        if current.unwrap_or_default() != from {
            return Ok(());
        }
        tx.execute(statement("ReleaseSeat")?, params![to, name])
            .map_err(sql_error)?;
        tx.execute(statement("MoveSeat")?, params![to, name, from])
            .map_err(sql_error)?;
        if shared_seat(from) != shared_seat(to)
            && tx
                .table_exists(None, "federation_owner")
                .map_err(sql_error)?
        {
            crate::federation::status::invalidate_owner(&tx, name)?;
        }
        tx.commit().map_err(sql_error)
    }

    /// Returns the seat bound to `name`, or an empty string for no seat or name.
    pub(crate) fn seat_of(&self, name: &str) -> Result<String, String> {
        let (agent, ok) = self.db_agent(name)?;
        Ok(if ok { agent.seat } else { String::new() })
    }

    /// Unbinds a name and revokes its hook, notice and review routes.
    ///
    /// The agent row, unread mail and room cursors deliberately remain with the
    /// name so another place can resume it. The error `unknown` means no agent
    /// has the name, ignoring ASCII case.
    pub(crate) fn release_name(&mut self, name: &str) -> Result<(), String> {
        let tx = self.db.transaction().map_err(sql_error)?;
        let changed = tx
            .execute(statement("ReleaseName")?, params![name])
            .map_err(sql_error)?;
        if changed == 0 {
            return Err("unknown".into());
        }
        tx.execute("DELETE FROM notice_route WHERE name=?", params![name])
            .map_err(sql_error)?;
        tx.execute("DELETE FROM review_binding WHERE name=?", params![name])
            .map_err(sql_error)?;
        tx.execute(statement("DropNameBindings")?, params![name])
            .map_err(sql_error)?;
        tx.commit().map_err(sql_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Settings;
    use rusqlite::params;

    const T0: i64 = 1_700_000_000_000;

    fn memory_hub() -> Hub {
        let mut hub = Hub::open_memory(Settings::default()).unwrap();
        hub.now = T0;
        hub
    }

    fn bodies(messages: &[Message]) -> Vec<String> {
        messages
            .iter()
            .map(|message| message.body.clone())
            .collect()
    }

    fn lines(messages: &[Message]) -> Vec<String> {
        messages.iter().map(Message::line).collect()
    }

    #[test]
    fn parses_every_named_statement() {
        let parsed = parse_queries(QUERIES_SQL).unwrap();
        let markers = QUERIES_SQL
            .lines()
            .filter(|line| line.trim_start().starts_with(NAME_MARKER))
            .count();
        assert_eq!(parsed.len(), markers);
        assert_eq!(markers, 56);
        assert!(parsed["AgentSeat"].contains("SELECT seat FROM agent"));
        assert!(parsed["EventWindow"].contains("LEFT JOIN"));
        assert!(parse_queries("-- name: one\nSELECT 1;\n-- name: one\nSELECT 2;\n").is_err());
        assert!(parse_queries("-- name: empty\n-- name: next\nSELECT 1;").is_err());
    }

    #[test]
    fn agents_rebind_caselessly_and_keep_machine_from_seat() {
        let mut hub = memory_hub();
        hub.db_upsert_agent("Fox", "@host1/cwd:/w#dcbe4907", T0)
            .unwrap();
        hub.db_upsert_agent("dog", "cwd:/work", T0).unwrap();

        let (agent, found) = hub.db_agent("FOX").unwrap();
        assert!(found);
        assert_eq!(agent.name, "Fox");
        assert_eq!(agent.machine, "host1");
        assert_eq!(agent.seat, "@host1/cwd:/w#dcbe4907");
        let (same, found) = hub.db_agent_by_seat("@host1/cwd:/w#dcbe4907").unwrap();
        assert!(found);
        assert_eq!(same.name, "Fox");

        hub.db_upsert_agent("fox", "@host1/cwd:/w#2fe7c71c", T0 + 1)
            .unwrap();
        let (moved, _) = hub.db_agent("fox").unwrap();
        assert_eq!(moved.seat, "@host1/cwd:/w#2fe7c71c");
        assert!(!hub.db_agent_by_seat("@host1/cwd:/w#dcbe4907").unwrap().1);

        assert_eq!(
            hub.db_upsert_agent("dog", "@host2/cwd:/w", T0 + 2),
            Err("name taken".into())
        );
        let (dog, _) = hub.db_agent("dog").unwrap();
        assert_eq!(dog.seat, "cwd:/work");
    }

    #[test]
    fn same_place_rebinding_reuses_the_name() {
        let mut hub = memory_hub();
        let seat = "@host/tty:/dev/pts/1#abcdef01";
        hub.db_upsert_agent("Fox", seat, T0).unwrap();
        let suffixless = "@host/tty:/dev/pts/1#12345678";
        hub.db_upsert_agent("Fox", suffixless, T0 + 1).unwrap();
        let (agent, _) = hub.db_agent("fox").unwrap();
        assert_eq!(agent.seat, suffixless);
    }

    #[test]
    fn room_reads_cursors_counts_and_topics_match_the_store_contract() {
        let mut hub = memory_hub();
        hub.db_upsert_agent("fox", "s1", T0).unwrap();
        hub.db_upsert_agent("dog", "s2", T0).unwrap();
        hub.db_join("fox", "team", 0).unwrap();
        for body in ["r1", "r2", "r3", "r4"] {
            hub.db_insert_room("all", "fox", body, T0).unwrap();
        }
        hub.db_insert_room("team", "dog", "t1", T0).unwrap();

        let tail = hub.db_room_tail("all", 2, 0).unwrap();
        assert_eq!(bodies(&tail), ["r3", "r4"]);
        assert_eq!(
            bodies(&hub.db_room_tail("all", 2, 2).unwrap()),
            ["r1", "r2"]
        );
        let since = hub.db_room_since("all", tail[0].id - 1, "dog", 10).unwrap();
        assert_eq!(bodies(&since), ["r3", "r4"]);
        assert_eq!(hub.db_room_count_since("all", 0, "fox").unwrap(), 0);
        assert_eq!(hub.db_room_count_since("all", 0, "dog").unwrap(), 4);
        let between = hub
            .db_room_between("all", 0, tail[1].id, "dog", 10)
            .unwrap();
        assert_eq!(bodies(&between), ["r3", "r2", "r1"]);

        hub.db_set_room_cursor("fox", "team", 7).unwrap();
        assert_eq!(
            hub.db_rooms("FOX").unwrap(),
            [("all".into(), 0), ("team".into(), 7)]
        );
        hub.db_leave("fox", "team").unwrap();
        assert_eq!(hub.db_rooms("fox").unwrap(), [("all".into(), 0)]);

        let topic = Topic {
            text: "goal".into(),
            setter: "fox".into(),
            machine: "box".into(),
            at: T0,
        };
        hub.db_set_topic("team", &topic).unwrap();
        assert_eq!(hub.db_topic("team").unwrap(), topic);
        hub.db_set_topic("team", &Topic::default()).unwrap();
        assert_eq!(hub.db_topic("team").unwrap(), Topic::default());
    }

    #[test]
    fn private_mail_is_unread_once_then_settled() {
        let mut hub = memory_hub();
        hub.db_upsert_agent("fox", "s1", T0).unwrap();
        hub.db_upsert_agent("dog", "s2", T0).unwrap();
        let first = hub.db_insert_pm("fox", &["dog".into()], "one", T0).unwrap();
        let second = hub
            .db_insert_pm("fox", &["dog".into()], "two", T0 + 1)
            .unwrap();
        assert!(hub.db_has_unread_pm("DOG").unwrap());

        let (messages, more, dropped) = hub.db_unread_pms("dog", T0 + 2, 1).unwrap();
        assert_eq!(bodies(&messages), ["one"]);
        assert_eq!(more, 1);
        assert_eq!(dropped, 0);
        assert!(hub.db_has_unread_pm("dog").unwrap());
        let (messages, more, _) = hub.db_unread_pms("dog", T0 + 3, 0).unwrap();
        assert_eq!(bodies(&messages), ["two"]);
        assert_eq!(more, 0);
        assert!(!hub.db_has_unread_pm("dog").unwrap());
        assert!(first.id < second.id);

        let after = hub.db_messages_after("pm", "dog", 0, 10).unwrap();
        assert_eq!(bodies(&after), ["one", "two"]);
        let private = hub.db_private_since("fox", T0).unwrap();
        assert_eq!(private.get("dog"), Some(&(T0 + 1)));
    }

    #[test]
    fn private_messages_deduplicate_recipients_and_are_delivered_once() {
        let mut hub = memory_hub();
        for (name, seat) in [("fox", "s1"), ("dog", "s2"), ("cat", "s3"), ("owl", "s4")] {
            hub.db_upsert_agent(name, seat, T0).unwrap();
        }
        let message = hub
            .db_insert_pm(
                "fox",
                &["dog".into(), "cat".into(), "dog".into(), "owl".into()],
                "meet at noon",
                T0,
            )
            .unwrap();
        assert_ne!(message.id, 0);
        assert_eq!(message.kind, "pm");
        assert_eq!(message.sender, "fox");
        assert_eq!(message.line(), "pm fox: meet at noon");
        let rows: i64 = hub
            .db
            .query_row("SELECT count(*) FROM delivery", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 3);
        for name in ["dog", "cat", "owl"] {
            assert!(hub.db_has_unread_pm(name).unwrap(), "{name}");
        }
        assert!(!hub.db_has_unread_pm("fox").unwrap());
        let (messages, more, dropped) = hub.db_unread_pms("dog", T0 + 60_000, 0).unwrap();
        assert_eq!(bodies(&messages), ["meet at noon"]);
        assert_eq!((more, dropped), (0, 0));
        assert!(!hub.db_has_unread_pm("dog").unwrap());
        assert!(hub.db_has_unread_pm("cat").unwrap());
    }

    #[test]
    fn unread_private_limit_pages_new_arrivals_and_exact_limits() {
        let mut hub = memory_hub();
        hub.db_upsert_agent("fox", "s1", T0).unwrap();
        hub.db_upsert_agent("dog", "s2", T0).unwrap();
        let send = |hub: &mut Hub, from: i32, to: i32| {
            for index in from..=to {
                hub.db_insert_pm("fox", &["dog".into()], &format!("p{index}"), T0)
                    .unwrap();
            }
        };
        send(&mut hub, 1, 25);
        let (messages, more, _) = hub.db_unread_pms("dog", T0 + 60_000, 20).unwrap();
        assert_eq!(messages.len(), 20);
        assert_eq!(messages[0].body, "p1");
        assert_eq!(messages[19].body, "p20");
        assert_eq!(more, 5);
        send(&mut hub, 26, 26);
        let (messages, more, _) = hub.db_unread_pms("dog", T0 + 60_000, 20).unwrap();
        assert_eq!(
            bodies(&messages),
            ["p21", "p22", "p23", "p24", "p25", "p26"]
        );
        assert_eq!(more, 0);
        let (messages, more, _) = hub.db_unread_pms("dog", T0 + 60_000, 20).unwrap();
        assert!(messages.is_empty());
        assert_eq!(more, 0);
        send(&mut hub, 27, 46);
        let (messages, more, _) = hub.db_unread_pms("dog", T0 + 60_000, 20).unwrap();
        assert_eq!(messages.len(), 20);
        assert_eq!(more, 0);
        assert!(!hub.db_has_unread_pm("dog").unwrap());
    }

    #[test]
    fn unread_overflow_drops_oldest_and_reports_count_once() {
        let mut hub = memory_hub();
        hub.db_upsert_agent("fox", "s1", T0).unwrap();
        hub.db_upsert_agent("dog", "s2", T0).unwrap();
        for index in 0..501 {
            hub.db_insert_pm("fox", &["dog".into()], &format!("m{index}"), T0 + index)
                .unwrap();
        }
        assert_eq!(hub.prune_at(T0 + 1000, 24, 1000).unwrap(), 1);
        let (messages, more, dropped) = hub.db_unread_pms("dog", T0 + 1001, 0).unwrap();
        assert_eq!(dropped, 1);
        assert_eq!(more, 0);
        assert_eq!(messages.len(), 500);
        assert_eq!(messages[0].body, "m1");
        let (_, _, dropped) = hub.db_unread_pms("dog", T0 + 1002, 0).unwrap();
        assert_eq!(dropped, 0);
    }

    #[test]
    fn pruning_uses_age_count_rooms_and_unread_rules() {
        let mut hub = memory_hub();
        hub.db_upsert_agent("fox", "s1", T0).unwrap();
        hub.db_upsert_agent("dog", "s2", T0).unwrap();
        for index in 0..5 {
            hub.db_insert_room("all", "fox", &format!("r{index}"), T0 + index)
                .unwrap();
        }
        hub.db_insert_pm("fox", &["dog".into()], "unread", T0 + 10)
            .unwrap();
        let now = T0 + 25 * 3_600_000;
        let deleted = hub.prune_at(now, 24, 3).unwrap();
        assert_eq!(deleted, 6);
        assert!(hub.db_room_tail("all", 10, 0).unwrap().is_empty());
        assert_eq!(
            bodies(&hub.db_unread_pms("dog", now, 0).unwrap().0),
            Vec::<String>::new()
        );

        for index in 0..5 {
            hub.db_insert_room("all", "fox", &format!("n{index}"), now + index)
                .unwrap();
        }
        hub.db_insert_pm("fox", &["dog".into()], "keep unread", now + 10)
            .unwrap();
        let deleted = hub.prune_at(now + 100, 24, 3).unwrap();
        assert_eq!(deleted, 2);
        assert_eq!(
            bodies(&hub.db_room_tail("all", 10, 0).unwrap()),
            ["n2", "n3", "n4"]
        );
        assert!(hub.db_has_unread_pm("dog").unwrap());
    }

    #[test]
    fn bindings_move_release_and_prune_without_losing_unread_mail() {
        let mut hub = memory_hub();
        hub.db_upsert_agent("fox", "s1", T0).unwrap();
        hub.db_upsert_agent("dog", "s2", T0).unwrap();
        hub.bind_hook_session("session-1", "fox").unwrap();
        hub.bind_hook_session("session-1", "dog").unwrap();
        assert_eq!(hub.hook_sessions().unwrap()["session-1"], "dog");
        assert_eq!(hub.seat_of("FOX").unwrap(), "s1");

        hub.move_seat("fox", "s1", "s3").unwrap();
        assert_eq!(hub.seat_of("fox").unwrap(), "s3");
        hub.move_seat("fox", "s1", "s4").unwrap();
        assert_eq!(hub.seat_of("fox").unwrap(), "s3");

        hub.release_name("FOX").unwrap();
        assert_eq!(hub.seat_of("fox").unwrap(), "");
        hub.release_name("fox").unwrap();
        assert_eq!(hub.hook_sessions().unwrap().len(), 1);

        assert_eq!(hub.prune_hook_sessions(T0 + 1).unwrap(), 1);
        hub.db_insert_pm("dog", &["fox".into()], "unread", T0)
            .unwrap();
        assert_eq!(hub.prune_agents(T0 + 10, &[]).unwrap(), 1);
        let (_, found) = hub.db_agent("fox").unwrap();
        assert!(found, "unread private mail keeps the addressee");
        let (_, found) = hub.db_agent("dog").unwrap();
        assert!(!found);
    }

    #[test]
    fn send_receipts_reconcile_conflict_and_expire() {
        let mut hub = memory_hub();
        hub.db_upsert_agent("fox", "s1", T0).unwrap();
        hub.db_upsert_agent("dog", "s2", T0).unwrap();
        let mut receipt = SendReceipt {
            scope: "machine".into(),
            destination: "dog".into(),
            key: "client-1".into(),
            fingerprint: "aa".into(),
            ..Default::default()
        };
        let message = hub
            .db_insert_once(
                Message {
                    at: T0,
                    sender: "fox".into(),
                    kind: "pm".into(),
                    body: "hello".into(),
                    ..Default::default()
                },
                &["dog".into()],
                Some(&mut receipt),
            )
            .unwrap();
        assert_eq!(receipt.message_id, message.id);
        assert_eq!(receipt.accepted, T0);
        assert!(hub.db_find_send(&mut receipt, T0 + 1).unwrap());

        receipt.fingerprint = "bb".into();
        assert_eq!(
            hub.db_find_send(&mut receipt, T0 + 1),
            Err("conflicting update".into())
        );
        receipt.fingerprint = "aa".into();
        hub.db
            .execute(
                "UPDATE send_receipt SET accepted_ms=? WHERE client_id='client-1'",
                params![T0 - RETRY_WINDOW_MS],
            )
            .unwrap();
        assert!(!hub.db_find_send(&mut receipt, T0).unwrap());
    }

    #[test]
    fn messages_keep_the_machine_the_sender_had_when_sent() {
        let mut hub = memory_hub();
        hub.db_upsert_agent("owl", "@spoke1/tmux:%1", T0).unwrap();
        hub.db_upsert_agent("bob", "@hub/tmux:%1", T0).unwrap();
        hub.db_insert_room("all", "owl", "from the spoke", T0)
            .unwrap();
        hub.db_insert_pm("owl", &["bob".into()], "psst", T0)
            .unwrap();
        hub.db
            .execute("UPDATE agent SET seat='@elsewhere/x' WHERE name='owl'", [])
            .unwrap();
        assert_eq!(
            lines(&hub.db_room_tail("all", 10, 0).unwrap()),
            ["room owl@spoke1: from the spoke"]
        );
        assert_eq!(
            lines(&hub.db_unread_pms("bob", T0, 0).unwrap().0),
            ["pm owl@spoke1: psst"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn relative_file_prefix_is_a_literal_database_path() {
        const CHILD: &str = "MAIRC_TEST_LITERAL_FILENAME";
        let path = Path::new("file:actual.db?mode=memory");
        if std::env::var_os(CHILD).is_some() {
            let db = open_connection(path).unwrap();
            db.execute_batch("CREATE TABLE proof(x)").unwrap();
            return;
        }
        // A child owns the temporary working directory. Other tests keep theirs.
        let dir = tempfile::tempdir().unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .current_dir(dir.path())
            .env(CHILD, "1")
            .args([
                "--exact",
                "store::tests::relative_file_prefix_is_a_literal_database_path",
            ])
            .status()
            .unwrap();
        assert!(result.success());
        let db = open_connection(&dir.path().join(path)).unwrap();
        db.prepare("SELECT x FROM proof").unwrap();
        assert!(!dir.path().join("actual.db").exists());
    }

    #[test]
    fn file_backed_store_keeps_data_and_pragmas() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(not(windows))]
        let path = dir.path().join("odd name #1 100%?.db");
        #[cfg(windows)]
        let path = dir.path().join("odd name #1 100%.db");
        {
            let mut hub = Hub::open(&path, Settings::default()).unwrap();
            hub.now = T0;
            hub.db_upsert_agent("fox", "cwd:/work", T0).unwrap();
            hub.db_insert_room("all", "fox", "still here", T0).unwrap();
            let mode: String = hub
                .db
                .query_row("PRAGMA journal_mode", [], |row| row.get(0))
                .unwrap();
            assert_eq!(mode, "wal");
            let foreign_keys: bool = hub
                .db
                .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
                .unwrap();
            assert!(foreign_keys);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                for suffix in ["", "-wal", "-shm"] {
                    let file = Path::new(&format!("{}{suffix}", path.display())).to_path_buf();
                    assert_eq!(
                        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                        0o600,
                        "{}",
                        file.display()
                    );
                }
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for suffix in ["", "-wal", "-shm"] {
                let file = Path::new(&format!("{}{suffix}", path.display())).to_path_buf();
                if file.exists() {
                    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644))
                        .unwrap();
                }
            }
        }
        let mut hub = Hub::open(&path, Settings::default()).unwrap();
        hub.db_upsert_agent("fox", "cwd:/work", T0 + 1).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for suffix in ["", "-wal", "-shm"] {
                let file = Path::new(&format!("{}{suffix}", path.display())).to_path_buf();
                assert_eq!(
                    std::fs::metadata(&file).unwrap().permissions().mode() & 0o077,
                    0,
                    "{}",
                    file.display()
                );
            }
        }
        let (agent, found) = hub.db_agent_by_seat("cwd:/work").unwrap();
        assert!(found);
        assert_eq!(agent.name, "fox");
        assert_eq!(
            bodies(&hub.db_room_tail("all", 10, 0).unwrap()),
            ["still here"]
        );
    }

    #[test]
    fn uri_significant_characters_in_database_paths_are_literal() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "odd name #1 100%.db",
            "literal%23%25.db",
            "literal%23%25%3f.db",
            #[cfg(not(windows))]
            "odd name #1 100%?.db",
        ] {
            let path = dir.path().join(name);
            {
                let mut hub = Hub::open(&path, Settings::default()).unwrap();
                hub.db_upsert_agent("fox", "seat", T0).unwrap();
            }
            assert!(path.exists(), "{}", path.display());
            let hub = Hub::open(&path, Settings::default()).unwrap();
            assert!(hub.db_agent("fox").unwrap().1);
        }
        assert!(
            !dir.path().join("literal#%.db").exists() && !dir.path().join("literal#%?.db").exists(),
            "percent escapes must not be decoded as a URI"
        );
    }

    #[test]
    fn old_database_is_moved_to_rooms_and_caseless_tables_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch(
                "CREATE TABLE agent (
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
                INSERT INTO hook_session VALUES ('sess', 'dog', 1);",
            )
            .unwrap();
        }
        for open in 1..=2 {
            let mut hub = Hub::open(&path, Settings::default()).unwrap();
            let ddl: String = hub
                .db
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE name='delivery'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert!(ddl.contains("COLLATE NOCASE"), "{ddl}");
            let (agents, messages, deliveries): (i64, i64, i64) = hub
                .db
                .query_row(
                    "SELECT (SELECT COUNT(*) FROM agent),(SELECT COUNT(*) FROM message),(SELECT COUNT(*) FROM delivery)",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
            assert_eq!((agents, messages, deliveries), (2, 3, 2), "open {open}");
            let (agent, found) = hub.db_agent("FOX").unwrap();
            assert!(found);
            assert_eq!(agent.name, "fox");
            assert_eq!(hub.db_rooms("FOX").unwrap(), [("all".into(), 1)]);
            assert_eq!(bodies(&hub.db_room_tail("all", 10, 0).unwrap()), ["hello"]);
            assert!(hub.db_has_unread_pm("Dog").unwrap());
            if open == 2 {
                let message = hub.db_insert_room("all", "Fox", "new", T0).unwrap();
                assert_eq!(message.id, 5, "an old autoincrement id was reused");
            }
        }
    }

    fn seat_of(hub: &Hub, name: &str) -> String {
        let (agent, found) = hub.db_agent(name).unwrap();
        assert!(found);
        agent.seat
    }

    #[test]
    fn hook_session_bindings_survive_reopen_and_prune_by_last_use() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bindings.db");
        {
            let mut hub = Hub::open(&path, Settings::default()).unwrap();
            assert!(hub.hook_sessions().unwrap().is_empty());
            hub.now = T0;
            hub.bind_hook_session("sess-a", "fox").unwrap();
            hub.now = T0 + 3_600_000;
            hub.bind_hook_session("sess-b", "dog").unwrap();
            hub.now = T0 + 7_200_000;
            hub.bind_hook_session("sess-a", "owl").unwrap();
        }
        let mut hub = Hub::open(&path, Settings::default()).unwrap();
        let got = hub.hook_sessions().unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got["sess-a"], "owl");
        assert_eq!(got["sess-b"], "dog");
        assert_eq!(hub.prune_hook_sessions(T0 + 5_400_000).unwrap(), 1);
        let got = hub.hook_sessions().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got["sess-a"], "owl");
    }

    #[test]
    fn private_since_is_per_recipient_and_inclusive() {
        let mut hub = memory_hub();
        for (index, name) in ["alice", "bob", "carol", "dave"].iter().enumerate() {
            hub.db_upsert_agent(name, &format!("seat{index}"), T0)
                .unwrap();
        }
        hub.db_insert_pm("alice", &["bob".into()], "x", T0).unwrap();
        hub.db_insert_pm("alice", &["bob".into(), "carol".into()], "x", T0 + 10_000)
            .unwrap();
        hub.db_insert_pm("alice", &["dave".into()], "x", T0 - 3_600_000)
            .unwrap();
        hub.db_insert_pm("bob", &["alice".into(), "carol".into()], "x", T0 + 20_000)
            .unwrap();
        hub.db_insert_room("all", "alice", "room", T0 + 30_000)
            .unwrap();
        let got = hub.db_private_since("alice", T0 - 60_000).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got["bob"], T0 + 10_000);
        assert_eq!(got["carol"], T0 + 10_000);
        assert_eq!(hub.db_private_since("alice", T0 + 10_000).unwrap().len(), 2);
        assert!(
            hub.db_private_since("alice", T0 + 11_000)
                .unwrap()
                .is_empty()
        );
        assert!(
            hub.db_private_since("carol", T0 - 3_600_000)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn move_and_upsert_seats_follow_the_shared_place_contract() {
        let mut hub = memory_hub();
        hub.db_upsert_agent("fox", "tmux:%1", T0).unwrap();
        hub.db_upsert_agent("dog", "tmux:%2", T0).unwrap();
        hub.move_seat("fox", "tmux:%1", "@pc/tmux:%1").unwrap();
        assert_eq!(seat_of(&hub, "fox"), "@pc/tmux:%1");
        hub.move_seat("fox", "tmux:%9", "@elsewhere/x").unwrap();
        assert_eq!(seat_of(&hub, "fox"), "@pc/tmux:%1");
        hub.move_seat("cat", "@pc/tmux:%1", "tmux:%3").unwrap();
        assert_eq!(seat_of(&hub, "dog"), "tmux:%2");
        hub.move_seat("fox", "@pc/tmux:%1", "tmux:%2").unwrap();
        assert_eq!(seat_of(&hub, "fox"), "tmux:%2");
        assert_eq!(seat_of(&hub, "dog"), "");

        let mut hub = memory_hub();
        hub.db_upsert_agent("fox", "@pc/cwd:/w#dcbe4907", T0)
            .unwrap();
        hub.db_upsert_agent("fox", "@pc/cwd:/w#2fe7c71c", T0 + 1)
            .unwrap();
        assert_eq!(seat_of(&hub, "fox"), "@pc/cwd:/w#2fe7c71c");
        hub.db_upsert_agent("fox", "@pc/cwd:/w", T0 + 2).unwrap();
        assert_eq!(seat_of(&hub, "fox"), "@pc/cwd:/w");
        assert_eq!(
            hub.db_upsert_agent("fox", "@pc/cwd:/x#dcbe4907", T0 + 3),
            Err("name taken".into())
        );
        assert_eq!(
            hub.db_upsert_agent("fox", "@laptop/cwd:/w", T0 + 4),
            Err("name taken".into())
        );
        hub.db_upsert_agent("fox", "tmux:%1", T0).unwrap_err();
        hub.db_upsert_agent("dog", "", T0).unwrap();
        hub.db_upsert_agent("dog", "tmux:%9", T0 + 1).unwrap();
        assert_eq!(seat_of(&hub, "dog"), "tmux:%9");
        hub.db_upsert_agent("dog", "", T0 + 2).unwrap();
        assert_eq!(seat_of(&hub, "dog"), "tmux:%9");
        hub.db_upsert_agent("owl", "tmux:%9", T0 + 3).unwrap();
        assert_eq!(seat_of(&hub, "dog"), "");
        assert_eq!(seat_of(&hub, "owl"), "tmux:%9");
    }

    #[test]
    fn release_keeps_unread_mail_for_the_next_holder() {
        let mut hub = memory_hub();
        hub.db_upsert_agent("bob", "@pc/cwd:/old", T0).unwrap();
        hub.db_upsert_agent("owl", "@pc/cwd:/owl", T0).unwrap();
        hub.db_insert_pm("owl", &["bob".into()], "unread", T0)
            .unwrap();
        hub.bind_hook_session("sess-bob", "bob").unwrap();
        hub.bind_hook_session("sess-owl", "owl").unwrap();
        assert_eq!(hub.release_name("nobody"), Err("unknown".into()));
        hub.release_name("BOB").unwrap();
        assert_eq!(seat_of(&hub, "bob"), "");
        let sessions = hub.hook_sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions["sess-owl"], "owl");
        hub.db_upsert_agent("bob", "@pc/cwd:/new", T0).unwrap();
        assert!(hub.db_has_unread_pm("bob").unwrap());
    }

    #[test]
    fn agent_lookup_pagination_prefixes_and_send_times_are_exact() {
        let mut hub = memory_hub();
        assert!(!hub.db_agent("nobody").unwrap().1);
        assert!(!hub.db_agent_by_seat("").unwrap().1);
        hub.db_upsert_agent("fox", "tty:/dev/pts/3", T0).unwrap();
        hub.db_upsert_agent("dog", "", T0 + 1_000).unwrap();
        hub.db_upsert_agent("old", "", T0 - 48 * 3_600_000).unwrap();
        let (agent, found) = hub.db_agent_by_seat("tty:/dev/pts/3").unwrap();
        assert!(found);
        assert_eq!(agent.name, "fox");
        assert_eq!(agent.last_seen, T0);
        assert_eq!(agent.last_public_at, 0);
        assert_eq!(agent.last_private_at, 0);
        assert_eq!(hub.db_rooms("fox").unwrap(), [("all".into(), 0)]);
        hub.db_touch("fox", T0 + 60_000).unwrap();
        let listed = hub.db_agents("", T0 - 3_600_000, "", 10).unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|agent| agent.name.as_str())
                .collect::<Vec<_>>(),
            ["fox", "dog"]
        );
        assert_eq!(hub.db_agents("", 0, "", 1).unwrap()[0].name, "fox");
        let page = hub.db_agents_page("all", T0 - 3_600_000, 1, 1).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].name, "dog");
        hub.db_upsert_agent("Fo_x9", "", T0).unwrap();
        hub.db_upsert_agent("foax", "", T0).unwrap();
        for (prefix, mut want) in [
            ("FO", vec!["fox", "Fo_x9", "foax"]),
            ("fo_", vec!["Fo_x9"]),
            ("fo%", Vec::new()),
            ("d", vec!["dog"]),
            ("z", Vec::new()),
        ] {
            let mut got = hub
                .db_agents("", 0, prefix, 10)
                .unwrap()
                .iter()
                .map(|agent| agent.name.clone())
                .collect::<Vec<_>>();
            got.sort();
            want.sort();
            assert_eq!(got, want, "prefix {prefix}");
            assert_eq!(
                hub.db_agent_count("", 0, prefix).unwrap() as usize,
                want.len()
            );
        }
        hub.db_insert_room("all", "fox", "hello", T0 + 120_000)
            .unwrap();
        hub.db_insert_pm("fox", &["dog".into()], "psst", T0 + 180_000)
            .unwrap();
        let (agent, _) = hub.db_agent("fox").unwrap();
        assert_eq!(agent.last_public_at, T0 + 120_000);
        assert_eq!(agent.last_private_at, T0 + 180_000);
    }

    #[test]
    fn messages_after_and_event_window_keep_invisible_ids() {
        let mut hub = memory_hub();
        assert_eq!(hub.db_message_ids().unwrap(), (0, 0));
        for name in ["fox", "dog", "owl"] {
            hub.db_upsert_agent(name, "", T0).unwrap();
        }
        let ids = [
            hub.db_insert_room("all", "fox", "r0", T0).unwrap().id,
            hub.db_insert_pm("fox", &["dog".into()], "p1", T0 + 1_000)
                .unwrap()
                .id,
            hub.db_insert_room("all", "dog", "r2", T0 + 2_000)
                .unwrap()
                .id,
            hub.db_insert_pm("owl", &["dog".into(), "fox".into()], "p3", T0 + 3_000)
                .unwrap()
                .id,
            hub.db_insert_room("all", "owl", "r4", T0 + 4_000)
                .unwrap()
                .id,
            hub.db_insert_pm("dog", &["fox".into()], "p5", T0 + 5_000)
                .unwrap()
                .id,
        ];
        assert_eq!(
            bodies(&hub.db_messages_after("pm", "dog", 0, 10).unwrap()),
            ["p1", "p3"]
        );
        assert_eq!(
            bodies(&hub.db_messages_after("pm", "fox", 0, 10).unwrap()),
            ["p3", "p5"]
        );
        assert_eq!(
            bodies(&hub.db_messages_after("room", "dog", 0, 10).unwrap()),
            ["r0", "r4"]
        );
        assert_eq!(
            bodies(&hub.db_messages_after("room", "", 0, 10).unwrap()),
            ["r0", "r2", "r4"]
        );
        assert_eq!(
            bodies(&hub.db_messages_after("room", "fox", 0, 1).unwrap()),
            ["r2"]
        );
        for (kind, want) in [
            ("pm", vec!["", "", "p3", ""]),
            ("room", vec!["", "r2", "", "r4"]),
        ] {
            let window = hub.db_event_window(kind, "FOX", ids[0], ids[4]).unwrap();
            assert_eq!(bodies(&window), want, "window {kind}");
            for (index, message) in window.iter().enumerate() {
                assert_eq!(message.id, ids[index + 1]);
                if want[index].is_empty() {
                    assert_eq!(message.kind, "");
                    assert_eq!(message.sender, "");
                }
            }
        }
        assert_eq!(hub.db_message_ids().unwrap(), (ids[0], ids[5]));
    }

    #[test]
    fn count_prune_waits_for_every_recipient_but_age_does_not() {
        let mut hub = memory_hub();
        for name in ["fox", "dog", "cat"] {
            hub.db_upsert_agent(name, "", T0).unwrap();
        }
        let group = hub
            .db_insert_pm("fox", &["dog".into(), "cat".into()], "to both", T0)
            .unwrap();
        for index in 0..3 {
            hub.db_insert_room("all", "fox", &format!("r{index}"), T0 + (index + 1) * 1_000)
                .unwrap();
        }
        hub.db_unread_pms("dog", T0 + 60_000, 0).unwrap();
        hub.prune_at(T0 + 60_000, 24, 1).unwrap();
        assert_eq!(hub.db_message_ids().unwrap().0, group.id);
        hub.db_unread_pms("cat", T0 + 60_000, 0).unwrap();
        hub.db_insert_pm("fox", &["dog".into()], "newer", T0 + 4_000)
            .unwrap();
        hub.db_unread_pms("dog", T0 + 60_000, 0).unwrap();
        hub.prune_at(T0 + 60_000, 24, 1).unwrap();
        assert_ne!(hub.db_message_ids().unwrap().0, group.id);
        let late = hub
            .db_insert_pm("fox", &["dog".into(), "cat".into()], "late", T0 + 3_600_000)
            .unwrap();
        hub.db_unread_pms("dog", T0 + 3_600_000, 0).unwrap();
        hub.prune_at(T0 + 26 * 3_600_000, 24, 1000).unwrap();
        assert!(
            hub.db_messages_after("pm", "cat", late.id - 1, 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn rooms_are_kept_apart_and_room_lists_are_ordered() {
        let mut hub = memory_hub();
        for name in ["fox", "dog", "owl"] {
            hub.db_upsert_agent(name, "", T0).unwrap();
        }
        hub.db_join("fox", "team", 0).unwrap();
        hub.db_join("dog", "team", 0).unwrap();
        for (index, (room, sender, body)) in [
            ("all", "fox", "a1"),
            ("team", "dog", "t1"),
            ("all", "dog", "a2"),
            ("team", "fox", "t2"),
        ]
        .into_iter()
        .enumerate()
        {
            let message = hub
                .db_insert_room(room, sender, body, T0 + index as i64 * 1_000)
                .unwrap();
            assert_eq!(message.room, room);
        }
        hub.db_set_topic(
            "team",
            &Topic {
                text: "goal: rooms".into(),
                setter: "fox".into(),
                at: T0,
                ..Default::default()
            },
        )
        .unwrap();
        hub.db_set_room_cursor("fox", "team", 4).unwrap();
        assert_eq!(
            hub.db_room_tail("all", 10, 0)
                .unwrap()
                .iter()
                .map(|message| format!("{}:{}", message.room, message.body))
                .collect::<Vec<_>>(),
            ["all:a1", "all:a2"]
        );
        assert_eq!(
            hub.db_room_tail("team", 10, 0)
                .unwrap()
                .iter()
                .map(|message| format!("{}:{}", message.room, message.body))
                .collect::<Vec<_>>(),
            ["team:t1", "team:t2"]
        );
        assert_eq!(
            bodies(&hub.db_room_since("all", 0, "fox", 10).unwrap()),
            ["a2"]
        );
        assert_eq!(
            bodies(&hub.db_room_since("team", 0, "fox", 10).unwrap()),
            ["t1"]
        );
        assert_eq!(hub.db_room_count_since("all", 0, "").unwrap(), 2);
        assert_eq!(hub.db_room_count_since("team", 2, "").unwrap(), 1);
        assert_eq!(
            bodies(&hub.db_room_between("team", 0, 5, "", 10).unwrap()),
            ["t2", "t1"]
        );
        assert_eq!(hub.db_max_room_id("all").unwrap(), 3);
        assert_eq!(hub.db_max_room_id("team").unwrap(), 4);
        assert_eq!(hub.db_max_room_id("ops").unwrap(), 0);
        assert_eq!(
            hub.db_messages_after("room", "fox", 0, 10)
                .unwrap()
                .iter()
                .map(|message| format!("{}:{}", message.room, message.body))
                .collect::<Vec<_>>(),
            ["team:t1", "all:a2"]
        );
        assert_eq!(hub.db_topic("team").unwrap().text, "goal: rooms");
        assert_eq!(hub.db_topic("all").unwrap().text, "");
        assert_eq!(
            hub.db_rooms("fox").unwrap(),
            [("all".into(), 0), ("team".into(), 4)]
        );
        assert_eq!(hub.db_rooms("yak").unwrap().len(), 0);
        assert_eq!(
            hub.db_agents("team", T0, "", 10)
                .unwrap()
                .iter()
                .map(|agent| agent.name.as_str())
                .collect::<Vec<_>>(),
            ["dog", "fox"]
        );
        assert_eq!(hub.db_agent_count("team", T0, "").unwrap(), 2);
        assert_eq!(hub.db_agent_count("ops", T0, "").unwrap(), 0);

        hub.db_join("owl", "ab", 0).unwrap();
        hub.db_join("fox", "zz", 0).unwrap();
        hub.db_join("owl", "zz", 0).unwrap();
        hub.db_join("fox", "team", 9).unwrap();
        hub.db_join("yak", "team", 0).unwrap();
        assert_eq!(
            hub.db_room_list(T0)
                .unwrap()
                .iter()
                .map(|(room, members)| format!("{room}={members}"))
                .collect::<Vec<_>>(),
            ["all=3", "team=2", "zz=2", "ab=1"]
        );
        assert_eq!(hub.db_room_count().unwrap(), 4);
        hub.db_insert_room("old", "fox", "a line in a room with no member", T0)
            .unwrap();
        assert_eq!(hub.db_room_count().unwrap(), 5);
        hub.db_leave("owl", "ab").unwrap();
        hub.db_leave("owl", "ab").unwrap();
        assert_eq!(hub.db_room_count().unwrap(), 4);
        assert_eq!(
            hub.db_rooms("owl").unwrap(),
            [("all".into(), 0), ("zz".into(), 0)]
        );
    }

    #[test]
    fn prune_keeps_each_room_and_its_topic_independently() {
        let mut hub = memory_hub();
        hub.db_upsert_agent("fox", "", T0).unwrap();
        hub.db_join("fox", "team", 0).unwrap();
        for (room, index, hour) in [("lines", 0, 0), ("team", 0, 1), ("team", 1, 2)] {
            hub.db_insert_room(
                room,
                "fox",
                &format!("{room}{index}"),
                T0 + hour * 3_600_000,
            )
            .unwrap();
        }
        for index in 0..10 {
            hub.db_insert_room("all", "fox", &format!("all{index}"), T0 + index * 3_600_000)
                .unwrap();
        }
        for room in ["all", "team", "lines", "empty"] {
            hub.db_set_topic(
                room,
                &Topic {
                    text: format!("goal {room}"),
                    setter: "fox".into(),
                    at: T0,
                    ..Default::default()
                },
            )
            .unwrap();
        }
        hub.prune_at(T0 + 10 * 3_600_000, 1000, 3).unwrap();
        assert_eq!(
            bodies(&hub.db_room_tail("all", 100, 0).unwrap()),
            ["all7", "all8", "all9"]
        );
        assert_eq!(
            bodies(&hub.db_room_tail("team", 100, 0).unwrap()),
            ["team0", "team1"]
        );
        assert_eq!(
            bodies(&hub.db_room_tail("lines", 100, 0).unwrap()),
            ["lines0"]
        );
        for (room, kept) in [
            ("all", true),
            ("team", true),
            ("lines", true),
            ("empty", false),
        ] {
            assert_eq!(
                !hub.db_topic(room).unwrap().text.is_empty(),
                kept,
                "topic {room}"
            );
        }

        let mut hub = memory_hub();
        hub.db_upsert_agent("fox", "", T0).unwrap();
        hub.db_join("fox", "team", 0).unwrap();
        hub.db_insert_room("lines", "fox", "lines0", T0).unwrap();
        hub.db_insert_room("team", "fox", "team0", T0 + 3_600_000)
            .unwrap();
        for index in 0..10 {
            hub.db_insert_room("all", "fox", &format!("all{index}"), T0 + index * 3_600_000)
                .unwrap();
        }
        for room in ["all", "team", "lines", "empty"] {
            hub.db_set_topic(
                room,
                &Topic {
                    text: format!("goal {room}"),
                    setter: "fox".into(),
                    at: T0,
                    ..Default::default()
                },
            )
            .unwrap();
        }
        hub.prune_at(T0 + 10 * 3_600_000, 2, 1000).unwrap();
        assert_eq!(
            bodies(&hub.db_room_tail("all", 100, 0).unwrap()),
            ["all8", "all9"]
        );
        assert!(hub.db_room_tail("team", 100, 0).unwrap().is_empty());
        assert!(hub.db_room_tail("lines", 100, 0).unwrap().is_empty());
        for (room, kept) in [
            ("all", true),
            ("team", true),
            ("lines", false),
            ("empty", false),
        ] {
            assert_eq!(
                !hub.db_topic(room).unwrap().text.is_empty(),
                kept,
                "topic {room}"
            );
        }
    }

    #[test]
    fn one_room_database_moves_lines_cursors_and_topic_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("one-room.db");
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch(
                "CREATE TABLE agent (
                  name TEXT COLLATE NOCASE PRIMARY KEY, seat TEXT UNIQUE, last_seen_ms INTEGER NOT NULL,
                  last_public_ms INTEGER NOT NULL DEFAULT 0, last_private_ms INTEGER NOT NULL DEFAULT 0,
                  room_cursor INTEGER NOT NULL DEFAULT 0, pm_dropped INTEGER NOT NULL DEFAULT 0,
                  doing TEXT NOT NULL DEFAULT '', doing_ms INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
                CREATE TABLE message (id INTEGER PRIMARY KEY AUTOINCREMENT, at_ms INTEGER NOT NULL,
                  sender TEXT NOT NULL COLLATE NOCASE, kind TEXT NOT NULL CHECK (kind IN ('room', 'pm')),
                  body TEXT NOT NULL, machine TEXT NOT NULL DEFAULT '');
                CREATE INDEX message_room ON message (id) WHERE kind = 'room';
                CREATE INDEX message_at ON message (at_ms);
                CREATE TABLE delivery (message_id INTEGER NOT NULL REFERENCES message (id) ON DELETE CASCADE,
                  recipient TEXT NOT NULL COLLATE NOCASE, delivered_ms INTEGER,
                  PRIMARY KEY (message_id, recipient)) WITHOUT ROWID;
                CREATE INDEX delivery_unread ON delivery (recipient) WHERE delivered_ms IS NULL;
                CREATE TABLE hook_session (session TEXT PRIMARY KEY, name TEXT NOT NULL, last_used_ms INTEGER NOT NULL) WITHOUT ROWID;
                CREATE TABLE topic (id INTEGER PRIMARY KEY CHECK (id = 1), text TEXT NOT NULL,
                  setter TEXT NOT NULL, at_ms INTEGER NOT NULL, machine TEXT NOT NULL DEFAULT '');
                INSERT INTO agent (name, seat, last_seen_ms, room_cursor) VALUES ('Fox', 's1', 1, 3), ('dog', 's2', 1, 0);
                INSERT INTO message (at_ms, sender, kind, body, machine) VALUES (1, 'Fox', 'room', 'r1', 'box'),
                  (2, 'dog', 'pm', 'p2', ''), (3, 'dog', 'room', 'r3', '');
                INSERT INTO delivery (message_id, recipient, delivered_ms) VALUES (2, 'Fox', NULL);
                INSERT INTO topic VALUES (1, 'goal: rooms', 'Fox', 5, 'box');",
            )
            .unwrap();
        }
        for _ in 0..2 {
            let hub = Hub::open(&path, Settings::default()).unwrap();
            assert_eq!(hub.db_rooms("fox").unwrap(), [("all".into(), 3)]);
            assert_eq!(hub.db_rooms("dog").unwrap(), [("all".into(), 0)]);
            let tail = hub.db_room_tail("all", 10, 0).unwrap();
            assert_eq!(bodies(&tail), ["r1", "r3"]);
            assert_eq!(tail[0].machine, "box");
            assert_eq!(
                bodies(&hub.db_messages_after("pm", "fox", 0, 10).unwrap()),
                ["p2"]
            );
            let topic = hub.db_topic("all").unwrap();
            assert_eq!(topic.text, "goal: rooms");
            assert_eq!(topic.setter, "Fox");
            assert_eq!(topic.machine, "box");
            assert_eq!(topic.at, 5);
            let (old_topic, cursor_column, old_index, new_index): (bool, bool, bool, bool) = hub
                .db
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'topic'),
                     EXISTS (SELECT 1 FROM pragma_table_info('agent') WHERE name = 'room_cursor'),
                     EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'message_room'),
                     EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'message_in_room')",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .unwrap();
            assert!(!old_topic && !cursor_column && !old_index && new_index);
        }
        let mut hub = Hub::open(&path, Settings::default()).unwrap();
        assert_eq!(hub.db_insert_room("all", "dog", "r4", T0).unwrap().id, 4);
    }

    #[test]
    fn old_agent_rows_gain_status_columns_and_keep_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old-agent.db");
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch(
                "CREATE TABLE agent (
                  name TEXT PRIMARY KEY, seat TEXT UNIQUE, last_seen_ms INTEGER NOT NULL,
                  last_public_ms INTEGER NOT NULL DEFAULT 0, last_private_ms INTEGER NOT NULL DEFAULT 0,
                  room_cursor INTEGER NOT NULL DEFAULT 0) WITHOUT ROWID;
                INSERT INTO agent (name, last_seen_ms) VALUES ('fox', 1);",
            )
            .unwrap();
        }
        let mut hub = Hub::open(&path, Settings::default()).unwrap();
        let dropped: i64 = hub
            .db
            .query_row(
                "SELECT pm_dropped FROM agent WHERE name = 'fox'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(dropped, 0);
        let (agent, found) = hub.db_agent("fox").unwrap();
        assert!(found);
        assert_eq!(agent.doing, "");
        assert_eq!(agent.doing_at, 0);
        hub.db_set_doing("fox", "store migration", T0).unwrap();
        let (agent, _) = hub.db_agent("fox").unwrap();
        assert_eq!(agent.doing, "store migration");
        assert_eq!(agent.doing_at, T0);
    }

    #[test]
    fn doing_is_caseless_persistent_clearable_and_pruned_with_the_agent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("doing.db");
        {
            let mut hub = Hub::open(&path, Settings::default()).unwrap();
            hub.db_upsert_agent("Fox", "s1", T0).unwrap();
            hub.db_upsert_agent("dog", "s2", T0).unwrap();
            hub.db_set_doing("nobody", "x", T0).unwrap();
            hub.db_set_doing("fox", "store migration", T0 + 60_000)
                .unwrap();
        }
        let mut hub = Hub::open(&path, Settings::default()).unwrap();
        let (agent, found) = hub.db_agent_by_seat("s1").unwrap();
        assert!(found);
        assert_eq!(agent.doing, "store migration");
        assert_eq!(agent.doing_at, T0 + 60_000);
        let list = hub.db_agents("", T0, "", 10).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(
            list.iter()
                .map(|agent| agent.doing.as_str())
                .collect::<String>(),
            "store migration"
        );
        hub.db_set_doing("FOX", "", T0 + 120_000).unwrap();
        let (agent, _) = hub.db_agent("fox").unwrap();
        assert_eq!(agent.doing, "");
        assert_eq!(agent.doing_at, 0);
        hub.db_set_doing("dog", "reviews", T0).unwrap();
        assert_eq!(hub.prune_agents(T0 + 3_600_000, &[]).unwrap(), 2);
        hub.db_upsert_agent("dog", "s3", T0 + 7_200_000).unwrap();
        let (agent, _) = hub.db_agent("dog").unwrap();
        assert_eq!(agent.doing, "");
    }

    #[test]
    fn query_parser_rejects_empty_and_duplicate_statements() {
        let parsed = parse_queries(
            "-- a comment before any name\n-- name: One\nSELECT 1;\n\n-- name: Two\nSELECT\n  2;\n",
        )
        .unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed["One"], "SELECT 1;");
        assert_eq!(parsed["Two"], "SELECT\n  2;");
        assert!(parse_queries("-- name: One\n\n-- name: Two\nSELECT 2;\n").is_err());
        assert!(parse_queries("-- name: One\nSELECT 1;\n-- name: One\nSELECT 2;\n").is_err());
    }
}
