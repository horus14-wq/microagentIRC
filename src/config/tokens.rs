//! Machine tokens beside the hub token: hashes, modes, rotation grace and the `machines` files.
//!
//! Mirrors Go `internal/config/tokens.go`: `machines.json` and `machines-used.json` live beside the
//! token file; the files hold SHA-256 hashes only, mode 0600. `add`, `set_mode`, `revoke_machine` and
//! `keep_previous` are the `mairc token` verbs' file operations.

use crate::config::{json_is_null, path_err, sibling, suffixed};
use crate::core::{self, SendLimit};
use crate::names;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// A full-access machine token.
pub(crate) const MODE_FULL: &str = "full";
/// A machine token that may only read.
pub(crate) const MODE_READ: &str = "read";
/// The stored prefix of a send-to-<names> machine token; the rest is a comma-separated name list.
pub(crate) const MODE_PM: &str = "pm:";

const ERR_MODE: &str = "mode: full, read or send-to <names>";
const ERR_MACHINE: &str =
    "machine: the machine's host name in lower case (letters, digits, . and -)";
const ERR_HOST_NAME: &str = "this machine's host name cannot name a machine token: ";

/// `MachinesPath` returns the path of the machine tokens file beside the installation's token.
pub(crate) fn machines_path(token_path: &Path) -> PathBuf {
    sibling(token_path, "machines.json")
}

/// `UsedPath` returns the path of the last-use file beside the installation's token.
pub(crate) fn used_path(token_path: &Path) -> PathBuf {
    sibling(token_path, "machines-used.json")
}

/// `Use` records when a machine token was last used, for `mairc token list`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Use {
    pub sha256: String,
    pub at: String,
}

/// `Machine` is one machine's token entry in `machines.json`: its SHA-256, when it was added, the
/// rotation grace `until` (RFC 3339, empty while the token is the current one) and its `mode`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Machine {
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub created: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub until: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mode: String,
}

impl Machine {
    /// `live` reports whether the token still works at `now` (Unix ms): always, unless the rotation grace
    /// `until` has passed. An unparseable `until` counts as expired.
    pub(crate) fn live(&self, now: i64) -> bool {
        if self.until.is_empty() {
            return true;
        }
        let Some(until) = core::parse_rfc3339(&self.until) else {
            return false;
        };
        until > now
    }

    /// `limit` decodes the machine's mode into a `SendLimit` for request checks.
    pub(crate) fn limit(&self) -> Result<SendLimit, String> {
        parse_mode(&self.mode).map(|(_, limit)| limit)
    }
}

/// `LoadUsed` reads the last-use file; a missing file is an empty map.
pub(crate) fn load_used(path: &Path) -> Result<BTreeMap<String, Use>, String> {
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(path_err("read", path, &e)),
    };
    if json_is_null(&raw) {
        return Ok(BTreeMap::new());
    }
    serde_json::from_slice(&raw).map_err(|e| format!("{}: {}", path.display(), e))
}

/// `SaveUsed` writes the last-use file, atomically and mode 0600.
pub(crate) fn save_used(path: &Path, used: &BTreeMap<String, Use>) -> Result<(), String> {
    let body = serde_json::to_string(used).map_err(|e| e.to_string())?;
    write_private(path, format!("{body}\n").as_bytes())
}

/// `LoadMachines` reads `machines.json`; a missing file is an empty map.
pub(crate) fn load_machines(path: &Path) -> Result<BTreeMap<String, Machine>, String> {
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(path_err("read", path, &e)),
    };
    if json_is_null(&raw) {
        return Ok(BTreeMap::new());
    }
    serde_json::from_slice(&raw).map_err(|e| format!("{}: {}", path.display(), e))
}

/// `SaveMachines` writes `machines.json` in Go's exact layout: two-space indent, compact machine
/// objects, names sorted, mode 0600, atomically.
pub(crate) fn save_machines(
    path: &Path,
    machines: &BTreeMap<String, Machine>,
) -> Result<(), String> {
    let mut out = String::from("{\n");
    for (i, (name, m)) in machines.iter().enumerate() {
        out.push_str("  ");
        out.push_str(&serde_json::to_string(name).map_err(|e| e.to_string())?);
        out.push_str(": ");
        out.push_str(&serde_json::to_string(m).map_err(|e| e.to_string())?);
        if i + 1 < machines.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("}\n");
    write_private(path, out.as_bytes())
}

/// `AddMachine` validates the name and mode, refuses an existing token, generates a token and stores
/// only its hash. Returns the token itself, shown once.
pub(crate) fn add_machine(path: &Path, name: &str, mode: &str, now: i64) -> Result<String, String> {
    if !valid_machine(name) {
        return Err(ERR_MACHINE.into());
    }
    let (stored, _) = parse_mode(mode)?;
    let mut machines = load_machines(path)?;
    if machines.contains_key(name) {
        return Err(format!(
            "machine {name} already has a token: revoke it first"
        ));
    }
    let token = new_token();
    machines.insert(
        name.to_owned(),
        Machine {
            sha256: hash_token(&token),
            created: core::rfc3339(now),
            mode: stored,
            ..Default::default()
        },
    );
    save_machines(path, &machines)?;
    Ok(token)
}

/// `SetMode` stores the normalized mode of an existing token. Returns false without an error when the
/// machine has no token.
pub(crate) fn set_mode(path: &Path, name: &str, mode: &str) -> Result<bool, String> {
    let (stored, _) = parse_mode(mode)?;
    let mut machines = load_machines(path)?;
    let Some(m) = machines.get_mut(name) else {
        return Ok(false);
    };
    m.mode = stored;
    save_machines(path, &machines)?;
    Ok(true)
}

/// `RevokeMachine` removes a machine's token. Returns false without an error when there was none.
pub(crate) fn revoke_machine(path: &Path, name: &str) -> Result<bool, String> {
    let mut machines = load_machines(path)?;
    if machines.remove(name).is_none() {
        return Ok(false);
    }
    save_machines(path, &machines)?;
    Ok(true)
}

/// `ValidMachine` reports whether `name` is a machine name: lowercase letters, digits, `.` and `-`,
/// at most 63 bytes, never "unknown".
pub(crate) fn valid_machine(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name != "unknown"
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
}

/// `NewToken` returns a fresh 256-bit token as 64 lowercase hex characters.
pub(crate) fn new_token() -> String {
    hex::encode(rand::random::<[u8; 32]>())
}

/// `HashToken` is the SHA-256 the daemon compares a presented token against.
pub(crate) fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// `KeepPrevious` adds `hubMachine`'s old token to `machines.json` so agents on this machine that an
/// older mairc started keep working until `until` (Unix ms), and no longer.
pub(crate) fn keep_previous(
    path: &Path,
    hub_machine: &str,
    old_token: &str,
    now: i64,
    until: i64,
) -> Result<(), String> {
    if !valid_machine(hub_machine) {
        return Err(format!("{ERR_HOST_NAME}{hub_machine}"));
    }
    let mut machines = load_machines(path)?;
    machines.insert(
        hub_machine.to_owned(),
        Machine {
            sha256: hash_token(old_token),
            created: core::rfc3339(now),
            until: core::rfc3339(until),
            ..Default::default()
        },
    );
    save_machines(path, &machines)
}

/// `ParseMode` normalizes a mode argument to its stored form plus the `SendLimit` it grants.
/// "", "full" and "read" are themselves; "pm:<names>" or a bare name list joined with commas or spaces
/// becomes "pm:a,b" after name validation. Anything else is `ERR_MODE`.
pub(crate) fn parse_mode(mode: &str) -> Result<(String, SendLimit), String> {
    match mode {
        "" | MODE_FULL => Ok((String::new(), SendLimit::default())),
        MODE_READ => Ok((
            MODE_READ.to_owned(),
            SendLimit {
                read_only: true,
                ..Default::default()
            },
        )),
        _ => {
            let Some(list) = mode.strip_prefix(MODE_PM) else {
                return Err(ERR_MODE.into());
            };
            let to: Vec<String> = list
                .split([',', ' '])
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            if to.is_empty() {
                return Err(ERR_MODE.into());
            }
            for name in &to {
                if let Err(e) = names::check(name) {
                    return Err(format!("{e}: {name}"));
                }
            }
            Ok((
                format!("{MODE_PM}{}", to.join(",")),
                SendLimit {
                    to,
                    ..Default::default()
                },
            ))
        }
    }
}

/// `WriteToken` writes the hub token file, mode 0600.
pub(crate) fn write_token(path: &Path, token: &str) -> Result<(), String> {
    write_private(path, token.as_bytes())
}

/// `writePrivate` writes `data` to `path + ".new"` mode 0600 and renames it over `path`, like Go's
/// `os.WriteFile` plus `os.Rename`: a failed rename removes the temp file, a failed write leaves it.
fn write_private(path: &Path, data: &[u8]) -> Result<(), String> {
    let tmp = suffixed(path, ".new");
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp).map_err(|e| path_err("open", &tmp, &e))?;
    if let Err(e) = f.write_all(data) {
        return Err(path_err("write", &tmp, &e));
    }
    drop(f);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(path_err("rename", &tmp, &e));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const WHEN: i64 = 1_794_906_000_000; // 2026-11-17T09:00:00Z in Unix ms

    #[test]
    fn machine_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let path = machines_path(&dir.path().join("token"));
        assert_eq!(path, dir.path().join("machines.json"));
        assert!(load_machines(&path).unwrap().is_empty());
        let token = add_machine(&path, "pc2", "", WHEN).unwrap();
        assert_eq!(token.len(), 64);
        let raw = fs::read_to_string(&path).unwrap();
        assert!(
            !raw.contains(&token) && raw.contains(&hash_token(&token)),
            "{raw}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let got = load_machines(&path).unwrap();
        assert_eq!(got["pc2"].sha256, hash_token(&token));
        assert_eq!(got["pc2"].created, "2026-11-17T09:00:00Z");
        assert!(
            add_machine(&path, "pc2", "", WHEN).is_err(),
            "second token refused"
        );
        for bad in ["", "PC2", "pc 2", "unknown", "pc_2", &"a".repeat(64)] {
            assert!(
                add_machine(&path, bad, "", WHEN).is_err(),
                "AddMachine({bad:?})"
            );
        }
        add_machine(&path, "build-box.example", "", WHEN).unwrap();
        assert!(revoke_machine(&path, "pc2").unwrap());
        assert!(!revoke_machine(&path, "pc2").unwrap(), "second revoke");
        let got = load_machines(&path).unwrap();
        assert_eq!(got.len(), 1);
        assert!(!got["build-box.example"].sha256.is_empty());
        fs::write(&path, b"{broken").unwrap();
        assert!(load_machines(&path).is_err(), "broken file");
    }

    #[test]
    fn machine_modes() {
        let cases: &[(&str, &str, SendLimit, &str)] = &[
            ("", "", SendLimit::default(), ""),
            ("full", "", SendLimit::default(), ""),
            (
                "read",
                "read",
                SendLimit {
                    read_only: true,
                    ..Default::default()
                },
                "",
            ),
            (
                "pm:alice",
                "pm:alice",
                SendLimit {
                    to: vec!["alice".into()],
                    ..Default::default()
                },
                "",
            ),
            (
                "pm:alice, Bob",
                "pm:alice,Bob",
                SendLimit {
                    to: vec!["alice".into(), "Bob".into()],
                    ..Default::default()
                },
                "",
            ),
            (
                "pm:",
                "",
                SendLimit::default(),
                "mode: full, read or send-to <names>",
            ),
            (
                "write",
                "",
                SendLimit::default(),
                "mode: full, read or send-to <names>",
            ),
            (
                "pm:alice,room",
                "",
                SendLimit::default(),
                "bad name: use letters, 0-9, _ or -, 2-24 chars, letter first: room",
            ),
        ];
        for (mode, stored, limit, err) in cases {
            let got = parse_mode(mode);
            match got {
                Ok((s, l)) => {
                    assert_eq!(s, *stored, "ParseMode({mode:?}) stored");
                    assert_eq!(l.read_only, limit.read_only);
                    assert_eq!(l.to, limit.to);
                    assert!(err.is_empty(), "ParseMode({mode:?}) wanted error {err}");
                }
                Err(e) => assert_eq!(e, *err, "ParseMode({mode:?})"),
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = machines_path(&dir.path().join("token"));
        assert!(add_machine(&path, "pc2", "nonsense", WHEN).is_err());
        assert!(
            load_machines(&path).unwrap().is_empty(),
            "refused add wrote"
        );
        add_machine(&path, "pc2", "read", WHEN).unwrap();
        add_machine(&path, "pc3", "", WHEN).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert_eq!(raw.matches("\"mode\"").count(), 1, "{raw}");
        assert!(raw.contains("\"mode\":\"read\""));
        let before = load_machines(&path).unwrap()["pc2"].sha256.clone();
        assert!(
            load_machines(&path).unwrap()["pc2"]
                .limit()
                .unwrap()
                .read_only
        );
        assert!(set_mode(&path, "pc2", "pm:alice,bob").unwrap());
        let got = load_machines(&path).unwrap();
        assert_eq!(got["pc2"].mode, "pm:alice,bob");
        assert_eq!(got["pc2"].sha256, before);
        assert!(set_mode(&path, "pc2", "full").unwrap());
        assert!(
            load_machines(&path).unwrap()["pc2"].mode.is_empty(),
            "full is no mode"
        );
        assert!(!set_mode(&path, "pc9", "read").unwrap(), "no token");
        assert!(set_mode(&path, "pc2", "pm:").is_err());
        assert!(
            Machine {
                mode: "everything".into(),
                ..Default::default()
            }
            .limit()
            .is_err()
        );
    }

    #[test]
    fn used_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = used_path(&dir.path().join("token"));
        assert_eq!(path, dir.path().join("machines-used.json"));
        assert!(load_used(&path).unwrap().is_empty());
        let mut want = BTreeMap::new();
        want.insert(
            "pc2".to_owned(),
            Use {
                sha256: hash_token("a"),
                at: "2026-12-08T09:00:00Z".into(),
            },
        );
        save_used(&path, &want).unwrap();
        assert_eq!(load_used(&path).unwrap(), want);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        fs::write(&path, b"{").unwrap();
        assert!(load_used(&path).is_err());
    }

    #[test]
    fn write_token_replaces_and_stays_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token");
        let first = new_token();
        assert_eq!(first.len(), 64);
        let second = new_token();
        assert_ne!(first, second);
        for token in [&first, &second] {
            write_token(&path, token).unwrap();
            assert_eq!(crate::config::read_token(&path).unwrap(), *token);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(!suffixed(&path, ".new").exists(), "temp file left behind");
    }

    #[test]
    fn keep_previous_has_an_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = machines_path(&dir.path().join("token"));
        let now = 1_794_938_400_000i64; // 2026-11-17T18:00:00Z
        let old = new_token();
        keep_previous(&path, "hubbox", &old, now, now + 86_400_000).unwrap();
        let got = load_machines(&path).unwrap();
        assert_eq!(got["hubbox"].sha256, hash_token(&old));
        assert_eq!(got["hubbox"].until, "2026-11-18T18:00:00Z");
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains(&old), "token itself stored");
        let m = &got["hubbox"];
        for (at, want) in [
            (now, true),
            (now + 86_400_000 - 1000, true),
            (now + 86_400_000, false),
            (now + 172_800_000, false),
        ] {
            assert_eq!(m.live(at), want, "Live at {at}");
        }
        assert!(
            Machine {
                sha256: "x".into(),
                ..Default::default()
            }
            .live(now + 3_600_000_000_000)
        );
        assert!(
            !Machine {
                until: "not a time".into(),
                ..Default::default()
            }
            .live(now)
        );
        let newer = new_token();
        keep_previous(&path, "hubbox", &newer, now, now + 3_600_000).unwrap();
        let got = load_machines(&path).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got["hubbox"].sha256, hash_token(&newer));
        assert!(keep_previous(&path, "Not A Host", &old, now, now).is_err());
    }
}
