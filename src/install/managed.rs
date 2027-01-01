//! Render and recognize family tags in the installer-owned client integrations.

use super::{
    AGY_HOOK_EVENTS, BlockSpec, mairc_binary,
    ordered::{Kind, Node, str_node},
    shell_word, windows_binary,
};

const CLI_PREFIX: &str = "--managed-cli=";
const PRIVATE_PREFIX: &str = "--managed-private=";
const PLUGIN_GUARD: &str = "const MANAGED_CLI = ";
const PLUGIN_HOOK_ARGS: &str = r#"["hook", "--client", "plain", "--event", event]"#;

/// The strongest mode present in any owned entry applies to the whole client.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Mode {
    #[default]
    Legacy,
    Managed,
    PrivateRequired,
}

impl Mode {
    /// Produce exactly one argv tag when the client opts in.
    pub(super) fn argument(self, family: &str) -> Option<String> {
        let prefix = match self {
            Self::Legacy => return None,
            Self::Managed => CLI_PREFIX,
            Self::PrivateRequired => PRIVATE_PREFIX,
        };
        Some(format!("{prefix}{family}"))
    }

    fn from_argument(argument: &str, family: &str) -> Self {
        match tag_parts(argument) {
            Some((mode, value)) if value == family => mode,
            _ => Self::Legacy,
        }
    }
}

fn tag_parts(argument: &str) -> Option<(Mode, &str)> {
    if let Some(family) = argument.strip_prefix(PRIVATE_PREFIX) {
        return Some((Mode::PrivateRequired, family));
    }
    argument
        .strip_prefix(CLI_PREFIX)
        .map(|family| (Mode::Managed, family))
}

/// Append the tag to the generated stdio argv (or OpenCode command array).
pub(super) fn server(entry: &mut Node, argument: &str) {
    let key = if entry.get("args").is_some() {
        "args"
    } else {
        "command"
    };
    if let Some(args) = entry.get_mut(key).filter(|args| args.kind == Kind::Array) {
        args.items.push(str_node(argument));
    }
}

/// Append the tag as a separate word after the generated shell hook command.
pub(super) fn hook(handler: &mut Node, argument: &str) {
    if let Some(command) = handler
        .get("command")
        .map(Node::string_value)
        .filter(|(_, ok)| *ok)
    {
        handler.set("command", str_node(&format!("{} {argument}", command.0)));
    }
}

/// Tag the named hook's event handlers in the same way as other shell hooks.
pub(super) fn named_hooks(entry: &mut Node, argument: &str) {
    for event in AGY_HOOK_EVENTS {
        if let Some(list) = entry.get_mut(event).filter(|node| node.kind == Kind::Array) {
            for handler in &mut list.items {
                hook(handler, argument);
            }
        }
    }
}

fn argv_mode(args: &[Node], subcommand: &str, family: &str) -> Mode {
    let Some((first, tail)) = args.split_first() else {
        return Mode::Legacy;
    };
    if first.string_value().0 != subcommand {
        return Mode::Legacy;
    }
    tail.iter()
        .map(|arg| Mode::from_argument(&arg.string_value().0, family))
        .max()
        .unwrap_or_default()
}

/// Read tags from the argv positions used by the installed MCP server.
pub(super) fn server_mode(entry: &Node, family: &str) -> Mode {
    let Some(command) = entry.get("command") else {
        return Mode::Legacy;
    };
    if command.kind == Kind::Array {
        // OpenCode stores [binary, subcommand, ...args] under command.
        return command
            .items
            .get(1..)
            .map_or(Mode::Legacy, |args| argv_mode(args, "stdio", family));
    }
    entry
        .get("args")
        .filter(|args| args.kind == Kind::Array)
        .map_or(Mode::Legacy, |args| argv_mode(&args.items, "stdio", family))
}

/// Return the command and tag only for the shell forms installed by mairc.
pub(super) fn split_hook_tag(command: &str) -> Option<(&str, &str)> {
    let (base, argument) = command
        .trim_end_matches([' ', '\t'])
        .rsplit_once([' ', '\t'])?;
    let base = base.trim_end_matches([' ', '\t']);
    let argument = argument
        .strip_prefix('"')
        .and_then(|arg| arg.strip_suffix('"'))
        .or_else(|| {
            argument
                .strip_prefix('\'')
                .and_then(|arg| arg.strip_suffix('\''))
        })
        .unwrap_or(argument);
    tag_parts(argument)?;
    let suffix = [
        " hook --client claude",
        " hook --client gemini",
        " hook --client plain",
        " hook --client agy --event SessionStart",
        " hook --client agy --event PreInvocation",
        " hook",
    ]
    .into_iter()
    .find(|suffix| base.ends_with(*suffix))?;
    let word = base.strip_suffix(suffix)?;
    if let Some(binary) = word.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return (windows_binary(binary) && !binary.contains('"') && mairc_binary(binary))
            .then_some((base, argument));
    }
    let binary = if let Some(quoted) = word.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        quoted.replace("'\"'\"'", "'")
    } else {
        word.to_owned()
    };
    (mairc_binary(&binary) && shell_word(&binary) == word).then_some((base, argument))
}

/// Read a tag from an owned hook's shell command or exec-form argv.
pub(super) fn hook_mode(handler: &Node, family: &str) -> Mode {
    let Some(command) = handler.get("command").map(|value| value.string_value().0) else {
        return Mode::Legacy;
    };
    if let Some(args) = handler.get("args") {
        if args.kind == Kind::Array && mairc_binary(&command) {
            return argv_mode(&args.items, "hook", family);
        }
        return Mode::Legacy;
    }
    split_hook_tag(&command).map_or(Mode::Legacy, |(_, argument)| {
        Mode::from_argument(argument, family)
    })
}

/// Inspect the named event lists for the strongest installed hook tag.
pub(super) fn named_hooks_mode(entry: &Node, family: &str) -> Mode {
    AGY_HOOK_EVENTS
        .iter()
        .filter_map(|event| entry.get(event).filter(|list| list.kind == Kind::Array))
        .flat_map(|list| &list.items)
        .map(|handler| hook_mode(handler, family))
        .max()
        .unwrap_or_default()
}

/// Read only the owned table or plugin guard inside the install markers.
pub(super) fn block_mode(raw: &[u8], block: &BlockSpec, family: &str) -> Mode {
    let text = String::from_utf8_lossy(raw);
    let begin = super::block::marker_prefix(&block.begin);
    let lines = text
        .lines()
        .skip_while(|line| !line.starts_with(begin))
        .skip(1)
        .take_while(|line| !line.starts_with(&block.end));
    if block.plugin {
        return lines
            .filter_map(|line| line.trim().strip_prefix(PLUGIN_GUARD)?.strip_suffix(';'))
            .filter_map(|literal| serde_json::from_str::<String>(literal).ok())
            .map(|value| {
                if value == family {
                    Mode::Managed
                } else {
                    Mode::from_argument(&value, family)
                }
            })
            .max()
            .unwrap_or_default();
    }
    if block.conflicts.is_empty() {
        return Mode::Legacy;
    }
    let table = lines
        .map(str::trim)
        .skip_while(|line| {
            !block
                .conflicts
                .iter()
                .any(|header| *line == header.as_str())
        })
        .skip(1)
        .take_while(|line| !line.starts_with('['));
    let mut table = table.skip_while(|line| {
        line.split_once('=')
            .is_none_or(|(key, _)| key.trim() != "args")
    });
    let Some((_, first)) = table.next().and_then(|line| line.split_once('=')) else {
        return Mode::Legacy;
    };
    let args = std::iter::once(first)
        .chain(table)
        .collect::<Vec<_>>()
        .join("\n");
    toml_args_mode(&args, family).unwrap_or_default()
}

fn toml_args_mode(input: &str, family: &str) -> Option<Mode> {
    let mut rest = input.trim_start().strip_prefix('[')?;
    let mut args = Vec::new();
    loop {
        rest = skip_toml_array_space(rest);
        if rest.starts_with(']') {
            break;
        }
        let (arg, tail) = if let Some(literal) = rest.strip_prefix('\'') {
            let (arg, tail) = literal.split_once('\'')?;
            (arg.to_owned(), tail)
        } else {
            // Installed basic strings use JSON-compatible escapes. Parse one
            // token so punctuation inside an argument stays part of that word.
            let mut strings = serde_json::Deserializer::from_str(rest).into_iter::<String>();
            let arg = strings.next()?.ok()?;
            (arg, &rest[strings.byte_offset()..])
        };
        args.push(arg);
        rest = skip_toml_array_space(tail);
        if rest.starts_with(']') {
            break;
        }
        rest = rest.strip_prefix(',')?;
    }
    let (_, tail) = args
        .split_first()
        .filter(|(subcommand, _)| *subcommand == "stdio")?;
    Some(
        tail.iter()
            .map(|argument| Mode::from_argument(argument, family))
            .max()
            .unwrap_or_default(),
    )
}

fn skip_toml_array_space(mut rest: &str) -> &str {
    loop {
        rest = rest.trim_start();
        if !rest.starts_with('#') {
            return rest;
        }
        rest = rest.split_once('\n').map_or("", |(_, tail)| tail);
    }
}

/// Render a tagged TOML server or plugin; instruction blocks are unchanged.
pub(super) fn block(block: &BlockSpec, binary: &str, argument: &str) -> String {
    if block.plugin {
        let body = (block.body)(binary);
        if let Some(family) = argument.strip_prefix(CLI_PREFIX) {
            return body.replacen(
                "const MANAGED_CLI = \"\";",
                &format!("{PLUGIN_GUARD}\"{family}\";"),
                1,
            );
        }
        // Shared hosts must stay guarded. Keep the hook argv explicit so it
        // also requires private delivery if trusted routing is enabled later.
        return body
            .replacen(
                "const MANAGED_CLI = \"\";",
                &format!("{PLUGIN_GUARD}\"{argument}\";"),
                1,
            )
            .replacen(
                PLUGIN_HOOK_ARGS,
                r#"["hook", "--client", "plain", "--event", event, MANAGED_CLI]"#,
                1,
            );
    }
    if !block.conflicts.is_empty() {
        return super::block::toml_mcp_server_with_tag(binary, Some(argument));
    }
    (block.body)(binary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::ordered::{object, parse};

    #[test]
    fn shell_tags_require_the_exact_family_and_a_mairc_hook_word() {
        for (command, mode) in [
            (
                "/bin/mairc hook --client claude --managed-private=codex",
                Mode::PrivateRequired,
            ),
            (
                r#""C:\a b\mairc.exe" hook --client claude --managed-private=codex"#,
                Mode::PrivateRequired,
            ),
            (
                "/bin/mairc hook --client claude --managed-cli=codex",
                Mode::Managed,
            ),
            (
                "/bin/mairc hook --client claude --managed-private=codex-extra",
                Mode::Legacy,
            ),
            (
                "/bin/mairc hook --client claude --managed-private=claude",
                Mode::Legacy,
            ),
            (
                "/bin/mairc hook --client claude '--managed-private=codex'",
                Mode::PrivateRequired,
            ),
            (
                "/bin/mairc hook --client claude '--managed-private=codex '",
                Mode::Legacy,
            ),
            (
                "/bin/mairc hook --client claude; echo --managed-private=codex",
                Mode::Legacy,
            ),
            (
                "'/dir --managed-private=codex /mairc' hook --client claude",
                Mode::Legacy,
            ),
            (
                "echo '/bin/mairc hook --client claude --managed-private=codex'",
                Mode::Legacy,
            ),
        ] {
            let handler = object(&[("command", str_node(command))]);
            assert_eq!(hook_mode(&handler, "codex"), mode, "{command}");
        }
    }

    #[test]
    fn server_tags_are_read_only_from_stdio_argv() {
        for (entry, mode) in [
            (
                r#"{"command":"/bin/mairc","args":["stdio","--managed-private=codex"]}"#,
                Mode::PrivateRequired,
            ),
            (
                r#"{"command":["/bin/mairc","stdio","--managed-private=codex"]}"#,
                Mode::PrivateRequired,
            ),
            (
                r#"{"command":"--managed-private=codex","args":["stdio"]}"#,
                Mode::Legacy,
            ),
            (
                r#"{"command":["--managed-private=codex","stdio"]}"#,
                Mode::Legacy,
            ),
            (
                r#"{"command":["/bin/mairc","stdio"],"args":["stdio","--managed-private=codex"]}"#,
                Mode::Legacy,
            ),
            (
                r#"{"command":"/bin/mairc","args":["stdio","--managed-private=codex-extra"]}"#,
                Mode::Legacy,
            ),
            (
                r#"{"command":"/bin/mairc","args":["stdio","note --managed-private=codex"]}"#,
                Mode::Legacy,
            ),
        ] {
            assert_eq!(
                server_mode(&parse(entry.as_bytes()).unwrap(), "codex"),
                mode,
                "{entry}"
            );
        }
    }

    #[test]
    fn toml_mode_ignores_command_text_and_foreign_tables() {
        let (begin, end) = super::super::block::toml_markers();
        let block = BlockSpec {
            begin: begin.into(),
            end: end.into(),
            body: Box::new(super::super::block::toml_mcp_server),
            conflicts: vec!["[mcp_servers.mairc]".into()],
            plugin: false,
        };
        for (args, mode) in [
            (
                "['stdio',\n # comment\n '--managed-private=codex',\n]",
                Mode::PrivateRequired,
            ),
            (
                r#"["stdio", "a string with # and ]", "--managed-private=codex"]"#,
                Mode::PrivateRequired,
            ),
            (r#"["stdio", "--managed-cli=codex"]"#, Mode::Managed),
            (
                r#"["stdio", "--managed-private=codex-extra"] # --managed-private=codex"#,
                Mode::Legacy,
            ),
            (r#"["stdio"]"#, Mode::Legacy),
        ] {
            let contents = format!(
                "{begin}\n[mcp_servers.mairc]\nargs = {args}\ncommand = '/path with --managed-private=codex /mairc'\n[mcp_servers.other]\nargs = ['stdio', '--managed-private=codex']\n{end}\n"
            );
            assert_eq!(
                block_mode(contents.as_bytes(), &block, "codex"),
                mode,
                "{args}"
            );
        }
    }
}
