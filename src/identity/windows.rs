//! Windows console and process-table probes using the Win32 API.

use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, INVALID_HANDLE_VALUE, STILL_ACTIVE, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Console::GetConsoleWindow;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

/// Returns `con:<window handle>` for the console this process is attached to.
pub(crate) fn controlling_tty() -> Option<String> {
    // SAFETY: GetConsoleWindow is a read-only Win32 query with no pointer arguments.
    let hwnd = unsafe { GetConsoleWindow() };
    super::console_tty(hwnd as usize)
}

/// Returns `pid`'s parent after checking snapshot presence and process-id reuse.
pub(crate) fn parent_of(pid: i64) -> Option<i64> {
    let mut table = process_table()?;
    if let Some(index) = table.iter().position(|row| i64::from(row.pid) == pid) {
        let ppid = table[index].ppid;
        table[index].started = started_at(table[index].pid);
        if let Some(parent_index) = table.iter().position(|row| row.pid == ppid) {
            table[parent_index].started = started_at(table[parent_index].pid);
        }
    }
    super::parent_in(&table, pid)
}

fn process_table() -> Option<Vec<super::ProcRecord>> {
    // SAFETY: the snapshot handle is checked and closed exactly once. PROCESSENTRY32W
    // is zeroed and its size field initialized as required by the Win32 ABI.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut table = Vec::new();
        if Process32FirstW(snapshot, &mut entry) != 0 {
            loop {
                table.push(super::ProcRecord {
                    pid: entry.th32ProcessID,
                    ppid: entry.th32ParentProcessID,
                    started: 0,
                });
                if Process32NextW(snapshot, &mut entry) == 0 {
                    break;
                }
            }
            CloseHandle(snapshot);
            Some(table)
        } else {
            CloseHandle(snapshot);
            None
        }
    }
}

fn started_at(pid: u32) -> u64 {
    // SAFETY: the process handle is checked and closed exactly once; the FILETIME
    // output pointers reference initialized stack values owned by this call.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return 0;
        }
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok = GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user);
        CloseHandle(process);
        if ok == 0 {
            0
        } else {
            (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime)
        }
    }
}

/// Check whether the process is still running without waiting for it to exit.
pub(crate) fn pid_alive(pid: i64) -> bool {
    super::pid_alive_windows_with(pid, |pid| {
        // A retained handle can keep an exited process open. A zero-time wait distinguishes
        // that case even if the child returned the numeric value of STILL_ACTIVE.
        // SAFETY: Each non-null process handle is closed once after the synchronous call.
        // The fallback output pointer is valid for a single u32 for the duration of the call.
        unsafe {
            let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if !process.is_null() {
                let state = WaitForSingleObject(process, 0);
                CloseHandle(process);
                return state == WAIT_TIMEOUT;
            }
            // Another account's process may grant limited queries without synchronization.
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return false;
            }
            let mut code = 0;
            let ok = GetExitCodeProcess(process, &mut code);
            CloseHandle(process);
            ok != 0 && code == STILL_ACTIVE as u32
        }
    })
}

/// Returns none because this port does not read ancestor environments on Windows.
pub(crate) fn env_of(_pid: i64, _name: &str) -> Option<String> {
    None
}
