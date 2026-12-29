//! Unknown-platform process probes that deliberately report no facts.

/// Returns none on platforms without a supported terminal probe.
pub(crate) fn controlling_tty() -> Option<String> {
    None
}

/// Returns none on platforms without a supported parent-process probe.
pub(crate) fn parent_of(_pid: i64) -> Option<i64> {
    None
}

/// Returns none on platforms without a supported environment probe.
pub(crate) fn env_of(_pid: i64, _name: &str) -> Option<String> {
    None
}
