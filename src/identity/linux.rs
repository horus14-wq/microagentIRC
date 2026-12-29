//! Linux `/proc` readers for terminal, parent and environment facts.

use std::fs;
use std::path::Path;

/// Returns the first controlling-terminal path linked by stdin, stdout or stderr.
pub(crate) fn controlling_tty() -> Option<String> {
    super::controlling_tty_with_links(|fd| {
        let path = Path::new("/proc/self/fd").join(fd);
        fs::read_link(path)
            .ok()
            .map(|target| target.to_string_lossy().into_owned())
    })
}

/// Returns `pid`'s parent from `/proc/<pid>/stat`, or none when unreadable.
pub(crate) fn parent_of(pid: i64) -> Option<i64> {
    super::parent_of_with_read(pid, |pid| {
        fs::read_to_string(format!("/proc/{pid}/stat")).ok()
    })
}

/// Returns one variable from `pid`'s initial environment, or none when unreadable.
pub(crate) fn env_of(pid: i64, name: &str) -> Option<String> {
    super::env_of_with_read(pid, name, |pid| {
        fs::read(format!("/proc/{pid}/environ")).ok()
    })
}
