//! Receiver-local elapsed time shared between a daemon and its private child.
//!
//! Values are meaningful only on the same boot of the same host. They must
//! never be read from a peer frame or persisted in a receipt.

/// Read a monotonic timestamp in milliseconds for one attempt, or fail closed.
#[cfg(unix)]
pub(crate) fn now_ms() -> Option<u64> {
    // Count suspend time on Linux. Both endpoints compile this same module.
    #[cfg(target_os = "linux")]
    let clock = libc::CLOCK_BOOTTIME;
    #[cfg(not(target_os = "linux"))]
    let clock = libc::CLOCK_MONOTONIC;
    let mut value = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: value is a writable timespec and clock is a platform clock ID.
    if unsafe { libc::clock_gettime(clock, &mut value) } != 0 {
        return None;
    }
    let secs = u64::try_from(value.tv_sec).ok()?;
    let nanos = u64::try_from(value.tv_nsec).ok()?;
    secs.checked_mul(1000)?.checked_add(nanos / 1_000_000)
}

/// Read the common tick count in milliseconds since Windows startup.
#[cfg(windows)]
pub(crate) fn now_ms() -> Option<u64> {
    // SAFETY: GetTickCount64 takes no arguments and cannot fail.
    Some(unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() })
}

/// Unreviewed platforms cannot establish a cross-process lease.
#[cfg(not(any(unix, windows)))]
pub(crate) fn now_ms() -> Option<u64> {
    None
}
