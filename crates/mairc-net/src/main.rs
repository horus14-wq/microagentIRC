//! Operator tools and supervised pinned streams for mairc federation.

#[path = "../../../src/federation/attempt_clock.rs"]
mod attempt_clock;
#[cfg(any(unix, windows))]
mod buffer;
mod contact;
mod direct;
mod directory;
mod dm;
mod identity;
mod ipc;
mod iroh_path;
mod join;
mod paths;
mod proof;
mod relay;
mod spoke_service;
mod spoke_transport;
mod tor_auth;
mod transport;
#[cfg(windows)]
mod windows_store;

use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use libp2p_identity::PeerId;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::net::TcpListener;
use tokio::time::timeout;

use transport::Role;

const USAGE: &str = "usage: mairc-net init|peer PROFILE or listen|dial PROFILE PIN LOOPBACK:PORT";
const LIMIT: Duration = Duration::from_secs(120);

fn main() -> ExitCode {
    let args: Result<Vec<_>, _> = std::env::args_os()
        .skip(1)
        .map(|s| s.into_string())
        .collect();
    let result = match args {
        Ok(args) => execute(&args),
        Err(_) => Err(USAGE),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("mairc-net: {message}");
            ExitCode::FAILURE
        }
    }
}

fn output(line: std::fmt::Arguments<'_>) -> Result<(), &'static str> {
    let mut out = io::stdout().lock();
    writeln!(out, "{line}")
        .and_then(|_| out.flush())
        .map_err(|_| "output failed")
}

fn execute(args: &[String]) -> Result<(), &'static str> {
    match args {
        [command] if command == "version" => output(format_args!("{}", env!("CARGO_PKG_VERSION"))),
        [command, home] if command == "spoke" => spoke_service::run(Path::new(home)),
        [command, args @ ..] if command == "contact" => {
            let result = contact::run(args, io::stdin().lock())?;
            output(format_args!("{result}"))
        }
        [command, root] if command == "tor-auth" => tor_auth::run(Path::new(root)),
        [command, profile] if command == "direct-offer" => output(format_args!(
            "{}",
            direct::issue(Path::new(profile), io::stdin().lock())?
        )),
        [command, profile] if command == "paths" => {
            paths::store(Path::new(profile), io::stdin().lock())
        }
        [command, profile] if command == "iroh-init" => {
            output(format_args!("{}", iroh_path::init(Path::new(profile))?))
        }
        [command, profile] if command == "directory-v3-grant" => output(format_args!(
            "{}",
            directory::v3::grant(Path::new(profile), io::stdin().lock())?
        )),
        [command, profile]
            if matches!(
                command.as_str(),
                "relay" | "directory" | "directory-v2" | "directory-v3"
            ) =>
        {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| "runtime unavailable")?;
            let profile = Path::new(profile);
            let result = match command.as_str() {
                "relay" => runtime.block_on(relay::serve(profile)),
                "directory-v2" => runtime.block_on(directory::v2::run(profile)),
                "directory-v3" => runtime.block_on(directory::v3::run(profile)),
                _ => runtime.block_on(directory::run(profile)),
            };
            runtime.shutdown_background();
            result
        }
        [command, profile, label] if command == "join-request" => output(format_args!(
            "{}",
            join::request(Path::new(profile), label)?
        )),
        [command, profile] if matches!(command.as_str(), "join-approve" | "join-move") => {
            let mut bytes = Vec::new();
            let mut input = std::io::Read::take(io::stdin().lock(), 2049);
            std::io::BufRead::read_until(&mut input, b'\n', &mut bytes)
                .map_err(|_| "invalid approval input")?;
            if command == "join-move" {
                return join::move_endpoint(Path::new(profile), &bytes);
            }
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| "clock unavailable")?
                .as_millis() as i64;
            join::approve(Path::new(profile), &bytes, now)
        }
        [command, profile] => {
            let key = match command.as_str() {
                "init" => identity::init(Path::new(profile))?,
                "peer" => identity::load(Path::new(profile))?,
                _ => return Err(USAGE),
            };
            output(format_args!("{}", key.public().to_peer_id()))
        }
        [command, profile, listen, socks, extra @ ..] if command == "hub" => {
            let key = identity::load(Path::new(profile))?;
            let listen = loopback(listen)?;
            let socks = loopback(socks)?;
            if socks.port() == 0 {
                return Err("invalid SOCKS proxy");
            }
            let paths = match extra {
                [] => None,
                [flag, file] if flag == "--paths" => Some(paths::Router::load(
                    Path::new(profile),
                    Path::new(file),
                    key.public().to_peer_id(),
                )?),
                _ => return Err(USAGE),
            };
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| "runtime unavailable")?;
            let result = runtime.block_on(ipc::serve(key, listen, socks, paths));
            runtime.shutdown_background();
            result
        }
        [command, profile, pin, address] => {
            let role = match command.as_str() {
                "listen" => Role::Accept,
                "dial" => Role::Dial,
                _ => return Err(USAGE),
            };
            let pin = pin.parse::<PeerId>().map_err(|_| "invalid peer")?;
            let addr = loopback(address)?;
            let key = identity::load(Path::new(profile))?;
            if key.public().to_peer_id() == pin {
                return Err("peer must be distinct");
            }
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| "runtime unavailable")?;
            let result = runtime.block_on(async {
                timeout(LIMIT, run(role, addr, &key, pin))
                    .await
                    .map_err(|_| "deadline expired")?
            });
            // A pending read on the operator's stdin must not outlive the deadline.
            runtime.shutdown_background();
            result
        }
        _ => Err(USAGE),
    }
}

fn loopback(value: &str) -> Result<SocketAddr, &'static str> {
    value
        .parse::<SocketAddr>()
        .ok()
        .filter(|addr| addr.ip().is_loopback())
        .ok_or("expected numeric loopback address")
}

async fn destination(input: impl AsyncReadExt + Unpin) -> Result<(String, u16), &'static str> {
    // The private controller writes the endpoint on stdin, keeping it out of process listings.
    let mut line = String::new();
    BufReader::new(input.take(69))
        .read_line(&mut line)
        .await
        .map_err(|_| "invalid endpoint")?;
    let (host, port) = line
        .strip_suffix('\n')
        .and_then(|s| s.split_once(':'))
        .ok_or("invalid endpoint")?;
    let port = port.parse().map_err(|_| "invalid endpoint")?;
    Ok((host.to_owned(), port))
}

async fn run(
    role: Role,
    addr: SocketAddr,
    key: &libp2p_identity::Keypair,
    pin: PeerId,
) -> Result<(), &'static str> {
    let (socket, connect) = match role {
        Role::Accept => {
            let listener = TcpListener::bind(addr).await.map_err(|_| "listen failed")?;
            let bound = listener.local_addr().map_err(|_| "listen failed")?;
            output(format_args!("ready {bound}"))?;
            let (socket, source) = listener.accept().await.map_err(|_| "accept failed")?;
            if !source.ip().is_loopback() {
                return Err("nonlocal connection");
            }
            (socket, Duration::ZERO)
        }
        Role::Dial => {
            let (host, port) = destination(tokio::io::stdin()).await?;
            let start = Instant::now();
            let socket = transport::dial(addr, &host, port).await?;
            (socket, start.elapsed())
        }
    };
    socket
        .set_nodelay(true)
        .map_err(|_| "socket setup failed")?;
    let [first, warm] = proof::exchange(socket, key, pin, role).await?;
    output(format_args!(
        "ok connect_us={} first_us={} warm_us={}",
        connect.as_micros(),
        first.as_micros(),
        warm.as_micros()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_loopback_only() {
        for s in ["[::1]:0", "127.0.0.1:4242"] {
            assert!(loopback(s).is_ok());
        }
        for s in ["0.0.0.0:100", "[::]:4242", "localhost:123", "192.0.2.1:1"] {
            assert!(loopback(s).is_err());
        }
    }

    #[tokio::test]
    async fn endpoint_input_requires_a_bounded_complete_line() {
        let host = format!("{}.onion", "a".repeat(56));
        assert_eq!(
            destination(format!("{host}:65535\n").as_bytes())
                .await
                .unwrap(),
            (host, 65535)
        );
        for s in [
            "missing-port\n",
            "host:1",
            "host:-1\n",
            &format!("{}:1\n", "x".repeat(100)),
        ] {
            assert_eq!(
                destination(s.as_bytes()).await.unwrap_err(),
                "invalid endpoint"
            );
        }
    }
}
