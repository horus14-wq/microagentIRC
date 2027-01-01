//! Inspect client installations without writing files or changing registered commands.

use super::block::{marker_prefix, toml_unquote};
use super::clis::{CliSpec, clis, detect};
use super::ordered::{self, Kind, Node};
use super::{HookSpec, Options};

/// Status is one supported CLI as `mairc doctor` finds it (Go's install.Status).
#[derive(Clone, Debug, Default)]
pub(crate) struct Status {
    /// The CLI's name in the table (`clis.rs`).
    pub name: String,
    /// Its binary is on PATH, or its configuration directory exists under home.
    pub detected: bool,
    /// Its binary on PATH ("" when only a configuration directory was found).
    /// Read by the doctor smoke tests; the checks themselves use mcp_command.
    #[allow(dead_code)]
    pub binary: String,

    // MCP: the file that should carry mairc's server entry for this scope.
    /// "" when the CLI has no MCP file for this scope.
    pub mcp_path: String,
    /// mairc's entry is in it.
    pub mcp_present: bool,
    /// The command the entry runs ("" when absent): what the CLI will execute.
    pub mcp_command: String,
    // Hook: the file that should carry mairc's hook, for the CLIs whose hook
    // output reaches the model.
    pub hook_path: String,
    pub hook_present: bool,
    /// The command the hook runs, as recorded ("" when absent).
    pub hook_command: String,
    /// A step only the user can take before the CLI runs the hook (e.g.
    /// approving it in the CLI); mairc cannot check it from outside. "" when
    /// there is none.
    pub hook_notice: String,
    // Fallback: the instruction file that carries the "read chat yourself"
    // note for a CLI with no hook.
    pub fallback_path: String,
    pub fallback_present: bool,
    /// How mairc's daemon delivers chat to this CLI when it has no hook (Prime
    /// Agent); "" for none.
    pub bridge: String,

    /// The first file that could not be read or parsed, and why.
    pub problem: String,
}

impl Status {
    /// configured reports whether mairc wrote anything for this CLI.
    pub(crate) fn configured(&self) -> bool {
        self.mcp_present || self.hook_present || self.fallback_present
    }
}

/// Statuses reports each supported CLI for a scope, in the table's order:
/// with o.Only set, exactly the named ones; otherwise every CLI that is
/// detected or already configured.
pub(crate) fn statuses(o: &Options) -> Vec<Status> {
    let scope = if o.scope.is_empty() {
        "user"
    } else {
        o.scope.as_str()
    };
    let mut out = Vec::new();
    for c in clis() {
        if !o.only.is_empty() && !contains_name(&o.only, c.name) {
            continue;
        }
        let s = status_of(&c, scope, o);
        if o.only.is_empty() && !s.detected && !s.configured() {
            continue;
        }
        out.push(s);
    }
    out
}

/// statusOf reads one CLI's files.
fn status_of(c: &CliSpec, scope: &str, o: &Options) -> Status {
    let mut s = Status {
        name: c.name.to_string(),
        detected: detect(c, o),
        binary: binary_on_path(o.look_path.as_deref(), c.binaries),
        bridge: c.bridge.to_string(),
        ..Default::default()
    };
    for f in (c.files)(scope, o) {
        let raw = match std::fs::read(&f.path) {
            Ok(r) => r,
            // A missing file still names its path and notice below; only a
            // real read error is a problem (Go: ErrNotExist falls through).
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                if s.problem.is_empty() {
                    s.problem = format!("{}: {}", f.path, e);
                }
                continue;
            }
        };
        if let Some(e) = f.server.as_ref()
            && f.named_hook
        {
            if s.hook_path.is_empty() {
                s.hook_path = f.path.clone();
                s.hook_notice = f.notice.clone();
            }
            if raw.is_empty() {
                continue;
            }
            let Some(root) = ordered::parse(&raw) else {
                if s.problem.is_empty() {
                    s.problem = format!("{}: not a JSON object", f.path);
                }
                continue;
            };
            if root.kind != Kind::Object {
                if s.problem.is_empty() {
                    s.problem = format!("{}: not a JSON object", f.path);
                }
                continue;
            }
            let entry = walk_keys(&root, &e.key_path).and_then(|n| n.get(&e.name));
            if let Some(command) = agy_hook_command(entry) {
                s.hook_present = true;
                s.hook_command = command;
            }
            continue;
        }
        if let Some(e) = f.server.as_ref() {
            if s.mcp_path.is_empty() {
                s.mcp_path = f.path.clone();
            }
            if f.hooks.is_some() && s.hook_path.is_empty() {
                s.hook_path = f.path.clone();
                s.hook_notice = f.notice.clone();
            }
            if raw.is_empty() {
                continue;
            }
            let parsed = ordered::parse(&raw).filter(|r| r.kind == Kind::Object);
            let Some(root) = parsed else {
                if s.problem.is_empty() {
                    s.problem = format!("{}: not a JSON object", f.path);
                }
                continue;
            };
            let entry = walk_keys(&root, &e.key_path).and_then(|n| n.get(&e.name));
            if let Some(command) = server_command(entry) {
                s.mcp_present = true;
                s.mcp_command = command;
            }
            if let Some(h) = &f.hooks
                && let Some(command) = hook_command_in(&root, h)
            {
                s.hook_present = true;
                s.hook_command = command;
            }
            continue;
        }
        if let Some(h) = &f.hooks {
            if s.hook_path.is_empty() {
                s.hook_path = f.path.clone();
                s.hook_notice = f.notice.clone();
            }
            if raw.is_empty() {
                continue;
            }
            let parsed = ordered::parse(&raw).filter(|r| r.kind == Kind::Object);
            let Some(root) = parsed else {
                if s.problem.is_empty() {
                    s.problem = format!("{}: not a JSON object", f.path);
                }
                continue;
            };
            if let Some(command) = hook_command_in(&root, h) {
                s.hook_present = true;
                s.hook_command = command;
            }
            continue;
        }
        if let Some(b) = &f.block {
            if b.plugin {
                // A plugin file is the CLI's hook: it runs `mairc hook`
                // itself, so there is no command to run from outside.
                if s.hook_path.is_empty() {
                    s.hook_path = f.path.clone();
                }
                if block_in(&raw, b).0 {
                    s.hook_present = true;
                }
                continue;
            }
            let instruction = b.begin.starts_with("<!--"); // the markdown marker; TOML uses "# ..."
            if instruction {
                if s.fallback_path.is_empty() {
                    s.fallback_path = f.path.clone();
                }
            } else if s.mcp_path.is_empty() {
                s.mcp_path = f.path.clone();
            }
            let (present, command) = block_in(&raw, b);
            if instruction && present {
                s.fallback_present = true;
            } else if !instruction && present {
                s.mcp_present = true;
                if s.mcp_command.is_empty() {
                    s.mcp_command = command;
                }
            }
        }
    }
    s
}

/// walkKeys follows a key path through objects; a missing step means every
/// lookup below it is absent (Go returns a throwaway empty object; the only
/// reads are `get`s, which yield None either way).
fn walk_keys<'a>(root: &'a Node, path: &[String]) -> Option<&'a Node> {
    let mut cur = root;
    for key in path {
        match cur.get(key) {
            Some(next) if next.kind == Kind::Object => cur = next,
            _ => return None,
        }
    }
    Some(cur)
}

/// serverCommand returns the command an MCP entry runs: the "command" value,
/// or the first of "args" when the entry is an OpenCode-style
/// {"type":"local","command":[...]} array.
pub(crate) fn server_command(entry: Option<&Node>) -> Option<String> {
    let entry = entry?;
    if entry.kind != Kind::Object {
        return None;
    }
    let command = entry.get("command")?;
    let (s, ok) = command.string_value();
    if ok {
        return Some(s);
    }
    if command.kind == Kind::Array && !command.items.is_empty() {
        let (first, ok) = command.items[0].string_value();
        if ok {
            return Some(first);
        }
    }
    None
}

/// Select Antigravity's delivery hook for the doctor's idle-output check.
/// SessionStart intentionally prints a join hint on a fresh seat. The installer
/// writes it first, but the order of event keys has no bearing on delivery.
fn agy_hook_command(entry: Option<&Node>) -> Option<String> {
    let entry = entry?;
    if entry.get("enabled").is_some_and(|n| n.raw != b"true") {
        return None;
    }
    let handlers = entry.get("PreInvocation")?;
    if handlers.kind != Kind::Array {
        return None;
    }
    handlers.items.iter().find_map(|handler| {
        if handler.get("type")?.string_value().0 != "command" {
            return None;
        }
        let (command, ok) = handler.get("command")?.string_value();
        (ok && !command.trim().is_empty()).then_some(command)
    })
}

/// hookCommandIn returns the command of the first handler under any of the
/// spec's events that mairc owns.
fn hook_command_in(root: &Node, spec: &HookSpec) -> Option<String> {
    let hooks = walk_keys(root, &spec.key_path)?;
    for event in spec.selected_events(true) {
        let Some(groups) = hooks.get(event) else {
            continue;
        };
        if groups.kind != Kind::Array {
            continue;
        }
        for group in &groups.items {
            let Some(handlers) = group.get("hooks") else {
                continue;
            };
            if handlers.kind != Kind::Array {
                continue;
            }
            for handler in &handlers.items {
                if (spec.ours)(handler) {
                    return Some(recorded_command(handler));
                }
            }
        }
    }
    None
}

/// recordedCommand spells a hook handler back into the command line it runs:
/// the exec form's command plus args, or the shell form's command as written.
fn recorded_command(handler: &Node) -> String {
    let (command, _) = handler
        .get("command")
        .map(|n| n.string_value())
        .unwrap_or_default();
    if let Some(args) = handler.get("args")
        && args.kind == Kind::Array
    {
        let mut parts = vec![command];
        for arg in &args.items {
            let (s, ok) = arg.string_value();
            if ok {
                parts.push(s);
            }
        }
        return parts.join(" ");
    }
    command
}

/// blockIn reports whether the file holds the spec's block, and for a TOML
/// server block the command it runs.
fn block_in(raw: &[u8], spec: &super::BlockSpec) -> (bool, String) {
    if raw.is_empty() {
        return (false, String::new());
    }
    let text = String::from_utf8_lossy(raw);
    let lines: Vec<&str> = text.split('\n').collect();
    let begin = marker_prefix(&spec.begin);
    let mut inside = false;
    for line in lines {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.starts_with(spec.end.as_str()) {
            inside = false;
        } else if inside {
            if let Some(value) = trimmed.trim().strip_prefix("command = ") {
                // The installer escapes the path (tomlString): a Windows
                // path's backslashes are doubled in the file.
                let command = toml_unquote(value).unwrap_or_default();
                return (true, command);
            }
        } else if trimmed.starts_with(begin) {
            inside = true;
        }
    }
    (text.contains(spec.end.as_str()), String::new())
}

/// binaryOnPath returns the path of the first of names found on PATH.
pub(crate) fn binary_on_path<F>(look: Option<&F>, names: &[&str]) -> String
where
    F: Fn(&str) -> Result<String, String> + ?Sized,
{
    let Some(look) = look else {
        return String::new();
    };
    for name in names {
        if let Ok(path) = look(name) {
            return path;
        }
    }
    String::new()
}

/// containsName is slices.Contains for the --only list.
fn contains_name(names: &[String], name: &str) -> bool {
    names.iter().any(|n| n == name)
}

#[cfg(test)]
mod tests {
    use super::super::Options;
    use super::*;
    use std::sync::Arc;

    fn opts(home: &std::path::Path) -> Options {
        Options {
            home: home.to_string_lossy().into_owned(),
            project: "/proj".to_string(),
            look_path: Some(Arc::new(|_| Err("nf".to_string()))),
            ..Default::default()
        }
    }

    #[test]
    fn statuses_reports_written_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(
            home.join(".claude.json"),
            r#"{"mcpServers":{"mairc":{"command":"/bin/mairc","args":["stdio"]}},"other":1}"#,
        )
        .unwrap();
        std::fs::write(
            home.join(".claude/settings.json"),
            r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"/bin/mairc hook --client claude","timeout":5}]}]}}"#,
        )
        .unwrap();
        let mut o = opts(home);
        o.only = vec!["claude".to_string()];
        let ss = statuses(&o);
        assert_eq!(ss.len(), 1);
        let s = &ss[0];
        assert_eq!(s.name, "claude");
        assert!(s.detected); // .claude dir exists
        assert!(s.mcp_present);
        assert_eq!(s.mcp_command, "/bin/mairc");
        assert!(s.hook_present);
        assert_eq!(s.hook_command, "/bin/mairc hook --client claude");
        assert!(s.configured());
    }

    #[test]
    fn antigravity_idle_probe_uses_pre_invocation_in_either_order() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(".gemini/config");
        std::fs::create_dir_all(&dir).unwrap();
        let mut opts = opts(tmp.path());
        opts.only = vec!["agy".into()];
        let installed = crate::install::agy_hooks("/bin/mairc");
        let mut reversed = installed.clone();
        reversed.keys.reverse();
        reversed.items.reverse();
        for entry in [installed, reversed] {
            let hooks = ordered::object(&[("mairc", entry)]);
            std::fs::write(dir.join("hooks.json"), hooks.bytes()).unwrap();
            let status = &statuses(&opts)[0];
            assert!(status.hook_present);
            assert_eq!(
                status.hook_command,
                "/bin/mairc hook --client agy --event PreInvocation"
            );
        }
    }

    #[test]
    fn antigravity_idle_probe_needs_an_enabled_delivery_command() {
        for entry in [
            r#"{"SessionStart":[{"type":"command","command":"start"}]}"#,
            r#"{"enabled":false,"PreInvocation":[{"type":"command","command":"disabled"}]}"#,
            r#"{"PreInvocation":{"type":"command","command":"wrong shape"}}"#,
            r#"{"PreInvocation":[null,{"type":"other","command":"skip"}]}"#,
            r#"{"PreInvocation":[{"type":"command","command":" "},{"type":"command","command":42}]}"#,
        ] {
            let node = ordered::parse(entry.as_bytes()).unwrap();
            assert_eq!(agy_hook_command(Some(&node)), None, "{entry}");
        }
    }

    #[test]
    fn statuses_skips_unconfigured_undetected() {
        let tmp = tempfile::tempdir().unwrap();
        let mut o = opts(tmp.path());
        o.only = vec!["claude".to_string(), "codex".to_string()];
        let ss = statuses(&o);
        assert_eq!(ss.len(), 2);
        assert!(!ss[0].configured());
        assert!(!ss[0].mcp_present);
    }

    #[test]
    fn statuses_flags_bad_json() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        std::fs::write(home.join(".claude.json"), "{not json").unwrap();
        let mut o = opts(home);
        o.only = vec!["claude".to_string()];
        let ss = statuses(&o);
        assert_eq!(ss.len(), 1);
        assert!(
            ss[0].problem.contains(".claude.json"),
            "{:?}",
            ss[0].problem
        );
    }

    #[test]
    fn statuses_block_format_detects_toml_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(
            home.join(".codex/config.toml"),
            "# mairc: begin (managed by `mairc install`; edits inside are replaced)\n[mcp_servers.mairc]\ncommand = \"/bin/mairc\"\nargs = [\"stdio\"]\n# mairc: end\n",
        )
        .unwrap();
        let mut o = opts(home);
        o.only = vec!["codex".to_string()];
        let ss = statuses(&o);
        let codex = ss.iter().find(|s| s.name == "codex").unwrap();
        assert!(codex.mcp_present, "{:?}", codex.problem);
        assert_eq!(codex.mcp_command, "/bin/mairc");
    }

    #[test]
    fn statuses_detected_by_binary_on_path() {
        let tmp = tempfile::tempdir().unwrap();
        let mut o = opts(tmp.path());
        o.look_path = Some(Arc::new(|name| {
            if name == "grok" {
                Ok("/usr/bin/grok".to_string())
            } else {
                Err("nf".to_string())
            }
        }));
        o.only = vec!["grok".to_string()];
        let ss = statuses(&o);
        assert_eq!(ss.len(), 1);
        assert!(ss[0].detected);
        assert_eq!(ss[0].binary, "/usr/bin/grok");
    }

    #[test]
    fn status_configured_covers_hook_only() {
        let s = Status {
            hook_present: true,
            ..Default::default()
        };
        assert!(s.configured());
        assert!(!s.mcp_present);
    }
}

#[cfg(test)]
mod go_vectors {
    //! Check installation status from synthetic configuration files.
    use super::super::block::{toml_string, toml_unquote};
    use super::super::ordered;
    use super::super::{Options, check_names};
    use super::*;
    use std::path::Path;
    use std::sync::Arc;

    fn write_file(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn opts(home: &Path, project: &Path) -> Options {
        Options {
            home: home.to_string_lossy().into_owned(),
            project: project.to_string_lossy().into_owned(),
            scope: "user".to_string(),
            look_path: Some(Arc::new(|_| Err("nf".to_string()))),
            ..Default::default()
        }
    }

    /// statusFor: the status of one CLI by name, without --only (detected or
    /// configured CLIs only, like Go's Statuses).
    fn status_for(o: &Options, name: &str) -> Status {
        statuses(o)
            .into_iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("no status for {name}"))
    }

    /// TestStatusesReportsWhatInstallWrote.
    #[test]
    fn statuses_reports_what_install_wrote() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let bin = home.join("bin/mairc");
        write_file(&bin, "#!/bin/sh\n");
        let bin_json = String::from_utf8(ordered::json_string(&bin.to_string_lossy())).unwrap();
        write_file(
            &home.join(".claude.json"),
            &format!(
                "{{\"mcpServers\":{{\"mairc\":{{\"command\":{bin_json},\"args\":[\"stdio\"]}}}}}}"
            ),
        );
        let hook_json = String::from_utf8(ordered::json_string(&format!(
            "{} hook --client claude",
            bin.display()
        )))
        .unwrap();
        write_file(
            &home.join(".claude/settings.json"),
            &format!(
                "{{\"hooks\":{{\"SessionStart\":[{{\"hooks\":[{{\"type\":\"command\",\"command\":{hook_json},\"timeout\":5}}]}}]}}}}"
            ),
        );
        let o = opts(&home, &project);
        let claude = status_for(&o, "claude");
        assert!(claude.mcp_present, "{claude:?}");
        assert_eq!(claude.mcp_command, bin.to_string_lossy());
        assert!(claude.hook_present, "{claude:?}");
        assert_eq!(
            claude.hook_command,
            format!("{} hook --client claude", bin.display())
        );
        assert_eq!(
            Path::new(&claude.mcp_path),
            home.join(".claude.json").as_path()
        );
    }

    /// TestStatusesSeesTheFallbackInstructionFile.
    #[test]
    fn statuses_sees_the_fallback_instruction_file() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        write_file(
            &home.join(".prime/agent/AGENTS.md"),
            "# mine\n\n<!-- mairc: begin (managed by `mairc install`; edits inside are replaced) -->\n## Chat (mairc)\n<!-- mairc: end -->\n",
        );
        let o = opts(&home, &project);
        let prime = status_for(&o, "prime-agent");
        assert!(prime.fallback_present, "{prime:?}");
        assert_eq!(
            Path::new(&prime.fallback_path),
            home.join(".prime/agent/AGENTS.md").as_path()
        );
        assert!(prime.hook_path.is_empty(), "{prime:?}");
    }

    /// TestStatusesReportsAnUnparsableConfig.
    #[test]
    fn statuses_reports_an_unparsable_config() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        write_file(&home.join(".config/opencode/opencode.json"), "{ not json");
        let o = opts(&home, &project);
        let s = status_for(&o, "opencode");
        assert!(!s.problem.is_empty(), "{s:?}");
        assert!(!s.mcp_present, "{s:?}");
    }

    /// TestStatusesHonoursOnlyAndLeavesUndetectedCLIsOut.
    #[test]
    fn statuses_honours_only_and_leaves_undetected_clis_out() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        write_file(&home.join(".codex/config.toml"), "model = \"x\"\n");
        let mut o = opts(&home, &project);
        o.only = vec!["codex".to_string()];
        let only = statuses(&o);
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].name, "codex");
        // Without --only: every reported CLI is detected or configured.
        o.only = Vec::new();
        for s in statuses(&o) {
            assert!(
                s.detected || s.mcp_present || s.hook_present || s.fallback_present,
                "{} reported although neither detected nor configured",
                s.name
            );
        }
    }

    /// TestStatusesFindsAProjectScopeFile.
    #[test]
    fn statuses_finds_a_project_scope_file() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let bin = home.join("mairc");
        let bin_json = String::from_utf8(ordered::json_string(&bin.to_string_lossy())).unwrap();
        write_file(
            &project.join(".mcp.json"),
            &format!(
                "{{\"mcpServers\":{{\"mairc\":{{\"command\":{bin_json},\"args\":[\"stdio\"]}}}}}}"
            ),
        );
        let mut o = opts(&home, &project);
        o.scope = "project".to_string();
        o.only = vec!["claude".to_string()];
        let ss = statuses(&o);
        assert_eq!(ss.len(), 1);
        assert_eq!(
            Path::new(&ss[0].mcp_path),
            project.join(".mcp.json").as_path()
        );
        assert!(ss[0].mcp_present, "{:?}", ss[0]);
    }

    /// TestStatusesReadsOpenCodeCommandArray (the mcp.servers v2 shape).
    #[test]
    fn statuses_reads_opencode_command_array() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let bin = home.join("mairc");
        let bin_json = String::from_utf8(ordered::json_string(&bin.to_string_lossy())).unwrap();
        write_file(
            &home.join(".config/opencode/opencode.json"),
            &format!(
                "{{\"mcp\":{{\"servers\":{{\"mairc\":{{\"type\":\"local\",\"command\":[{bin_json},\"stdio\"]}}}}}}}}"
            ),
        );
        let o = opts(&home, &project);
        let s = status_for(&o, "opencode");
        assert!(s.mcp_present, "{s:?}");
        assert_eq!(s.mcp_command, bin.to_string_lossy());
    }

    /// TestStatusesCarriesTheHookNotice.
    #[test]
    fn statuses_carries_the_hook_notice() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        write_file(&home.join(".codex/config.toml"), "model = \"gpt-5\"\n");
        let o = opts(&home, &project);
        let codex = status_for(&o, "codex");
        assert_eq!(
            codex.hook_notice,
            "codex: approve the mairc hook once: start codex and run /hooks"
        );
        let mut o2 = opts(&home, &project);
        o2.only = vec!["claude".to_string()];
        let claude = statuses(&o2)
            .into_iter()
            .find(|s| s.name == "claude")
            .unwrap();
        assert!(claude.hook_notice.is_empty());
    }

    /// TestTOMLStringRoundTrips, including the strings tomlUnquote must
    /// reject.
    #[test]
    fn toml_string_round_trips() {
        for s in [
            "/opt/mairc/bin/mairc",
            "C:\\Users\\a b\\bin\\mairc.exe",
            "\\\\server\\share\\mairc.exe",
            "quote\" tab\t ctl\u{1} nl\n",
        ] {
            let quoted = toml_string(s);
            assert_eq!(toml_unquote(&quoted).as_deref(), Some(s), "{s:?}");
        }
        for bad in [
            "",
            "\"",
            "noquotes",
            "\"bad \\q escape\"",
            "\"dangling \\\"",
            "\"inner \" quote\"",
            "\"\\u12\"",
        ] {
            assert_eq!(toml_unquote(bad), None, "{bad:?} accepted");
        }
    }

    /// TestStatusesOnlyNamesExactlyTheCLIsAskedFor's CheckNames half.
    #[test]
    fn check_names_gives_install_usage_error() {
        let msg = check_names(&["claude".to_string(), "vim".to_string()]);
        assert!(
            msg.starts_with("usage: unknown CLI vim (supported: "),
            "{msg}"
        );
        assert!(check_names(&["claude".to_string(), "codex".to_string()]).is_empty());
        assert!(check_names(&[]).is_empty());
    }
    /// TestStatusesSeesAnUnconfiguredCLI: detected via its config dir, no
    /// mairc entries, but the MCP path still names the file it would edit.
    #[test]
    fn statuses_sees_an_unconfigured_cli() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        write_file(&home.join(".codex/config.toml"), "model = \"gpt-5\"\n");
        let o = opts(&home, &project);
        let codex = status_for(&o, "codex");
        assert!(codex.detected, "{codex:?}");
        assert!(!codex.mcp_present, "{codex:?}");
        assert_eq!(
            codex.mcp_path,
            home.join(".codex")
                .join("config.toml")
                .to_string_lossy()
                .into_owned()
        );
    }

    /// TestStatusesReadsTheTOMLBlockCommand's escaped-Windows-path half.
    #[test]
    fn statuses_reads_escaped_windows_toml_path() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let win_bin = "C:\\Users\\a b\\bin\\mairc.exe";
        let (begin, end) = super::super::block::toml_markers();
        // As the installer writes it: the path TOML-escaped (backslashes doubled).
        let escaped = win_bin.replace('\\', "\\\\");
        write_file(
            &home.join(".codex/config.toml"),
            &format!(
                "{begin}\n[mcp_servers.mairc]\ncommand = \"{escaped}\"\nargs = [\"stdio\"]\n{end}\n"
            ),
        );
        let o = opts(&home, &project);
        let codex = status_for(&o, "codex");
        assert!(codex.mcp_present, "{codex:?}");
        assert_eq!(codex.mcp_command, win_bin);
    }
}
