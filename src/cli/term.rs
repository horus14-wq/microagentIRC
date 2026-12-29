//! Terminal size and ANSI mode for `tail --screen` and `tail --human`, the per-OS bits of
//! `cmd/mairc/platform_unix.go` and `platform_windows.go`.

/// `termSize` asks the terminal on stdout for its size in characters; `None` when stdout is not a
/// terminal. A terminal that does not know its size answers `Some((0, 0))`, like Go's ioctl result.
#[cfg(unix)]
pub(crate) fn term_size() -> Option<(i64, i64)> {
    // SAFETY: ioctl TIOCGWINSZ writes a winsize into `ws`; the call itself is safe.
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0 {
            Some((i64::from(ws.ws_col), i64::from(ws.ws_row)))
        } else {
            None
        }
    }
}

/// `termSize` asks the console on stdout for its window size; `None` when stdout is not a console.
#[cfg(windows)]
pub(crate) fn term_size() -> Option<(i64, i64)> {
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo, GetStdHandle, STD_OUTPUT_HANDLE,
    };
    // SAFETY: GetConsoleScreenBufferInfo writes a CONSOLE_SCREEN_BUFFER_INFO; the call is safe.
    unsafe {
        let h: HANDLE = GetStdHandle(STD_OUTPUT_HANDLE);
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = std::mem::zeroed();
        if GetConsoleScreenBufferInfo(h, &mut info) == 0
            || info.srWindow.Right < info.srWindow.Left
            || info.srWindow.Bottom < info.srWindow.Top
        {
            return None;
        }
        Some((
            i64::from(info.srWindow.Right - info.srWindow.Left) + 1,
            i64::from(info.srWindow.Bottom - info.srWindow.Top) + 1,
        ))
    }
}

/// `enableVT` turns on ANSI escape codes in a Windows console; a no-op elsewhere, like Go.
#[cfg(unix)]
pub(crate) fn enable_vt() {}

/// `enableVT` turns on ANSI escape codes in the console on stdout, which Windows 10 and later
/// consoles accept but do not all have on; a console that refuses keeps its mode.
#[cfg(windows)]
pub(crate) fn enable_vt() {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_OUTPUT_HANDLE,
        SetConsoleMode,
    };
    // SAFETY: GetConsoleMode/SetConsoleMode take the console handle and a mode out/in parameter.
    unsafe {
        let h: HANDLE = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode: u32 = 0;
        if h.is_null() || h == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            return;
        }
        if GetConsoleMode(h, &mut mode) == 0 || mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0 {
            return;
        }
        let _ = SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
    }
}
