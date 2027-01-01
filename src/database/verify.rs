//! Compare the actual schema and every typed row on two independent handles.
use super::{Connection, Result, hub_schema};

/// A fixed diagnostic that cannot leak SQL values.
pub(super) const INVALID: &str =
    "database validation failed; preserve the original and check integrity";

/// Check SQLite, schema and foreign key integrity and authenticated pages when keyed.
pub(super) fn integrity(db: &Connection, encrypted: bool) -> Result<()> {
    hub_schema(db)?;
    if db
        .pragma_query_one::<String>(None, "integrity_check")
        .map_err(|_| INVALID)?
        != "ok"
    {
        return Err(INVALID);
    }
    for check in ["foreign_key_check", "cipher_integrity_check"] {
        if check == "cipher_integrity_check" && !encrypted {
            continue;
        }
        let mut stmt = db
            .prepare(&format!("PRAGMA {check}"))
            .map_err(|_| INVALID)?;
        if stmt.column_count() == 0 || stmt.exists([]).map_err(|_| INVALID)? {
            return Err(INVALID);
        }
    }
    Ok(())
}

/// Persistent header settings which export does not copy automatically.
pub(super) const SETTINGS: [&str; 4] = [
    "auto_vacuum",
    "user_version",
    "application_id",
    "schema_version",
];

fn rows_equal(a: &Connection, b: &Connection, query: &str) -> rusqlite::Result<bool> {
    let mut left = a.prepare(query)?;
    let mut right = b.prepare(query)?;
    let n = left.column_count();
    if n != right.column_count() {
        return Ok(false);
    }
    let mut left = left.query([])?;
    let mut right = right.query([])?;
    loop {
        match (left.next()?, right.next()?) {
            (None, None) => return Ok(true),
            (Some(x), Some(y)) => {
                for i in 0..n {
                    if x.get_ref(i)? != y.get_ref(i)? {
                        return Ok(false);
                    }
                }
            }
            _ => return Ok(false),
        }
    }
}

fn equivalent(a: &Connection, b: &Connection) -> rusqlite::Result<bool> {
    for setting in SETTINGS {
        if !rows_equal(a, b, &format!("PRAGMA {setting}"))? {
            return Ok(false);
        }
    }
    if !rows_equal(
        a,
        b,
        "SELECT type,name,tbl_name,sql FROM sqlite_schema ORDER BY type,name",
    )? {
        return Ok(false);
    }
    let mut tables = a.prepare("SELECT name FROM sqlite_schema WHERE type='table'")?;
    let names = tables.query_map([], |row| row.get::<_, String>(0))?;
    for name in names {
        let query = format!("SELECT * FROM \"{}\"", name?.replace('"', "\"\""));
        let count = a.prepare(&query)?.column_count();
        // Binary ordering keeps collations such as NOCASE from hiding changes.
        let order = (1..=count)
            .map(|i| format!("{i} COLLATE BINARY"))
            .collect::<Vec<_>>()
            .join(",");
        if !rows_equal(a, b, &format!("{query} ORDER BY {order}"))? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Require identical schema and typed contents on two independently opened databases.
pub(super) fn compare(a: &Connection, b: &Connection) -> Result<()> {
    if !equivalent(a, b).map_err(|_| INVALID)? {
        return Err(INVALID);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("../../assets/sql/schema.sql"))
            .unwrap();
        db.execute_batch(
            "INSERT INTO agent_room VALUES ('Elm','all',17);
             INSERT INTO message(at_ms,sender,kind,body) VALUES (1,'Oak','pm','fixture');
             INSERT INTO delivery(message_id,recipient) VALUES (1,'Elm');
             CREATE TABLE extra(id PRIMARY KEY, val);
             INSERT INTO extra VALUES (1,x'0102');",
        )
        .unwrap();
        db
    }

    #[test]
    fn validation_detects_same_count_drift_and_broken_links() {
        let db = fixture();
        let other = fixture();
        compare(&db, &other).unwrap();
        for sql in [
            "UPDATE delivery SET delivered_ms=0",
            "UPDATE agent_room SET cursor=18",
            "UPDATE extra SET val=x'0201'",
            "UPDATE message SET sender='oak'",
            "UPDATE sqlite_sequence SET seq=100",
            "PRAGMA user_version=1",
            "DROP INDEX delivery_unread",
        ] {
            other.execute_batch("SAVEPOINT mutation").unwrap();
            other.execute_batch(sql).unwrap();
            assert_eq!(compare(&db, &other), Err(INVALID));
            other
                .execute_batch("ROLLBACK TO mutation; RELEASE mutation;")
                .unwrap();
        }
        other
            .execute_batch("PRAGMA foreign_keys=OFF; UPDATE delivery SET message_id=999;")
            .unwrap();
        assert_eq!(integrity(&other, false), Err(INVALID));
    }
}
