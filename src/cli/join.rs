//! The local join command persists spoke role before invoking the networking helper.

use std::{
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const LIMIT: u64 = 2048;
const USAGE: &str = "usage: mairc join [--hub ALIAS] [--label LABEL] | mairc join [--hub ALIAS] (--approve|--move) [--no-service]";

/// Prepare a spoke and produce a request, or import one approval from stdin.
///
/// The marker is durable before the helper is started. Approval and private key material
/// are never put in arguments or diagnostics. The helper must be beside the current binary.
pub(crate) fn run(args: &[String]) -> i32 {
    let (selected, args) = match args {
        [flag, alias, rest @ ..] if flag == "--hub" && crate::spoke::alias(alias) => {
            (Some(alias.clone()), rest)
        }
        _ => match crate::spoke::selected() {
            Ok(alias) => (alias, args),
            Err(message) => {
                eprintln!("{message}");
                return 2;
            }
        },
    };
    let (import, label) = match args {
        [] => (None, ""),
        [flag] | [flag, _]
            if matches!(flag.as_str(), "--move" | "--approve")
                && args.get(1).is_none_or(|s| s == "--no-service") =>
        {
            (
                Some(if flag == "--move" {
                    "join-move"
                } else {
                    "join-approve"
                }),
                "",
            )
        }
        [flag, label]
            if flag == "--label"
                && label.len() <= 40
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'_' | b'-')) =>
        {
            (None, label.as_str())
        }
        _ => {
            eprintln!("{USAGE}");
            return 2;
        }
    };
    match execute(import, label, args.len() == 1, selected.as_deref()) {
        Ok(Some(request)) => {
            print!("{request}");
            0
        }
        Ok(None) => 0,
        Err(message) => {
            eprintln!("{message}");
            1
        }
    }
}

fn execute(
    import: Option<&str>,
    label: &str,
    register: bool,
    selected: Option<&str>,
) -> Result<Option<String>, &'static str> {
    let paths = crate::config::resolve_paths().map_err(|_| "spoke home unavailable")?;
    // The Windows store creates the leaf with a protected DACL in one operation.
    #[cfg(not(windows))]
    crate::config::ensure_home(&paths).map_err(|_| "spoke home unavailable")?;
    let home = std::path::absolute(&paths.home).map_err(|_| "spoke home unavailable")?;
    crate::install::spoke::ensure_spoke_role(&home)?;
    let profile = profile_for(home.as_path(), selected);
    let helper = helper_path()?;
    let mut command = Command::new(helper);
    let approve = import.is_some();
    if let Some(action) = import {
        command.arg(action).arg(profile);
    } else {
        command.arg("join-request").arg(profile).arg(label);
    }
    command
        .stdin(if approve {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let input = if approve {
        let mut bytes = Vec::new();
        io::stdin()
            .lock()
            .take(LIMIT + 1)
            .read_until(b'\n', &mut bytes)
            .map_err(|_| "approval input unavailable")?;
        if bytes.is_empty() || bytes.len() > LIMIT as usize || bytes.last() != Some(&b'\n') {
            return Err("invalid approval input");
        }
        Some(bytes)
    } else {
        None
    };
    let mut child = command.spawn().map_err(|_| "mairc-net unavailable")?;
    if let Some(bytes) = input {
        let result = child
            .stdin
            .take()
            .ok_or("mairc-net unavailable")?
            .write_all(&bytes);
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("enrollment failed");
        }
    }
    let mut output = Vec::new();
    let mut stdout = child.stdout.take().ok_or("mairc-net unavailable")?;
    if stdout
        .by_ref()
        .take(LIMIT + 1)
        .read_to_end(&mut output)
        .is_err()
        || output.len() > LIMIT as usize
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err("enrollment failed");
    }
    drop(stdout);
    if !child.wait().map_err(|_| "enrollment failed")?.success() {
        return Err("enrollment failed");
    }
    if approve {
        if !output.is_empty() {
            return Err("enrollment failed");
        }
        if register {
            service_action(&home, "install", selected)?;
        }
        Ok(None)
    } else {
        if output.last() != Some(&b'\n') || output[..output.len() - 1].contains(&b'\n') {
            return Err("enrollment failed");
        }
        Ok(Some(
            String::from_utf8(output).map_err(|_| "enrollment failed")?,
        ))
    }
}

fn helper_path() -> Result<PathBuf, &'static str> {
    let exe = std::env::current_exe().map_err(|_| "mairc-net unavailable")?;
    Ok(exe.with_file_name(if cfg!(windows) {
        "mairc-net.exe"
    } else {
        "mairc-net"
    }))
}

/// Manage only the supervisor entry belonging to a previously configured spoke.
pub(crate) fn service(args: &[String]) -> i32 {
    match args {
        [op] if matches!(
            op.as_str(),
            "install" | "remove" | "status" | "print" | "print-launchd"
        ) =>
        {
            let action = || {
                let paths = crate::config::resolve_paths().map_err(|_| "spoke home unavailable")?;
                let home = std::path::absolute(paths.home).map_err(|_| "spoke home unavailable")?;
                service_action(&home, op, crate::spoke::selected()?.as_deref())
            };
            match action() {
                Ok(()) => 0,
                Err(message) => {
                    eprintln!("{message}");
                    1
                }
            }
        }
        _ => {
            eprintln!("usage: mairc spoke-service install|status|remove|print|print-launchd");
            2
        }
    }
}

fn profile_for(home: &Path, selected: Option<&str>) -> PathBuf {
    match selected {
        None | Some("default") => home.join("spoke-profile"),
        Some(alias) => home.join(format!("spoke-profile-{alias}")),
    }
}

fn service_action(home: &Path, op: &str, selected: Option<&str>) -> Result<(), &'static str> {
    use crate::install::spoke::{self, ServiceStatus};
    if !crate::spoke::configured(home) {
        return Err("spoke not configured");
    }
    let mut options = spoke::options(home, helper_path()?)?;
    match op {
        "print" | "print-launchd" => {
            if op == "print-launchd" {
                options.platform = spoke::Platform::Launchd;
            }
            io::stdout()
                .lock()
                .write_all(spoke::definition(&options)?.as_bytes())
                .map_err(|_| "spoke service definition unavailable")
        }
        "install" => {
            spoke::ensure_spoke_role(home)?;
            // Only this explicit role can operate the dedicated instance.
            let profile = profile_for(home, selected);
            #[cfg(windows)]
            crate::windows_store::read(&profile, "approval.json", LIMIT as usize)
                .map_err(|_| "spoke enrollment incomplete")?;
            #[cfg(not(windows))]
            if !profile.join("approval.json").is_file() {
                return Err("spoke enrollment incomplete");
            }
            #[cfg(windows)]
            if std::env::var_os("MAIRC_STAGE_WINDOWS_SUPERVISOR").as_deref()
                != Some(std::ffi::OsStr::new("1"))
            {
                return Err("spoke service unavailable on this platform");
            }
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            provision(&options.binary, home, &profile)?;
            #[cfg(not(windows))]
            crate::create_dirs(&options.service_dir, 0o700)
                .map_err(|_| "spoke service directory unavailable")?;
            spoke::install(&options)
        }
        "remove" => spoke::remove(&options),
        "status" => match spoke::status(&options)? {
            ServiceStatus::Running => {
                println!("spoke service running");
                Ok(())
            }
            ServiceStatus::Unavailable => Err("spoke service unavailable"),
        },
        _ => unreachable!(),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
fn provision(binary: &Path, home: &Path, profile: &Path) -> Result<(), &'static str> {
    const ERROR: &str = "Tor authorization unavailable";
    let input = serde_json::json!({"op":"provision", "profile":profile.to_str().ok_or(ERROR)?});
    let mut child = Command::new(binary)
        .arg("tor-auth")
        .arg(home.join("tor"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "mairc-net unavailable")?;
    let written = child
        .stdin
        .take()
        .is_some_and(|mut pipe| writeln!(pipe, "{input}").is_ok());
    if child.wait().map_err(|_| ERROR)?.success() && written {
        Ok(())
    } else {
        Err(ERROR)
    }
}
