//! Owner-only vault persistence. No client or bearer can request wrapping keys.
//! A locked or missing provider is a hard error, including on a headless host.

use super::{Fault, Result, Vault};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
#[cfg(unix)]
use std::fs;
use std::{
    env,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

pub(super) const VAULT: &str = "vault.v1";
pub(super) const BACKUP: &str = "backup.v1";
const MAX_VAULT: usize = 8 * 1024 * 1024;
const MAGIC: &[u8; 8] = b"maircKV1";
type Secret = Zeroizing<[u8; 32]>;

/// Resolve local storage independently of the server's database directory.
pub(super) fn home() -> Result<PathBuf> {
    let path = match env::var_os("MAIRC_KEY_HOME") {
        Some(p) => PathBuf::from(p),
        None => std::path::absolute(
            crate::config::resolve_paths()
                .map_err(|_| Fault::Locked)?
                .home,
        )
        .map_err(|_| Fault::Locked)?
        .join("keys"),
    };
    if !path.is_absolute() {
        return Err(Fault::Locked);
    }
    Ok(path)
}

#[cfg(unix)]
pub(super) fn ensure(home: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    crate::create_dirs(home, 0o700).map_err(|_| Fault::Locked)?;
    let meta = fs::symlink_metadata(home).map_err(|_| Fault::Locked)?;
    // SAFETY: geteuid has no preconditions.
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o7777 != 0o700 {
        return Err(Fault::Locked);
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn ensure(home: &Path) -> Result<()> {
    crate::windows_store::ensure_directory(home).map_err(|_| Fault::Locked)
}

fn read(home: &Path, name: &str) -> Result<Option<Vec<u8>>> {
    #[cfg(unix)]
    {
        crate::credentials::private(&home.join(name), MAX_VAULT).map_err(|_| Fault::Locked)
    }
    #[cfg(windows)]
    {
        crate::windows_store::read_optional(home, name, MAX_VAULT).map_err(|_| Fault::Locked)
    }
}

#[cfg(unix)]
fn replace(home: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let temp = home.join(format!(
        ".stage-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)
        .map_err(|_| Fault::Locked)?;
    let result = (|| {
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&temp, home.join(name))?;
        fs::File::open(home)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result.map_err(|_| Fault::Locked)
}

#[cfg(windows)]
fn replace(home: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    crate::windows_store::replace_checked(home, name, bytes, MAX_VAULT, None)
        .map_err(|_| Fault::Locked)
}

fn service_credential(name: &str) -> Result<Secret> {
    crate::credentials::service(name).map_err(|_| Fault::Locked)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn wrapping_key(_home: &Path, _new: bool) -> Result<Secret> {
    service_credential("mairc-vault")
}

#[cfg(target_os = "macos")]
fn wrapping_key(home: &Path, new: bool) -> Result<Secret> {
    use security_framework::os::macos::keychain::{SecKeychain, SecPreferencesDomain};
    use sha2::{Digest, Sha256};
    if env::var_os("CREDENTIALS_DIRECTORY").is_some() {
        return service_credential("mairc-vault");
    }
    let id = hex::encode(Sha256::digest(home.as_os_str().as_encoded_bytes()));
    const SERVICE: &str = "mairc-keyd-v1";
    const ITEM_NOT_FOUND: i32 = -25300;
    const DUPLICATE_ITEM: i32 = -25299;
    // This runs while opening the vault, before the key service accepts
    // clients. A locked keychain must fail without triggering a UI prompt.
    let _no_ui = SecKeychain::user_interaction_allowed()
        .map_err(|_| Fault::Locked)?
        .then(SecKeychain::disable_user_interaction)
        .transpose()
        .map_err(|_| Fault::Locked)?;
    let keychain =
        SecKeychain::default_for_domain(SecPreferencesDomain::User).map_err(|_| Fault::Locked)?;
    let read = || {
        keychain
            .find_generic_password(SERVICE, &id)
            .map(|(key, _)| key)
    };
    let key = match read() {
        Ok(key) => key,
        Err(error) if new && error.code() == ITEM_NOT_FOUND => {
            let fresh = Zeroizing::new(rand::random::<[u8; 32]>());
            match keychain.add_generic_password(SERVICE, &id, &fresh[..]) {
                Ok(()) => return Ok(fresh),
                // A duplicate is resolved by rereading, never by overwriting
                // another entry that could already wrap a vault.
                Err(error) if error.code() == DUPLICATE_ITEM => {
                    read().map_err(|_| Fault::Locked)?
                }
                Err(_) => return Err(Fault::Locked),
            }
        }
        Err(_) => return Err(Fault::Locked),
    };
    Ok(Zeroizing::new(
        key.as_ref().try_into().map_err(|_| Fault::Locked)?,
    ))
}

#[cfg(windows)]
fn wrapping_key(home: &Path, new: bool) -> Result<Secret> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    if env::var_os("CREDENTIALS_DIRECTORY").is_some() {
        return service_credential("mairc-vault");
    }
    fn protect(data: &[u8], seal: bool) -> Result<Zeroizing<Vec<u8>>> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr().cast_mut(),
        };
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        };
        // SAFETY: input outlives this synchronous call. The OS owns the only output allocation.
        let ok = unsafe {
            if seal {
                CryptProtectData(
                    &input,
                    null(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    null_mut(),
                    null(),
                    null(),
                    null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            }
        };
        if ok == 0 || out.pbData.is_null() {
            return Err(Fault::Locked);
        }
        // SAFETY: DPAPI returned cbData bytes allocated by LocalAlloc. Clear before release.
        unsafe {
            let buf = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
            let bytes = Zeroizing::new(buf.to_vec());
            zeroize::Zeroize::zeroize(buf);
            LocalFree(out.pbData.cast());
            Ok(bytes)
        }
    }
    let blob = match crate::windows_store::read_optional(home, "vault.dpapi", 8192)
        .map_err(|_| Fault::Locked)?
    {
        Some(blob) => blob,
        None if new => {
            let key = Zeroizing::new(rand::random::<[u8; 32]>());
            crate::windows_store::create_or_read(
                home,
                "vault.dpapi",
                &protect(&key[..], true)?,
                8192,
            )
            .map_err(|_| Fault::Locked)?
        }
        None => return Err(Fault::Locked),
    };
    Ok(Zeroizing::new(
        protect(&blob, false)?
            .as_slice()
            .try_into()
            .map_err(|_| Fault::Locked)?,
    ))
}

pub(super) struct Store {
    pub home: PathBuf,
    key: Secret,
}

impl Store {
    /// The service owns the lock throughout read, decode, validation and publication.
    pub fn open(home: PathBuf) -> Result<(Self, Vault)> {
        let bytes = read(&home, VAULT)?;
        let key = wrapping_key(&home, bytes.is_none())?;
        let store = Self { home, key };
        let vault = match bytes {
            Some(bytes) => decode(&store.key, VAULT, &bytes)?,
            None => {
                let v = Vault::default();
                store.save(&v)?;
                v
            }
        };
        Ok((store, vault))
    }

    pub fn save(&self, vault: &Vault) -> Result<()> {
        let encrypted = encode(&self.key, VAULT, vault)?;
        replace(&self.home, VAULT, &encrypted)
    }

    pub fn backup(&self, vault: &Vault) -> Result<()> {
        let key = service_credential("mairc-recovery")?;
        if *key == *self.key {
            return Err(Fault::Denied);
        }
        let bytes = encode(&key, BACKUP, vault)?;
        let _: Vault = decode(&key, BACKUP, &bytes)?;
        replace(&self.home, BACKUP, &bytes)
    }

    /// Restore only into an empty profile, initially blocking every identity.
    pub fn restore(&self, current: &Vault) -> Result<Vault> {
        if !current.slots.is_empty() {
            return Err(Fault::Conflict);
        }
        let key = service_credential("mairc-recovery")?;
        if *key == *self.key {
            return Err(Fault::Denied);
        }
        let bytes = read(&self.home, BACKUP)?.ok_or(Fault::Locked)?;
        let mut restored = decode(&key, BACKUP, &bytes)?;
        for slot in restored.slots.values_mut() {
            slot.pending = true;
            slot.peers.clear();
            slot.retired.clear();
            slot.previous = None;
        }
        self.save(&restored)?;
        Ok(restored)
    }
}

fn encode(key: &[u8; 32], purpose: &str, vault: &Vault) -> Result<Vec<u8>> {
    let bytes = Zeroizing::new(serde_json::to_vec(vault).map_err(|_| Fault::Locked)?);
    if bytes.len() > MAX_VAULT - 48 {
        return Err(Fault::Capacity);
    }
    let nonce = XNonce::from(rand::random::<[u8; 24]>());
    let body = XChaCha20Poly1305::new(key.into())
        .encrypt(
            &nonce,
            Payload {
                msg: &bytes,
                aad: purpose.as_bytes(),
            },
        )
        .map_err(|_| Fault::Locked)?;
    let mut output = MAGIC.to_vec();
    output.extend_from_slice(&nonce);
    output.extend_from_slice(&body);
    Ok(output)
}

fn decode(key: &[u8; 32], purpose: &str, bytes: &[u8]) -> Result<Vault> {
    if bytes.len() < 48 || bytes.len() > MAX_VAULT || !bytes.starts_with(MAGIC) {
        return Err(Fault::Locked);
    }
    let nonce = XNonce::from(<[u8; 24]>::try_from(&bytes[8..32]).map_err(|_| Fault::Locked)?);
    let clear = Zeroizing::new(
        XChaCha20Poly1305::new(key.into())
            .decrypt(
                &nonce,
                Payload {
                    msg: &bytes[32..],
                    aad: purpose.as_bytes(),
                },
            )
            .map_err(|_| Fault::Locked)?,
    );
    serde_json::from_slice(&clear).map_err(|_| Fault::Locked)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authenticated_vault_rejects_other_keys_purposes_and_truncation() {
        let v = Vault::default();
        let a = encode(&[1; 32], VAULT, &v).unwrap();
        let b = encode(&[1; 32], VAULT, &v).unwrap();
        assert_ne!(a, b);
        assert!(decode(&[1; 32], VAULT, &a).is_ok());
        assert!(decode(&[2; 32], VAULT, &a).is_err());
        assert!(decode(&[1; 32], BACKUP, &a).is_err());
        for i in 0..a.len() {
            assert!(decode(&[1; 32], VAULT, &a[..i]).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_vault_files_allow_more_than_the_configuration_limit() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("private-vault");
        ensure(&home).unwrap();
        let data = vec![7; 65_537];
        for name in [VAULT, BACKUP] {
            assert!(read(&home, name).unwrap().is_none());
            replace(&home, name, &data).unwrap();
            assert_eq!(read(&home, name).unwrap().as_deref(), Some(data.as_slice()));
            replace(&home, name, b"next version").unwrap();
            assert_eq!(read(&home, name).unwrap().unwrap(), b"next version");
        }
        assert!(replace(&home, "config.json", &data).is_err());
    }
}
