//! Opt-in family tags for the installer-owned parts of each client config.

use super::{
    BlockSpec,
    ordered::{Kind, Node, str_node},
};

/// The installed runtime receives the family in argv even if it filters env.
pub(super) fn argument(family: &str) -> String {
    format!("--managed-cli={family}")
}

pub(super) fn server(entry: &mut Node, family: &str) {
    let key = if entry.get("args").is_some() {
        "args"
    } else {
        "command"
    };
    if let Some(args) = entry.get_mut(key).filter(|args| args.kind == Kind::Array) {
        args.items.push(str_node(&argument(family)));
    }
}

pub(super) fn hook(handler: &mut Node, family: &str) {
    if let Some(command) = handler
        .get("command")
        .map(Node::string_value)
        .filter(|(_, ok)| *ok)
    {
        handler.set(
            "command",
            str_node(&format!("{} {}", command.0, argument(family))),
        );
    }
}

pub(super) fn named_hooks(entry: &mut Node, family: &str) {
    for list in entry
        .items
        .iter_mut()
        .filter(|node| node.kind == Kind::Array)
    {
        for handler in &mut list.items {
            hook(handler, family);
        }
    }
}

pub(super) fn has_server(entry: &Node) -> bool {
    ["args", "command"].iter().any(|key| {
        entry.get(key).is_some_and(|args| {
            args.kind == Kind::Array
                && args.items.iter().any(|arg| {
                    let (arg, ok) = arg.string_value();
                    ok && arg.starts_with("--managed-cli=")
                })
        })
    })
}

pub(super) fn has_hook(handler: &Node) -> bool {
    handler.get("command").is_some_and(|command| {
        let (command, ok) = command.string_value();
        ok && command.contains(" --managed-cli=")
    })
}

pub(super) fn has_named_hooks(entry: &Node) -> bool {
    entry
        .items
        .iter()
        .any(|list| list.kind == Kind::Array && list.items.iter().any(has_hook))
}

pub(super) fn has_block(raw: &[u8], block: &BlockSpec) -> bool {
    let Ok(text) = std::str::from_utf8(raw) else {
        return false;
    };
    let begin = super::block::marker_prefix(&block.begin);
    text.lines()
        .skip_while(|line| !line.starts_with(begin))
        .skip(1)
        .take_while(|line| !line.starts_with(&block.end))
        .any(|line| {
            line.starts_with("args = [\"stdio\", \"--managed-cli=")
                || line.starts_with("const MANAGED_CLI = \"") && line != "const MANAGED_CLI = \"\";"
        })
}

pub(super) fn block(block: &BlockSpec, binary: &str, family: &str) -> String {
    let body = (block.body)(binary);
    if block.plugin {
        body.replacen(
            "const MANAGED_CLI = \"\";",
            &format!("const MANAGED_CLI = \"{family}\";"),
            1,
        )
    } else {
        body.replacen(
            "args = [\"stdio\"]",
            &format!("args = [\"stdio\", \"{}\"]", argument(family)),
            1,
        )
    }
}
