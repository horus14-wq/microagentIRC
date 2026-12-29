//! macOS process facts read through the system `/bin/ps` command.

use std::process::Command;

fn ps_command(args: &[&str]) -> Option<String> {
    let output = Command::new("/bin/ps").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Returns this process's controlling terminal path, or none when it has no terminal.
pub(crate) fn controlling_tty() -> Option<String> {
    super::controlling_tty_with_ps(ps_command, std::process::id().into())
}

/// Returns `pid`'s parent according to `/bin/ps`, or none when unavailable.
pub(crate) fn parent_of(pid: i64) -> Option<i64> {
    super::parent_of_with_ps(ps_command, pid)
}

/// Returns none because macOS does not expose another process's environment unprivileged.
pub(crate) fn env_of(_pid: i64, _name: &str) -> Option<String> {
    None
}
