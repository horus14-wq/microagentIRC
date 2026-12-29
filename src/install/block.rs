//! The block writer: the one writer for text configuration (TOML) and
//! instruction files. It never re-encodes the user's content. mairc owns
//! exactly the lines between a begin and an end marker: install appends the
//! block (or replaces it on a re-run, in place), uninstall removes it together
//! with the one blank line install put before it. A file that already holds
//! one of the block's own headers outside the block (a user wrote
//! [mcp_servers.mairc] by hand) is refused rather than guessed at. Port of Go
//! `internal/install/writer_block.go`.

use super::BlockSpec;

/// tomlMarkers are the block markers for TOML files.
pub(crate) fn toml_markers() -> (&'static str, &'static str) {
    (
        "# mairc: begin (managed by `mairc install`; edits inside are replaced)",
        "# mairc: end",
    )
}

/// applyBlock returns the file with mairc's block added, replaced or removed.
/// problem is a refusal to write (Go's applyBlock).
pub(crate) fn apply_block(
    raw: &[u8],
    b: &BlockSpec,
    binary: &str,
    uninstall: bool,
) -> (Vec<u8>, bool, String) {
    let lines = split_keep(raw);
    let begin_prefix = marker_prefix(&b.begin);
    let mut start = usize::MAX;
    let mut stop = usize::MAX;
    for (i, line) in lines.iter().enumerate() {
        let trimmed = trim_line_end(line);
        if start == usize::MAX && trimmed.starts_with(begin_prefix.as_bytes()) {
            start = i;
        } else if start != usize::MAX && stop == usize::MAX && trimmed.starts_with(b.end.as_bytes())
        {
            stop = i;
        }
    }
    let has_block = start != usize::MAX;
    if has_block && stop == usize::MAX {
        return (
            Vec::new(),
            false,
            "has a mairc begin marker without an end marker: fix it or use --print".into(),
        );
    }
    for (i, line) in lines.iter().enumerate() {
        if has_block && i >= start && i <= stop {
            continue;
        }
        let trimmed = String::from_utf8_lossy(line).trim().to_string();
        for c in &b.conflicts {
            if trimmed == *c {
                return (
                    Vec::new(),
                    false,
                    format!("already defines {c} outside mairc's block: remove it or use --print"),
                );
            }
        }
    }
    let mut block = Vec::new();
    block.extend_from_slice(b.begin.as_bytes());
    block.push(b'\n');
    block.extend_from_slice((b.body)(binary).as_bytes());
    block.extend_from_slice(b.end.as_bytes());
    block.push(b'\n');
    // What sits between the markers and is not mairc's: a CLI that rewrites its own TOML file can put its tables
    // before the end marker (Grok 1.0.88 did, with [marketplace]). Those lines are the user's; they are kept, after
    // the block, and never replaced or removed with it.
    let foreign = if has_block {
        foreign_lines(&lines[start + 1..stop], b)
    } else {
        Vec::new()
    };
    if uninstall {
        if !has_block {
            return (raw.to_vec(), false, String::new());
        }
        let mut from = start;
        if from > 0 && trim_line_end(&lines[from - 1]).is_empty() {
            from -= 1; // the blank line install put before the block
        }
        let mut out = Vec::new();
        for l in &lines[..from] {
            out.extend_from_slice(l);
        }
        out.extend_from_slice(&foreign);
        for l in &lines[stop + 1..] {
            out.extend_from_slice(l);
        }
        return (out, true, String::new());
    }
    if has_block {
        let mut current = Vec::new();
        for l in &lines[start..=stop] {
            current.extend_from_slice(l);
        }
        if current == block {
            return (raw.to_vec(), false, String::new());
        }
        let mut out = Vec::new();
        for l in &lines[..start] {
            out.extend_from_slice(l);
        }
        out.extend_from_slice(&block);
        out.extend_from_slice(&foreign);
        for l in &lines[stop + 1..] {
            out.extend_from_slice(l);
        }
        return (out, true, String::new());
    }
    let mut text = raw.to_vec();
    if !text.is_empty() {
        if !text.ends_with(b"\n") {
            text.push(b'\n');
        }
        text.push(b'\n');
    }
    text.extend_from_slice(&block);
    (text, true, String::new())
}

/// foreignLines returns the lines between mairc's markers that belong to
/// somebody else, joined. Only a block that names its own table headers (a
/// TOML block: b.conflicts) can hold such lines: every table header that is
/// not one of mairc's starts a foreign table, which runs until the next header
/// of mairc's own. A block without headers (an instruction file) is mairc's
/// from marker to marker.
fn foreign_lines(inner: &[Vec<u8>], b: &BlockSpec) -> Vec<u8> {
    if b.conflicts.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut theirs = false;
    for line in inner {
        let trimmed = String::from_utf8_lossy(line).trim().to_string();
        if trimmed.starts_with('[') {
            theirs = true;
            for own in &b.conflicts {
                if trimmed == *own {
                    theirs = false;
                }
            }
        }
        if theirs {
            out.extend_from_slice(line);
            if !line.ends_with(b"\n") {
                out.push(b'\n');
            }
        }
    }
    out
}

/// markerPrefix is the part of a begin marker that identifies it, before any
/// note in parentheses.
pub(crate) fn marker_prefix(begin: &str) -> &str {
    match begin.find(" (") {
        Some(i) => &begin[..i],
        None => begin,
    }
}

/// splitKeep splits text into lines that keep their line endings (Go's
/// strings.SplitAfter(text, "\n")).
fn split_keep(text: &[u8]) -> Vec<Vec<u8>> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0;
    for (i, &b) in text.iter().enumerate() {
        if b == b'\n' {
            out.push(text[start..=i].to_vec());
            start = i + 1;
        }
    }
    if start < text.len() {
        out.push(text[start..].to_vec());
    }
    out
}

/// trim_line_end drops trailing '\r' and '\n' bytes (Go's
/// strings.TrimRight(line, "\r\n")).
fn trim_line_end(line: &[u8]) -> &[u8] {
    let mut end = line.len();
    while end > 0 && matches!(line[end - 1], b'\r' | b'\n') {
        end -= 1;
    }
    &line[..end]
}

/// tomlString is a TOML basic string: quotes, backslashes and control
/// characters escaped.
pub(crate) fn toml_string(s: &str) -> String {
    let mut b = String::with_capacity(s.len() + 2);
    b.push('"');
    for r in s.chars() {
        match r {
            '"' => b.push_str("\\\""),
            '\\' => b.push_str("\\\\"),
            '\n' => b.push_str("\\n"),
            '\r' => b.push_str("\\r"),
            '\t' => b.push_str("\\t"),
            r if (r as u32) < 0x20 || r == '\u{7f}' => {
                b.push_str(&format!("\\u{:04x}", r as u32));
            }
            r => b.push(r),
        }
    }
    b.push('"');
    b
}

/// tomlUnquote reads back a TOML basic string as tomlString writes it ("..."
/// with \" \\ \n \r \t \uXXXX escapes); None for anything else (Go's
/// tomlUnquote).
pub(crate) fn toml_unquote(quoted: &str) -> Option<String> {
    let body = quoted.as_bytes();
    if body.len() < 2 || body[0] != b'"' || body[body.len() - 1] != b'"' {
        return None;
    }
    let body = &body[1..body.len() - 1];
    let mut out: Vec<u8> = Vec::with_capacity(body.len());
    let mut i = 0;
    while i < body.len() {
        let c = body[i];
        if c == b'"' {
            return None;
        }
        if c != b'\\' {
            out.push(c);
            i += 1;
            continue;
        }
        if i + 1 >= body.len() {
            return None;
        }
        i += 1;
        match body[i] {
            b'"' => out.push(b'"'),
            b'\\' => out.push(b'\\'),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'u' => {
                if i + 4 >= body.len() {
                    return None;
                }
                let hex = std::str::from_utf8(&body[i + 1..i + 5]).ok()?;
                let v = u32::from_str_radix(hex, 16).ok()?;
                if v > 0xffff {
                    return None;
                }
                let r = char::from_u32(v).unwrap_or('\u{fffd}');
                let mut buf = [0u8; 4];
                out.extend_from_slice(r.encode_utf8(&mut buf).as_bytes());
                i += 4;
            }
            _ => return None,
        }
        i += 1;
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// tomlMCPServer is mairc's [mcp_servers.mairc] table for TOML-configured
/// CLIs (Codex, Grok).
pub(crate) fn toml_mcp_server(binary: &str) -> String {
    format!(
        "[mcp_servers.mairc]\ncommand = {}\nargs = [\"stdio\"]\n",
        toml_string(binary)
    )
}

#[cfg(test)]
mod tests {
    use super::super::BlockSpec;
    use super::*;

    fn toml_spec() -> BlockSpec {
        BlockSpec {
            begin: toml_markers().0.to_string(),
            end: toml_markers().1.to_string(),
            body: Box::new(toml_mcp_server),
            conflicts: vec!["[mcp_servers.mairc]".to_string()],
            plugin: false,
        }
    }

    #[test]
    fn toml_string_round_trip() {
        for (input, want) in [
            ("/bin/mairc", "\"/bin/mairc\""),
            ("C:\\tools\\mairc.exe", "\"C:\\\\tools\\\\mairc.exe\""),
            ("a\"b", "\"a\\\"b\""),
            ("a\\b", "\"a\\\\b\""),
        ] {
            assert_eq!(toml_string(input), want, "{input}");
            assert_eq!(toml_unquote(want).as_deref(), Some(input), "{want}");
        }
        assert_eq!(toml_unquote("notquoted"), None);
        assert_eq!(toml_unquote("\"unterminated"), None);
    }

    #[test]
    fn marker_prefix_strips_note() {
        assert_eq!(
            marker_prefix("# mairc: begin (managed by `mairc install`; edits inside are replaced)"),
            "# mairc: begin"
        );
        assert_eq!(
            marker_prefix("<!-- mairc: begin (x) -->"),
            "<!-- mairc: begin"
        );
        assert_eq!(marker_prefix("plain"), "plain");
    }

    #[test]
    fn apply_block_inserts_and_is_idempotent() {
        let spec = toml_spec();
        let original = b"model = \"x\"\n\n[mcp_servers.other]\ncommand = \"y\"\n".to_vec();
        let (out1, edited1, problem) = apply_block(&original, &spec, "/bin/mairc", false);
        assert!(problem.is_empty() && edited1);
        let text = String::from_utf8_lossy(&out1).into_owned();
        assert!(text.contains("# mairc: begin"), "{text}");
        assert!(text.contains("command = \"/bin/mairc\""), "{text}");
        assert!(text.contains("[mcp_servers.other]"), "{text}");
        assert!(text.contains("model = \"x\""), "{text}");
        // second run replaces in place: no duplicate markers
        let (out2, edited2, _) = apply_block(&out1, &spec, "/bin/mairc", false);
        assert!(!edited2);
        assert_eq!(out1, out2);
        // changed binary -> updated, still one block
        let (out3, edited3, _) = apply_block(&out2, &spec, "/new/mairc", false);
        assert!(edited3);
        let t3 = String::from_utf8_lossy(&out3).into_owned();
        assert_eq!(t3.matches("# mairc: begin").count(), 1, "{t3}");
        assert!(t3.contains("/new/mairc"), "{t3}");
    }

    #[test]
    fn apply_block_uninstall_removes_block_keeps_rest() {
        let spec = toml_spec();
        let (installed, _, _) = apply_block(b"a = 1\n", &spec, "/bin/mairc", false);
        let (out, edited, problem) = apply_block(&installed, &spec, "/bin/mairc", true);
        assert!(problem.is_empty() && edited);
        assert_eq!(String::from_utf8_lossy(&out), "a = 1\n");
    }

    #[test]
    fn foreign_conflict_is_a_problem() {
        let spec = toml_spec();
        let doc = b"[mcp_servers.mairc]\ncommand = \"x\"\n".to_vec();
        let (_, edited, problem) = apply_block(&doc, &spec, "/bin/mairc", false);
        assert!(!edited);
        assert!(problem.contains("[mcp_servers.mairc]"), "{problem}");
    }

    #[test]
    fn conflict_inside_own_block_is_fine() {
        let spec = toml_spec();
        let (installed, _, _) = apply_block(b"", &spec, "/bin/mairc", false);
        // the managed block itself contains [mcp_servers.mairc]? No — it
        // contains the marker lines and command; conflicts only match
        // outside. Re-applying must not flag its own content.
        let (_, edited, problem) = apply_block(&installed, &spec, "/bin/mairc", false);
        assert!(problem.is_empty());
        assert!(!edited);
    }

    #[test]
    fn user_lines_inside_block_are_kept() {
        // A client can rewrite its own TOML tables inside the managed markers.
        let spec = toml_spec();
        let (begin, end) = toml_markers();
        let theirs = "[marketplace]\nofficial = true\n\n[[marketplace.sources]]\ngit = \"https://example.com/m.git\"\n";
        let old = toml_mcp_server("/old/mairc");
        let new = toml_mcp_server("/new/mairc");
        for middle in [format!("{old}\n{theirs}"), format!("{theirs}{old}")] {
            let raw = format!("a = 1\n\n{begin}\n{middle}{end}\n[after]\nb = 2\n");
            let (out, edited, problem) = apply_block(raw.as_bytes(), &spec, "/new/mairc", false);
            assert!(edited && problem.is_empty());
            assert_eq!(
                out,
                format!("a = 1\n\n{begin}\n{new}{end}\n{theirs}[after]\nb = 2\n").as_bytes()
            );
            let (again, changed, problem) = apply_block(&out, &spec, "/new/mairc", false);
            assert!(!changed && problem.is_empty());
            assert_eq!(out, again);
            let (removed, changed, problem) = apply_block(raw.as_bytes(), &spec, "", true);
            assert!(changed && problem.is_empty());
            assert_eq!(
                removed,
                format!("a = 1\n{theirs}[after]\nb = 2\n").as_bytes()
            );
        }
        let unfinished = format!("a = 1\n{begin}\n{old}");
        let (_, edited, problem) = apply_block(unfinished.as_bytes(), &spec, "/new/mairc", false);
        assert!(!edited && problem.contains("without an end marker"));
    }

    #[test]
    fn empty_input_creates_block() {
        let spec = toml_spec();
        let (out, edited, problem) = apply_block(b"", &spec, "/bin/mairc", false);
        assert!(problem.is_empty() && edited);
        let text = String::from_utf8_lossy(&out).into_owned();
        assert!(text.starts_with("# mairc: begin"), "{text}");
        assert!(text.trim_end().ends_with("# mairc: end"), "{text}");
    }

    #[test]
    fn instruction_block_markers() {
        let spec = BlockSpec {
            begin: "<!-- mairc: begin (managed by `mairc install`; edits inside are replaced) -->"
                .to_string(),
            end: "<!-- mairc: end -->".to_string(),
            body: Box::new(|_| "SNIPPET\n".to_string()),
            conflicts: Vec::new(),
            plugin: false,
        };
        let doc = b"# My agents\n\nSome text.\n".to_vec();
        let (out, edited, problem) = apply_block(&doc, &spec, "/bin/mairc", false);
        assert!(problem.is_empty() && edited);
        let text = String::from_utf8_lossy(&out).into_owned();
        assert!(text.contains("<!-- mairc: begin"), "{text}");
        assert!(text.contains("SNIPPET"), "{text}");
        assert!(text.contains("Some text."), "{text}");
        let (out2, edited2, _) = apply_block(&out, &spec, "/bin/mairc", false);
        assert!(!edited2 && out == out2);
    }
}
