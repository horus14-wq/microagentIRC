//! Offline client authorization for a dedicated Windows spoke Tor instance.
//!
//! The operator stops and restarts the dedicated Tor process. This module never
//! opens a Tor control connection or changes service-side authorization.

use std::path::{Path, PathBuf};

use data_encoding::BASE32_NOPAD;
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

const INVALID: &str = "invalid Tor authorization request";
const PRIVATE: &str = "unsafe or inaccessible Tor authorization path";
const LIMIT: u64 = 4096;

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, tag = "op", rename_all = "lowercase")]
enum Request {
    Provision { profile: PathBuf },
}

fn parse(input: &[u8]) -> Result<Request> {
    if input.len() > LIMIT as usize || !input.ends_with(b"\n") {
        return Err(INVALID);
    }
    serde_json::from_slice(input).map_err(|_| INVALID)
}

// Keep the same file name and Tor grammar as the Unix spoke implementation.
fn entry(host: &str, secret: &str) -> Result<(String, Vec<u8>)> {
    if !crate::transport::valid_endpoint(host, 1) {
        return Err(INVALID);
    }
    let stem = host.strip_suffix(".onion").ok_or(INVALID)?;
    let decoded = BASE32_NOPAD
        .decode(secret.as_bytes())
        .map_err(|_| INVALID)?;
    if decoded.len() != 32 {
        return Err(INVALID);
    }
    Ok((
        format!("mairc-{stem}.auth_private"),
        format!("{stem}:descriptor:x25519:{secret}\n").into_bytes(),
    ))
}

async fn execute(root: &Path) -> Result<&'static str> {
    let mut input = Vec::new();
    BufReader::new(tokio::io::stdin())
        .take(LIMIT)
        .read_until(b'\n', &mut input)
        .await
        .map_err(|_| INVALID)?;
    let Request::Provision { profile } = parse(&input)?;
    let (host, secret) = crate::join::provisioning(&profile)?;
    let (name, bytes) = entry(&host, &secret)?;
    crate::windows_store::ensure_directory(root).map_err(|_| PRIVATE)?;
    let auth = root.join("auth");
    crate::windows_store::ensure_directory(&auth).map_err(|_| PRIVATE)?;
    crate::windows_store::replace(&auth, &name, &bytes).map_err(|_| PRIVATE)?;
    Ok("authorization installed; restart required")
}

/// Install the enrolled spoke's authorization file without contacting Tor.
///
/// `root` is the absolute private dedicated instance root. The operator must
/// stop the instance before invoking this and restart it after success. A failure
/// can leave the desired file installed; retry while the instance is stopped.
pub(super) fn run(root: &Path) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "runtime unavailable")?;
    let result = runtime.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(15), execute(root))
            .await
            .map_err(|_| "Tor authorization deadline expired; retry")?
    });
    runtime.shutdown_background();
    crate::output(format_args!("{}", result?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_rejects_non_provision_and_unknown_fields() {
        for input in [
            &b"{\"op\":\"guard\"}\n"[..],
            &b"{\"op\":\"revoke\",\"machine\":\"x\"}\n"[..],
            &b"{\"op\":\"provision\",\"profile\":\"C:\\\\profile\",\"extra\":1}\n"[..],
            &b"{\"op\":\"provision\",\"profile\":\"C:\\\\profile\"}"[..],
        ] {
            assert!(parse(input).is_err());
        }
        assert!(parse(b"{\"op\":\"provision\",\"profile\":\"C:\\\\profile\"}\n").is_ok());
    }

    #[test]
    fn client_file_grammar_and_validation() {
        let stem = "a".repeat(56);
        let secret = BASE32_NOPAD.encode(&[42; 32]);
        let (name, contents) = entry(&format!("{stem}.onion"), &secret).unwrap();
        assert_eq!(name, format!("mairc-{stem}.auth_private"));
        assert_eq!(
            contents,
            format!("{stem}:descriptor:x25519:{secret}\n").as_bytes()
        );
        for (host, key) in [
            ("short.onion", secret.as_str()),
            (
                "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA.onion",
                secret.as_str(),
            ),
            (
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.onion",
                "BAD",
            ),
        ] {
            assert!(entry(host, key).is_err());
        }
    }
}
