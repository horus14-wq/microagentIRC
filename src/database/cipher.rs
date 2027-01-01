//! Per-generation data keys and independent authenticated service and recovery wraps.
use super::{LOCKED, Result, UNSAFE, connect, hub_schema, metadata, schema, suffix};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use rand::{RngCore, rngs::OsRng};
use rusqlite::{Connection, ffi};
use serde::{Deserialize, Serialize};
use std::{fs, path::Path};
use zeroize::Zeroizing;

/// A zeroizing 256-bit credential or per-file database key.
pub(super) type Key = Zeroizing<[u8; 32]>;
const SERVICE: &str = "mairc-database";
const RECOVERY: &str = "mairc-database-recovery";
const FORMAT: &str = "mairc-sqlcipher4-v1";
const CREDENTIAL: &str =
    "check independent private mairc-database and mairc-database-recovery credentials";

fn credential(name: &str) -> Result<Key> {
    crate::credentials::service(name).map_err(|_| match name {
        SERVICE => "check the private mairc-database service credential",
        _ => "check the independent mairc-database-recovery credential",
    })
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| "OS randomness unavailable")?;
    Ok(bytes)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wrap {
    nonce: [u8; 24],
    body: Vec<u8>,
}

fn context(version: u64, name: &str) -> String {
    format!("{FORMAT}/{version}/{name}")
}

fn wrap(key: &Key, secret: &Key, version: u64, name: &str) -> Result<Wrap> {
    let nonce = random()?;
    let body = XChaCha20Poly1305::new((&**secret).into())
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: &key[..],
                aad: context(version, name).as_bytes(),
            },
        )
        .map_err(|_| LOCKED)?;
    Ok(Wrap { nonce, body })
}

/// Non-secret metadata stored beside the matching SQLCipher database.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    format: String,
    /// Data key generation for the encrypted file.
    pub(super) version: u64,
    service: Wrap,
    recovery: Wrap,
}

impl Record {
    /// Create a fresh data key and wrap it under both independent credentials.
    pub(super) fn new(version: u64) -> Result<(Self, Key)> {
        let service = credential(SERVICE)?;
        let recovery = credential(RECOVERY)?;
        if service == recovery {
            return Err(CREDENTIAL);
        }
        let key = Zeroizing::new(random()?);
        let record = Self {
            format: FORMAT.into(),
            version,
            service: wrap(&key, &service, version, SERVICE)?,
            recovery: wrap(&key, &recovery, version, RECOVERY)?,
        };
        Ok((record, key))
    }
    /// Authenticate the requested wrap before handing a data key to SQLCipher.
    pub(super) fn unlock(&self, recovery: bool) -> Result<Key> {
        if self.format != FORMAT || self.version == 0 {
            return Err(LOCKED);
        }
        let (name, wrapped) = if recovery {
            (RECOVERY, &self.recovery)
        } else {
            (SERVICE, &self.service)
        };
        let secret = credential(name)?;
        let data = Zeroizing::new(
            XChaCha20Poly1305::new((&*secret).into())
                .decrypt(
                    &XNonce::from(wrapped.nonce),
                    Payload {
                        msg: &wrapped.body,
                        aad: context(self.version, name).as_bytes(),
                    },
                )
                .map_err(|_| LOCKED)?,
        );
        Ok(Zeroizing::new(
            data.as_slice().try_into().map_err(|_| LOCKED)?,
        ))
    }
}

/// Decode a bounded local state file without following a final symlink.
pub(super) fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    if metadata(path)?.ok_or(UNSAFE)?.len() > 4096 {
        return Err(UNSAFE);
    }
    serde_json::from_slice(&fs::read(path).map_err(|_| UNSAFE)?).map_err(|_| UNSAFE)
}

/// Load the versioned key record adjacent to a database.
pub(super) fn record(path: &Path) -> Result<Record> {
    read(&suffix(path, ".cipher"))
}

// SQLCipher raw key notation bypasses password derivation for a random 256-bit key.
// Keep the encoded bytes out of SQL text, tracing and error messages.
/// Encode the random data key in SQLCipher raw-key notation.
pub(super) fn raw(key: &Key) -> Zeroizing<[u8; 67]> {
    let mut raw = Zeroizing::new([0; 67]);
    raw[..2].copy_from_slice(b"x'");
    hex::encode_to_slice(&key[..], &mut raw[2..66]).expect("fixed hex length");
    raw[66] = b'\'';
    raw
}

/// Install the codec before reading the schema or touching the WAL.
pub(super) fn open(path: &Path, key: &Key) -> Result<Connection> {
    let db = connect(path)?;
    let raw = raw(key);
    // SAFETY: this new connection is exclusively owned. SQLCipher consumes
    // the indicated buffer synchronously and retains its own key material.
    let rc = unsafe { ffi::sqlite3_key(db.handle(), raw.as_ptr().cast(), raw.len() as i32) };
    if rc != ffi::SQLITE_OK {
        return Err(LOCKED);
    }
    version(&db)?;
    schema(&db)?;
    hub_schema(&db)?;
    Ok(db)
}

/// Require a linked SQLCipher 4 codec, including for plaintext export.
pub(super) fn version(db: &Connection) -> Result<String> {
    let version: String = db
        .pragma_query_one(None, "cipher_version")
        .map_err(|_| LOCKED)?;
    if !version.starts_with("4.") {
        return Err(LOCKED);
    }
    Ok(version)
}

/// Identify the active provider, codec version and key generation.
pub(super) fn status(db: &Connection, path: &Path) -> Result<String> {
    let provider: String = db
        .pragma_query_one(None, "cipher_provider")
        .map_err(|_| LOCKED)?;
    Ok(format!(
        "SQLCipher {} ({provider}), key version {}",
        version(db)?,
        record(path)?.version
    ))
}
