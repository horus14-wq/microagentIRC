//! JSON reading and writing helpers for byte-pinned MCP wire output.

use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// A decoded JSON object whose member values retain their source bytes.
pub(crate) type RawObject = BTreeMap<String, Box<serde_json::value::RawValue>>;

/// Trims the four whitespace characters JSON permits outside tokens.
pub(crate) fn trim(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
        .map_or(start, |pos| pos + 1);
    &bytes[start..end]
}

/// Returns JSON bytes with unpaired Unicode surrogate escapes rewritten as U+FFFD.
///
/// The rewrite is length-preserving (`\ufffd` is six bytes like every `\uXXXX`
/// escape), so member positions do not move. Valid surrogate pairs are unchanged.
pub(crate) fn normalized_json(bytes: &[u8]) -> Vec<u8> {
    fn hex4(bytes: &[u8], at: usize) -> Option<u16> {
        if bytes.len() < at + 4 {
            return None;
        }
        let text = std::str::from_utf8(&bytes[at..at + 4]).ok()?;
        u16::from_str_radix(text, 16).ok()
    }

    let mut out = bytes.to_vec();
    let mut pos = 0;
    let mut in_string = false;
    while pos < bytes.len() {
        match bytes[pos] {
            b'"' if !in_string => {
                in_string = true;
                pos += 1;
            }
            b'"' => {
                in_string = false;
                pos += 1;
            }
            b'\\' if in_string && pos + 1 < bytes.len() && bytes[pos + 1] == b'u' => {
                let Some(first) = hex4(bytes, pos + 2) else {
                    pos += 2;
                    continue;
                };
                if (0xd800..0xdc00).contains(&first) {
                    let paired = pos + 12 <= bytes.len()
                        && bytes[pos + 6] == b'\\'
                        && bytes[pos + 7] == b'u'
                        && hex4(bytes, pos + 8)
                            .is_some_and(|second| (0xdc00..0xe000).contains(&second));
                    if paired {
                        pos += 12;
                        continue;
                    }
                    out[pos + 2..pos + 6].copy_from_slice(b"fffd");
                } else if (0xdc00..0xe000).contains(&first) {
                    out[pos + 2..pos + 6].copy_from_slice(b"fffd");
                }
                pos += 6;
            }
            b'\\' if in_string => pos += 2,
            _ => pos += 1,
        }
    }
    out
}

/// Decodes a JSON object while preserving each member's raw value bytes.
pub(crate) fn raw_object(bytes: &[u8]) -> Result<RawObject, ()> {
    let trimmed = trim(bytes);
    if trimmed.first() != Some(&b'{') {
        return Err(());
    }
    serde_json::from_slice::<RawObject>(&normalized_json(trimmed)).map_err(|_| ())
}

/// Reads a JSON string member, rejecting every other JSON type.
///
/// Unicode escapes follow Go's decoder: valid surrogate pairs combine and
/// unpaired halves become U+FFFD rather than making the string invalid.
pub(crate) fn read_string(raw: &[u8]) -> Option<String> {
    let trimmed = trim(raw);
    let mut scanner = Scanner {
        bytes: trimmed,
        pos: 0,
    };
    let text = scanner.string()?;
    (scanner.pos == trimmed.len()).then_some(text)
}

/// Reports whether raw JSON is exactly null after whitespace trimming.
pub(crate) fn raw_is_null(raw: &[u8]) -> bool {
    trim(raw) == b"null"
}

/// Reads the id member exactly as received when it is a string or number.
pub(crate) fn read_id(fields: &RawObject) -> (Vec<u8>, bool) {
    let Some(raw) = fields.get("id") else {
        return (Vec::new(), false);
    };
    let trimmed = trim(raw.get().as_bytes());
    let Some(first) = trimmed.first() else {
        return (Vec::new(), false);
    };
    match first {
        b'{' | b'[' | b'n' => (Vec::new(), false),
        b'"' | b'-' | b'0'..=b'9' => (trimmed.to_vec(), true),
        _ => (Vec::new(), false),
    }
}

/// Checks exact object fields, rejecting aliases, unknown keys and explicit nulls.
pub(crate) fn exact_fields(raw: &[u8], allowed: &[&str]) -> bool {
    let Ok(fields) = raw_object(raw) else {
        return false;
    };
    fields.iter().all(|(key, value)| {
        allowed.iter().any(|allowed| key == allowed) && !raw_is_null(value.get().as_bytes())
    })
}

/// Reads a nonnegative whole JSON number through the same float rules as Go.
pub(crate) fn read_count(raw: &[u8]) -> Option<i64> {
    let trimmed = trim(raw);
    let first = *trimmed.first()?;
    if first != b'-' && !first.is_ascii_digit() {
        return None;
    }
    let value = serde_json::from_slice::<f64>(trimmed).ok()?;
    if !value.is_finite() || value < 0.0 || value.fract() != 0.0 {
        return None;
    }
    if value >= i64::MAX as f64 {
        return Some(i64::MAX);
    }
    Some(value as i64)
}

/// Reports whether valid JSON contains a duplicate object member name anywhere.
///
/// Keys are compared after JSON escape decoding, so `\\u0069d` duplicates `id`.
pub(crate) fn has_duplicate_keys(bytes: &[u8]) -> bool {
    if serde_json::from_slice::<Value>(&normalized_json(bytes)).is_err() {
        return false;
    }
    let mut scanner = Scanner { bytes, pos: 0 };
    scanner.ws();
    matches!(scanner.value(0), Scan::Duplicate)
}

enum Scan {
    Clean,
    Duplicate,
    Invalid,
}

struct Scanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Scanner<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn take(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.pos += 1;
        Some(byte)
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn value(&mut self, depth: usize) -> Scan {
        if depth > 256 {
            return Scan::Invalid;
        }
        self.ws();
        match self.peek() {
            Some(b'{') => self.object(depth + 1),
            Some(b'[') => self.array(depth + 1),
            Some(b'"') => {
                if self.string().is_some() {
                    Scan::Clean
                } else {
                    Scan::Invalid
                }
            }
            Some(b't') => self.literal(b"true"),
            Some(b'f') => self.literal(b"false"),
            Some(b'n') => self.literal(b"null"),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Scan::Invalid,
        }
    }

    fn literal(&mut self, text: &[u8]) -> Scan {
        if self.bytes.len() >= self.pos + text.len()
            && &self.bytes[self.pos..self.pos + text.len()] == text
        {
            self.pos += text.len();
            Scan::Clean
        } else {
            Scan::Invalid
        }
    }

    fn number(&mut self) -> Scan {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        self.digits();
        if self.peek() == Some(b'.') {
            self.pos += 1;
            self.digits();
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.digits();
        }
        Scan::Clean
    }

    fn digits(&mut self) {
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
    }

    fn array(&mut self, depth: usize) -> Scan {
        self.pos += 1;
        self.ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Scan::Clean;
        }
        loop {
            match self.value(depth) {
                Scan::Clean => {}
                scan => return scan,
            }
            self.ws();
            match self.take() {
                Some(b']') => return Scan::Clean,
                Some(b',') => self.ws(),
                _ => return Scan::Invalid,
            }
        }
    }

    fn object(&mut self, depth: usize) -> Scan {
        self.pos += 1;
        self.ws();
        let mut names = std::collections::HashSet::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Scan::Clean;
        }
        loop {
            self.ws();
            if self.peek() != Some(b'"') {
                return Scan::Invalid;
            }
            let Some(name) = self.string() else {
                return Scan::Invalid;
            };
            if !names.insert(name) {
                return Scan::Duplicate;
            }
            self.ws();
            if self.take() != Some(b':') {
                return Scan::Invalid;
            }
            match self.value(depth) {
                Scan::Clean => {}
                scan => return scan,
            }
            self.ws();
            match self.take() {
                Some(b'}') => return Scan::Clean,
                Some(b',') => self.ws(),
                _ => return Scan::Invalid,
            }
        }
    }

    fn string(&mut self) -> Option<String> {
        if self.take() != Some(b'"') {
            return None;
        }
        let mut out = String::new();
        loop {
            match self.take()? {
                b'"' => return Some(out),
                b'\\' => match self.take()? {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{8}'),
                    b'f' => out.push('\u{c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let first = self.hex4()?;
                        if (0xd800..0xdc00).contains(&first) {
                            let save = self.pos;
                            if self.take() == Some(b'\\') && self.take() == Some(b'u') {
                                let second = self.hex4()?;
                                if (0xdc00..0xe000).contains(&second) {
                                    let scalar = 0x10000
                                        + (((first - 0xd800) as u32) << 10)
                                        + ((second - 0xdc00) as u32);
                                    out.push(char::from_u32(scalar).unwrap_or('\u{fffd}'));
                                } else {
                                    out.push('\u{fffd}');
                                    out.push(char::from_u32(second as u32).unwrap_or('\u{fffd}'));
                                }
                            } else {
                                self.pos = save;
                                out.push('\u{fffd}');
                            }
                        } else if (0xdc00..0xe000).contains(&first) {
                            out.push('\u{fffd}');
                        } else {
                            out.push(char::from_u32(first as u32).unwrap_or('\u{fffd}'));
                        }
                    }
                    _ => return None,
                },
                byte if byte < 0x20 => return None,
                byte if byte < 0x80 => out.push(byte as char),
                byte => {
                    let width = utf8_width(byte)?;
                    let start = self.pos - 1;
                    if self.bytes.len() < start + width {
                        return None;
                    }
                    let text = std::str::from_utf8(&self.bytes[start..start + width]).ok()?;
                    out.push_str(text);
                    self.pos = start + width;
                }
            }
        }
    }

    fn hex4(&mut self) -> Option<u16> {
        if self.bytes.len() < self.pos + 4 {
            return None;
        }
        let text = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]).ok()?;
        let value = u16::from_str_radix(text, 16).ok()?;
        self.pos += 4;
        Some(value)
    }
}

fn utf8_width(first: u8) -> Option<usize> {
    match first {
        0xc2..=0xdf => Some(2),
        0xe0..=0xef => Some(3),
        0xf0..=0xf4 => Some(4),
        _ => None,
    }
}

/// Writes a JSON string with the small escape set used by the Go MCP core.
pub(crate) fn write_string(out: &mut Vec<u8>, text: &str) {
    out.push(b'"');
    for c in text.chars() {
        match c {
            '"' => out.extend_from_slice(br#"\""#),
            '\\' => out.extend_from_slice(br#"\\"#),
            '\n' => out.extend_from_slice(br#"\n"#),
            '\r' => out.extend_from_slice(br#"\r"#),
            '\t' => out.extend_from_slice(br#"\t"#),
            c if (c as u32) < 0x20 => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes());
            }
            c => {
                let mut buf = [0_u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

/// Writes a JSON string as Go encoding/json does, including HTML escaping.
pub(crate) fn write_go_string(out: &mut Vec<u8>, text: &str) {
    out.push(b'"');
    for c in text.chars() {
        match c {
            '"' => out.extend_from_slice(br#"\""#),
            '\\' => out.extend_from_slice(br#"\\"#),
            '\n' => out.extend_from_slice(br#"\n"#),
            '\r' => out.extend_from_slice(br#"\r"#),
            '\t' => out.extend_from_slice(br#"\t"#),
            '\u{8}' => out.extend_from_slice(br#"\b"#),
            '\u{c}' => out.extend_from_slice(br#"\f"#),
            '<' => out.extend_from_slice(br#"\u003c"#),
            '>' => out.extend_from_slice(br#"\u003e"#),
            '&' => out.extend_from_slice(br#"\u0026"#),
            '\u{2028}' => out.extend_from_slice(br#"\u2028"#),
            '\u{2029}' => out.extend_from_slice(br#"\u2029"#),
            c if (c as u32) < 0x20 => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes());
            }
            c => {
                let mut buf = [0_u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

/// Serializes a value like Go encoding/json, including sorted object keys.
pub(crate) fn write_go_value(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(v) => out.extend_from_slice(if *v { b"true" } else { b"false" }),
        Value::Number(n) => out.extend_from_slice(n.to_string().as_bytes()),
        Value::String(s) => write_go_string(out, s),
        Value::Array(items) => {
            out.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_go_value(out, item);
            }
            out.push(b']');
        }
        Value::Object(object) => {
            out.push(b'{');
            let keys: std::collections::BTreeSet<&String> = object.keys().collect();
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_go_string(out, key);
                out.push(b':');
                if let Some(value) = object.get(key) {
                    write_go_value(out, value);
                }
            }
            out.push(b'}');
        }
    }
}

/// Serializes a value like Go encoding/json.
pub(crate) fn go_json(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write_go_value(&mut out, value);
    out
}

/// Builds one JSON object value from insertion-ordered key/value pairs.
pub(crate) fn object(fields: Vec<(&str, Value)>) -> Value {
    Value::Object(Map::from_iter(
        fields
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value)),
    ))
}

/// Builds one JSON string value.
pub(crate) fn text(text: impl Into<String>) -> Value {
    json!(text.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_detection_decodes_escaped_keys_anywhere() {
        for bytes in [
            &br#"{"id":1,"id":2}"#[..],
            &br#"{"id":1,"\u0069d":2}"#[..],
            &br#"{"outer":{"method":"x","method":"y"}}"#[..],
            &br#"[{"id":1,"id":2}]"#[..],
        ] {
            assert!(
                has_duplicate_keys(bytes),
                "{}",
                String::from_utf8_lossy(bytes)
            );
        }
        for bytes in [
            &br#"{"id":1,"method":"x"}"#[..],
            &br#"{"outer":[{"id":1},{"id":2}]}"#[..],
            &b"not json"[..],
        ] {
            assert!(
                !has_duplicate_keys(bytes),
                "{}",
                String::from_utf8_lossy(bytes)
            );
        }
    }

    #[test]
    fn exact_fields_decodes_escaped_keys_and_rejects_extras() {
        assert!(exact_fields(br#"{"id":1}"#, &["id"]));
        assert!(exact_fields(br#"{"\u0069d":1}"#, &["id"]));
        assert!(exact_fields(br#"{"id":1,"extra":2}"#, &["id", "extra"]));
        assert!(!exact_fields(br#"{"id":1,"extra":2}"#, &["id"]));
        assert!(exact_fields(br#"{"id":1}"#, &["id", "extra"]));
        assert!(exact_fields(br#"{"text":"\ud800"}"#, &["text"]));
        assert!(!exact_fields(br#"[1]"#, &["id"]));
        assert!(!exact_fields(br#"{"id":null}"#, &["id"]));
    }

    #[test]
    fn counts_accept_json_float_exponents_as_integral_counts() {
        assert_eq!(read_count(b"1"), Some(1));
        assert_eq!(read_count(b"1e2"), Some(100));
        assert_eq!(read_count(b"0"), Some(0));
        assert_eq!(read_count(b"-0"), Some(0));
        assert_eq!(read_count(b"1e300"), Some(i64::MAX));
        assert_eq!(read_count(b"-1"), None);
        assert_eq!(read_count(b"1.5"), None);
        assert_eq!(read_count(br#""1""#), None);
        assert_eq!(read_count(b"1e999"), None);
    }

    #[test]
    fn json_string_reader_decodes_pairs_and_replacement_chars() {
        assert_eq!(read_string(br#""plain""#).as_deref(), Some("plain"));
        assert_eq!(read_string(br#""a\nb\"c""#).as_deref(), Some("a\nb\"c"));
        assert_eq!(
            read_string(br#""\ud834\udd1e""#).as_deref(),
            Some("\u{1d11e}")
        );
        assert_eq!(read_string(br#""\ud800x""#).as_deref(), Some("\u{fffd}x"));
        assert_eq!(read_string(br#""\udc00""#).as_deref(), Some("\u{fffd}"));
        assert_eq!(read_string(br#""bad\x""#), None);
        assert_eq!(read_string(br#""unterminated"#), None);
        assert_eq!(read_string(b"7"), None);
        assert_eq!(
            String::from_utf8(normalized_json(br#"{"a":"\ud800x","b":"\ud834\udd1e"}"#)).unwrap(),
            r#"{"a":"\ufffdx","b":"\ud834\udd1e"}"#
        );
    }

    #[test]
    fn go_json_escapes_html_and_sorts_object_keys() {
        let value = object(vec![
            ("z", text("<&>")),
            ("a", json!({"y":1,"x":"\u{2028}"})),
        ]);
        assert_eq!(
            String::from_utf8(go_json(&value)).unwrap(),
            r#"{"a":{"x":"\u2028","y":1},"z":"\u003c\u0026\u003e"}"#
        );
    }
}
