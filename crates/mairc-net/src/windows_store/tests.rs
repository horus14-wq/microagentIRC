//! Native Windows tests using only disposable local directories.

use super::*;
use std::{fs, path::PathBuf, process::Command, sync::Barrier};

fn profile() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("private");
    ensure_directory(&path).unwrap();
    (temp, path)
}

#[test]
fn rejects_namespaces_and_ambiguous_components() {
    for path in [
        r"relative",
        r"C:relative",
        r"\\host\share\dir",
        r"\\.\C:\dir",
        r"C:\",
        r"C:\safe\..\dir",
        r"C:\dir:stream",
        r"C:\dir.",
        r"C:\dir ",
    ] {
        assert!(open_directory(Path::new(path)).is_err());
    }
    let (_temp, path) = profile();
    for child in [
        "",
        ".",
        "..",
        "a:b",
        "child.",
        "child ",
        "sub/name",
        r"sub\name",
        STAGING,
        LOCK,
    ] {
        assert!(read_optional(&path, child, 0).is_err());
        assert!(replace(&path, child, b"x").is_err());
    }
    assert_eq!(read_optional(&path, "missing", 0).unwrap(), None);
    assert!(read_optional(&path.join("missing"), "missing", 0).is_err());
}

#[test]
fn stale_private_stage_is_never_published_and_retry_is_idempotent() {
    let (_temp, path) = profile();
    let dir = open_directory(&path).unwrap();
    let mut partial = child(&dir, STAGING, &User::current().unwrap(), Open::Stage)
        .unwrap()
        .unwrap();
    partial
        .write_all(b"incomplete data left by an interrupted operation")
        .unwrap();
    drop(partial);
    assert!(read(&path, "key", 8).is_err());
    assert_eq!(create_or_read(&path, "key", b"first", 8).unwrap(), b"first");
    assert_eq!(
        create_or_read(&path, "key", b"second", 8).unwrap(),
        b"first"
    );
    assert!(read(&path, "key", 4).is_err());
    assert!(replace_checked(&path, "key", b"next", 8, Some(b"wrong")).is_err());
    assert_eq!(read(&path, "key", 8).unwrap(), b"first");
    replace_checked(&path, "key", b"next", 8, Some(b"first")).unwrap();
    assert_eq!(read(&path, "key", 8).unwrap(), b"next");
    assert!(!path.join(STAGING).exists());
}

#[test]
fn existing_handles_block_substitution_and_cross_process_writes() {
    let (_temp, path) = profile();
    replace(&path, "key", b"first").unwrap();
    let dir = open_directory(&path).unwrap();
    assert!(fs::rename(&path, path.with_file_name("moved")).is_err());
    let user = User::current().unwrap();
    let key = child(&dir, "key", &user, Open::Read).unwrap().unwrap();
    assert!(fs::write(path.join("key"), "changed").is_err());
    assert!(fs::rename(path.join("key"), path.join("other")).is_err());
    assert!(replace(&path, "key", b"second").is_err());
    drop(key);
    let writer = OpenOptions::new()
        .write(true)
        .open(path.join("key"))
        .unwrap();
    assert!(read(&path, "key", 8).is_err());
    drop(writer);
    assert_eq!(read(&path, "key", 8).unwrap(), b"first");
}

#[test]
fn concurrent_initialization_has_one_winner_and_stable_retries() {
    let (_temp, path) = profile();
    let start = Barrier::new(2);
    let attempt = |bytes: &[u8]| {
        start.wait();
        create_or_read(&path, "key", bytes, 8)
    };
    let results = std::thread::scope(|scope| {
        let first = scope.spawn(|| attempt(b"one"));
        let second = scope.spawn(|| attempt(b"two"));
        [first.join().unwrap(), second.join().unwrap()]
    });
    let winner = read(&path, "key", 8).unwrap();
    assert!(results.iter().any(Result::is_ok));
    for bytes in results.into_iter().flatten() {
        assert_eq!(bytes, winner);
    }
    assert_eq!(create_or_read(&path, "key", b"retry", 8).unwrap(), winner);
}

#[test]
fn hard_links_to_key_or_staging_file_are_never_opened_for_mutation() {
    let (_temp, path) = profile();
    replace(&path, "key", b"first").unwrap();
    fs::hard_link(path.join("key"), path.join(STAGING)).unwrap();
    assert!(read(&path, "key", 8).is_err());
    assert!(replace(&path, "key", b"changed").is_err());
    assert!(replace(&path, "other", b"changed").is_err());
    assert_eq!(fs::read(path.join("key")).unwrap(), b"first");
    assert!(!path.join("other").exists());
}

#[test]
fn junctions_are_refused_as_leaf_and_ancestor() {
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("target");
    ensure_directory(&target).unwrap();
    // Creating a local junction requires no symbolic-link privilege. Use only
    // literal shell arguments in a disposable working directory.
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    let output = Command::new(system.join(r"System32\cmd.exe"))
        .current_dir(temp.path())
        .args(["/D", "/C", "mklink", "/J", "alias", "target"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let alias = temp.path().join("alias");
    assert!(open_directory(&alias).is_err());
    assert!(ensure_directory(&alias.join("child")).is_err());
    assert!(!target.join("child").exists());
    fs::remove_dir(alias).unwrap();
}
