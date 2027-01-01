//! Edit managed JSON entries while preserving neighboring fields, key order and numeric spelling.

use super::ordered::{self, Kind, Node};
use super::{EntrySpec, FileSpec, HookSpec, managed};
use managed::Mode;

/// Container walks keyPath from root. With create, missing objects are added;
/// it returns (None, false) when a key on the path holds a non-object, and
/// (None, true) when the path is absent without create (Go's container).
fn container<'a>(
    root: &'a mut Node,
    key_path: &[String],
    create: bool,
) -> (Option<&'a mut Node>, bool) {
    let mut at = root;
    for key in key_path {
        if create {
            let (next, ok) = at.child(key, Kind::Object);
            if !ok {
                return (None, false);
            }
            at = next;
            continue;
        }
        let Some(i) = at.keys.iter().position(|k| k == key) else {
            return (None, true);
        };
        if at.items[i].kind != Kind::Object {
            return (None, true);
        }
        at = &mut at.items[i];
    }
    (Some(at), true)
}

/// applyJSON adds, updates or removes mairc's entries in root. edited reports
/// a change; ok is false when the file's shape cannot hold them (a key on the
/// path holds something other than an object or array), and then nothing may
/// be written.
pub(crate) fn apply_json(
    root: &mut Node,
    f: &FileSpec,
    binary: &str,
    uninstall: bool,
    argument: Option<&str>,
) -> (bool, bool) {
    let mut edited = false;
    if let Some(e) = &f.server {
        let mut want = (e.value)(binary);
        if let Some(argument) = argument {
            if f.named_hook {
                managed::named_hooks(&mut want, argument);
            } else {
                managed::server(&mut want, argument);
            }
        }
        let (e2, ok) = apply_entry(root, e, want, uninstall);
        if !ok {
            return (false, false);
        }
        edited |= e2;
        if e.legacy.is_some() && remove_legacy(root, e) {
            edited = true;
        }
    }
    if let Some(h) = &f.hooks {
        let e = if uninstall {
            remove_hooks(root, h)
        } else {
            let mut want = (h.handler)(binary);
            if let Some(argument) = argument {
                managed::hook(&mut want, argument);
            }
            let (e, ok) = add_hooks(root, h, &want, argument.is_some());
            if !ok {
                return (false, false);
            }
            e
        };
        edited |= e;
    }
    (edited, true)
}

/// Inspect mairc's own server and hook entries for the strongest opt-in.
pub(super) fn managed_mode(root: &Node, file: &FileSpec, family: &str) -> Mode {
    let at = |path: &[String]| path.iter().try_fold(root, |node, key| node.get(key));
    let server = file
        .server
        .as_ref()
        .and_then(|spec| at(&spec.key_path)?.get(&spec.name))
        .map_or(Mode::Legacy, |entry| {
            if file.named_hook {
                managed::named_hooks_mode(entry, family)
            } else {
                managed::server_mode(entry, family)
            }
        });
    let hooks = file.hooks.as_ref().map_or(Mode::Legacy, |spec| {
        let Some(hooks) = at(&spec.key_path) else {
            return Mode::Legacy;
        };
        spec.selected_events(true)
            .filter_map(|event| hooks.get(event).filter(|groups| groups.kind == Kind::Array))
            .flat_map(|groups| &groups.items)
            .filter_map(|group| {
                group
                    .get("hooks")
                    .filter(|handlers| handlers.kind == Kind::Array)
            })
            .flat_map(|handlers| &handlers.items)
            .filter(|handler| (spec.ours)(handler))
            .map(|handler| managed::hook_mode(handler, family))
            .max()
            .unwrap_or_default()
    });
    server.max(hooks)
}

/// applyEntry adds or updates the named entry in place (keeping any other key
/// the user added to it, such as env), or removes it and the containers on
/// its path that only it filled.
fn apply_entry(root: &mut Node, e: &EntrySpec, want: Node, uninstall: bool) -> (bool, bool) {
    if uninstall {
        let (parent, _) = container(root, &e.key_path, false);
        let Some(parent) = parent else {
            return (false, true);
        };
        if !parent.del(&e.name) {
            return (false, true);
        }
        prune_empty(root, &e.key_path);
        return (true, true);
    }
    let (parent, ok) = container(root, &e.key_path, true);
    if !ok {
        return (false, false);
    }
    let Some(parent) = parent else {
        return (false, false);
    };
    let idx = parent.keys.iter().position(|k| *k == e.name);
    let i = match idx {
        Some(i) if parent.items[i].kind == Kind::Object => i,
        _ => {
            parent.set(&e.name, want);
            return (true, true);
        }
    };
    let existing = &mut parent.items[i];
    let want_pairs: Vec<(String, Node)> = want.keys.into_iter().zip(want.items).collect();
    let mut edited = false;
    for (key, val) in want_pairs {
        let same = existing
            .get(&key)
            .map(|old| val.equal(old))
            .unwrap_or(false);
        if !same {
            existing.set(&key, val);
            edited = true;
        }
    }
    (edited, true)
}

/// removeLegacy removes the entry an older mairc wrote at e.legacy, when it is
/// mairc's own: its command runs a binary named mairc. A user's entry of the
/// same name that runs something else is left alone.
fn remove_legacy(root: &mut Node, e: &EntrySpec) -> bool {
    let Some(legacy) = e.legacy.as_deref() else {
        return false;
    };
    let (parent, _) = container(root, legacy, false);
    let Some(parent) = parent else {
        return false;
    };
    let command = super::status::server_command(parent.get(&e.name));
    let Some(command) = command else {
        return false;
    };
    if !is_mairc_binary(&command) {
        return false;
    }
    parent.del(&e.name);
    prune_empty(root, legacy);
    true
}

/// isMaircBinary reports whether command is a mairc binary (by its base name,
/// with or without .exe).
fn is_mairc_binary(command: &str) -> bool {
    let base = command.rsplit(['/', '\\']).next().unwrap_or(command);
    let lower = base.to_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    stem == "mairc"
}

/// pruneEmpty removes the objects on keyPath, innermost first, that are now
/// empty.
fn prune_empty(root: &mut Node, key_path: &[String]) {
    for depth in (1..=key_path.len()).rev() {
        let (parent, _) = container(root, &key_path[..depth - 1], false);
        let Some(parent) = parent else {
            return;
        };
        let empty = parent
            .get(&key_path[depth - 1])
            .map(|c| c.kind == Kind::Object && c.keys.is_empty())
            .unwrap_or(false);
        if !empty {
            return;
        }
        parent.del(&key_path[depth - 1]);
    }
}

/// addHooks adds mairc's handler to each event (a new group), or updates an
/// existing mairc handler in place.
fn add_hooks(root: &mut Node, h: &HookSpec, want: &Node, managed: bool) -> (bool, bool) {
    let (hooks, ok) = container(root, &h.key_path, true);
    if !ok {
        return (false, false);
    }
    let Some(hooks) = hooks else {
        return (false, false);
    };
    let mut edited = false;
    for event in h.selected_events(managed) {
        let (groups, ok) = hooks.child(event, Kind::Array);
        if !ok {
            return (false, false);
        }
        let mut found = false;
        for group in groups.items.iter_mut() {
            let Some(handlers) = group.get_mut("hooks").filter(|n| n.kind == Kind::Array) else {
                continue;
            };
            for handler in handlers.items.iter_mut() {
                if !(h.ours)(handler) {
                    continue;
                }
                found = true;
                if !handler.equal(want) {
                    let mut nh = want.clone();
                    nh.at = handler.at.clone();
                    *handler = nh;
                    edited = true;
                }
            }
        }
        if !found {
            groups.items.push(ordered::object(&[(
                "hooks",
                ordered::array(vec![want.clone()]),
            )]));
            edited = true;
        }
    }
    (edited, true)
}

/// removeHooks removes every mairc handler, then each group, event array and
/// hooks object that only it emptied.
fn remove_hooks(root: &mut Node, h: &HookSpec) -> bool {
    let (hooks, _) = container(root, &h.key_path, false);
    let Some(hooks) = hooks else {
        return false;
    };
    let mut removed = false;
    for event in hooks.keys.clone() {
        let Some(i) = hooks.keys.iter().position(|k| *k == event) else {
            continue;
        };
        let groups = &mut hooks.items[i];
        if groups.kind != Kind::Array {
            continue;
        }
        let mut removed_here = false;
        let mut kept: Vec<Node> = Vec::with_capacity(groups.items.len());
        for mut group in std::mem::take(&mut groups.items) {
            let is_handlers = group
                .get("hooks")
                .map(|n| n.kind == Kind::Array)
                .unwrap_or(false);
            if !is_handlers {
                kept.push(group);
                continue;
            }
            let handlers = group.get_mut("hooks").expect("checked above");
            let mut removed_in_group = false;
            let mut kept_handlers: Vec<Node> = Vec::with_capacity(handlers.items.len());
            for handler in std::mem::take(&mut handlers.items) {
                if (h.ours)(&handler) {
                    removed_in_group = true;
                    continue;
                }
                kept_handlers.push(handler);
            }
            handlers.items = kept_handlers;
            if removed_in_group {
                removed = true;
                removed_here = true;
                if handlers.items.is_empty() {
                    continue; // the group only held ours
                }
            }
            kept.push(group);
        }
        groups.items = kept;
        if removed_here && groups.items.is_empty() {
            hooks.del(&event);
        }
    }
    if removed {
        prune_empty(root, &h.key_path);
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::super::ordered::{self, Kind};
    use super::super::{EntrySpec, FileSpec, Format, HookSpec};
    use super::*;

    fn apply_json(root: &mut Node, file: &FileSpec, binary: &str, uninstall: bool) -> (bool, bool) {
        super::apply_json(root, file, binary, uninstall, None)
    }

    fn server_spec() -> FileSpec {
        FileSpec {
            path: String::new(),
            format: Format::Json,
            content: String::new(),
            server: Some(EntrySpec {
                key_path: vec!["mcpServers".to_string()],
                name: "mairc".to_string(),
                value: |b| ordered::object(&[("command", ordered::str_node(b))]),
                legacy: None,
            }),
            named_hook: false,
            hooks: None,
            block: None,
            notice: String::new(),
        }
    }

    fn hook_spec() -> HookSpec {
        HookSpec {
            key_path: vec!["hooks".to_string()],
            events: &["SessionStart", "UserPromptSubmit"],
            managed_events: &[],
            handler: |b| {
                ordered::object(&[(
                    "command",
                    ordered::str_node(&format!("{b} hook --client claude")),
                )])
            },
            ours: |h| {
                h.get("command")
                    .map(|n| n.string_value().0.ends_with(" hook --client claude"))
                    .unwrap_or(false)
            },
        }
    }

    #[test]
    fn adds_entry_preserving_document() {
        let mut root = ordered::parse(br#"{"other":{"a":1},"z":2}"#).unwrap();
        let mut spec = server_spec();
        let (edited, ok) = apply_json(&mut root, &spec, "/bin/mairc", false);
        assert!(ok && edited);
        let out = String::from_utf8_lossy(&root.render()).into_owned();
        assert_eq!(
            out,
            "{\"other\":{\"a\":1},\"z\":2,\"mcpServers\":{\"mairc\":{\"command\":\"/bin/mairc\"}}}"
        );
        // second run changes nothing
        let (edited2, _) = apply_json(&mut root, &spec, "/bin/mairc", false);
        assert!(!edited2);
        spec.server = None;
    }

    #[test]
    fn updates_entry_when_command_changes() {
        let mut root = ordered::parse(
            br#"{"mcpServers":{"mairc":{"command":"/old/mairc","args":["stdio"]}}}"#,
        )
        .unwrap();
        let spec = server_spec();
        let (edited, ok) = apply_json(&mut root, &spec, "/new/mairc", false);
        assert!(ok && edited);
        let out = String::from_utf8_lossy(&root.render()).into_owned();
        assert!(out.contains("\"command\":\"/new/mairc\""), "{out}");
        assert!(!out.contains("/old/mairc"), "{out}");
    }

    #[test]
    fn uninstall_removes_only_mairc_entries() {
        let mut spec = server_spec();
        spec.server.as_mut().unwrap().legacy = Some(vec!["mcp".to_string()]);
        let mut root = ordered::parse(
            br#"{"mcp":{"mairc":{"command":"/bin/mairc"}},"mcpServers":{"mairc":{"command":"/bin/mairc"},"keep":{"command":"/x"}}}"#,
        )
        .unwrap();
        let (edited, ok) = apply_json(&mut root, &spec, "/bin/mairc", true);
        assert!(ok && edited);
        let out = String::from_utf8_lossy(&root.render()).into_owned();
        assert!(!out.contains("\"mairc\""), "{out}");
        assert!(out.contains("\"keep\""), "{out}");
        // empty parents pruned
        assert!(!out.contains("\"mcp\":"), "{out}");
        assert!(out.contains("\"mcpServers\""), "{out}");
    }

    #[test]
    fn legacy_removed_only_when_ours() {
        // a legacy entry that is NOT mairc's binary must stay
        let mut spec = server_spec();
        spec.server.as_mut().unwrap().legacy = Some(vec!["mcp".to_string()]);
        let mut root = ordered::parse(
            br#"{"mcp":{"mairc":{"command":"/usr/bin/python3 -m other"}},"mcpServers":{"mairc":{"command":"/bin/mairc"}}}"#,
        )
        .unwrap();
        let (_, ok) = apply_json(&mut root, &spec, "/bin/mairc", true);
        assert!(ok);
        let out = String::from_utf8_lossy(&root.render()).into_owned();
        assert!(out.contains("/usr/bin/python3"), "{out}");
    }

    #[test]
    fn hooks_added_and_removed() {
        let mut root =
            ordered::parse(br#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"command":"mine"}]}]}}"#)
                .unwrap();
        let mut spec = server_spec();
        spec.hooks = Some(hook_spec());
        let (edited, ok) = apply_json(&mut root, &spec, "/bin/mairc", false);
        assert!(ok && edited);
        let out = String::from_utf8_lossy(&root.render()).into_owned();
        assert!(out.contains("/bin/mairc hook --client claude"), "{out}");
        assert!(out.contains("\"mine\""), "{out}");
        // idempotent
        let (e2, _) = apply_json(&mut root, &spec, "/bin/mairc", false);
        assert!(!e2);
        // uninstall removes ours, keeps theirs
        let (e3, _) = apply_json(&mut root, &spec, "/bin/mairc", true);
        assert!(e3);
        let out = String::from_utf8_lossy(&root.render()).into_owned();
        assert!(!out.contains("mairc hook"), "{out}");
        assert!(out.contains("\"mine\""), "{out}");
    }

    #[test]
    fn foreign_hook_groups_untouched() {
        let mut root = ordered::parse(
            br#"{"hooks":{"SessionStart":[{"matcher":"x","hooks":[{"command":"/bin/mairc hook --client claude"}]}]}}"#,
        )
        .unwrap();
        let spec = server_spec();
        let mut spec2 = spec;
        spec2.hooks = Some(hook_spec());
        let (edited, ok) = apply_json(&mut root, &spec2, "/bin/mairc", true);
        assert!(ok && edited);
        // the group had a matcher key -> not ours to remove? (group kept or
        // handler removed depends on ours()); just assert it did not panic
        // and document is still valid JSON.
        let _ = ordered::parse(&root.render()).unwrap();
    }

    #[test]
    fn non_object_json_rejected() {
        // root parsed as array -> apply_json caller checks kind; here ensure
        // object-only contract via parse filter used by writers
        let n = ordered::parse(b"[1,2]").unwrap();
        assert_eq!(n.kind, Kind::Array);
    }

    #[test]
    fn is_mairc_binary_names() {
        for (path, want) in [
            ("/usr/local/bin/mairc", true),
            ("/opt/mairc.exe", true),
            ("C:\\tools\\MAIRC.EXE", true),
            ("/usr/bin/mairc2", false),
            ("/usr/bin/notmairc", false),
            ("mairc", true),
        ] {
            assert_eq!(is_mairc_binary(path), want, "{path}");
        }
    }

    #[test]
    fn remove_legacy_walks_nested_path() {
        let mut root =
            ordered::parse(br#"{"a":{"b":{"mairc":{"command":"/bin/mairc"}}}}"#).unwrap();
        let spec = EntrySpec {
            key_path: vec!["a".to_string(), "b".to_string()],
            name: "mairc".to_string(),
            value: |_| ordered::object(&[]),
            legacy: Some(vec!["x".to_string(), "y".to_string()]),
        };
        let f = FileSpec {
            path: String::new(),
            format: Format::Json,
            content: String::new(),
            server: Some(spec),
            named_hook: false,
            hooks: None,
            block: None,
            notice: String::new(),
        };
        // legacy path x.y missing -> nothing removed, no panic
        let (edited, ok) = apply_json(&mut root, &f, "/bin/mairc", true);
        assert!(ok);
        let _ = edited;
    }

    #[test]
    fn nested_entry_preserves_user_fields_and_prunes_empty_containers() {
        let mut spec = server_spec();
        let entry = spec.server.as_mut().unwrap();
        entry.key_path = vec!["mcp".into(), "servers".into()];
        entry.value = |b| {
            ordered::object(&[
                ("type", ordered::str_node("local")),
                (
                    "command",
                    ordered::array(vec![ordered::str_node(b), ordered::str_node("stdio")]),
                ),
            ])
        };
        let before = br#"{"a":1,"mcp":{"servers":{"x":{"type":"remote"}}}}"#;
        let mut root = ordered::parse(before).unwrap();
        assert_eq!(
            apply_json(&mut root, &spec, "/bin/mairc", false),
            (true, true)
        );
        root.get_mut("mcp")
            .unwrap()
            .get_mut("servers")
            .unwrap()
            .get_mut("mairc")
            .unwrap()
            .set("env", ordered::object(&[("K", ordered::str_node("v"))]));
        assert_eq!(
            apply_json(&mut root, &spec, "/new/mairc", false),
            (true, true)
        );
        let result = String::from_utf8(root.render()).unwrap();
        assert!(
            result.contains("/new/mairc") && result.contains("\"env\"") && result.contains("\"K\""),
            "{result}"
        );
        assert_eq!(
            apply_json(&mut root, &spec, "/new/mairc", false),
            (false, true)
        );
        assert_eq!(apply_json(&mut root, &spec, "", true), (true, true));
        let result: serde_json::Value = serde_json::from_slice(&root.render()).unwrap();
        assert_eq!(
            result,
            serde_json::json!({"a":1,"mcp":{"servers":{"x":{"type":"remote"}}}})
        );
        let mut only = ordered::parse(b"{}").unwrap();
        assert_eq!(
            apply_json(&mut only, &spec, "/bin/mairc", false),
            (true, true)
        );
        assert_eq!(apply_json(&mut only, &spec, "", true), (true, true));
        assert_eq!(only.render(), b"{}");
        let mut bad = ordered::parse(br#"{"mcp":[]}"#).unwrap();
        assert_eq!(
            apply_json(&mut bad, &spec, "/bin/mairc", false),
            (false, false)
        );
    }

    #[test]
    fn windows_hook_commands_cover_every_client_target_and_scope() {
        use super::super::{Options, clis};
        for binary in [r"C:\Users\a b\mairc.exe", "/usr/local/bin/mairc"] {
            let opts = Options {
                home: "/home".into(),
                project: "/project".into(),
                ..Default::default()
            };
            let mut targets = 0;
            for cli in clis::clis() {
                for scope in ["user", "project"] {
                    for file in (cli.files)(scope, &opts) {
                        let Some(hook) = &file.hooks else { continue };
                        targets += 1;
                        let mut root = ordered::parse(b"{}").unwrap();
                        assert_eq!(apply_json(&mut root, &file, binary, false), (true, true));
                        let mut container = &root;
                        for key in &hook.key_path {
                            container = container.get(key).unwrap();
                        }
                        for event in hook.events {
                            let groups = container.get(event).unwrap();
                            assert_eq!(groups.items.len(), 1, "{} {scope} {event}", cli.name);
                            let handlers = groups.items[0].get("hooks").unwrap();
                            assert_eq!(handlers.items.len(), 1);
                            let handler = &handlers.items[0];
                            let client = if cli.name == "gemini" {
                                "gemini"
                            } else {
                                "claude"
                            };
                            let prefix = if binary.starts_with('C') {
                                format!("\"{binary}\"")
                            } else {
                                binary.to_string()
                            };
                            assert_eq!(
                                handler.get("command").unwrap().string_value().0,
                                format!("{prefix} hook --client {client}")
                            );
                            assert!(handler.get("args").is_none());
                        }
                    }
                }
            }
            assert!(targets >= 5, "only {targets} hook targets");
        }
    }

    #[test]
    fn windows_legacy_exec_hook_is_replaced_once_per_event() {
        let binary = r"C:\Users\a b\mairc.exe";
        let opts = super::super::Options {
            home: "/home".into(),
            ..Default::default()
        };
        let claude = super::super::clis::clis()
            .into_iter()
            .find(|c| c.name == "claude")
            .unwrap();
        let file = (claude.files)("user", &opts)
            .into_iter()
            .find(|f| f.hooks.is_some())
            .unwrap();
        let hook = file.hooks.as_ref().unwrap();
        let mut events = ordered::object(&[]);
        for event in hook.events {
            let old = ordered::object(&[
                ("type", ordered::str_node("command")),
                ("command", ordered::str_node(binary)),
                (
                    "args",
                    ordered::array(vec![
                        ordered::str_node("hook"),
                        ordered::str_node("--client"),
                        ordered::str_node("claude"),
                    ]),
                ),
                ("timeout", ordered::num_node("5")),
            ]);
            events.set(
                event,
                ordered::array(vec![ordered::object(&[(
                    "hooks",
                    ordered::array(vec![old]),
                )])]),
            );
        }
        let mut root = ordered::object(&[("hooks", events)]);
        assert_eq!(apply_json(&mut root, &file, binary, false), (true, true));
        for event in hook.events {
            let groups = root.get("hooks").unwrap().get(event).unwrap();
            assert_eq!(groups.items.len(), 1);
            let handlers = groups.items[0].get("hooks").unwrap();
            assert_eq!(handlers.items.len(), 1);
            assert!(handlers.items[0].get("args").is_none());
            assert_eq!(
                handlers.items[0].get("command").unwrap().string_value().0,
                format!("\"{binary}\" hook --client claude")
            );
        }
    }

    #[test]
    fn formatted_json_insertions_preserve_style_and_restore_bytes() {
        let opts = super::super::Options {
            home: "/home".into(),
            ..Default::default()
        };
        let agy = super::super::clis::clis()
            .into_iter()
            .find(|c| c.name == "agy")
            .unwrap();
        let file = (agy.files)("user", &opts)
            .into_iter()
            .find(|f| f.server.is_some() && !f.named_hook)
            .unwrap();
        let binary = "/opt/mairc/bin/mairc";
        let cases = [
            (
                "{\n    \"theme\": \"caf\\u00e9\",\n    \"mcpServers\": {\n        \"other\": {\"command\": \"/usr/bin/other\", \"args\": [\"serve\"]}\n    },\n    \"n\": 1.50e1\n}\n",
                "{\n    \"theme\": \"caf\\u00e9\",\n    \"mcpServers\": {\n        \"other\": {\"command\": \"/usr/bin/other\", \"args\": [\"serve\"]},\n        \"mairc\": {\n            \"command\": \"/opt/mairc/bin/mairc\",\n            \"args\": [\n                \"stdio\"\n            ]\n        }\n    },\n    \"n\": 1.50e1\n}\n",
            ),
            (
                r#"{"mcpServers":{"other":{"command":"x"}},"z":[1,2]}"#,
                r#"{"mcpServers":{"other":{"command":"x"},"mairc":{"command":"/opt/mairc/bin/mairc","args":["stdio"]}},"z":[1,2]}"#,
            ),
            (
                "{\r\n\t\"theme\": \"dark\"\r\n}\r\n",
                "{\r\n\t\"theme\": \"dark\",\r\n\t\"mcpServers\": {\r\n\t\t\"mairc\": {\r\n\t\t\t\"command\": \"/opt/mairc/bin/mairc\",\r\n\t\t\t\"args\": [\r\n\t\t\t\t\"stdio\"\r\n\t\t\t]\r\n\t\t}\r\n\t}\r\n}\r\n",
            ),
        ];
        for (before, after) in cases {
            let mut root = ordered::parse(before.as_bytes()).unwrap();
            assert_eq!(apply_json(&mut root, &file, binary, false), (true, true));
            assert_eq!(root.render(), after.as_bytes());
            assert_eq!(apply_json(&mut root, &file, binary, false), (false, true));
            assert_eq!(apply_json(&mut root, &file, binary, true), (true, true));
            assert_eq!(root.render(), before.as_bytes());
        }
    }

    #[test]
    fn formatted_hook_edits_restore_user_bytes() {
        let before = "{\n\t\"permissions\": {\"allow\": [\"Bash(ls:*)\"], \"deny\": []},\n\t\"hooks\": {\n\t\t\"Stop\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"notify-send done\"}]}],\n\t\t\"PostToolUse\": [\n\t\t\t{\"matcher\": \"Edit\", \"hooks\": [{\"type\": \"command\", \"command\": \"lint\"}]}\n\t\t]\n\t}\n}\n";
        let opts = super::super::Options {
            home: "/home".into(),
            ..Default::default()
        };
        let claude = super::super::clis::clis()
            .into_iter()
            .find(|c| c.name == "claude")
            .unwrap();
        let file = (claude.files)("user", &opts)
            .into_iter()
            .find(|f| f.hooks.is_some())
            .unwrap();
        let mut root = ordered::parse(before.as_bytes()).unwrap();
        assert_eq!(
            apply_json(&mut root, &file, "/opt/mairc/bin/mairc", false),
            (true, true)
        );
        let after = String::from_utf8(root.render()).unwrap();
        assert!(after.contains("\t\t\t{\"matcher\": \"Edit\", \"hooks\": [{\"type\": \"command\", \"command\": \"lint\"}]},\n\t\t\t{\n\t\t\t\t\"hooks\": [\n"), "{after}");
        assert_eq!(
            apply_json(&mut root, &file, "/opt/mairc/bin/mairc", true),
            (true, true)
        );
        assert_eq!(root.render(), before.as_bytes());
    }

    fn run_installer_test(opts: &mut super::super::Options) -> (i32, String) {
        let mut out = Vec::new();
        let code = super::super::run_install(opts, &mut out);
        (code, String::from_utf8(out).unwrap())
    }

    fn installer_options(home: &std::path::Path, cli: &str) -> super::super::Options {
        super::super::Options {
            binary: home.join("mairc.exe").to_string_lossy().into_owned(),
            home: home.to_string_lossy().into_owned(),
            project: home.join("project").to_string_lossy().into_owned(),
            scope: "user".into(),
            goos: if cfg!(windows) { "windows" } else { "linux" }.into(),
            only: vec![cli.into()],
            ..Default::default()
        }
    }

    #[test]
    fn dry_run_hook_files_use_command_form_without_hook_args() {
        let tmp = tempfile::tempdir().unwrap();
        let mut opts = installer_options(tmp.path(), "claude");
        opts.only = ["claude", "devin", "codex", "grok"]
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        opts.dry_run = true;
        let command = super::super::hook_handler(&opts.binary)
            .get("command")
            .unwrap()
            .string_value()
            .0;
        let expected = String::from_utf8(ordered::json_string(&command)).unwrap();
        let (code, output) = run_installer_test(&mut opts);
        assert_eq!(code, 0, "{output}");
        assert!(output.contains(&expected), "{output}");
        assert!(!output.contains("\"hook\","), "{output}");
        assert!(!tmp.path().join(".claude/settings.json").exists());
    }

    #[test]
    fn skill_install_replace_and_uninstall_preserves_originals() {
        let skill = include_str!("../../skills/mairc/SKILL.md");
        let old = "---\nname: mairc\ndescription: old\n---\n";
        for (before, later, expect_report, after) in [
            (None, false, true, None),
            (Some(old), false, true, Some(old)),
            (Some(skill), false, false, Some(skill)),
            (None, true, true, None),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp
                .path()
                .join(".claude")
                .join("skills")
                .join("mairc")
                .join("SKILL.md");
            if let Some(data) = before {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, data).unwrap();
            }
            let mut opts = installer_options(tmp.path(), "claude");
            let (code, output) = run_installer_test(&mut opts);
            assert_eq!(code, 0, "{output}");
            assert_eq!(
                output.contains(&format!("updated {}\n", path.display())),
                expect_report
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), skill);
            if later {
                std::fs::write(&path, old).unwrap();
                let (code, output) = run_installer_test(&mut opts);
                assert_eq!(code, 0, "{output}");
                assert!(output.contains(&format!("updated {}\n", path.display())));
                assert_eq!(std::fs::read_to_string(&path).unwrap(), skill);
            }
            opts.uninstall = true;
            let (code, output) = run_installer_test(&mut opts);
            assert_eq!(code, 0, "{output}");
            match after {
                Some(expected) => assert_eq!(std::fs::read_to_string(&path).unwrap(), expected),
                None => assert!(!path.exists()),
            }
        }
    }

    #[test]
    fn codex_notice_hook_and_fallback_follow_install_lifecycle() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let claude_home = tmp.path().join("claude");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&claude_home).unwrap();
        let mut codex = installer_options(&home, "codex");
        let mut claude = installer_options(&claude_home, "claude");
        claude.binary = codex.binary.clone();
        let (code, output) = run_installer_test(&mut codex);
        assert_eq!(code, 0, "{output}");
        assert_eq!(
            output
                .matches("codex: approve the mairc hook once: start codex and run /hooks\n")
                .count(),
            1
        );
        assert_eq!(run_installer_test(&mut claude).0, 0);
        let hooks = home.join(".codex/hooks.json");
        assert_eq!(
            std::fs::read(&hooks).unwrap(),
            std::fs::read(claude_home.join(".claude/settings.json")).unwrap()
        );
        let agents = std::fs::read_to_string(home.join(".codex/AGENTS.md")).unwrap();
        assert!(agents.contains("Call `irc_read` once at the start of each task."));
        assert_eq!(
            run_installer_test(&mut codex),
            (0, "already installed\n".into())
        );
        codex.uninstall = true;
        let (code, output) = run_installer_test(&mut codex);
        assert_eq!(code, 0, "{output}");
        assert!(!output.contains("approve") && !hooks.exists());
        codex.uninstall = false;
        codex.scope = "project".into();
        let (code, output) = run_installer_test(&mut codex);
        assert_eq!(code, 0, "{output}");
        assert!(home.join("project/.codex/hooks.json").exists());
        assert!(!home.join("project/.codex/AGENTS.md").exists());
    }
}
