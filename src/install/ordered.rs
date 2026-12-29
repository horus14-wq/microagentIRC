//! An order-preserving JSON document that renders back the user's own bytes.
//!
//! Port of Go `internal/install/ordered.go`. A `Node` keeps every member's
//! original text and the whitespace around it, so install inserts only its own
//! entry and uninstall restores the file byte for byte. Numbers and `true`,
//! `false`, `null` are kept as raw text; only strings are re-encoded, in Go's
//! `encoding/json` style with HTML escaping off.

/// The kind of a JSON value a `Node` holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Kind {
    #[default]
    Object,
    Array,
    Scalar,
}

/// The whitespace and key text around one member, as found in the file.
#[derive(Clone, Debug, Default)]
pub(crate) struct Placement {
    pub lead: Vec<u8>,
    pub key: Vec<u8>,
    pub sep: Vec<u8>,
    pub post: Vec<u8>,
}

/// One JSON value. Objects keep `keys` parallel to `items`; arrays use `items`
/// alone. `raw` holds a scalar's exact text, `close` the whitespace before a
/// parsed container's closing bracket, and `at` the member's placement in its
/// parent (the root's `at` holds the document's lead and post).
#[derive(Clone, Debug, Default)]
pub(crate) struct Node {
    pub kind: Kind,
    pub keys: Vec<String>,
    pub items: Vec<Node>,
    pub raw: Vec<u8>,
    pub at: Option<Placement>,
    pub parsed: bool,
    pub was_empty: bool,
    pub close: Vec<u8>,
}

/// How a container's members are spaced, learned from the file's first member.
#[derive(Clone, Debug)]
pub(crate) struct Style {
    pub newline: bool,
    pub unit: Vec<u8>,
    pub eol: Vec<u8>,
    pub sep: Vec<u8>,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            newline: true,
            unit: b"  ".to_vec(),
            eol: b"\n".to_vec(),
            sep: b": ".to_vec(),
        }
    }
}

/// Encodes s the way Go's json.Encoder with SetEscapeHTML(false) does: quotes,
/// backslashes and control bytes escaped, U+2028/U+2029 always escaped, all
/// other text raw UTF-8.
pub(crate) fn json_string(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() + 2);
    out.push(b'"');
    for c in s.chars() {
        match c {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\u{2028}' => out.extend_from_slice(b"\\u2028"),
            '\u{2029}' => out.extend_from_slice(b"\\u2029"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes());
            }
            c => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
    out
}

/// Encodes s the way Go's json.Marshal does by default (HTML escaping on):
/// like json_string, plus `<`, `>` and `&` as <, > and &. Used where a
/// JavaScript string literal is wanted (jsBlock).
pub(crate) fn json_string_html(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() + 2);
    out.push(b'"');
    for c in s.chars() {
        match c {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\u{2028}' => out.extend_from_slice(b"\\u2028"),
            '\u{2029}' => out.extend_from_slice(b"\\u2029"),
            '<' => out.extend_from_slice(b"\\u003c"),
            '>' => out.extend_from_slice(b"\\u003e"),
            '&' => out.extend_from_slice(b"\\u0026"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes());
            }
            c => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
    out
}

/// Parses data into a Node, keeping every byte the user wrote. Returns None
/// when data is not valid JSON (Go's json.Valid).
pub(crate) fn parse(data: &[u8]) -> Option<Node> {
    if serde_json::from_slice::<serde_json::Value>(data).is_err() {
        return None;
    }
    let mut s = Scanner { data, pos: 0 };
    let lead = s.space().to_vec();
    let mut n = s.value()?;
    let post = s.space().to_vec();
    if s.pos != data.len() {
        return None;
    }
    n.at = Some(Placement {
        lead,
        post,
        ..Default::default()
    });
    Some(n)
}

/// A fresh string scalar holding s.
pub(crate) fn str_node(s: &str) -> Node {
    Node {
        kind: Kind::Scalar,
        raw: json_string(s),
        ..Default::default()
    }
}

/// A fresh scalar holding text verbatim (a number, true, false or null).
pub(crate) fn num_node(text: &str) -> Node {
    Node {
        kind: Kind::Scalar,
        raw: text.as_bytes().to_vec(),
        ..Default::default()
    }
}

/// A fresh object from (key, value) pairs, in order.
pub(crate) fn object(pairs: &[(&str, Node)]) -> Node {
    let mut n = Node {
        kind: Kind::Object,
        ..Default::default()
    };
    for (k, v) in pairs {
        n.keys.push((*k).to_string());
        n.items.push(v.clone());
    }
    n
}

/// A fresh array from its items.
pub(crate) fn array(items: Vec<Node>) -> Node {
    Node {
        kind: Kind::Array,
        items,
        ..Default::default()
    }
}

struct Scanner<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Scanner<'a> {
    fn peek(&self) -> u8 {
        *self.data.get(self.pos).unwrap_or(&0)
    }
    /// Whitespace before the next token, returned and consumed.
    fn space(&mut self) -> &'a [u8] {
        let start = self.pos;
        while matches!(self.peek(), b' ' | b'\t' | b'\n' | b'\r') {
            self.pos += 1;
        }
        &self.data[start..self.pos]
    }
    fn expect(&mut self, c: u8) -> bool {
        if self.peek() == c {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    /// A quoted string's raw text, quotes and escapes included.
    fn string_text(&mut self) -> Option<&'a [u8]> {
        if self.peek() != b'"' {
            return None;
        }
        let start = self.pos;
        self.pos += 1;
        while self.pos < self.data.len() {
            match self.data[self.pos] {
                b'\\' => self.pos += 2,
                b'"' => {
                    self.pos += 1;
                    return Some(&self.data[start..self.pos]);
                }
                _ => self.pos += 1,
            }
        }
        None
    }
    fn value(&mut self) -> Option<Node> {
        match self.peek() {
            b'{' => self.container(Kind::Object, b'}'),
            b'[' => self.container(Kind::Array, b']'),
            b'"' => {
                let start = self.pos;
                self.string_text()?;
                Some(Node {
                    kind: Kind::Scalar,
                    raw: self.data[start..self.pos].to_vec(),
                    ..Default::default()
                })
            }
            _ => {
                let start = self.pos;
                while self.pos < self.data.len()
                    && !matches!(
                        self.data[self.pos],
                        b' ' | b'\t' | b'\n' | b'\r' | b',' | b']' | b'}'
                    )
                {
                    self.pos += 1;
                }
                if self.pos == start {
                    return None;
                }
                Some(Node {
                    kind: Kind::Scalar,
                    raw: self.data[start..self.pos].to_vec(),
                    ..Default::default()
                })
            }
        }
    }
    fn container(&mut self, kind: Kind, closing: u8) -> Option<Node> {
        self.pos += 1; // the opening bracket
        let mut n = Node {
            kind,
            parsed: true,
            ..Default::default()
        };
        let mut lead = self.space().to_vec();
        if self.peek() == closing {
            self.pos += 1;
            n.was_empty = true;
            n.close = lead;
            return Some(n);
        }
        loop {
            let mut at = Placement {
                lead: lead.clone(),
                ..Default::default()
            };
            if kind == Kind::Object {
                let key_text = self.string_text()?;
                at.key = key_text.to_vec();
                let key: String = serde_json::from_slice(key_text).ok()?;
                let sep_start = self.pos;
                self.space();
                if !self.expect(b':') {
                    return None;
                }
                self.space();
                at.sep = self.data[sep_start..self.pos].to_vec();
                n.keys.push(key);
            }
            let mut child = self.value()?;
            child.at = Some(at);
            n.items.push(child);
            let trailing = self.space().to_vec();
            if self.expect(b',') {
                if let Some(at) = n.items.last_mut().and_then(|l| l.at.as_mut()) {
                    at.post = trailing;
                }
                lead = self.space().to_vec();
                continue;
            }
            if self.peek() == closing {
                self.pos += 1;
                n.close = trailing;
                return Some(n);
            }
            return None;
        }
    }
}

impl Node {
    pub(crate) fn new(kind: Kind) -> Self {
        Node {
            kind,
            ..Default::default()
        }
    }

    /// The canonical two-space rendering plus a trailing newline (Go's bytes()).
    pub(crate) fn bytes(&self) -> Vec<u8> {
        let mut b = Vec::new();
        self.write(&mut b, 0);
        b.push(b'\n');
        b
    }

    fn write(&self, b: &mut Vec<u8>, depth: usize) {
        match self.kind {
            Kind::Scalar => b.extend_from_slice(&self.raw),
            Kind::Object | Kind::Array => {
                let empty = self.items.is_empty();
                if empty {
                    b.extend_from_slice(if self.kind == Kind::Object {
                        b"{}"
                    } else {
                        b"[]"
                    });
                    return;
                }
                let (open, closing) = if self.kind == Kind::Object {
                    (b'{', b'}')
                } else {
                    (b'[', b']')
                };
                b.push(open);
                b.push(b'\n');
                for (i, child) in self.items.iter().enumerate() {
                    for _ in 0..=depth {
                        b.extend_from_slice(b"  ");
                    }
                    if self.kind == Kind::Object {
                        b.extend_from_slice(&json_string(&self.keys[i]));
                        b.extend_from_slice(b": ");
                    }
                    child.write(b, depth + 1);
                    if i + 1 < self.items.len() {
                        b.push(b',');
                    }
                    b.push(b'\n');
                }
                for _ in 0..depth {
                    b.extend_from_slice(b"  ");
                }
                b.push(closing);
            }
        }
    }

    /// The file's own rendering: original placements where they exist, the
    /// file's style for members install added (Go's render).
    pub(crate) fn render(&self) -> Vec<u8> {
        let st = style_of(self);
        let mut b = Vec::new();
        if let Some(at) = &self.at {
            b.extend_from_slice(&at.lead);
        }
        self.emit(&mut b, 0, &st);
        if let Some(at) = &self.at {
            b.extend_from_slice(&at.post);
        } else {
            b.push(b'\n');
        }
        b
    }

    fn emit(&self, b: &mut Vec<u8>, depth: usize, st: &Style) {
        match self.kind {
            Kind::Scalar => b.extend_from_slice(&self.raw),
            Kind::Object | Kind::Array => {
                let (open, closing) = if self.kind == Kind::Object {
                    (b'{', b'}')
                } else {
                    (b'[', b']')
                };
                b.push(open);
                if self.items.is_empty() {
                    if self.parsed && self.was_empty {
                        b.extend_from_slice(&self.close);
                    }
                    b.push(closing);
                    return;
                }
                for (i, child) in self.items.iter().enumerate() {
                    if i > 0 {
                        b.push(b',');
                    }
                    let at = self.placement_of(i, depth, st);
                    b.extend_from_slice(&at.lead);
                    if self.kind == Kind::Object {
                        b.extend_from_slice(&at.key);
                        b.extend_from_slice(&at.sep);
                    }
                    child.emit(b, depth + 1, st);
                    b.extend_from_slice(&at.post);
                }
                if self.parsed && !self.was_empty {
                    b.extend_from_slice(&self.close);
                } else if st.newline {
                    b.extend_from_slice(&st.eol);
                    for _ in 0..depth {
                        b.extend_from_slice(&st.unit);
                    }
                }
                b.push(closing);
            }
        }
    }

    /// Where member i sits: its own placement, or one built in the file's
    /// style (Go's placementOf).
    fn placement_of(&self, i: usize, depth: usize, st: &Style) -> Placement {
        if let Some(at) = self.items[i].at.clone() {
            return at;
        }
        let mut at = Placement {
            sep: st.sep.clone(),
            ..Default::default()
        };
        if st.newline {
            at.lead = st.eol.clone();
            for _ in 0..=depth {
                at.lead.extend_from_slice(&st.unit);
            }
        }
        for j in sibling_order(i, self.items.len()) {
            if let Some(sib) = &self.items[j].at {
                at.lead = sib.lead.clone();
                at.sep = sib.sep.clone();
                break;
            }
        }
        if self.kind == Kind::Object {
            at.key = json_string(&self.keys[i]);
        }
        at
    }

    /// Byte-equal renders (Go's equal).
    pub(crate) fn equal(&self, other: &Node) -> bool {
        self.bytes() == other.bytes()
    }

    /// The member named key, mutable (Go's get used for writes).
    pub(crate) fn get_mut(&mut self, key: &str) -> Option<&mut Node> {
        if self.kind != Kind::Object {
            return None;
        }
        let i = self.keys.iter().position(|k| k == key)?;
        Some(&mut self.items[i])
    }

    /// The member named key, first match (Go's get).
    pub(crate) fn get(&self, key: &str) -> Option<&Node> {
        if self.kind != Kind::Object {
            return None;
        }
        self.keys
            .iter()
            .position(|k| k == key)
            .map(|i| &self.items[i])
    }

    /// Sets key to value, replacing in place so order and the old member's
    /// placement stay; appends when absent (Go's set).
    pub(crate) fn set(&mut self, key: &str, value: Node) {
        if let Some(i) = self.keys.iter().position(|k| k == key) {
            let mut v = value;
            if let Some(old) = self.items[i].at.clone() {
                v.at = Some(old);
            }
            self.items[i] = v;
            return;
        }
        self.keys.push(key.to_string());
        self.items.push(value);
    }

    /// Removes key; true when it was there (Go's del).
    pub(crate) fn del(&mut self, key: &str) -> bool {
        if let Some(i) = self.keys.iter().position(|k| k == key) {
            self.keys.remove(i);
            self.items.remove(i);
            true
        } else {
            false
        }
    }

    /// The member at key as kind, creating it when absent; the bool is false
    /// when it exists with another kind — do not write through it then
    /// (Go's child).
    pub(crate) fn child(&mut self, key: &str, kind: Kind) -> (&mut Node, bool) {
        if let Some(i) = self.keys.iter().position(|k| k == key) {
            let n = &mut self.items[i];
            let ok = n.kind == kind;
            return (n, ok);
        }
        self.keys.push(key.to_string());
        self.items.push(Node::new(kind));
        let n = self.items.last_mut().expect("just pushed");
        (n, true)
    }

    /// The scalar's decoded string (Go's stringValue).
    pub(crate) fn string_value(&self) -> (String, bool) {
        if self.kind != Kind::Scalar {
            return (String::new(), false);
        }
        match serde_json::from_slice::<String>(&self.raw) {
            Ok(s) => (s, true),
            Err(_) => (String::new(), false),
        }
    }
}

/// Member indexes nearest to i first, earlier before later (Go's siblingOrder).
fn sibling_order(i: usize, count: usize) -> Vec<usize> {
    let mut out = Vec::new();
    for d in 1..count {
        if i >= d {
            out.push(i - d);
        }
        if i + d < count {
            out.push(i + d);
        }
    }
    out
}

/// The container's spacing style, from its first member's placement.
fn style_of(root: &Node) -> Style {
    let mut st = Style::default();
    let Some(first) = root.items.first() else {
        return st;
    };
    let Some(at) = &first.at else {
        return st;
    };
    if !at.sep.is_empty() {
        st.sep = at.sep.clone();
    }
    let lead = &at.lead;
    let Some(i) = lead.iter().rposition(|&b| b == b'\n') else {
        st.newline = false;
        return st;
    };
    if lead.windows(2).any(|w| w == b"\r\n") {
        st.eol = b"\r\n".to_vec();
    }
    let unit = &lead[i + 1..];
    if !unit.is_empty() {
        st.unit = unit.to_vec();
    }
    st
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_render_round_trip_preserves_bytes() {
        // Every byte the user wrote survives a parse+render when nothing changed.
        for doc in [
            "{\n  \"a\": 1,\n  \"b\": [true, null, \"x\"]\n}\n",
            "{\"a\":1}",
            "{\n\t\"k\" : { \"n\" : -1.5e2 } , \"z\":[]\n}",
            "  { \"a\" : 1 }  ",
            "[]",
            "\"scalar\"",
            "123",
        ] {
            let n = parse(doc.as_bytes()).expect("parse");
            assert_eq!(String::from_utf8_lossy(&n.render()), doc, "doc: {doc:?}");
        }
    }

    #[test]
    fn invalid_json_is_none() {
        for doc in ["", "{", "{\"a\":}", "{\"a\":1} x", "nul", "01"] {
            assert!(parse(doc.as_bytes()).is_none(), "doc: {doc:?}");
        }
    }

    #[test]
    fn get_set_del_child() {
        let mut n = parse(br#"{"a":{"b":1},"c":[1,2]}"#).unwrap();
        assert_eq!(n.get("a").unwrap().kind, Kind::Object);
        assert!(n.get("zzz").is_none());
        // child creates and reports whether it made the node
        let (b, made) = n.child("d", Kind::Array);
        assert!(made);
        b.items.push(num_node("7"));
        n.set("e", str_node("v"));
        assert!(n.del("c"));
        assert!(!n.del("c"));
        let out = String::from_utf8_lossy(&n.render()).into_owned();
        assert!(out.contains("\"d\":[7]"), "{out}");
        assert!(out.contains("\"e\":\"v\""), "{out}");
        assert!(!out.contains("\"c\""), "{out}");
    }

    #[test]
    fn set_into_existing_container_keeps_place() {
        let mut n = parse(br#"{"mcpServers":{"other":{"command":"x"}},"top":1}"#).unwrap();
        let (ms, _) = n.child("mcpServers", Kind::Object);
        ms.set("mairc", object(&[("command", str_node("/bin/mairc"))]));
        let out = String::from_utf8_lossy(&n.render()).into_owned();
        // new member lands after the existing one, in the file's style
        assert_eq!(
            out,
            "{\"mcpServers\":{\"other\":{\"command\":\"x\"},\"mairc\":{\"command\":\"/bin/mairc\"}},\"top\":1}"
        );
    }

    #[test]
    fn string_value_and_equal() {
        let s = str_node("hi");
        assert_eq!(s.string_value(), ("hi".to_string(), true));
        let n = num_node("42");
        assert_eq!(n.string_value(), (String::new(), false));
        assert!(str_node("a").equal(&str_node("a")));
        assert!(!str_node("a").equal(&str_node("b")));
        assert!(!str_node("a").equal(&num_node("1")));
    }

    #[test]
    fn json_string_escapes_like_go() {
        assert_eq!(
            String::from_utf8_lossy(&json_string("a\"b\\c\n\t<>&\u{7f}\u{2028}")),
            "\"a\\\"b\\\\c\\n\\t<>&\\u007f\\u2028\""
        );
        assert_eq!(
            String::from_utf8_lossy(&json_string_html("<b>&\"")),
            "\"\\u003cb\\u003e\\u0026\\\"\""
        );
    }

    #[test]
    fn new_container_renders_default_style() {
        let mut o = Node::new(Kind::Object);
        o.set("a", num_node("1"));
        assert_eq!(String::from_utf8_lossy(&o.render()), "{\n  \"a\": 1\n}\n");
        let mut a = Node::new(Kind::Array);
        a.items.push(str_node("x"));
        assert_eq!(String::from_utf8_lossy(&a.render()), "[\n  \"x\"\n]\n");
    }
}
