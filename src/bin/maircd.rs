//! Standalone entry point for the opt-in federation daemon.

fn main() -> std::process::ExitCode {
    let args = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    std::process::ExitCode::from(mairc::run_maircd(&args) as u8)
}
