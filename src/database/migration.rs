//! Stopped-home conversion. Before intent publication the source is authoritative.
//! Afterwards only a verified roll-forward can reopen the home to writers.
use super::{
    Connection, Format, INTERRUPTED, Result, UNSAFE, cipher, existing, metadata,
    platform::{self, IO},
    sidecars, suffix,
    verify::{self, INVALID},
};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
};

const BUSY: &str = "close all database handles and check WAL and journal files";
const SPACE: &str = "insufficient free space for protected backup and conversion";
const EXPORT: &str = "SQLCipher export failed; check available space and schema";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Switch {
    id: u64,
    source: [u8; 32],
    target: [u8; 32],
    record: cipher::Record,
}

fn folder(path: &Path, id: u64) -> PathBuf {
    path.with_file_name(format!("database-backup-{id:016x}"))
}

fn hash(path: &Path) -> Result<[u8; 32]> {
    metadata(path)?.ok_or(UNSAFE)?;
    let mut digest = Sha256::new();
    std::io::copy(&mut File::open(path).map_err(|_| IO)?, &mut digest).map_err(|_| IO)?;
    Ok(digest.finalize().into())
}

fn clean(path: &Path) -> Result<()> {
    if sidecars(path)? {
        return Err(BUSY);
    }
    Ok(())
}

fn sync(path: &Path) -> Result<()> {
    File::options()
        .write(true)
        .open(path)
        .and_then(|f| f.sync_all())
        .map_err(|_| IO)
}

fn checkpoint(db: &Connection) -> Result<()> {
    db.execute_batch("PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF;")
        .map_err(|_| BUSY)?;
    let busy: i64 = db
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .map_err(|_| BUSY)?;
    if busy != 0 {
        return Err(BUSY);
    }
    Ok(())
}

fn export(db: &Connection, dest: &Path, version: u64) -> Result<cipher::Record> {
    let (record, key) = cipher::Record::new(version)?;
    drop(platform::create(dest)?);
    let raw = cipher::raw(&key);
    let spec = std::str::from_utf8(&raw[..]).map_err(|_| EXPORT)?;
    db.execute(
        "ATTACH DATABASE ?1 AS sealed KEY ?2",
        params![dest.to_str().ok_or(EXPORT)?, spec],
    )
    .map_err(|_| EXPORT)?;
    // Confirm the attached pager actually has a codec before copying any rows.
    db.query_row("PRAGMA sealed.cipher_provider", [], |row| {
        row.get::<_, String>(0)
    })
    .map_err(|_| EXPORT)?;
    let mut settings = String::new();
    for name in verify::SETTINGS {
        let n: i64 = db.pragma_query_one(None, name).map_err(|_| EXPORT)?;
        let pragma = format!("PRAGMA sealed.{name}={n};");
        // Set auto_vacuum before creating any tables. Writing the schema
        // cookie now invalidates sqlcipher_export's prepared statements.
        if name == "auto_vacuum" {
            db.execute_batch(&pragma).map_err(|_| EXPORT)?;
        } else {
            settings.push_str(&pragma);
        }
    }
    db.query_row("SELECT sqlcipher_export('sealed')", [], |_| Ok(()))
        .map_err(|_| EXPORT)?;
    // INSERT during export can create its own AUTOINCREMENT high water
    // marks. Preserve deleted IDs and never leave duplicate sequence rows.
    db.execute_batch(
        "DELETE FROM sealed.sqlite_sequence;
        INSERT INTO sealed.sqlite_sequence SELECT * FROM main.sqlite_sequence;",
    )
    .map_err(|_| EXPORT)?;
    // Restore the original schema cookie only after all export DDL has run.
    db.execute_batch(&settings).map_err(|_| EXPORT)?;
    db.execute_batch("DETACH DATABASE sealed")
        .map_err(|_| EXPORT)?;
    clean(dest)?;
    sync(dest)?;
    let reopened = cipher::open(dest, &record.unlock(true)?)?;
    verify::integrity(&reopened, true)?;
    verify::compare(db, &reopened)?;
    drop(reopened);
    clean(dest)?;
    Ok(record)
}

fn check_space(bytes: u64, free: u64) -> Result<u64> {
    let needed = bytes.saturating_mul(4).saturating_add(16 * 1024 * 1024);
    if free < needed {
        return Err(SPACE);
    }
    Ok(needed)
}

/// Convert or inspect a stopped hub while its owner holds the home lock.
pub(super) fn run(path: &Path, format: Format, action: &str) -> Result<String> {
    convert(path, format, action, &mut |_| Ok(()))
}

type Hook<'a> = dyn FnMut(&str) -> Result<()> + 'a;

fn convert(path: &Path, format: Format, action: &str, hook: &mut Hook<'_>) -> Result<String> {
    let encrypted = format == Format::Cipher;
    if (action == "enable" && encrypted) || (matches!(action, "rotate" | "restore") && !encrypted) {
        return Err("check database status before selecting a conversion");
    }
    let (db, version) = if encrypted {
        let record = cipher::record(path)?;
        let key = record.unlock(action == "restore")?;
        (
            cipher::open(path, &key)?,
            record.version.checked_add(1).ok_or(UNSAFE)?,
        )
    } else {
        (existing(path, format)?, 1)
    };
    let provider = cipher::version(&db)?;
    let dir = path.parent().ok_or(UNSAFE)?;
    let pages: i64 = db
        .pragma_query_one(None, "page_count")
        .map_err(|_| INVALID)?;
    let size: i64 = if encrypted {
        // SQLCipher overrides page_size on keyed connections and returns decimal text.
        let size: String = db
            .pragma_query_one(None, "page_size")
            .map_err(|_| INVALID)?;
        size.parse().map_err(|_| INVALID)?
    } else {
        db.pragma_query_one(None, "page_size")
            .map_err(|_| INVALID)?
    };
    let bytes = u64::try_from(pages)
        .map_err(|_| INVALID)?
        .checked_mul(u64::try_from(size).map_err(|_| INVALID)?)
        .ok_or(UNSAFE)?;
    let needed = check_space(bytes, platform::available(dir)?)?;
    if action == "preview" {
        verify::integrity(&db, encrypted)?;
        return Ok(format!(
            "SQLCipher {provider}, estimated free space required {needed} bytes, next key version {version}"
        ));
    }
    // Hold an exclusive SQLite lock as well as the daemon ownership lock.
    // The lock persists across export transactions until the handle closes.
    db.execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;")
        .map_err(|_| BUSY)?;
    checkpoint(&db)?;
    verify::integrity(&db, encrypted)?;
    hook("checkpoint")?;
    let id = rand::random();
    let folder = folder(path, id);
    platform::directory(&folder)?;
    let backup = folder.join("mairc.db");
    let backup_record = export(&db, &backup, version)?;
    platform::publish(&suffix(&backup, ".cipher"), &backup_record)?;
    let copy = cipher::open(&backup, &cipher::record(&backup)?.unlock(false)?)?;
    verify::compare(&db, &copy)?;
    drop(copy);
    hook("backup")?;
    if action == "export" {
        return Ok(format!(
            "verified encrypted export database-backup-{id:016x}"
        ));
    }
    let target = folder.join("next.db");
    let record = export(&db, &target, version)?;
    db.close().map_err(|_| BUSY)?;
    clean(path)?;
    sync(path)?;
    platform::sync_dir(&folder)?;
    let intent = Switch {
        id,
        source: hash(path)?,
        target: hash(&target)?,
        record,
    };
    hook("staged")?;
    platform::publish(&suffix(path, ".switch"), &intent)?;
    hook("intent")?;
    finish(path, hook)
}

/// Finish a verified file switch without replaying any earlier snapshot.
pub(super) fn resume(path: &Path) -> Result<String> {
    finish(path, &mut |_| Ok(()))
}

fn finish(path: &Path, hook: &mut Hook<'_>) -> Result<String> {
    let marker = suffix(path, ".switch");
    let intent: Switch = cipher::read(&marker)?;
    let folder = folder(path, intent.id);
    if !fs::symlink_metadata(&folder).map_err(|_| UNSAFE)?.is_dir() {
        return Err(UNSAFE);
    }
    let next = folder.join("next.db");
    let key = intent.record.unlock(false)?;
    clean(path)?;
    clean(&next)?;
    if metadata(&next)?.is_some() {
        if hash(path)? != intent.source || hash(&next)? != intent.target {
            return Err(INTERRUPTED);
        }
        let candidate = cipher::open(&next, &key)?;
        verify::integrity(&candidate, true)?;
        drop(candidate);
        clean(&next)?;
        platform::replace(&next, path)?;
        platform::sync_dir(&folder)?;
        hook("database")?;
    }
    if hash(path)? != intent.target {
        return Err(INTERRUPTED);
    }
    platform::publish(&suffix(path, ".cipher"), &intent.record)?;
    hook("record")?;
    let db = cipher::open(path, &cipher::record(path)?.unlock(false)?)?;
    verify::integrity(&db, true)?;
    let status = cipher::status(&db, path)?;
    drop(db);
    hook("verified")?;
    fs::remove_file(marker).map_err(|_| IO)?;
    platform::sync_dir(path.parent().ok_or(UNSAFE)?)?;
    Ok(format!(
        "{status}, protected backup database-backup-{:016x}",
        intent.id
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::{detect, open};

    #[test]
    fn free_space_guard() {
        assert_eq!(check_space(4096, 0), Err(SPACE));
        assert_eq!(check_space(u64::MAX, 1 << 30), Err(SPACE));
    }

    #[cfg(unix)]
    const INTERRUPT_EXIT: i32 = 83;

    #[cfg(unix)]
    fn test_process() -> std::process::Command {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args([
            "--exact",
            "database::migration::tests::interruption_recovery",
            "--nocapture",
        ]);
        child
    }

    #[cfg(unix)]
    fn interrupt(path: &Path, action: &str, stop: &str, abrupt: bool) {
        let db = open(path).unwrap();
        db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL; PRAGMA user_version=25; PRAGMA application_id=73; PRAGMA journal_mode=WAL;").unwrap();
        db.execute_batch(include_str!("../../assets/sql/schema.sql"))
            .unwrap();
        db.execute_batch("INSERT INTO message(at_ms,sender,kind,body) VALUES(1,'a','pm','fixture'),(2,'b','pm','later');
          DELETE FROM message WHERE id=2;
          INSERT INTO delivery(message_id,recipient) VALUES(1,'b');
          INSERT INTO agent_room VALUES ('a','all',1);
          CREATE TRIGGER trigger1 AFTER UPDATE ON agent BEGIN SELECT 1; END;").unwrap();
        drop(db);
        if action != "enable" {
            run(path, Format::Plain, "enable").unwrap();
        }
        let db = open(path).unwrap();
        db.execute_batch(
            "INSERT INTO message(at_ms,sender,kind,body) VALUES
               (3,'a','pm','accepted'), (4,'a','pm','deleted');
             DELETE FROM message WHERE id=4;",
        )
        .unwrap();
        drop(db);
        let outcome = convert(path, detect(path).unwrap(), action, &mut |step| {
            if step == stop {
                if abrupt {
                    // No Rust destructor can close a handle or tidy up staging.
                    std::process::exit(INTERRUPT_EXIT);
                }
                Err("test interruption")
            } else {
                Ok(())
            }
        });
        assert_eq!(outcome.unwrap_err(), "test interruption", "{action} {stop}");
    }

    #[cfg(unix)]
    fn check_recovery(path: &Path, action: &str, stop: &str) {
        if matches!(stop, "checkpoint" | "backup" | "staged") {
            assert!(open(path).is_ok());
            run(path, detect(path).unwrap(), action).unwrap();
        } else {
            assert!(open(path).is_err());
            if stop == "intent" {
                let wal = suffix(path, "-wal");
                fs::write(&wal, b"stale").unwrap();
                assert_eq!(resume(path), Err(BUSY));
                fs::remove_file(wal).unwrap();
                let original = fs::read(path).unwrap();
                fs::write(path, b"newer source").unwrap();
                assert_eq!(resume(path), Err(INTERRUPTED));
                fs::write(path, original).unwrap();
            }
            resume(path).unwrap();
        }
        let db = open(path).unwrap();
        verify::integrity(&db, true).unwrap();
        let body: String = db
            .query_row("SELECT body FROM message WHERE id=3", [], |r| r.get(0))
            .unwrap();
        assert_eq!(body, "accepted");
        let preserved: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM delivery WHERE message_id=1 AND recipient='b')
                    AND EXISTS(SELECT 1 FROM agent_room WHERE name='a' AND room='all' AND cursor=1)
                    AND EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND name='trigger1')
                    AND (SELECT count(*) FROM message)=2
                    AND (SELECT seq FROM sqlite_sequence WHERE name='message')=4",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(preserved, "{action} {stop}");
        assert_eq!(db.pragma_query_one::<i64>(None, "auto_vacuum").unwrap(), 2);
        assert_eq!(
            db.pragma_query_one::<i64>(None, "user_version").unwrap(),
            25
        );
        assert_eq!(
            db.pragma_query_one::<i64>(None, "application_id").unwrap(),
            73
        );
    }

    #[test]
    #[cfg(unix)]
    fn interruption_recovery() {
        // Isolate synthetic credentials from every other test and never mutate
        // the parent process environment.
        if std::env::var_os("MAIRC_DATABASE_TEST_CHILD").is_none() {
            let root = tempfile::tempdir().unwrap();
            for name in ["mairc-database", "mairc-database-recovery"] {
                let path = root.path().join(name);
                drop(platform::create(&path).unwrap());
                fs::write(path, rand::random::<[u8; 32]>()).unwrap();
            }
            let result = test_process()
                .env_clear()
                .env("CREDENTIALS_DIRECTORY", root.path())
                .env("MAIRC_DATABASE_TEST_CHILD", "1")
                .env("HOME", root.path())
                .env("MAIRC_HOME", root.path())
                .status()
                .unwrap();
            assert!(result.success());
            return;
        }
        if let Ok(case) = std::env::var("MAIRC_DATABASE_TEST_EXIT") {
            // The parent owns the temporary directory and must survive this exit.
            let root = std::env::current_dir().unwrap().join("abrupt");
            platform::directory(&root).unwrap();
            let (action, stop) = case.split_once('/').unwrap();
            interrupt(&root.join("mairc.db"), action, stop, true);
            panic!("did not exit at {case}");
        }
        for action in ["enable", "rotate", "restore"] {
            for stop in [
                "checkpoint",
                "backup",
                "staged",
                "intent",
                "database",
                "record",
                "verified",
            ] {
                let root = tempfile::tempdir().unwrap();
                let path = root.path().join("mairc.db");
                interrupt(&path, action, stop, false);
                check_recovery(&path, action, stop);

                let result = test_process()
                    .current_dir(root.path())
                    .env("MAIRC_DATABASE_TEST_EXIT", format!("{action}/{stop}"))
                    .output()
                    .unwrap();
                assert_eq!(
                    result.status.code(),
                    Some(INTERRUPT_EXIT),
                    "{action} {stop}: {}",
                    String::from_utf8_lossy(&result.stderr)
                );
                check_recovery(&root.path().join("abrupt/mairc.db"), action, stop);
            }
        }
    }
}
