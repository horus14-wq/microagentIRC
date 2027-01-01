//! Application entry points for the mairc executable.

/// Version shared by the binary, the daemon and protocol discovery.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

mod chat;
mod cli;
mod config;
mod conversation;
mod coord;
mod core;
mod credentials;
mod daemon;
mod database;
mod doctor;
mod federation;
mod hook;
mod identity;
mod install;
mod keys;
mod mcp;
mod names;
mod protected;
mod shim;
mod spoke;
mod store;
mod tools;
#[cfg(windows)]
#[path = "../crates/mairc-net/src/windows_store.rs"]
mod windows_store;

/// Configure the rustls provider before constructing any client, including isolated test clients.
fn prepare_tls() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

/// Build a client with the bundled TLS implementation on all supported platforms.
fn http_client() -> reqwest::ClientBuilder {
    prepare_tls();
    reqwest::Client::builder()
}

/// Create missing parent directories with the requested Unix mode, leaving existing ones alone.
fn create_dirs(path: &std::path::Path, mode: u32) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    builder.create(path)
}

const USAGE: &str = "usage: mairc daemon|stdio|hook|config|install|status|tail|doctor|token|release|notify|inbox|review|version";

/// Dispatches command arguments without the executable name and returns the CLI exit code.
///
/// Commands use the current environment and process streams. The daemon runs until signalled.
pub fn run(args: &[String]) -> i32 {
    let Some((cmd, flags)) = args.split_first() else {
        eprintln!("{USAGE}");
        return 2;
    };
    let command = cmd.as_str();
    if matches!(command, "version" | "daemon" | "status") && !flags.is_empty() && flags != ["--"] {
        eprintln!("usage: mairc {command}");
        return 2;
    }
    if command == "version" {
        println!("{VERSION}");
        return 0;
    }
    match command {
        "keyd" if flags.is_empty() => return keys::run(),
        "keys" => return keys::command(flags),
        "database" => return database::command(flags),
        "conversation" => return conversation::admin(flags),
        _ => {}
    }
    // Installer probes and ordinary doctor checks use the blocking HTTP client.
    if command == "install" {
        return install::run(flags);
    }
    if command == "doctor" && flags != ["--notices"] {
        return doctor::run(flags);
    }
    let runtime = if command == "daemon" {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
    } else {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
    };
    let rt = match runtime {
        Ok(rt) => rt,
        Err(_) if command == "hook" || command == "stdio" => return 0,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let result = rt.block_on(async {
        match command {
            "hook" => hook::run(flags).await,
            "stdio" => shim::run(flags).await,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            "delegate" if flags.is_empty() => conversation::local::delegate::run().await,
            "daemon" => match daemon::run().await {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("{e}");
                    1
                }
            },
            "doctor" => coord::notices_check().await,
            "review" | "inbox" | "notify" => coord::run(args).await,
            "config" | "status" | "tail" | "token" | "release" | "federation" | "join"
            | "spoke-service" => cli::run(args).await,
            _ => {
                eprintln!("{USAGE}");
                2
            }
        }
    });
    // Process stdin may be blocked in a platform read after an interrupted session.
    rt.shutdown_timeout(std::time::Duration::from_millis(100));
    result
}

/// Runs the standalone daemon, optionally enabling explicitly configured federation.
///
/// The legacy no-argument form retains ordinary daemon behavior. Invalid configuration
/// fails before opening a listener. Errors are reported on stderr.
pub fn run_maircd(args: &[String]) -> i32 {
    if args == ["version"] {
        println!("{VERSION}");
        return 0;
    }
    if args.is_empty() || args == ["--"] {
        return run(&["daemon".to_string()]);
    }
    let options = match federation::ipc::Options::parse(args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    let result = rt.block_on(daemon::run_with(Some(options)));
    rt.shutdown_timeout(std::time::Duration::from_millis(100));
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}
