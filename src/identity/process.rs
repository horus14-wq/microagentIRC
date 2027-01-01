//! OS-verified process facts for conversation ownership. Terminal and environment
//! hints are deliberately outside this interface.

#[cfg(windows)]
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;

const MAX_ARGUMENT_BYTES: usize = 16 * 1024;

/// A native PID and creation timestamp, compared together to detect reuse.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub(crate) struct Lifetime {
    pub pid: u32,
    pub born: u64,
}

/// Process image and parent as verified under the local effective account.
pub(crate) struct Process {
    pub lifetime: Lifetime,
    pub parent: u32,
    pub image: PathBuf,
}

/// Read the process under the current effective account, or fail closed.
#[cfg(target_os = "linux")]
pub(crate) fn process(pid: u32) -> Option<Process> {
    use std::{fs, os::unix::fs::MetadataExt};

    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let root = PathBuf::from(format!("/proc/{pid}"));
    if fs::metadata(&root).ok()?.uid() != uid {
        return None;
    }
    let facts = || {
        let stat = fs::read_to_string(root.join("stat")).ok()?;
        let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
        if matches!(fields.next()?, "Z" | "X") {
            return None;
        }
        let parent = fields.next()?.parse().ok()?;
        let born = fields.nth(17)?.parse().ok()?;
        Some((parent, born))
    };
    let (parent, born) = facts()?;
    let image = fs::read_link(root.join("exe")).ok()?;
    if facts()? != (parent, born) || fs::metadata(&root).ok()?.uid() != uid {
        return None;
    }
    Some(Process {
        lifetime: Lifetime { pid, born },
        parent,
        image,
    })
}

/// Read same-account process facts through libproc.
#[cfg(target_os = "macos")]
pub(crate) fn process(pid: u32) -> Option<Process> {
    use std::{
        ffi::OsString,
        mem::{MaybeUninit, size_of},
        os::unix::ffi::OsStringExt,
    };

    let native = i32::try_from(pid).ok()?;
    let facts = || {
        let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
        // SAFETY: libproc writes at most the size of this buffer. An exact
        // return size is required before reading the record.
        let len = unsafe {
            libc::proc_pidinfo(
                native,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size_of::<libc::proc_bsdinfo>() as i32,
            )
        };
        if len as usize != size_of::<libc::proc_bsdinfo>() {
            return None;
        }
        // SAFETY: libproc initialized this record. geteuid has no preconditions.
        let (info, uid) = unsafe { (info.assume_init(), libc::geteuid()) };
        if info.pbi_pid != pid || info.pbi_uid != uid || info.pbi_status == libc::SZOMB {
            return None;
        }
        let born = info
            .pbi_start_tvsec
            .checked_mul(1_000_000)?
            .checked_add(info.pbi_start_tvusec)?;
        Some((info.pbi_ppid, born))
    };
    let (parent, born) = facts()?;
    let mut path = vec![0; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: The buffer is writable for its entire advertised length.
    if unsafe { libc::proc_pidpath(native, path.as_mut_ptr().cast(), path.len() as u32) } <= 0 {
        return None;
    }
    path.truncate(path.iter().position(|byte| *byte == 0)?);
    if path.is_empty() || facts()? != (parent, born) {
        return None;
    }
    Some(Process {
        lifetime: Lifetime { pid, born },
        parent,
        image: OsString::from_vec(path).into(),
    })
}

/// Read live process facts through a same-SID process handle.
#[cfg(target_os = "windows")]
pub(crate) fn process(pid: u32) -> Option<Process> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows_sys::Win32::System::Threading::QueryFullProcessImageNameW;

    let (handle, lifetime) = windows_process(pid)?;
    let parent = u32::try_from(super::parent_of(pid.into())?).ok()?;
    let mut image = vec![0; 32768];
    let mut len = image.len() as u32;
    // SAFETY: The process handle and writable image buffer live through the query.
    if unsafe {
        QueryFullProcessImageNameW(handle.as_raw_handle(), 0, image.as_mut_ptr(), &mut len)
    } == 0
        || !windows_live(&handle)
    {
        return None;
    }
    Some(Process {
        lifetime,
        parent,
        image: OsString::from_wide(image.get(..len as usize)?).into(),
    })
}

#[cfg(windows)]
fn windows_process(pid: u32) -> Option<(OwnedHandle, Lifetime)> {
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Foundation::FILETIME,
        Security::TOKEN_QUERY,
        System::Threading::{
            GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_SYNCHRONIZE,
        },
    };

    // SAFETY: This opens a process handle with query and wait access only.
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        return None;
    }
    // SAFETY: OpenProcess returned a fresh owned handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let raw = handle.as_raw_handle();
    let mut token = null_mut();
    // SAFETY: The process handle remains open and the token output is writable.
    if unsafe { OpenProcessToken(raw, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    // SAFETY: The successful call created a fresh token handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    crate::windows_store::User::current()
        .ok()?
        .verify_token(token.as_handle())
        .ok()?;
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: The process handle is live and all FILETIME outputs are writable.
    if unsafe { GetProcessTimes(raw, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let born = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    Some((handle, Lifetime { pid, born }))
}

#[cfg(windows)]
fn windows_live(handle: &OwnedHandle) -> bool {
    use windows_sys::Win32::{Foundation::WAIT_TIMEOUT, System::Threading::WaitForSingleObject};
    // SAFETY: The process handle has SYNCHRONIZE access. A zero-time wait never blocks.
    unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) == WAIT_TIMEOUT }
}

/// Whether the process identified by this PID and birth time is still present.
pub(crate) fn live(lifetime: Lifetime) -> bool {
    #[cfg(windows)]
    {
        windows_process(lifetime.pid)
            .is_some_and(|(handle, current)| current == lifetime && windows_live(&handle))
    }
    #[cfg(unix)]
    process(lifetime.pid).is_some_and(|current| current.lifetime == lifetime)
}

/// Reject service, shared-host and unrecognized launch modes before automatic selection.
#[cfg(target_os = "linux")]
pub(crate) fn allows_automatic_owner(lifetime: Lifetime, family: &str) -> bool {
    arguments(lifetime.pid).is_some_and(|raw| {
        let Ok(text) = std::str::from_utf8(&raw) else {
            return false;
        };
        let mut args = text.split('\0');
        let Some(launcher) = args.next() else {
            return false;
        };
        let args = args.collect::<Vec<_>>();
        if family == "grok" {
            let Some(owner) = process(lifetime.pid).filter(|owner| owner.lifetime == lifetime)
            else {
                return false;
            };
            if !versioned_grok(&owner.image) || !grok_launcher(launcher, &owner.image) {
                return false;
            }
        }
        dedicated_arguments(family, &args) && live(lifetime)
    })
}

#[cfg(target_os = "linux")]
fn arguments(pid: u32) -> Option<zeroize::Zeroizing<Vec<u8>>> {
    use std::{fs::File, io::Read};
    // Reserve the complete bounded buffer so reading cannot leave old copies of argv.
    let mut raw = zeroize::Zeroizing::new(Vec::with_capacity(MAX_ARGUMENT_BYTES + 1));
    File::open(format!("/proc/{pid}/cmdline"))
        .ok()?
        .take(MAX_ARGUMENT_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() > MAX_ARGUMENT_BYTES || raw.pop()? != 0 || raw.is_empty() {
        return None;
    }
    Some(raw)
}

/// Read bounded kernel argv without flattening its argument boundaries.
#[cfg(target_os = "macos")]
pub(crate) fn allows_automatic_owner(lifetime: Lifetime, family: &str) -> bool {
    mac_argv(lifetime.pid).is_some_and(|raw| {
        mac_arguments(&raw).is_some_and(|args| dedicated_arguments(family, &args)) && live(lifetime)
    })
}

#[cfg(target_os = "macos")]
fn mac_argv(pid: u32) -> Option<zeroize::Zeroizing<Vec<u8>>> {
    use std::{mem::size_of_val, ptr::null_mut};
    let mut limits = [libc::CTL_KERN, libc::KERN_ARGMAX];
    let mut argmax = 0i32;
    let mut len = size_of_val(&argmax);
    // SAFETY: The MIB is fixed and the output points at one writable C int.
    if unsafe {
        libc::sysctl(
            limits.as_mut_ptr(),
            2,
            (&raw mut argmax).cast(),
            &mut len,
            null_mut(),
            0,
        )
    } != 0
        || len != size_of_val(&argmax)
        || !(1..=1024 * 1024).contains(&argmax)
    {
        return None;
    }
    let mut mib = [
        libc::CTL_KERN,
        libc::KERN_PROCARGS2,
        i32::try_from(pid).ok()?,
    ];
    // The kernel includes environment data after argv. Keep it in this buffer only.
    let mut raw = zeroize::Zeroizing::new(vec![0; argmax as usize]);
    let mut len = raw.len();
    // SAFETY: All output pointers address writable storage of the advertised size.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            raw.as_mut_ptr().cast(),
            &mut len,
            null_mut(),
            0,
        )
    } != 0
        || len > raw.len()
    {
        return None;
    }
    zeroize::Zeroize::zeroize(&mut raw[len..]);
    raw.truncate(len);
    Some(raw)
}

/// Recognize the Grok release verified with dedicated Linux print sessions.
#[cfg(target_os = "linux")]
pub(crate) fn versioned_grok(image: &std::path::Path) -> bool {
    if image.file_name().and_then(|name| name.to_str()) != Some("grok-1.0.124-linux-x86_64") {
        return false;
    }
    let Some(root) = image
        .parent()
        .filter(|dir| dir.ends_with(".grok/downloads"))
        .and_then(std::path::Path::parent)
    else {
        return false;
    };
    std::fs::canonicalize(root.join("bin/grok")).is_ok_and(|target| target == image)
}

#[cfg(target_os = "linux")]
fn grok_launcher(launcher: &str, image: &std::path::Path) -> bool {
    use std::path::Path;

    let path = Path::new(launcher);
    launcher == "grok"
        || (path.is_absolute()
            && (path == image
                || (path.ends_with(".grok/bin/grok")
                    && std::fs::canonicalize(path).is_ok_and(|target| target == image))))
}

/// Recognize a native Claude installation whose actual executable is named
/// after its release. The stable launcher must still resolve to that image.
#[cfg(any(target_os = "linux", target_os = "macos", test))]
pub(crate) fn versioned_claude(image: &std::path::Path) -> bool {
    let Some(release) = image.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let mut parts = release.split('.');
    if !(0..3).all(|_| {
        parts
            .next()
            .is_some_and(|s| (1..=10).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()))
    }) || parts.next().is_some()
    {
        return false;
    }
    let Some(dir) = image
        .parent()
        .filter(|p| p.ends_with(".local/share/claude/versions"))
    else {
        return false;
    };
    let Some(local) = dir.ancestors().nth(3) else {
        return false;
    };
    std::fs::canonicalize(local.join("bin/claude")).is_ok_and(|target| target == image)
}

#[cfg(any(target_os = "macos", test))]
fn mac_arguments(raw: &[u8]) -> Option<Vec<&str>> {
    use std::path::Path;

    fn nul_field(raw: &[u8]) -> Option<(&[u8], &[u8])> {
        let nul = raw.iter().position(|byte| *byte == 0)?;
        Some((&raw[..nul], &raw[nul + 1..]))
    }

    let (count, tail) = raw.split_at_checked(size_of::<i32>())?;
    let count = usize::try_from(i32::from_ne_bytes(count.try_into().ok()?)).ok()?;
    let tail = tail.get(..tail.len().min(MAX_ARGUMENT_BYTES))?;
    let (path, padded) = nul_field(tail)?;
    if path.is_empty() || !(1..=padded.len()).contains(&count) {
        return None;
    }
    let argv = padded.iter().position(|byte| *byte != 0)?;
    let mut rest = &padded[argv..];
    let mut args = Vec::new();
    for index in 0..count {
        let (arg, next) = nul_field(rest)?;
        rest = next;
        let arg = std::str::from_utf8(arg).ok()?;
        if index == 0 {
            // Padding precedes argv[0]. Require its basename to agree
            // with the kernel path so an empty or ambiguous argv[0]
            // cannot make us consume the next argument as the executable.
            let executable = std::str::from_utf8(path).ok()?;
            let name = Path::new(arg).file_name()?;
            if name != Path::new(executable).file_name()?
                && !(name == "claude" && versioned_claude(Path::new(executable)))
            {
                return None;
            }
        } else {
            args.push(arg);
        }
    }
    Some(args)
}

fn dedicated_arguments(family: &str, args: &[&str]) -> bool {
    // Inspect all tokens so a global option before a shared subcommand does
    // not hide the subcommand. Only a small set of known dedicated first
    // arguments is allowed when the process was started with arguments.
    if args.iter().any(|arg| {
        matches!(
            arg.split_once('=').map_or(*arg, |(flag, _)| flag),
            "acp"
                | "app-server"
                | "app-server-proxy"
                | "daemon"
                | "exec-server"
                | "host-server"
                | "mcp"
                | "mcp-server"
                | "server"
                | "serve"
                | "worker"
                | "--acp"
                | "--experimental-acp"
                | "--leader"
                | "--server"
        )
    }) {
        return false;
    }
    #[cfg(target_os = "linux")]
    if family == "grok" {
        return grok_print_arguments(args);
    }
    let first = args.first().copied().unwrap_or("--");
    if first == "--" {
        return matches!(family, "codex" | "claude" | "agy" | "gemini");
    }
    match family {
        "codex" => matches!(first, "exec" | "resume" | "fork"),
        "claude" => matches!(
            first,
            "--resume" | "--continue" | "--fork-session" | "--print" | "-r" | "-c" | "-p"
        ),
        "agy" => matches!(first, "--conversation" | "--print" | "-p"),
        "gemini" => matches!(first, "--resume" | "--prompt" | "-r" | "-p"),
        _ => false,
    }
}

#[cfg(target_os = "linux")]
fn grok_print_arguments(args: &[&str]) -> bool {
    // One prompt, one native process. The verified tool list excludes native
    // tools that could start work for a second conversation under this owner.
    let ["-p", prompt, rest @ ..] = args else {
        return false;
    };
    if prompt.is_empty() || prompt.starts_with('-') {
        return false;
    }

    let mut flags = rest;
    let mut no_subagents = false;
    let mut mcp_tools = false;
    let mut resume = false;
    let mut session = false;
    let mut fork = false;
    while let [flag, rest @ ..] = flags {
        flags = rest;
        match *flag {
            "--no-subagents" if !no_subagents => no_subagents = true,
            "--no-memory" | "--disable-web-search" => (),
            "--fork-session" if !fork => fork = true,
            "--tools" if !mcp_tools => {
                let ["search_tool,use_tool", tail @ ..] = flags else {
                    return false;
                };
                mcp_tools = true;
                flags = tail;
            }
            "--resume" | "--session-id" | "--model" | "--output-format" | "--allow" => {
                let [value, tail @ ..] = flags else {
                    return false;
                };
                if value.is_empty() || value.starts_with('-') {
                    return false;
                }
                match *flag {
                    "--resume" if !resume && !session => resume = true,
                    "--session-id" if !session && !resume => session = true,
                    "--model" | "--output-format" | "--allow" => (),
                    _ => return false,
                }
                flags = tail;
            }
            _ => return false,
        }
    }
    no_subagents && mcp_tools && (!fork || resume)
}

#[cfg(windows)]
/// Check native argv only for a live, same-user Windows process instance.
pub(crate) fn allows_automatic_owner(lifetime: Lifetime, family: &str) -> bool {
    windows_process(lifetime.pid).is_some_and(|(handle, current)| {
        current == lifetime
            && windows_command_line(&handle)
                .and_then(|line| windows_arguments(&line))
                .is_some_and(|args| {
                    let borrowed = args.iter().map(|arg| arg.as_str()).collect::<Vec<_>>();
                    dedicated_arguments(family, &borrowed)
                })
            && windows_live(&handle)
    })
}

#[cfg(windows)]
fn windows_command_line(handle: &OwnedHandle) -> Option<zeroize::Zeroizing<Vec<u16>>> {
    use windows_sys::{
        Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation},
        Win32::Foundation::UNICODE_STRING,
    };
    use zeroize::Zeroizing;

    // The native record starts with an aligned UNICODE_STRING containing a
    // byte count and a pointer into the same buffer.
    let mut raw = Zeroizing::new(vec![0usize; MAX_ARGUMENT_BYTES / size_of::<usize>()]);
    let base = raw.as_mut_ptr().cast::<u8>();
    let mut len = 0;
    // SAFETY: The live process handle has query access. The aligned buffer
    // and the returned-length output live through this synchronous call.
    let status = unsafe {
        NtQueryInformationProcess(
            handle.as_raw_handle(),
            ProcessCommandLineInformation,
            base.cast(),
            MAX_ARGUMENT_BYTES as u32,
            &mut len,
        )
    };
    let len = len as usize;
    let header = size_of::<UNICODE_STRING>();
    if status != 0 || !(header..=MAX_ARGUMENT_BYTES).contains(&len) {
        return None;
    }
    // SAFETY: The successful query returned at least one aligned native record.
    let line = unsafe { base.cast::<UNICODE_STRING>().read() };
    let start = line.Buffer.addr().checked_sub(base.addr())?;
    let end = start.checked_add(usize::from(line.Length))?;
    if start < header || end > len || !(start | end).is_multiple_of(2) || start == end {
        return None;
    }
    // SAFETY: The offset and length describe initialized, aligned UTF-16
    // storage wholly inside raw. Derive the pointer from raw itself.
    let text =
        unsafe { std::slice::from_raw_parts(base.add(start).cast::<u16>(), (end - start) / 2) };
    if text.contains(&0) {
        return None;
    }
    let mut text_with_nul = Zeroizing::new(Vec::with_capacity(text.len() + 1));
    text_with_nul.extend_from_slice(text);
    text_with_nul.push(0);
    Some(text_with_nul)
}

#[cfg(windows)]
fn windows_arguments(line: &[u16]) -> Option<Vec<zeroize::Zeroizing<String>>> {
    use windows_sys::Win32::{Foundation::LocalFree, UI::Shell::CommandLineToArgvW};
    use zeroize::{Zeroize, Zeroizing};

    if line.last() != Some(&0) || line.len() < 2 {
        return None;
    }
    struct Argv(*mut *mut u16);
    impl Drop for Argv {
        fn drop(&mut self) {
            // SAFETY: The parser returned one LocalAlloc allocation for argv.
            unsafe { LocalFree(self.0.cast()) };
        }
    }
    let mut count = 0;
    // SAFETY: line is NUL-terminated, and count is writable.
    let argv = unsafe { CommandLineToArgvW(line.as_ptr(), &mut count) };
    if argv.is_null() {
        return None;
    }
    let argv = Argv(argv);
    if !(1..line.len()).contains(&usize::try_from(count).ok()?) {
        return None;
    }
    // SAFETY: The OS returned count initialized pointers to NUL-terminated
    // strings in argv's allocation. We own the allocation until drop.
    let parts = unsafe { std::slice::from_raw_parts(argv.0, count as usize) };
    let mut args = Vec::new();
    let mut valid = true;
    for (index, &arg) in parts.iter().enumerate() {
        // SAFETY: Each OS argv entry points to its own writable string.
        let text = unsafe {
            let mut len = 0;
            while *arg.add(len) != 0 {
                len += 1;
            }
            std::slice::from_raw_parts_mut(arg, len)
        };
        if index == 0 {
            valid &= !text.is_empty();
        } else if let Ok(arg) = String::from_utf16(text) {
            args.push(Zeroizing::new(arg));
        } else {
            valid = false;
        }
        text.zeroize();
    }
    valid.then_some(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn versioned_claude_requires_a_matching_launcher() {
        let root = tempfile::tempdir().unwrap();
        let local = root.path().canonicalize().unwrap().join(".local");
        let versions = local.join("share/claude/versions");
        let launcher = local.join("bin/claude");
        std::fs::create_dir_all(&versions).unwrap();
        std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        let image = versions.join("2.1.358");
        std::fs::write(&image, []).unwrap();
        assert!(!versioned_claude(&image));
        std::os::unix::fs::symlink(&image, &launcher).unwrap();
        assert!(versioned_claude(&image));
        let mut raw = 2i32.to_ne_bytes().to_vec();
        raw.extend_from_slice(image.to_str().unwrap().as_bytes());
        raw.extend_from_slice(b"\0\0claude\0--continue\0");
        assert_eq!(mac_arguments(&raw).unwrap(), vec!["--continue"]);
        let other = versions.join("2.1.359");
        std::fs::write(&other, []).unwrap();
        assert!(!versioned_claude(&other));
        std::fs::remove_file(&launcher).unwrap();
        let invalid = versions.join("2.1.358-extra");
        std::fs::write(&invalid, []).unwrap();
        std::os::unix::fs::symlink(&invalid, &launcher).unwrap();
        assert!(!versioned_claude(&invalid));
        assert!(mac_arguments(&raw).is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn grok_requires_verified_launcher_and_restricted_print_arguments() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(".grok");
        let launcher = root.join("bin/grok");
        let image = root.join("downloads/grok-1.0.124-linux-x86_64");
        std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        std::fs::create_dir_all(image.parent().unwrap()).unwrap();
        std::fs::write(&image, []).unwrap();
        assert!(!versioned_grok(&image));
        std::os::unix::fs::symlink(&image, &launcher).unwrap();
        assert!(versioned_grok(&image));
        assert!(grok_launcher(launcher.to_str().unwrap(), &image));
        assert!(!grok_launcher("shim/grok", &image));
        assert!(!versioned_grok(
            &root.join("downloads/grok-1.0.125-linux-x86_64")
        ));

        let base = [
            "-p",
            "one prompt",
            "--no-subagents",
            "--tools",
            "search_tool,use_tool",
        ];
        assert!(dedicated_arguments("grok", &base));
        assert!(dedicated_arguments(
            "grok",
            &[&base[..], &["--resume", "local-id", "--fork-session"]].concat()
        ));
        for extra in [
            &["acp"][..],
            &["daemon"],
            &["--leader"],
            &["--leader-socket", "/tmp/shared"],
            &["agent", "stdio"],
            &["--tools", "search_tool,use_tool,workflow"],
            &["--fork-session"],
            &["--resume", "local-id", "--session-id", "other-id"],
        ] {
            assert!(!dedicated_arguments("grok", &[&base[..], extra].concat()));
        }
        assert!(!dedicated_arguments(
            "grok",
            &["-p", "one prompt", "--tools", "search_tool,use_tool"]
        ));
        assert!(!dedicated_arguments("grok", &base[..3]));
        assert!(!dedicated_arguments("grok", &base[1..]));
    }

    #[test]
    fn automatic_owner_needs_a_supported_dedicated_invocation() {
        for (family, args, allowed) in [
            ("codex", vec![], true),
            ("codex", vec!["resume", "thread-id"], true),
            ("codex", vec!["app-server"], false),
            ("codex", vec!["resume", "--server=true"], false),
            ("claude", vec!["--continue"], true),
            ("claude", vec!["mcp", "serve"], false),
            ("agy", vec!["--conversation", "native-id"], true),
            ("gemini", vec!["--experimental-acp"], false),
            ("devin", vec![], false),
            ("opencode", vec!["--"], false),
        ] {
            assert_eq!(
                dedicated_arguments(family, &args),
                allowed,
                "{family} {args:?}"
            );
        }
    }

    #[test]
    fn mac_arguments_preserve_spaces_and_exclude_environment() {
        let mut raw = 4i32.to_ne_bytes().to_vec();
        raw.extend_from_slice(b"/Applications/Codex Beta/codex\0\0/Applications/Codex Beta/codex\0resume\0two words\0\0ENV=app-server\0");
        let args = mac_arguments(&raw).unwrap();
        assert_eq!(args, ["resume", "two words", ""]);
        assert!(dedicated_arguments("codex", &args));
        raw.truncate(raw.len() - b"\0ENV=app-server\0".len());
        assert!(mac_arguments(&raw).is_none());

        let mut raw = 2i32.to_ne_bytes().to_vec();
        raw.extend_from_slice(b"/opt/codex\0\0app-server\0ENV=value\0");
        assert!(mac_arguments(&raw).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_can_query_argv_for_the_current_process() {
        let this = process(std::process::id()).unwrap();
        let raw = mac_argv(this.lifetime.pid).unwrap();
        let actual = mac_arguments(&raw).unwrap();
        assert!(
            actual == std::env::args().skip(1).collect::<Vec<_>>(),
            "the kernel and runtime disagree on the current process argv"
        );
        assert!(live(this.lifetime));
        assert!(!live(Lifetime {
            born: this.lifetime.born ^ 1,
            ..this.lifetime
        }));
    }

    #[cfg(windows)]
    #[test]
    fn windows_arguments_parse_paths_with_spaces_and_reject_shared_modes() {
        for (line, expected) in [
            (
                r#""C:\Program Files\Codex\codex.exe" resume "two words""#,
                true,
            ),
            (r#""C:\Program Files\Codex\codex.exe" "app-server""#, false),
            (r#" "C:\Program Files\Codex\codex.exe" resume"#, false),
        ] {
            let line = line.encode_utf16().chain([0]).collect::<Vec<_>>();
            let actual = windows_arguments(&line).is_some_and(|args| {
                let args = args.iter().map(|arg| arg.as_str()).collect::<Vec<_>>();
                dedicated_arguments("codex", &args)
            });
            assert_eq!(actual, expected);
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_can_query_argv_for_the_current_process() {
        let (handle, lifetime) = windows_process(std::process::id()).unwrap();
        let line = windows_command_line(&handle).unwrap();
        let args = windows_arguments(&line).unwrap();
        assert!(
            args.iter().map(|arg| arg.as_str()).collect::<Vec<_>>()
                == std::env::args().skip(1).collect::<Vec<_>>(),
            "the kernel and runtime disagree on the current process argv"
        );
        assert!(live(lifetime));
        assert!(!live(Lifetime {
            born: lifetime.born ^ 1,
            ..lifetime
        }));
    }
}
