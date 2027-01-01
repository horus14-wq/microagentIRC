//! Offline hub encryption and the single gate for opening an on-disk hub.
use rusqlite::{Connection, OpenFlags};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

#[cfg(feature = "sqlcipher")]
mod cipher;
#[cfg(feature = "sqlcipher")]
mod migration;
#[cfg(feature = "sqlcipher")]
mod platform;
#[cfg(feature = "sqlcipher")]
mod verify;

type Result<T> = std::result::Result<T, &'static str>;
const UNSAFE: &str =
    "missing or unsafe database state; preserve the stopped home and check database recovery";
const LOCKED: &str =
    "database unreadable; use a SQLCipher build with matching database credentials and state";
const INTERRUPTED: &str =
    "interrupted database conversion; keep writers stopped and run database resume";
const USAGE: &str = "usage: mairc database status|preview|enable|rotate|restore|export|resume";

fn suffix(path: &Path, extra: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(extra);
    name.into()
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                // Replacing a multiply linked plaintext file would leave another
                // name pointing at the unencrypted original.
                if m.nlink() != 1 {
                    return Err(UNSAFE);
                }
            }
            Ok(Some(m))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(UNSAFE),
    }
}

fn sidecars(path: &Path) -> Result<bool> {
    let mut any = false;
    for ext in ["-wal", "-shm", "-journal"] {
        any |= metadata(&suffix(path, ext))?.is_some();
    }
    Ok(any)
}

#[derive(PartialEq, Eq)]
enum Format {
    New,
    Plain,
    Cipher,
}

fn detect(path: &Path) -> Result<Format> {
    if metadata(&suffix(path, ".switch"))?.is_some() {
        return Err(INTERRUPTED);
    }
    let marked = metadata(&suffix(path, ".cipher"))?.is_some();
    let sides = sidecars(path)?;
    let Some(m) = metadata(path)? else {
        return if marked || sides {
            Err(UNSAFE)
        } else {
            Ok(Format::New)
        };
    };
    if m.len() < 100 {
        return Err(LOCKED);
    }
    let mut header = [0; 16];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut header))
        .map_err(|_| LOCKED)?;
    match (&header == b"SQLite format 3\0", marked) {
        (true, false) => Ok(Format::Plain),
        (false, true) => Ok(Format::Cipher),
        _ => Err(LOCKED),
    }
}

/// Expand only the two system aliases used by macOS temporary directories.
///
/// SQLite's NOFOLLOW rejects a link in any component. Resolving the full
/// filename here would also follow links inside the operator's profile.
#[cfg(target_os = "macos")]
fn macos_sqlite_path(path: &Path) -> Result<PathBuf> {
    for (root, real) in [("/tmp", "/private/tmp"), ("/var", "/private/var")] {
        let Ok(rest) = path.strip_prefix(root) else {
            continue;
        };
        if fs::symlink_metadata(root).map_err(|_| UNSAFE)?.is_symlink() {
            if rest.as_os_str().is_empty()
                || fs::canonicalize(root).map_err(|_| UNSAFE)? != Path::new(real)
            {
                return Err(UNSAFE);
            }
            return Ok(Path::new(real).join(rest));
        }
    }
    Ok(path.to_path_buf())
}

fn connect(path: &Path) -> Result<Connection> {
    #[cfg(target_os = "macos")]
    let path = macos_sqlite_path(path)?;
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| LOCKED)
}

fn schema(db: &Connection) -> Result<()> {
    db.execute_batch("PRAGMA temp_store=MEMORY;")
        .map_err(|_| LOCKED)?;
    db.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))
        .map_err(|_| LOCKED)
}

fn hub_schema(db: &Connection) -> Result<()> {
    for query in [
        "SELECT name FROM agent",
        "SELECT id,body FROM message",
        "SELECT message_id,recipient FROM delivery",
    ] {
        db.prepare(query).map_err(|_| LOCKED)?;
    }
    Ok(())
}

fn existing(path: &Path, format: Format) -> Result<Connection> {
    match format {
        Format::New => Err(UNSAFE),
        Format::Plain => {
            let db = connect(path)?;
            schema(&db)?;
            Ok(db)
        }
        #[cfg(feature = "sqlcipher")]
        Format::Cipher => cipher::open(path, &cipher::record(path)?.unlock(false)?),
        #[cfg(not(feature = "sqlcipher"))]
        Format::Cipher => Err(LOCKED),
    }
}

/// Detect state before allowing SQLite or the permissions helper to create anything.
pub(crate) fn open(path: &Path) -> std::result::Result<Connection, String> {
    let format = detect(path)?;
    if format == Format::Cipher {
        return Ok(existing(path, format)?);
    }
    crate::store::ensure_private(path)?;
    Ok(existing(path, Format::Plain)?)
}

/// Execute an owner-local offline action, with no daemon or network fallback.
pub(crate) fn command(flags: &[String]) -> i32 {
    match run(flags) {
        Ok(message) => {
            println!("{message}");
            0
        }
        Err(message) => {
            eprintln!("database: {message}");
            1
        }
    }
}

fn run(flags: &[String]) -> Result<String> {
    let [action] = flags else { return Err(USAGE) };
    if !matches!(
        action.as_str(),
        "status" | "preview" | "enable" | "rotate" | "restore" | "export" | "resume"
    ) {
        return Err(USAGE);
    }
    let paths = crate::config::resolve_paths().map_err(|_| UNSAFE)?;
    let path = std::path::absolute(paths.db).map_err(|_| UNSAFE)?;
    let home = path.parent().ok_or(UNSAFE)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = fs::symlink_metadata(home).map_err(|_| UNSAFE)?;
        // SAFETY: geteuid takes no arguments.
        if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
            return Err(UNSAFE);
        }
    }
    #[cfg(windows)]
    let _private = crate::windows_store::open_directory(home).map_err(|_| UNSAFE)?;
    let _lock = crate::daemon::ownership::acquire(home)
        .map_err(|_| UNSAFE)?
        .ok_or("stop the daemon before database maintenance")?;
    #[cfg(feature = "sqlcipher")]
    if action == "resume" {
        return migration::resume(&path);
    }
    let format = detect(&path)?;
    if action == "status" {
        let encrypted = format == Format::Cipher;
        let db = existing(&path, format)?;
        hub_schema(&db)?;
        if encrypted {
            #[cfg(feature = "sqlcipher")]
            return cipher::status(&db, &path);
            #[cfg(not(feature = "sqlcipher"))]
            return Err(LOCKED);
        }
        return Ok("plaintext SQLite".into());
    }
    #[cfg(feature = "sqlcipher")]
    return migration::run(&path, format, action);
    #[cfg(not(feature = "sqlcipher"))]
    Err("requires a SQLCipher build")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn refuses_aliases_before_creating_or_changing_a_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mairc.db");
        let source = dir.path().join("source");
        fs::write(&source, b"unchanged").unwrap();
        std::os::unix::fs::symlink(&source, &path).unwrap();
        assert!(open(&path).is_err());
        fs::remove_file(&path).unwrap();
        fs::hard_link(&source, &path).unwrap();
        assert!(open(&path).is_err());
        assert_eq!(fs::read(source).unwrap(), b"unchanged");
    }

    #[cfg(unix)]
    #[test]
    fn opening_a_literal_database_keeps_user_directory_links_forbidden() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("real");
        let alias = temp.path().join("alias");
        fs::create_dir(&home).unwrap();
        let path = home.join("mairc.db");
        open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE preserved(value); INSERT INTO preserved VALUES (42);")
            .unwrap();
        std::os::unix::fs::symlink(&home, &alias).unwrap();
        assert!(open(&alias.join("mairc.db")).is_err());
        let value: i64 = open(&path)
            .unwrap()
            .query_row("SELECT value FROM preserved", [], |row| row.get(0))
            .unwrap();
        assert_eq!(value, 42);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_temporary_directories_resolve_only_the_system_prefix() {
        for root in ["/tmp", "/var"] {
            let path = Path::new(root).join("test-home/mairc.db");
            assert_eq!(
                macos_sqlite_path(&path).unwrap(),
                fs::canonicalize(root).unwrap().join("test-home/mairc.db")
            );
        }
        let temp = tempfile::tempdir_in("/tmp").unwrap();
        let path = temp.path().join("literal ? #.db");
        open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE probe(value);")
            .unwrap();
        assert!(path.is_file());
        assert!(open(&path).is_ok());
    }

    #[test]
    fn inconsistent_files_never_become_empty_databases() {
        let dir = tempfile::tempdir().unwrap();
        for (header, extra) in [
            (None, ".cipher"),
            (Some(&b""[..]), ""),
            (None, "-wal"),
            (None, ".switch"),
            (Some(&b"unrecognized bytes"[..]), ""),
            (Some(&b"SQLite format 3\0"[..]), ".cipher"),
            (Some(&b"SQLite format 3\0corrupt"[..]), ""),
        ] {
            let path = dir.path().join("mairc.db");
            if let Some(bytes) = header {
                fs::write(&path, bytes).unwrap()
            }
            if !extra.is_empty() {
                fs::write(suffix(&path, extra), b"invalid").unwrap()
            }
            assert!(open(&path).is_err());
            assert_eq!(fs::read(&path).ok().as_deref(), header);
            if header.is_some() {
                fs::remove_file(&path).unwrap()
            }
            if !extra.is_empty() {
                fs::remove_file(suffix(&path, extra)).unwrap()
            }
        }
    }
}
