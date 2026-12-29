//! The optional machine policy file beside the token: strict, small, role-based permissions.
//!
//! Mirrors Go `internal/config/policy.go`: `policy.json` holds `version`, `roles` (name → permission
//! spec) and `machines` (name → role). The parser is a hand port of `json.Decoder.Token`/`Decode`
//! strictness: exact unique keys, no nulls, no trailing data, 64 KiB cap.

use crate::config::{is_not_found, path_err, sibling};
use crate::core::{self, MachinePolicy};
use crate::names;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

const MAX_POLICY_BYTES: usize = 64 << 10;

/// `core.MaxRecipients`, which core.rs does not export yet (16).
const MAX_RECIPIENTS: i64 = 16;

/// `PolicyPath` returns the path of the optional machine policy beside the installation's token.
pub(crate) fn policy_path(token_path: &Path) -> std::path::PathBuf {
    sibling(token_path, "policy.json")
}

/// `LoadPolicy` reads optional machine permissions from `policy.json` beside the installation's token.
/// It returns `None` if there is no file and `Some(map)` for every valid policy, including an empty one.
/// Policies are read-only snapshots shared by machines with the same role. Invalid files return an error.
pub(crate) fn load_policy(
    token_path: &Path,
) -> Result<Option<HashMap<String, MachinePolicy>>, String> {
    let path = policy_path(token_path);
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if is_not_found(&e) => return Ok(None),
        Err(e) => return Err(format!("policy: {}", path_err("lstat", &path, &e))),
    };
    // A configured link with a missing target is a read error, not an absent policy.
    let meta = if meta.file_type().is_symlink() {
        match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) => return Err(format!("policy: {}", path_err("stat", &path, &e))),
        }
    } else {
        meta
    };
    if !meta.is_file() {
        return Err("policy: expected a regular file".into());
    }
    let f = File::open(&path).map_err(|e| format!("policy: {}", path_err("open", &path, &e)))?;
    let mut raw = Vec::new();
    (&f).take((MAX_POLICY_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(|e| format!("policy: {}", path_err("read", &path, &e)))?;
    if raw.len() > MAX_POLICY_BYTES {
        return Err("policy: file exceeds 64 KiB".into());
    }
    if std::str::from_utf8(&raw).is_err() {
        return Err("policy: invalid UTF-8".into());
    }
    decode_policy(&raw).map(Some)
}

fn decode_policy(raw: &[u8]) -> Result<HashMap<String, MachinePolicy>, String> {
    let fields = policy_object(raw, &["version", "roles", "machines"])
        .map_err(|e| format!("policy: {e}"))?;
    // A missing version decodes to 0 like Go's struct field, so it fails the same check.
    let version = match field(&fields, "version") {
        Some(raw) => j_i64(raw).map_err(|e| format!("policy: {e}"))?,
        None => 0,
    };
    if version != 1 {
        return Err("policy: version must be 1".into());
    }
    let role_fields = policy_object(field(&fields, "roles").unwrap_or(&[]), &[])
        .map_err(|e| format!("policy: roles: {e}"))?;
    let mut roles = HashMap::with_capacity(role_fields.len());
    for (role, raw) in &role_fields {
        if !valid_policy_role(role) {
            return Err("policy: invalid role name".into());
        }
        let policy =
            decode_policy_role(role, raw).map_err(|e| format!("policy: role {role}: {e}"))?;
        roles.insert(role.clone(), policy);
    }
    let machine_fields = policy_object(field(&fields, "machines").unwrap_or(&[]), &[])
        .map_err(|e| format!("policy: machines: {e}"))?;
    let mut out = HashMap::with_capacity(machine_fields.len());
    for (machine, raw) in &machine_fields {
        if !crate::config::valid_machine(machine) {
            return Err("policy: invalid machine name".into());
        }
        let role = j_string(raw).map_err(|e| format!("policy: machine {machine}: {e}"))?;
        if !roles.contains_key(&role) {
            return Err(format!(
                "policy: machine {machine}: expected a defined role"
            ));
        }
        out.insert(machine.clone(), roles[&role].clone());
    }
    Ok(out)
}

fn field<'a>(fields: &'a [(String, Vec<u8>)], key: &str) -> Option<&'a [u8]> {
    fields
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_slice())
}

/// A role name: 1–32 bytes, a lowercase letter first, then letters, digits, `-` or `_`.
fn valid_policy_role(role: &str) -> bool {
    let b = role.as_bytes();
    if b.is_empty() || b.len() > 32 || !b[0].is_ascii_lowercase() {
        return false;
    }
    b[1..]
        .iter()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-' || *c == b'_')
}

fn decode_policy_role(role: &str, raw: &[u8]) -> Result<MachinePolicy, String> {
    let fields = policy_object(
        raw,
        &[
            "rooms",
            "send",
            "recipients",
            "max_recipients",
            "sends_per_minute",
            "notices",
            "reviews",
        ],
    )?;
    let mut rooms_present = false;
    let mut rooms: Vec<String> = Vec::new();
    let mut send = String::new();
    let mut recipients_present = false;
    let mut recipients: Vec<String> = Vec::new();
    let mut max_recipients = MAX_RECIPIENTS;
    let mut sends_per_minute = 0i64;
    let mut notices = false;
    let mut reviews = false;
    // Typed decoding happens in document order; the first field of the wrong type is "invalid field type".
    for (name, raw) in &fields {
        match name.as_str() {
            "rooms" => {
                rooms = j_str_array(raw)?;
                rooms_present = true;
            }
            "send" => send = j_string(raw)?,
            "recipients" => {
                recipients = j_str_array(raw)?;
                recipients_present = true;
            }
            "max_recipients" => max_recipients = j_i64(raw)?,
            "sends_per_minute" => sends_per_minute = j_i64(raw)?,
            "notices" => notices = j_bool(raw)?,
            "reviews" => reviews = j_bool(raw)?,
            _ => return Err("invalid field type".into()),
        }
    }
    if !rooms_present || !normalize_policy_names(&mut rooms, core::valid_room, core::room_key) {
        return Err("rooms must list unique room names".into());
    }
    if !matches!(send.as_str(), "none" | "private" | "rooms" | "both") {
        return Err("send must be none, private, rooms or both".into());
    }
    if recipients_present
        && (recipients.is_empty()
            || !normalize_policy_names(&mut recipients, names::valid, names::key))
    {
        return Err("recipients must list one or more unique agent names".into());
    }
    if !(1..=MAX_RECIPIENTS).contains(&max_recipients) {
        return Err(format!(
            "max_recipients must be between 1 and {MAX_RECIPIENTS}"
        ));
    }
    if sends_per_minute < 0 {
        return Err("sends_per_minute must be nonnegative".into());
    }
    Ok(MachinePolicy {
        role: role.to_owned(),
        rooms,
        send,
        recipients: recipients_present.then_some(recipients),
        max_recipients,
        sends_per_minute,
        notices,
        reviews,
    })
}

/// Validates each name, replaces it by its key and refuses duplicates of the normalized form.
fn normalize_policy_names(
    values: &mut [String],
    valid: fn(&str) -> bool,
    key: fn(&str) -> String,
) -> bool {
    let mut seen = std::collections::HashSet::with_capacity(values.len());
    for value in values.iter_mut() {
        if !valid(value) {
            return false;
        }
        *value = key(value);
        if !seen.insert(value.clone()) {
            return false;
        }
    }
    true
}

/// JSON leaf decoders on a raw value: each maps a type mismatch to "invalid field type" like Go's
/// `json.Unmarshal` into the spec struct.
fn j_string(raw: &[u8]) -> Result<String, String> {
    serde_json::from_slice::<String>(raw).map_err(|_| "invalid field type".to_owned())
}

fn j_i64(raw: &[u8]) -> Result<i64, String> {
    match serde_json::from_slice::<serde_json::Value>(raw)
        .map_err(|_| "invalid field type".to_owned())?
    {
        serde_json::Value::Number(n) => n.as_i64().ok_or_else(|| "invalid field type".to_owned()),
        serde_json::Value::Null => Ok(0),
        _ => Err("invalid field type".into()),
    }
}

fn j_bool(raw: &[u8]) -> Result<bool, String> {
    match serde_json::from_slice::<serde_json::Value>(raw)
        .map_err(|_| "invalid field type".to_owned())?
    {
        serde_json::Value::Bool(b) => Ok(b),
        serde_json::Value::Null => Ok(false),
        _ => Err("invalid field type".into()),
    }
}

/// A JSON array of strings; `null` elements decode to "" like Go's `[]string`.
fn j_str_array(raw: &[u8]) -> Result<Vec<String>, String> {
    let values: Vec<serde_json::Value> =
        serde_json::from_slice(raw).map_err(|_| "invalid field type".to_owned())?;
    values
        .into_iter()
        .map(|v| match v {
            serde_json::Value::String(s) => Ok(s),
            serde_json::Value::Null => Ok(String::new()),
            _ => Err("invalid field type".to_owned()),
        })
        .collect()
}

// The strict object scanner, a port of `policyObject`: it reads one JSON object token by token with
// `Decoder.Token`/`Decode` semantics — exact unique keys, values fully validated, `null` refused,
// nothing allowed after the closing brace.

struct Parser<'a> {
    raw: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn ws(&mut self) {
        while self
            .raw
            .get(self.pos)
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.raw.get(self.pos).copied()
    }

    /// The raw span of a JSON string at `pos`, quotes included; `None` when unterminated.
    fn string_span(&mut self) -> Option<&'a [u8]> {
        let raw = self.raw;
        if self.peek() != Some(b'"') {
            return None;
        }
        let start = self.pos;
        self.pos += 1;
        while self.pos < raw.len() {
            match raw[self.pos] {
                b'\\' => self.pos += 2,
                b'"' => {
                    self.pos += 1;
                    return Some(&raw[start..self.pos]);
                }
                _ => self.pos += 1,
            }
        }
        None
    }

    /// The raw span of one JSON value at `pos`; `None` when it does not start like one.
    fn value_span(&mut self) -> Option<&'a [u8]> {
        let raw = self.raw;
        let start = self.pos;
        match self.peek()? {
            b'"' => {
                self.string_span()?;
                Some(&raw[start..self.pos])
            }
            b'{' | b'[' => {
                let mut depth = 0usize;
                let mut in_str = false;
                let mut esc = false;
                while self.pos < raw.len() {
                    let c = raw[self.pos];
                    self.pos += 1;
                    if in_str {
                        if esc {
                            esc = false;
                        } else if c == b'\\' {
                            esc = true;
                        } else if c == b'"' {
                            in_str = false;
                        }
                        continue;
                    }
                    match c {
                        b'"' => in_str = true,
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth = depth.checked_sub(1)?;
                            if depth == 0 {
                                return Some(&raw[start..self.pos]);
                            }
                        }
                        _ => {}
                    }
                }
                None
            }
            b't' => self.literal(b"true"),
            b'f' => self.literal(b"false"),
            b'n' => self.literal(b"null"),
            b'-' | b'0'..=b'9' => self.number_span(start),
            _ => None,
        }
    }

    fn literal(&mut self, word: &[u8]) -> Option<&'a [u8]> {
        let raw = self.raw;
        if raw[self.pos..].starts_with(word) {
            self.pos += word.len();
            Some(&raw[self.pos - word.len()..self.pos])
        } else {
            None
        }
    }

    /// A JSON number: Go's scanner takes the longest valid prefix (`01` yields `0`), but a `.` or `e`
    /// commits to a fraction or exponent that must have digits.
    fn number_span(&mut self, start: usize) -> Option<&'a [u8]> {
        let raw = self.raw;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek()? {
            b'0' => self.pos += 1,
            b'1'..=b'9' => {
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => return None,
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return None;
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                self.pos += 1;
            }
            if !self.peek().is_some_and(|c| c.is_ascii_digit()) {
                return None;
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.pos += 1;
            }
        }
        Some(&raw[start..self.pos])
    }
}

/// `policyObject`: reads one strict JSON object into `(key, raw value)` pairs in document order.
/// `allowed` empty means every key is accepted.
///
/// The state machine mirrors `Decoder.More`/`Token`: after `{` a `}` or `]` ends the object (Go's `More`
/// stops on either close delimiter and `Token` accepts the `]`), while after a `,` only a string key
/// may follow — `}` there is "invalid JSON object key", as is anything that is not a string.
fn policy_object(raw: &[u8], allowed: &[&str]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut p = Parser { raw, pos: 0 };
    p.ws();
    if p.peek() != Some(b'{') {
        return Err("expected a JSON object".into());
    }
    p.pos += 1;
    let mut fields: Vec<(String, Vec<u8>)> = Vec::new();
    p.ws();
    match p.peek() {
        Some(b'}') | Some(b']') => {
            p.pos += 1;
            return finish(&mut p, fields);
        }
        None => return Err("invalid end of JSON object".into()),
        _ => {}
    }
    loop {
        p.ws();
        let key_raw = p
            .string_span()
            .ok_or_else(|| "invalid JSON object key".to_owned())?;
        let key: String =
            serde_json::from_slice(key_raw).map_err(|_| "invalid JSON object key".to_owned())?;
        if !allowed.is_empty() && !allowed.contains(&key.as_str()) {
            return Err("unknown field".into());
        }
        if fields.iter().any(|(k, _)| *k == key) {
            return Err("duplicate key".into());
        }
        p.ws();
        if p.peek() != Some(b':') {
            return Err("invalid JSON field value".into());
        }
        p.pos += 1;
        p.ws();
        let value = p
            .value_span()
            .ok_or_else(|| "invalid JSON field value".to_owned())?;
        if serde_json::from_slice::<serde_json::Value>(value).is_err() {
            return Err("invalid JSON field value".into());
        }
        if value == b"null" {
            return Err("null field value".into());
        }
        fields.push((key, value.to_vec()));
        p.ws();
        match p.peek() {
            Some(b',') => {
                p.pos += 1;
                p.ws();
                if p.peek().is_none() {
                    return Err("invalid JSON object key".into());
                }
            }
            Some(b'}') => {
                p.pos += 1;
                return finish(&mut p, fields);
            }
            None | Some(b']') => return Err("invalid end of JSON object".into()),
            _ => return Err("invalid JSON object key".into()),
        }
    }
}

/// After the closing brace: whitespace then end of input, like the second `dec.Token()` for `io.EOF`.
fn finish(
    p: &mut Parser,
    fields: Vec<(String, Vec<u8>)>,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    p.ws();
    if p.pos == p.raw.len() {
        Ok(fields)
    } else {
        Err("unexpected data after JSON object".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn load_policy_ok() {
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("custom-token");
        let path = policy_path(&token);
        assert_eq!(path, dir.path().join("policy.json"));
        assert_eq!(load_policy(&token).unwrap(), None, "absent policy");
        fs::write(&path, br#"{"version":1,"roles":{},"machines":{}}"#).unwrap();
        assert_eq!(
            load_policy(&token).unwrap(),
            Some(HashMap::new()),
            "empty policy"
        );
        let config = r##"{
          "version": 1,
          "roles": {
            "review": {"rooms":["#all","#Docs"],"send":"both","recipients":["BuildPeer","Checker"],
                       "max_recipients":2,"sends_per_minute":10,"notices":true,"reviews":true},
            "observer": {"rooms":[],"send":"none"}
          },
          "machines": {"review-pc":"review","second-pc":"review","observer-1":"observer"}
        }"##;
        fs::write(&path, config).unwrap();
        let p = load_policy(&token).unwrap().unwrap();
        assert_eq!(p.len(), 3);
        let review = &p["review-pc"];
        assert_eq!(review.role, "review");
        assert_eq!(review.rooms, vec!["all", "docs"]);
        assert_eq!(review.send, "both");
        assert_eq!(
            review.recipients,
            Some(vec!["buildpeer".into(), "checker".into()])
        );
        assert_eq!(review.max_recipients, 2);
        assert_eq!(review.sends_per_minute, 10);
        assert!(review.notices && review.reviews);
        assert_eq!(p["second-pc"], *review);
        let observer = &p["observer-1"];
        assert_eq!(observer.role, "observer");
        assert_eq!(observer.recipients, None);
        assert!(observer.rooms.is_empty());
        assert_eq!(observer.send, "none");
        assert_eq!(observer.max_recipients, MAX_RECIPIENTS);
    }

    #[test]
    fn load_policy_rejects_invalid_file() {
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("token");
        let path = policy_path(&token);
        let base = r##"{"version":1,"roles":{"review":{"rooms":["#docs"],"send":"private"}},"machines":{"pc":"review"}}"##;
        let rep = |from: &str, to: &str| base.replacen(from, to, 1);
        let rep_all = |from: &str, to: &str| base.replace(from, to);
        let mut cases: Vec<(String, &str)> = vec![
            ("[]".into(), "expected a JSON object"),
            (format!("{base}{{}}"), "unexpected data after JSON object"),
            (rep("\"version\":1", "\"version\":2"), "version must be 1"),
            (
                r#"{"version":1,"machines":{}}"#.into(),
                "roles: expected a JSON object",
            ),
            (
                r#"{"version":1,"roles":{}}"#.into(),
                "machines: expected a JSON object",
            ),
            (
                rep("\"version\":1", "\"version\":1,\"ver\\u0073ion\":1"),
                "duplicate key",
            ),
            (
                rep("\"version\":1", "\"version\":1,\"default\":\"review\""),
                "unknown field",
            ),
            (
                r#"{"version":1,"roles":null,"machines":{}}"#.into(),
                "null field value",
            ),
            (
                rep("\"roles\":{", "\"roles\":{\"review\":{},"),
                "roles: duplicate key",
            ),
            (
                rep("\"machines\":{", "\"machines\":{\"pc\":\"review\","),
                "machines: duplicate key",
            ),
            (
                rep(
                    "\"send\":\"private\"",
                    "\"send\":\"none\",\"send\":\"private\"",
                ),
                "duplicate key",
            ),
            (rep("\"rooms\"", "\"Rooms\""), "unknown field"),
            (
                rep(
                    "\"send\":\"private\"",
                    "\"send\":\"private\",\"notices\":null",
                ),
                "null field value",
            ),
            (rep_all("\"review\"", "\"*\""), "invalid role name"),
            (rep("\"pc\"", "\"*\""), "invalid machine name"),
            (
                rep("\"pc\":\"review\"", "\"pc\":\"builder\""),
                "expected a defined role",
            ),
            (
                rep("\"rooms\":[\"#docs\"],", ""),
                "rooms must list unique room names",
            ),
            (
                rep("\"#docs\"", "\"#docs\",\"#Docs\""),
                "rooms must list unique room names",
            ),
            (
                rep("\"#docs\"", "null"),
                "rooms must list unique room names",
            ),
            (
                rep("\"#docs\"", "\"#*\""),
                "rooms must list unique room names",
            ),
            (rep("\"private\"", "\"all\""), "send must be"),
            (
                rep(
                    "\"send\":\"private\"",
                    "\"send\":\"private\",\"recipients\":[]",
                ),
                "recipients must list",
            ),
            (
                rep(
                    "\"send\":\"private\"",
                    "\"send\":\"private\",\"recipients\":[\"Peer\",\"PEER\"]",
                ),
                "recipients must list",
            ),
            (
                rep(
                    "\"send\":\"private\"",
                    "\"send\":\"private\",\"recipients\":[\"a*\"]",
                ),
                "recipients must list",
            ),
            (
                rep(
                    "\"send\":\"private\"",
                    "\"send\":\"private\",\"sends_per_minute\":-1",
                ),
                "sends_per_minute must be nonnegative",
            ),
            (
                rep(
                    "\"send\":\"private\"",
                    "\"send\":\"private\",\"max_recipients\":17",
                ),
                "max_recipients must be",
            ),
            (
                rep(
                    "\"send\":\"private\"",
                    "\"send\":\"private\",\"notices\":\"yes\"",
                ),
                "invalid field type",
            ),
            (format!("{base}\u{fffd}"), "invalid UTF-8"),
        ];
        // The invalid-UTF-8 case needs a raw 0xFF byte, not U+FFFD.
        cases[27].0 = format!("{base}\u{ff}");
        for (i, (body, want)) in cases.iter().enumerate() {
            let body_bytes = if i == 27 {
                let mut b = base.as_bytes().to_vec();
                b.push(0xff);
                b
            } else {
                body.as_bytes().to_vec()
            };
            fs::write(&path, &body_bytes).unwrap();
            let got = load_policy(&token);
            let err = got
                .err()
                .unwrap_or_else(|| panic!("case {i} ({want}) parsed"));
            assert!(err.contains(want), "case {i}: {err} lacks {want:?}");
        }
        // Oversized file.
        let mut big = base.to_string();
        big.push_str(&" ".repeat(MAX_POLICY_BYTES - base.len() + 1));
        fs::write(&path, big).unwrap();
        assert!(
            load_policy(&token)
                .unwrap_err()
                .contains("file exceeds 64 KiB")
        );
    }

    #[test]
    fn load_policy_rejects_directory() {
        let dir = tempfile::tempdir().unwrap();
        let token = dir.path().join("token");
        fs::create_dir(policy_path(&token)).unwrap();
        assert_eq!(
            load_policy(&token).unwrap_err(),
            "policy: expected a regular file"
        );
    }
}
