//! Install and remove the mairc server, hooks, plugins and skills for supported clients.
//! An installation merges managed entries with existing files and keeps recovery data.
//! The print and dry-run modes leave managed files untouched.

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

pub(crate) mod block;
pub(crate) mod clis;
pub(crate) mod json;
mod managed;
pub(crate) mod ordered;
pub(crate) mod spoke;
pub(crate) mod status;
pub(crate) mod target;

pub(crate) use self::ordered::{Kind, Node};
use self::ordered::{array, num_node, object, str_node};

use self::managed::Mode;
use self::target::Target;

/// A file's format selects its one writer (Go's fileSpec.format).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Format {
    /// Managed entries inside a JSON document.
    Json,
    /// Managed blocks in TOML and instruction files.
    Block,
    /// The whole file is mairc's (a skill).
    File,
}

/// A fileSpec is one configuration file and what mairc owns in it.
pub(crate) struct FileSpec {
    pub path: String,
    pub format: Format,
    /// file: the file's bytes.
    pub content: String,
    /// JSON: the MCP server entry, or nil.
    pub server: Option<EntrySpec>,
    /// namedHook says the entry in server is not an MCP server but the CLI's
    /// hook: a named object whose event keys hold bare handler lists
    /// (Antigravity). The JSON writer treats it as any entry; status reports
    /// it as the hook.
    pub named_hook: bool,
    /// JSON: Claude-style hook entries, or nil.
    pub hooks: Option<HookSpec>,
    /// block: mairc's marked block.
    pub block: Option<BlockSpec>,
    /// One line printed after install changed this file (a step only the user
    /// can do).
    pub notice: String,
}

/// An entrySpec is one named entry inside an object reached by keyPath, e.g.
/// mcpServers.mairc.
pub(crate) struct EntrySpec {
    pub key_path: Vec<String>,
    pub name: String,
    pub value: fn(&str) -> Node,
    /// legacy is where an older mairc wrote the same entry; install and
    /// uninstall both remove it there when it is mairc's own (its command runs
    /// a mairc binary). None: none.
    pub legacy: Option<Vec<String>>,
}

/// A hookSpec is mairc's handler on each of events, in Claude-style hooks:
/// {"<Event>": [{"hooks": [handler]}]}.
pub(crate) struct HookSpec {
    pub key_path: Vec<String>,
    pub events: &'static [&'static str],
    /// Extra events that only managed entries register.
    pub managed_events: &'static [&'static str],
    pub handler: fn(&str) -> Node,
    pub ours: fn(&Node) -> bool,
}

impl HookSpec {
    fn selected_events(&self, managed: bool) -> impl Iterator<Item = &'static str> {
        self.events
            .iter()
            .chain(self.managed_events.iter().filter(move |_| managed))
            .copied()
    }
}

/// A blockSpec is mairc's block in a text file.
pub(crate) struct BlockSpec {
    /// Marker lines; matched by prefix, so the begin line may carry a note.
    pub begin: String,
    pub end: String,
    /// The lines between the markers, each ending in "\n".
    pub body: Box<dyn Fn(&str) -> String>,
    /// Lines that must not appear outside the block (trimmed match).
    pub conflicts: Vec<String>,
    /// plugin marks a block that is the CLI's chat delivery itself (a plugin
    /// file), not an MCP entry or a note: doctor reports it as the CLI's hook.
    pub plugin: bool,
}

/// Options is everything one install, uninstall or print needs. The cmd layer
/// fills it from the flags (Go's install.Options).
#[derive(Default)]
pub(crate) struct Options {
    /// Absolute path of the mairc binary to reference.
    pub binary: String,
    /// "user" (default) or "project".
    pub scope: String,
    /// The user's home directory.
    pub home: String,
    /// The project directory (for scope "project").
    pub project: String,
    /// --print: change nothing, write the snippets to the output.
    pub print: bool,
    /// --uninstall: remove what install added.
    pub uninstall: bool,
    /// --managed: tag installed MCP and hook commands for managed identity.
    pub managed: bool,
    /// --private: the requested delivery policy, currently only "required".
    pub private: Option<String>,
    /// The CLIs to set up (--only); empty means every supported CLI detected
    /// on this machine.
    pub only: Vec<String>,
    /// --dry-run: print what would change and write nothing.
    pub dry_run: bool,
    /// Asked once, with the files about to change, before anything is written;
    /// None means yes (--yes).
    pub confirm: Option<ConfirmFn>,
    /// Finds a CLI's binary for detection; None detects by config directory
    /// only.
    pub look_path: Option<LookPathFn>,
    /// Runs a CLI's binary for a probe such as `pi --version` (returns
    /// combined output); None skips probes.
    pub exec: Option<ExecFn>,
    /// Selects per-OS configuration paths; "" means linux rules.
    pub goos: String,
    /// Runs once after the selection validates and before any file is written,
    /// and returns the binary path to record (e.g. copying an unstable binary
    /// somewhere stable first); None records Binary as given.
    pub prepare_binary: Option<PrepareFn>,
}

pub(crate) type LookPathFn = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;
pub(crate) type ExecFn = Arc<dyn Fn(&str, &[&str]) -> Result<String, String> + Send + Sync>;
pub(crate) type ConfirmFn = Arc<dyn Fn(&[String]) -> bool + Send + Sync>;
pub(crate) type PrepareFn = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// hookEvents returns the Claude Code events mairc's hook runs on, in the
/// order they are written.
pub(crate) static HOOK_EVENTS: &[&str] = &["SessionStart", "UserPromptSubmit", "PostToolUse"];

/// hookTimeoutSeconds is the timeout Claude Code gives the hook command.
pub(crate) const HOOK_TIMEOUT_SECONDS: &str = "5";

/// hookHandler is one fresh copy of mairc's hook handler.
pub(crate) fn hook_handler(binary: &str) -> Node {
    if windows_binary(binary) {
        // The double-quoted shell form, for every CLI: Devin CLI has no "args"
        // field and runs the command through Git Bash, which ate the
        // backslashes of a bare exec-form path (GitHub issue #3). This form
        // works under Git Bash and cmd.exe, and Claude Code accepts it.
        return object(&[
            ("type", str_node("command")),
            (
                "command",
                str_node(&format!("\"{binary}\" hook --client claude")),
            ),
            ("timeout", num_node(HOOK_TIMEOUT_SECONDS)),
        ]);
    }
    object(&[
        ("type", str_node("command")),
        ("command", str_node(&hook_command(binary))),
        ("timeout", num_node(HOOK_TIMEOUT_SECONDS)),
    ])
}

/// Gemini's hook timeout is milliseconds, unlike the Claude-compatible hook
/// timeout in seconds.
pub(crate) fn gemini_hook_handler(binary: &str) -> Node {
    object(&[
        ("type", str_node("command")),
        ("command", str_node(&gemini_hook_command(binary))),
        ("timeout", num_node("5000")),
    ])
}

fn gemini_hook_command(binary: &str) -> String {
    if windows_binary(binary) {
        return format!("\"{binary}\" hook --client gemini");
    }
    format!("{} hook --client gemini", shell_word(binary))
}

pub(crate) fn is_gemini_hook(handler: &Node) -> bool {
    let (command, ok) = handler
        .get("command")
        .map(|n| n.string_value())
        .unwrap_or_default();
    ok && legacy_hook_command(&command).ends_with(" hook --client gemini") && is_our_hook(handler)
}

/// Run installs, uninstalls or prints. It returns the process exit code
/// (0 ok, 1 error, 2 usage) — Go's install.Run.
pub(crate) fn run_install(o: &mut Options, out: &mut dyn Write) -> i32 {
    let scope = if o.scope.is_empty() {
        "user"
    } else {
        o.scope.as_str()
    };
    let usage_msg = usage(o, scope);
    if !usage_msg.is_empty() {
        let _ = writeln!(out, "{usage_msg}");
        return 2;
    }
    let requested = if o.private.is_some() {
        Mode::PrivateRequired
    } else if o.managed {
        Mode::Managed
    } else {
        Mode::Legacy
    };
    if o.print {
        print_snippets(out, &o.binary, requested);
        return 0;
    }
    let (selected, skipped, msg) = select_clis(o);
    if !msg.is_empty() {
        let _ = writeln!(out, "{msg}");
        return 2;
    }
    for name in &skipped {
        let _ = writeln!(out, "{name}: not found, skipped");
    }
    if o.prepare_binary.is_some() && !o.uninstall {
        let prep = o.prepare_binary.clone().unwrap();
        match prep(&o.binary) {
            Ok(b) => o.binary = b,
            Err(e) => {
                let _ = writeln!(out, "{e}");
                return 1;
            }
        }
    }
    // Each CLI is read, checked and edited in memory before anything is
    // written. A CLI with a file that cannot be read, parsed or merged is
    // skipped whole, with one line naming the file; the others go ahead.
    let backups = backup_root(o);
    let mut ready: Vec<CliRun> = Vec::new();
    let mut failed: Vec<CliRun> = Vec::new();
    for c in &selected {
        let specs = (c.files)(scope, o);
        if specs.is_empty() {
            let _ = writeln!(out, "{}: no {}-scope configuration, skipped", c.name, scope);
            continue;
        }
        let mut run = CliRun {
            name: c.name.to_string(),
            files: specs
                .into_iter()
                .map(|f| Target::new(f, &backups))
                .collect(),
            changed: Vec::new(),
        };
        let mode = match run.prepare(&o.binary, o.uninstall, requested) {
            Ok(mode) => mode,
            Err(problem) => {
                let _ = writeln!(out, "{}: skipped, {}", run.name, problem);
                failed.push(run);
                continue;
            }
        };
        // A valid tagged configuration can still have no safe automatic route.
        // Explain that distinction before confirmation, including in previews.
        if o.managed {
            match c.name {
                "devin" | "opencode" | "pi" | "prime-agent" => {
                    let pending = if mode == Mode::PrivateRequired {
                        "managed private chat stays pending here. Use a dedicated stdio profile."
                    } else {
                        "managed chat stays pending here. Use a dedicated stdio profile or keep legacy mode."
                    };
                    let _ = writeln!(out, "{}: {pending}", c.name);
                }
                "grok" => {
                    if matches!(o.goos.as_str(), "" | "linux") {
                        let _ = writeln!(
                            out,
                            "grok: automatic managed chat requires Grok 1.0.124 on Linux x86_64 in print mode with --no-subagents --tools search_tool,use_tool. Other launches stay pending."
                        );
                    } else {
                        let _ = writeln!(
                            out,
                            "grok: automatic managed chat stays pending here. Use a dedicated stdio profile."
                        );
                    }
                }
                "agy" if matches!(o.goos.as_str(), "" | "linux") => {
                    let _ = writeln!(
                        out,
                        "agy: automatic managed chat requires a dedicated native agy or antigravity process. Launchers that run agy-real stay pending."
                    );
                }
                "gemini" => {
                    let _ = writeln!(
                        out,
                        "gemini: automatic managed chat requires a dedicated native executable. Interpreter launches stay pending."
                    );
                }
                _ => (),
            }
        }
        ready.push(run);
    }
    // (run index, file index) pairs of every changed file, in run order.
    let mut changed: Vec<(usize, usize)> = Vec::new();
    for (ri, run) in ready.iter().enumerate() {
        for &fi in &run.changed {
            changed.push((ri, fi));
        }
    }
    if o.dry_run {
        for &(ri, fi) in &changed {
            let f = &ready[ri].files[fi];
            if f.remove {
                let _ = writeln!(out, "would remove {}", f.path);
                continue;
            }
            let _ = write!(
                out,
                "would update {}\n{}",
                f.path,
                short_diff(&f.raw, f.out_bytes())
            );
        }
    } else if !changed.is_empty()
        && let Some(confirm) = &o.confirm
    {
        let files: Vec<String> = changed
            .iter()
            .map(|&(ri, fi)| ready[ri].files[fi].path.clone())
            .collect();
        if !confirm(&files) {
            let _ = writeln!(out, "nothing changed");
            return 1;
        }
    }
    if !o.dry_run {
        let mut stored: Vec<CliRun> = Vec::new();
        for mut run in ready {
            match run.store(out, o.uninstall) {
                Ok(()) => stored.push(run),
                Err(fi) => {
                    let _ = writeln!(out, "{}: cannot write {}", run.name, run.files[fi].path);
                    failed.push(run);
                }
            }
        }
        ready = stored;
    }
    if !failed.is_empty() {
        let _ = writeln!(out, "{}", summary(&ready, &failed, o));
        return 1;
    }
    if changed.is_empty() && !o.uninstall {
        let _ = writeln!(out, "already installed");
    }
    0
}

/// A cliRun is one CLI's files in one run: all of them are written, or none.
pub(crate) struct CliRun {
    pub name: String,
    pub files: Vec<Target>,
    /// Indexes into files, in the order they were edited.
    pub changed: Vec<usize>,
}

impl CliRun {
    /// Load and edit every file in memory, returning the effective mode or a
    /// one-line reason to skip this CLI.
    fn prepare(&mut self, binary: &str, uninstall: bool, requested: Mode) -> Result<Mode, String> {
        for f in &mut self.files {
            if let Err(e) = f.load() {
                return Err(match e {
                    target::LoadError::NotJson => {
                        format!("cannot parse {}: fix it or use --print", f.path)
                    }
                    target::LoadError::Io => format!("cannot read {}", f.path),
                });
            }
        }
        let mode = if uninstall {
            Mode::Legacy
        } else {
            self.files
                .iter()
                .map(|file| file.managed_mode(&self.name))
                .fold(requested, Mode::max)
        };
        let argument = mode.argument(&self.name);
        for i in 0..self.files.len() {
            let (mut edited, problem) =
                self.files[i].apply_mode(binary, uninstall, argument.as_deref());
            if !problem.is_empty() {
                return Err(problem);
            }
            // A file mairc created that uninstall leaves empty is a stub: it
            // is removed, not written back.
            if uninstall
                && self.files[i].existed
                && self.files[i].empty()
                && self.files[i].created()
            {
                self.files[i].remove = true;
                edited = true;
            }
            if edited {
                self.changed.push(i);
            }
        }
        Ok(mode)
    }

    /// store writes the CLI's changed files and reports each; it stops at the
    /// first file it cannot write (returned as its index). After a whole
    /// uninstall, the CLI's backups are dropped: nothing of mairc's is left.
    pub(crate) fn store(&mut self, out: &mut dyn Write, uninstall: bool) -> Result<(), usize> {
        for n in 0..self.changed.len() {
            let i = self.changed[n];
            if self.files[i].remove {
                if let Err(_e) = self.files[i].remove_stub() {
                    return Err(i);
                }
                let _ = writeln!(out, "removed {}", self.files[i].path);
                continue;
            }
            if let Err(_e) = self.files[i].store(!uninstall) {
                return Err(i);
            }
            let _ = writeln!(out, "updated {}", self.files[i].path);
            if !self.files[i].spec.notice.is_empty() && !uninstall {
                let _ = writeln!(out, "{}", self.files[i].spec.notice);
            }
        }
        if uninstall {
            for n in 0..self.changed.len() {
                let i = self.changed[n];
                if self.files[i].remove {
                    self.files[i].prune_made();
                }
            }
            for f in &mut self.files {
                f.drop_backup();
            }
        }
        Ok(())
    }
}

/// summary is the closing line of a run in which some CLI was skipped.
fn summary(done: &[CliRun], failed: &[CliRun], o: &Options) -> String {
    let verb = match (o.uninstall, o.dry_run) {
        (false, false) => "set up",
        (true, false) => "removed from",
        (false, true) => "would set up",
        (true, true) => "would remove from",
    };
    let names = |runs: &[&CliRun]| -> String {
        if runs.is_empty() {
            return "none".to_string();
        }
        runs.iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let done_refs: Vec<&CliRun> = done.iter().collect();
    // Failed runs are reported in the table's order, not the order they failed.
    let mut sorted: Vec<&CliRun> = Vec::new();
    'outer: for c in clis::clis() {
        for r in failed {
            if r.name == c.name {
                sorted.push(r);
                continue 'outer;
            }
        }
    }
    format!(
        "summary: {} {}; skipped {}",
        verb,
        names(&done_refs),
        names(&sorted)
    )
}

/// checkNames returns the usage error install gives for the first name the
/// table does not know, or "" when every name is a supported CLI (for commands
/// such as doctor that take the same --only list).
pub(crate) fn check_names(names: &[String]) -> String {
    for name in names {
        if !clis::clis().iter().any(|c| c.name == name) {
            return format!("usage: unknown CLI {name} (supported: {})", cli_names());
        }
    }
    String::new()
}

/// cliNames lists the supported CLIs for a usage message.
pub(crate) fn cli_names() -> String {
    clis::clis()
        .iter()
        .map(|c| c.name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// selectCLIs returns the CLIs to set up: those named by --only (an unknown
/// name is a usage error), else every supported CLI detected on this machine,
/// with the names of the ones not found.
fn select_clis(o: &Options) -> (Vec<clis::CliSpec>, Vec<String>, String) {
    if !o.only.is_empty() {
        let mut selected = Vec::new();
        for name in &o.only {
            let mut found = false;
            for c in clis::clis() {
                if c.name == name {
                    selected.push(c);
                    found = true;
                }
            }
            if !found {
                return (
                    Vec::new(),
                    Vec::new(),
                    format!("usage: unknown CLI {name} (supported: {})", cli_names()),
                );
            }
        }
        return (selected, Vec::new(), String::new());
    }
    let mut selected = Vec::new();
    let mut skipped = Vec::new();
    for c in clis::clis() {
        if clis::detect(&c, o) {
            selected.push(c);
        } else {
            skipped.push(c.name.to_string());
        }
    }
    (selected, skipped, String::new())
}

/// shortDiff shows the changed region between before and after: the lines
/// after their common head and before their common tail, at most
/// maxDiffLines of each side.
fn short_diff(before: &[u8], after: &[u8]) -> String {
    use std::fmt::Write as _;
    const MAX_DIFF_LINES: usize = 40;
    let a = split_lines(before);
    let b = split_lines(after);
    let mut head = 0;
    while head < a.len() && head < b.len() && a[head] == b[head] {
        head += 1;
    }
    let mut tail = 0;
    while tail < a.len() - head
        && tail < b.len() - head
        && a[a.len() - 1 - tail] == b[b.len() - 1 - tail]
    {
        tail += 1;
    }
    let mut s = String::new();
    for (side, lines) in [&a[head..a.len() - tail], &b[head..b.len() - tail]]
        .iter()
        .enumerate()
    {
        let mark = if side == 1 { "+ " } else { "- " };
        for (i, line) in lines.iter().enumerate() {
            if i == MAX_DIFF_LINES {
                let _ = writeln!(s, "{mark}… ({} more lines)", lines.len() - MAX_DIFF_LINES);
                break;
            }
            let _ = writeln!(s, "{mark}{line}");
        }
    }
    s
}

fn split_lines(b: &[u8]) -> Vec<String> {
    if b.is_empty() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(b);
    let text = text.strip_suffix('\n').unwrap_or(&text);
    text.split('\n').map(|l| l.to_string()).collect()
}

const PRIVATE_VALUE_USAGE: &str = "usage: --private must be required";

fn usage(o: &Options, scope: &str) -> String {
    if let Some(private) = &o.private {
        if private != "required" {
            return PRIVATE_VALUE_USAGE.to_string();
        }
        if o.uninstall {
            return "usage: --private and --uninstall cannot be combined".to_string();
        }
        if !o.managed {
            return "usage: --private=required requires --managed".to_string();
        }
    }
    if o.managed && o.uninstall {
        return "usage: --managed and --uninstall cannot be combined".to_string();
    }
    if o.print && o.uninstall {
        return "usage: --print and --uninstall cannot be combined".to_string();
    }
    // An explicit target selects its path syntax even when checking foreign fixtures.
    let absolute = match o.goos.as_str() {
        "windows" => windows_binary(&o.binary),
        "linux" | "darwin" => o.binary.starts_with('/'),
        _ => Path::new(&o.binary).is_absolute(),
    };
    if !absolute {
        return "usage: the mairc binary must be an absolute path".to_string();
    }
    if scope != "user" && scope != "project" {
        return "usage: scope must be user or project".to_string();
    }
    if !o.print && scope == "user" && o.home.is_empty() {
        return "usage: the home directory is unknown".to_string();
    }
    if !o.print && scope == "project" && o.project.is_empty() {
        return "usage: scope project needs a project directory".to_string();
    }
    String::new()
}

/// hookCommand is the command Claude Code runs for each hook event.
fn hook_command(binary: &str) -> String {
    format!("{} hook --client claude", shell_word(binary))
}

/// shellWord is binary as one POSIX shell word: unchanged when it holds only
/// safe characters, single-quoted otherwise.
pub(crate) fn shell_word(binary: &str) -> String {
    for c in binary.chars() {
        if c.is_ascii_alphanumeric() || "/_-.:+".contains(c) {
            continue;
        }
        return format!("'{}'", binary.replace('\'', "'\"'\"'"));
    }
    binary.to_string()
}

/// agyHookEvents are the Antigravity events whose hook output reaches the
/// model at a moment mairc wants, in the order they are written.
pub(crate) static AGY_HOOK_EVENTS: &[&str] = &["SessionStart", "PreInvocation"];

/// agyHooks is mairc's named hook in Antigravity's hooks.json: {"mairc":
/// {"enabled": true, "<Event>": [{"type": "command", "command": "...",
/// "timeout": N}]}}. The whole entry is mairc's: install rewrites these keys
/// and keeps any other key the user added to it; uninstall removes the entry.
pub(crate) fn agy_hooks(binary: &str) -> Node {
    let mut pairs: Vec<(&str, Node)> = vec![("enabled", num_node("true"))];
    for &event in AGY_HOOK_EVENTS {
        let mut command = format!("{} hook --client agy --event {}", shell_word(binary), event);
        if windows_binary(binary) {
            command = format!("\"{binary}\" hook --client agy --event {event}");
        }
        pairs.push((
            event,
            array(vec![object(&[
                ("type", str_node("command")),
                ("command", str_node(&command)),
                ("timeout", num_node(HOOK_TIMEOUT_SECONDS)),
            ])]),
        ));
    }
    object(&pairs)
}

pub(crate) fn windows_binary(binary: &str) -> bool {
    let b = binary.as_bytes();
    binary.starts_with("\\\\")
        || binary.starts_with("//")
        || (b.len() >= 3 && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
}

/// maircBinary reports whether binary's base name is mairc (with or without
/// .exe, any case for the suffix).
pub(crate) fn mairc_binary(binary: &str) -> bool {
    let base = binary.rsplit(['/', '\\']).next().unwrap_or(binary);
    base == "mairc" || base.eq_ignore_ascii_case("mairc.exe")
}

/// isOurHook reports whether a hook handler runs `<any path>/mairc hook`: in
/// exec form (command plus args), the single-quoted Unix shell form, the
/// double-quoted Windows shell form, or a bare path.
pub(crate) fn is_our_hook(h: &Node) -> bool {
    let (command, ok) = h
        .get("command")
        .map(|n| n.string_value())
        .unwrap_or_default();
    if !ok {
        return false;
    }
    if let Some(rest) = command.strip_prefix('"')
        && h.get("args").is_none()
    {
        let Some(end) = rest.find('"') else {
            return false;
        };
        let after = &rest[end + 1..];
        return mairc_binary(&rest[..end]) && (after == " hook" || after.starts_with(" hook "));
    }
    if let Some(args) = h.get("args") {
        if args.kind != Kind::Array || args.items.is_empty() {
            return false;
        }
        let (first, _) = args.items[0].string_value();
        return mairc_binary(&command) && first == "hook";
    }
    let command = legacy_hook_command(&command);
    for suffix in [" hook --client claude", " hook --client gemini"] {
        if let Some(quoted) = command.strip_suffix(suffix) {
            let qb = quoted.as_bytes();
            if qb.len() >= 2 && qb[0] == b'\'' && qb[qb.len() - 1] == b'\'' {
                let binary = quoted[1..quoted.len() - 1].replace("'\"'\"'", "'");
                return mairc_binary(&binary)
                    && format!("{}{}", shell_word(&binary), suffix) == command;
            }
        }
    }
    let fields: Vec<&str> = command.split_whitespace().collect();
    fields.len() >= 2 && mairc_binary(fields[0]) && fields[1] == "hook"
}

fn legacy_hook_command(command: &str) -> &str {
    if let Some((base, argument)) = managed::split_hook_tag(command)
        && let Some((_, family)) = argument.split_once('=')
        && clis::clis().iter().any(|cli| cli.name == family)
    {
        return base;
    }
    command
}

/// printSnippets writes the Claude Code snippets and the generic lines for
/// other agent CLIs; it changes no file.
fn print_snippets(out: &mut dyn Write, binary: &str, mode: Mode) {
    let mut server = object(&[
        ("command", str_node(binary)),
        ("args", array(vec![str_node("stdio")])),
    ]);
    let mut handler = hook_handler(binary);
    if let Some(argument) = mode.argument("claude") {
        managed::server(&mut server, &argument);
        managed::hook(&mut handler, &argument);
    }
    let mcp = object(&[("mcpServers", object(&[("mairc", server)]))]);
    let mut hooks = Node::new(Kind::Object);
    for &event in HOOK_EVENTS {
        hooks.set(
            event,
            array(vec![object(&[("hooks", array(vec![handler.clone()]))])]),
        );
    }
    let settings = object(&[("hooks", hooks)]);
    let _ = writeln!(
        out,
        "Claude Code MCP server: merge into ~/.claude.json (user) or <project>/.mcp.json (project)"
    );
    let _ = out.write_all(&mcp.bytes());
    let _ = writeln!(
        out,
        "Claude Code hooks: merge into ~/.claude/settings.json (user) or <project>/.claude/settings.json (project)"
    );
    let _ = out.write_all(&settings.bytes());
    let _ = writeln!(out, "Other agent CLIs:");
    let family = mode
        .argument("<family>")
        .map_or_else(String::new, |argument| format!(" {argument}"));
    let binary = if mode == Mode::PrivateRequired {
        if windows_binary(binary) {
            format!("\"{binary}\"")
        } else {
            shell_word(binary)
        }
    } else {
        binary.to_owned()
    };
    let _ = writeln!(out, "MCP (stdio): {binary} stdio{family}");
    let _ = writeln!(
        out,
        "Hook (any event, zero output when nothing is new): {binary} hook --client plain{family}"
    );
}

/// backupFile is where the backup of path is kept under root: the path's own
/// directories below root, with a Windows volume (C: or \\server\share) as one
/// plain directory name.
pub(crate) fn backup_file(root: &str, path: &str) -> String {
    let volume = volume_name(path);
    let name: String = volume
        .trim_start_matches(['\\', '/'])
        .chars()
        .map(|r| {
            if r == ':' || r == '\\' || r == '/' {
                '_'
            } else {
                r
            }
        })
        .collect();
    // filepath.Join cleans the doubled separator the rest's leading slash makes.
    let rest = path[volume.len()..].trim_start_matches(['/', '\\']);
    join(&[root, &name, rest])
}

/// volumeName is filepath.VolumeName: "" on unix; "C:" or "\\\\host\\share" on
/// Windows.
#[cfg(windows)]
fn volume_name(path: &str) -> &str {
    let b = path.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return &path[..2];
    }
    if b.len() >= 2 && (b[0] == b'\\' || b[0] == b'/') && (b[1] == b'\\' || b[1] == b'/') {
        // \\host\share: the volume runs through the share name.
        let mut i = 2;
        while i < b.len() && b[i] != b'\\' && b[i] != b'/' {
            i += 1;
        }
        while i < b.len() && (b[i] == b'\\' || b[i] == b'/') {
            i += 1;
        }
        while i < b.len() && b[i] != b'\\' && b[i] != b'/' {
            i += 1;
        }
        return &path[..i];
    }
    ""
}

#[cfg(not(windows))]
fn volume_name(_path: &str) -> &str {
    ""
}

/// join mimics filepath.Join: elements joined with the host separator and
/// cleaned of duplicate separators (no ".." resolution is needed here).
pub(crate) fn join(parts: &[&str]) -> String {
    let mut out = String::new();
    let sep = std::path::MAIN_SEPARATOR;
    for part in parts {
        if part.is_empty() {
            continue;
        }
        if !out.is_empty() && !out.ends_with(sep) {
            out.push(sep);
        }
        out.push_str(part);
    }
    if out.is_empty() {
        return ".".to_string();
    }
    out
}

/// backupRoot is mairc's own directory for install backups, under the user's
/// home: mairc's default data directory on each OS plus install-backup. ""
/// without a home: then nothing is backed up.
pub(crate) fn backup_root(o: &Options) -> String {
    if o.home.is_empty() {
        return String::new();
    }
    match o.goos.as_str() {
        "darwin" => join(&[
            &o.home,
            "Library",
            "Application Support",
            "mairc",
            "install-backup",
        ]),
        "windows" => join(&[&o.home, "AppData", "Local", "mairc", "install-backup"]),
        _ => join(&[&o.home, ".local", "share", "mairc", "install-backup"]),
    }
}

/// parentDir is filepath.Dir for the absolute paths the installer handles.
pub(crate) fn parent_dir(path: &str) -> String {
    match Path::new(path).parent() {
        Some(p) => {
            let s = p.as_os_str().to_string_lossy();
            if s.is_empty() {
                ".".to_string()
            } else {
                s.into_owned()
            }
        }
        None => {
            if path.is_empty() {
                ".".to_string()
            } else {
                path.to_string()
            }
        }
    }
}

/// createdSuffix marks, in the backup directory, a file mairc created; its
/// content is the first directory mairc made for it ("" when the directory
/// was there).
pub(crate) const CREATED_SUFFIX: &str = ".created";

/// madeFile, in the backup directory, names the first directory install made
/// to hold it.
pub(crate) const MADE_FILE: &str = "made";

/// pruneDirs removes dir and its parents while they are empty, up to and
/// including stop, which must contain dir.
pub(crate) fn prune_dirs(dir: &str, stop: &str) {
    if !Path::new(dir).starts_with(Path::new(stop)) {
        return;
    }
    let mut d = dir.to_string();
    loop {
        if std::fs::remove_dir(&d).is_err() || d == stop {
            return;
        }
        let parent = parent_dir(&d);
        if parent == d {
            return;
        }
        d = parent;
    }
}

/// topMissing returns the outermost directory of dir's path that does not
/// exist yet ("" when dir exists).
pub(crate) fn top_missing(dir: &str) -> String {
    let mut top = String::new();
    let mut d = dir.to_string();
    loop {
        if Path::new(&d).exists() {
            return top;
        }
        top = d.clone();
        let parent = parent_dir(&d);
        if parent == d {
            return top;
        }
        d = parent;
    }
}

/// backup writes the original content once; an existing backup is never
/// overwritten.
pub(crate) fn backup(path: &Path, raw: &[u8], mode: u32) -> std::io::Result<()> {
    #[cfg(not(unix))]
    let _ = mode;
    use std::io::Write as _;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(mode);
    match opts.open(path) {
        Ok(mut f) => {
            f.write_all(raw)?;
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

// ---------------------------------------------------------------------------
// Install command and prompts

/// installUsage is `mairc install`'s usage line.
pub(crate) const INSTALL_USAGE: &str = "usage: mairc install [--only cli,...] [--user|--project] [--dry-run] [--yes] [--uninstall] [--print]";

/// Run parses `mairc install`'s flags and runs the install — Go's runInstall.
/// args excludes the command name. stdin/stdout/stderr are the process's.
/// Synchronous: it must not run inside the async runtime.
pub fn run(args: &[String]) -> i32 {
    let specs = [
        ("scope", false),
        ("user", true),
        ("project", true),
        ("only", false),
        ("dry-run", true),
        ("yes", true),
        ("print", true),
        ("uninstall", true),
        ("managed", true),
        ("private", false),
    ];
    let mut vals: Vec<Option<String>> = vec![None; specs.len()];
    let mut i = 0;
    let mut parse_failed = false;
    'outer: while i < args.len() {
        let a = &args[i];
        if a == "--" {
            i += 1;
            break;
        }
        if a.len() < 2 || !a.starts_with('-') {
            break;
        }
        let body = a.trim_start_matches('-');
        let (name, inline) = match body.find('=') {
            Some(p) => (&body[..p], Some(body[p + 1..].to_string())),
            None => (body, None),
        };
        let Some(idx) = specs.iter().position(|(n, _)| *n == name) else {
            parse_failed = true;
            break 'outer;
        };
        let is_bool = specs[idx].1;
        if is_bool {
            match inline {
                Some(v) => match parse_bool(&v) {
                    Some(b) => vals[idx] = Some(if b { "true" } else { "false" }.to_string()),
                    None => {
                        parse_failed = true;
                        break 'outer;
                    }
                },
                None => vals[idx] = Some("true".to_string()),
            }
        } else {
            let v = match inline {
                Some(v) => v,
                None => {
                    i += 1;
                    if i >= args.len() {
                        parse_failed = true;
                        break 'outer;
                    }
                    args[i].clone()
                }
            };
            if name == "private" && v != "required" {
                eprintln!("{PRIVATE_VALUE_USAGE}");
                return 2;
            }
            vals[idx] = Some(v);
        }
        i += 1;
    }
    let narg = args.len() - i;
    let get = |idx: usize| vals[idx].clone().unwrap_or_default();
    let flag = |idx: usize| vals[idx].as_deref() == Some("true");
    let (scope_flag, user, project, only, dry_run, yes, print_only, uninstall) = (
        vals[0].clone().unwrap_or_else(|| "user".to_string()),
        flag(1),
        flag(2),
        get(3),
        flag(4),
        flag(5),
        flag(6),
        flag(7),
    );
    let mut scope = scope_flag;
    if user {
        scope = "user".to_string();
    }
    if project {
        scope = "project".to_string();
    }
    let mut only_list: Vec<String> = Vec::new();
    for name in only.split(',') {
        let name = name.trim();
        if !name.is_empty() {
            only_list.push(name.to_string());
        }
    }
    if parse_failed || narg > 0 || (user && project) {
        eprintln!("{INSTALL_USAGE}");
        return 2;
    }

    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    let confirm: Option<ConfirmFn> = if !yes {
        let si = std::io::stdin();
        let so = std::io::stdout();
        Some(Arc::new(move |files: &[String]| {
            let mut r = si.lock();
            let mut w = so.lock();
            ask(&mut r, &mut w, files)
        }))
    } else {
        None
    };

    let binary = match std::env::current_exe().and_then(|p| std::path::absolute(&p)) {
        Ok(p) => p.to_string_lossy().into_owned(),
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let home = std::env::home_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    // Every CLI config records the binary's absolute path, so a binary in a
    // temporary or Downloads directory disappears with the next cleanup and
    // breaks every entry. install asks PrepareBinary once its selection
    // validates: offer a copy to a stable location first; --yes accepts
    // without asking, --dry-run warns but writes nothing.
    let prepare: PrepareFn = {
        let si = std::io::stdin();
        let so = std::io::stdout();
        let home2 = home.clone();
        Arc::new(move |binary: &str| -> Result<String, String> {
            let mut w = so.lock();
            if !unstable_dir(binary, &home2) {
                return Ok(binary.to_string());
            }
            let stable = stable_binary_path(&home2);
            if same_bytes(binary, &stable) {
                // an earlier install already copied this very binary
                return Ok(stable);
            }
            if dry_run {
                let _ = writeln!(
                    w,
                    "{binary} sits in a temporary or Downloads directory; it would be copied to {stable} first"
                );
                return Ok(stable);
            }
            let prompt = format!(
                "{binary} sits in a temporary or Downloads directory; the recorded path disappears with the next cleanup.\nCopy mairc to {stable} first? [y/N] "
            );
            let mut r = si.lock();
            if yes || ask_yes_no(&mut r, &mut w, &prompt) {
                copy_file(binary, &stable, 0o755).map_err(|e| e.to_string())?;
                let _ = writeln!(w, "copied {binary} to {stable}");
                return Ok(stable);
            }
            let _ = writeln!(
                w,
                "warning: every CLI config will record {binary} — install again from a stable path"
            );
            Ok(binary.to_string())
        })
    };

    let mut options = Options {
        binary,
        scope: scope.clone(),
        home: home.clone(),
        project: cwd.clone(),
        print: print_only,
        uninstall,
        managed: flag(8),
        private: vals[9].take(),
        only: only_list.clone(),
        dry_run,
        confirm,
        look_path: Some(Arc::new(|name| {
            which_in_path(name).ok_or_else(|| format!("{name} not found"))
        })),
        exec: Some(Arc::new(probe_exec)),
        goos: goos_name(),
        prepare_binary: Some(prepare),
    };
    let code = run_install(&mut options, &mut out);
    drop(out);

    if code == 0 && uninstall && !dry_run && !print_only && only_list.is_empty() {
        binary_stays(&stable_binary_path(&home), &mut std::io::stdout().lock());
    }
    if code == 0 && !uninstall && !dry_run && !print_only {
        // What was just written is checked as `mairc doctor` checks it; the
        // install's own result is the exit code.
        let _ = crate::doctor::check_setup(crate::doctor::SetupCheck {
            scope: scope.clone(),
            only: only_list.clone(),
            live: false,
            yes: false,
            after_install: true,
        });
    }
    code
}

fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// ask lists the files about to change and reads one yes/no answer; anything
/// but y or yes (end of input included) is no.
fn ask<R: std::io::BufRead, W: Write>(stdin: &mut R, out: &mut W, files: &[String]) -> bool {
    let _ = writeln!(out, "mairc will change:");
    for f in files {
        let _ = writeln!(out, "  {f}");
    }
    ask_yes_no(stdin, out, "Proceed? [y/N] ")
}

/// askYesNo prints prompt and reads one yes/no answer; anything but y or yes
/// (end of input included) is no.
fn ask_yes_no<R: std::io::BufRead, W: Write>(stdin: &mut R, out: &mut W, prompt: &str) -> bool {
    let _ = write!(out, "{prompt}");
    let _ = out.flush();
    let mut line = String::new();
    if stdin.read_line(&mut line).is_err() && line.is_empty() {
        return false;
    }
    matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
}

/// Find a client on PATH without running a probe from a relative search directory.
#[cfg(not(windows))]
pub(crate) fn which_in_path(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(md) = std::fs::metadata(&candidate)
                && md.is_file()
                && md.permissions().mode() & 0o111 != 0
            {
                return candidate
                    .is_absolute()
                    .then(|| candidate.to_string_lossy().into_owned());
            }
        }
        #[cfg(not(unix))]
        {
            if candidate.is_file() {
                return candidate
                    .is_absolute()
                    .then(|| candidate.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// Resolve client commands using the user's Windows executable extension order.
#[cfg(windows)]
pub(crate) fn which_in_path(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    let extensions = std::env::var("PATHEXT").unwrap_or_default();
    let dot = std::env::var_os("NoDefaultCurrentDirectoryInExePath").is_none();
    windows_lookup(name, std::env::split_paths(&path), &extensions, dot)
}

#[cfg(any(windows, test))]
fn windows_lookup(
    name: &str,
    dirs: impl Iterator<Item = std::path::PathBuf>,
    extensions: &str,
    check_current: bool,
) -> Option<String> {
    let extensions = if extensions.is_empty() {
        ".com;.exe;.bat;.cmd"
    } else {
        extensions
    };
    let mut names = Vec::new();
    if Path::new(name).extension().is_some() {
        names.push(name.to_owned());
    }
    for ext in extensions.split(';').filter(|s| !s.is_empty()) {
        names.push(format!(
            "{name}.{}",
            ext.trim_start_matches('.').to_lowercase()
        ));
    }
    let find = |dir: &Path| names.iter().map(|n| dir.join(n)).find(|p| p.is_file());
    // A local shadow of a program on PATH must never be executed as a probe.
    let mut relative = if check_current {
        find(Path::new("."))
    } else {
        None
    };
    for dir in dirs.filter(|p| !p.as_os_str().is_empty()) {
        let Some(file) = find(&dir) else { continue };
        if let Some(other) = &relative
            && other.canonicalize().ok()? != file.canonicalize().ok()?
        {
            return None;
        }
        if file.is_absolute() {
            return Some(file.to_string_lossy().into_owned());
        }
        relative = Some(file);
    }
    None
}

/// probeExec runs a CLI binary for install's variant probes
/// (install.Options.Exec), bounded so a hung binary cannot stall install.
/// Output is combined stdout+stderr, drained concurrently like Go's
/// CombinedOutput so a chatty binary cannot fill the pipe and stall.
pub(crate) fn probe_exec(name: &str, args: &[&str]) -> Result<String, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut child = Command::new(name)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut so = child.stdout.take().expect("piped");
    let mut se = child.stderr.take().expect("piped");
    let h_out = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = so.read_to_end(&mut buf);
        buf
    });
    let h_err = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = se.read_to_end(&mut buf);
        buf
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Ok(s),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err("timed out".to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => break Err(e.to_string()),
        }
    };
    let mut out = h_out.join().unwrap_or_default();
    out.extend(h_err.join().unwrap_or_default());
    match status {
        Ok(s) if s.success() => Ok(String::from_utf8_lossy(&out).into_owned()),
        Ok(s) => Err(exit_error(&s)),
        Err(e) => Err(e),
    }
}

/// exitError renders a failed ExitStatus the way Go's exec does: "exit
/// status N" or "signal: name".
pub(crate) fn exit_error(status: &std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            let name = match sig {
                1 => "hangup",
                2 => "interrupt",
                3 => "quit",
                6 => "abort",
                9 => "killed",
                11 => "segmentation fault",
                13 => "broken pipe",
                15 => "terminated",
                _ => "signal",
            };
            return format!("signal: {name}");
        }
    }
    format!("exit status {}", status.code().unwrap_or(-1))
}

/// unstableDir reports whether path sits in a directory a cleanup may empty:
/// the system temporary directory or the user's Downloads folder.
fn unstable_dir(path: &str, home: &str) -> bool {
    let Some(dir) = Path::new(path).parent() else {
        return false;
    };
    // Compare path components, including when TMPDIR already ends in a separator.
    [std::env::temp_dir(), Path::new(home).join("Downloads")]
        .iter()
        .any(|root| std::path::absolute(root).is_ok_and(|base| dir.starts_with(base)))
}

/// sameBytes reports whether both files exist and hold the same bytes.
fn same_bytes(a: &str, b: &str) -> bool {
    match (std::fs::read(a), std::fs::read(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// copyFile copies src to dst, creating dst's directory and giving dst mode.
/// The write goes beside the target and renames over it: writing into the
/// target itself fails with "text file busy" while an agent's shim or the
/// daemon runs from it; a rename replaces the name and leaves the running
/// copy alone.
fn copy_file(src: &str, dst: &str, mode: u32) -> std::io::Result<()> {
    #[cfg(not(unix))]
    let _ = mode;
    let dst_path = Path::new(dst);
    if let Some(dir) = dst_path.parent() {
        crate::create_dirs(dir, 0o750)?;
    }
    let b = std::fs::read(src)?;
    // The same binary is already there (a second install): nothing to copy.
    if let Ok(old) = std::fs::read(dst)
        && old == b
    {
        return Ok(());
    }
    let tmp = format!("{dst}.new");
    {
        use std::io::Write as _;
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        opts.mode(mode);
        let mut f = opts.open(&tmp)?;
        f.write_all(&b)?;
    }
    if let Err(e) = std::fs::rename(&tmp, dst) {
        let _ = std::fs::remove_file(&tmp);
        return Err(std::io::Error::new(
            e.kind(),
            format!(
                "{e} (is mairc running from {dst}? stop the agents that use it and install again)"
            ),
        ));
    }
    Ok(())
}

/// stableBinaryPath is where `mairc install` copies a binary that sits in an
/// unstable directory: the user's stable bin folder on each OS.
#[cfg(windows)]
fn stable_binary_path(home: &str) -> String {
    join(&[home, "bin", "mairc.exe"])
}

#[cfg(not(windows))]
fn stable_binary_path(home: &str) -> String {
    join(&[home, ".local", "bin", "mairc"])
}

/// binaryStays says, after a full uninstall, that mairc's own program file is
/// still there.
fn binary_stays(stable: &str, out: &mut dyn Write) {
    match std::fs::metadata(stable) {
        Ok(info) if !info.is_dir() => {
            let _ = writeln!(
                out,
                "the mairc program itself stays at {stable}: delete that file to remove mairc completely"
            );
        }
        _ => {}
    }
}

/// goosName maps std::env::consts::OS to Go's runtime.GOOS values the table
/// checks ("darwin", "windows", else linux rules).
fn goos_name() -> String {
    match std::env::consts::OS {
        "macos" => "darwin".to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn base_opts(home: &std::path::Path) -> Options {
        Options {
            binary: "/bin/mairc".to_string(),
            scope: "user".to_string(),
            home: home.to_string_lossy().into_owned(),
            project: home.join("proj").to_string_lossy().into_owned(),
            goos: "linux".to_string(),
            look_path: Some(Arc::new(|_| Err("nf".to_string()))),
            ..Default::default()
        }
    }

    fn run_opts(o: &mut Options) -> (i32, String) {
        let mut buf = Vec::new();
        let code = run_install(o, &mut buf);
        // Normalize to '/' so path assertions hold on Windows too.
        (code, String::from_utf8_lossy(&buf).replace('\\', "/"))
    }

    #[test]
    fn usage_errors_exit_2() {
        let tmp = tempfile::tempdir().unwrap();
        let mut o = base_opts(tmp.path());
        o.binary = "relative/mairc".to_string();
        let (code, out) = run_opts(&mut o);
        assert_eq!(code, 2);
        assert!(out.contains("absolute path"), "{out}");
        let mut o = base_opts(tmp.path());
        o.scope = "bogus".to_string();
        let (code, _) = run_opts(&mut o);
        assert_eq!(code, 2);
        let mut o = base_opts(tmp.path());
        o.only = vec!["nosuchcli".to_string()];
        let (code, out) = run_opts(&mut o);
        assert_eq!(code, 2);
        assert!(out.contains("unknown CLI nosuchcli"), "{out}");
    }

    #[test]
    fn print_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let mut o = base_opts(tmp.path());
        o.print = true;
        let (code, out) = run_opts(&mut o);
        assert_eq!(code, 0);
        assert!(out.contains("Claude Code MCP server"), "{out}");
        assert!(out.contains("mcpServers"), "{out}");
        assert!(out.contains("Other agent CLIs"), "{out}");
        assert!(!tmp.path().join(".claude.json").exists());
    }

    #[test]
    fn private_install_rejects_invalid_options_before_preparation() {
        let tmp = tempfile::tempdir().unwrap();
        for (managed, uninstall, private, error) in [
            (
                false,
                false,
                "required",
                "--private=required requires --managed",
            ),
            (true, false, "", "--private must be required"),
            (true, false, "optional", "--private must be required"),
            (
                true,
                true,
                "required",
                "--private and --uninstall cannot be combined",
            ),
        ] {
            let mut o = base_opts(tmp.path());
            o.only = vec!["codex".into()];
            o.managed = managed;
            o.private = Some(private.into());
            o.uninstall = uninstall;
            o.prepare_binary = Some(Arc::new(|_| panic!("invalid flags reached preparation")));
            assert_eq!(run_opts(&mut o), (2, format!("usage: {error}\n")));
            assert!(tmp.path().read_dir().unwrap().next().is_none());
        }
        // An unsupported value must be rejected even if a later flag is valid.
        let args = [
            "--print",
            "--managed",
            "--private=optional",
            "--private=required",
        ]
        .map(str::to_owned);
        assert_eq!(run(&args), 2);
    }

    #[test]
    fn private_print_and_dry_run_leave_no_files() {
        let tmp = tempfile::tempdir().unwrap();
        let mut o = base_opts(tmp.path());
        o.only = vec!["codex".into()];
        o.binary = "/tools with spaces/mairc".into();
        o.managed = true;
        o.private = Some("required".into());
        o.print = true;
        let (code, out) = run_opts(&mut o);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("\"--managed-private=claude\""), "{out}");
        assert!(
            out.contains("hook --client claude --managed-private=claude"),
            "{out}"
        );
        assert!(
            out.contains("'/tools with spaces/mairc' stdio --managed-private=<family>"),
            "{out}"
        );
        assert!(!out.contains("--managed-cli"), "{out}");

        o.print = false;
        o.dry_run = true;
        let (code, out) = run_opts(&mut o);
        assert_eq!(code, 0, "{out}");
        assert!(
            out.contains("args = [\"stdio\", \"--managed-private=codex\"]"),
            "{out}"
        );
        assert!(
            out.contains("hook --client claude --managed-private=codex"),
            "{out}"
        );
        assert!(tmp.path().read_dir().unwrap().next().is_none());
    }

    #[test]
    fn grok_adds_session_start_for_managed_hooks_only() {
        let tmp = tempfile::tempdir().unwrap();
        let mut opts = base_opts(tmp.path());
        opts.only = vec!["grok".into()];
        let path = std::path::Path::new(&opts.home).join(".grok/hooks/mairc.json");

        let (code, out) = run_opts(&mut opts);
        assert_eq!(code, 0, "{out}");
        let legacy = std::fs::read_to_string(&path).unwrap();
        assert!(legacy.contains("PostToolUse"));
        assert!(!legacy.contains("SessionStart"));

        opts.managed = true;
        let (code, out) = run_opts(&mut opts);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("--tools search_tool,use_tool"), "{out}");
        let installed = std::fs::read_to_string(&path).unwrap();
        assert!(installed.contains("SessionStart"));
        assert_eq!(installed.matches("--managed-cli=grok").count(), 2);

        opts.managed = false;
        let (code, out) = run_opts(&mut opts);
        assert_eq!(code, 0, "{out}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), installed);

        opts.uninstall = true;
        let (code, out) = run_opts(&mut opts);
        assert_eq!(code, 0, "{out}");
        if let Ok(remaining) = std::fs::read_to_string(&path) {
            assert!(!remaining.contains("SessionStart"));
            assert!(!remaining.contains("PostToolUse"));
        }
    }

    #[test]
    fn agy_preview_explains_pending_linux_wrapper() {
        let tmp = tempfile::tempdir().unwrap();
        let notice = "agy: automatic managed chat requires a dedicated native agy or antigravity process. Launchers that run agy-real stay pending.";
        for (platform, managed, private, notices) in [
            ("linux", false, None, 0),
            ("linux", true, None, 1),
            ("linux", true, Some("required"), 1),
            ("darwin", true, Some("required"), 0),
            ("windows", true, Some("required"), 0),
        ] {
            let mut options = base_opts(tmp.path());
            options.goos = platform.into();
            if platform == "windows" {
                options.binary = r"C:\bin\mairc.exe".into();
            }
            options.only = vec!["agy".into()];
            options.dry_run = true;
            options.managed = managed;
            options.private = private.map(str::to_owned);
            let (code, output) = run_opts(&mut options);
            assert_eq!(code, 0, "{platform}: {output}");
            assert_eq!(
                output.lines().filter(|line| *line == notice).count(),
                notices,
                "{platform}: {output}"
            );
            assert!(tmp.path().read_dir().unwrap().next().is_none());
        }
    }

    #[test]
    fn every_family_upgrades_to_private_and_keeps_it_on_reinstall() {
        let clients = clis::clis();
        let tags: std::collections::BTreeMap<String, [String; 2]> = serde_json::from_str(
            include_str!("../testdata/vectors/install/managed-argv.json"),
        )
        .unwrap();
        assert_eq!(clients.len(), tags.len());
        for client in clients {
            let tmp = tempfile::tempdir().unwrap();
            let mut o = base_opts(tmp.path());
            o.only = vec![client.name.into()];
            o.managed = true;

            let (code, out) = run_opts(&mut o);
            assert_eq!(code, 0, "{}: {out}", client.name);
            let [managed, protected] = tags[client.name].clone();
            let files = (client.files)("user", &o);
            let mut tagged = Vec::new();
            for f in &files {
                let plugin = f.block.as_ref().is_some_and(|block| block.plugin);
                let toml = f
                    .block
                    .as_ref()
                    .is_some_and(|block| !block.conflicts.is_empty());
                let commands = usize::from(f.server.is_some() && !f.named_hook)
                    + usize::from(toml)
                    + usize::from(plugin)
                    + if f.named_hook {
                        AGY_HOOK_EVENTS.len()
                    } else {
                        0
                    }
                    + f.hooks
                        .as_ref()
                        .map_or(0, |spec| spec.selected_events(true).count());
                if commands == 0 {
                    continue;
                }
                let contents = std::fs::read_to_string(&f.path).unwrap();
                if plugin {
                    assert!(
                        contents.contains(&format!("const MANAGED_CLI = \"{}\";", client.name))
                    );
                    assert!(contents.contains("if (MANAGED_CLI) return;"));
                } else {
                    assert_eq!(contents.matches(&managed).count(), commands, "{}", f.path);
                }
                assert!(!contents.contains(&protected), "{}", f.path);
                tagged.push((f, commands, plugin));
            }

            o.private = Some("required".into());
            let (code, out) = run_opts(&mut o);
            assert_eq!(code, 0, "{}: {out}", client.name);
            for (f, commands, plugin) in &tagged {
                let contents = std::fs::read_to_string(&f.path).unwrap();
                assert_eq!(
                    contents.matches(&protected).count(),
                    *commands,
                    "{}",
                    f.path
                );
                assert!(!contents.contains(&managed), "{}", f.path);
                if *plugin {
                    assert!(contents.contains("if (MANAGED_CLI) return;"));
                    assert!(contents.contains(
                        "[\"hook\", \"--client\", \"plain\", \"--event\", event, MANAGED_CLI]"
                    ));
                }
            }

            for (managed_flag, private) in
                [(true, Some("required".into())), (true, None), (false, None)]
            {
                o.managed = managed_flag;
                o.private = private;
                let (code, out) = run_opts(&mut o);
                assert_eq!(code, 0, "{}: {out}", client.name);
                assert!(out.contains("already installed"), "{}: {out}", client.name);
            }

            o.uninstall = true;
            let (code, out) = run_opts(&mut o);
            assert_eq!(code, 0, "{}: {out}", client.name);
            for f in &files {
                assert!(!Path::new(&f.path).exists(), "{}", f.path);
            }
        }
    }

    #[test]
    fn repeats_repair_a_mixed_codex_install_from_either_private_tag() {
        for downgraded in [".codex/config.toml", ".codex/hooks.json"] {
            let tmp = tempfile::tempdir().unwrap();
            let mut o = base_opts(tmp.path());
            o.only = vec!["codex".into()];
            o.binary = "/tools with 'quotes'/mairc".into();
            o.managed = true;
            o.private = Some("required".into());
            assert_eq!(run_opts(&mut o).0, 0);
            let path = tmp.path().join(downgraded);
            let original = std::fs::read_to_string(&path).unwrap();
            std::fs::write(
                &path,
                original.replace("--managed-private=codex", "--managed-cli=codex"),
            )
            .unwrap();
            o.private = None;
            o.managed = false;
            assert_eq!(run_opts(&mut o).0, 0);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        }
    }

    #[test]
    fn install_claude_then_uninstall_restores() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let mut o = base_opts(home);
        o.only = vec!["claude".to_string()];
        // install
        let (code, out) = run_opts(&mut o);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("updated "), "{out}");
        let mcp = home.join(".claude.json");
        let settings = home.join(".claude/settings.json");
        let skill = home.join(".claude/skills/mairc/SKILL.md");
        let mcp_text = std::fs::read_to_string(&mcp).unwrap();
        assert!(mcp_text.contains("\"mairc\""), "{mcp_text}");
        assert!(mcp_text.contains("/bin/mairc"), "{mcp_text}");
        let settings_text = std::fs::read_to_string(&settings).unwrap();
        assert!(
            settings_text.contains("hook --client claude"),
            "{settings_text}"
        );
        assert!(skill.exists());
        // second install: nothing changes
        let (code2, out2) = run_opts(&mut o);
        assert_eq!(code2, 0, "{out2}");
        assert!(out2.contains("already installed"), "{out2}");
        // uninstall
        o.uninstall = true;
        let (code3, out3) = run_opts(&mut o);
        assert_eq!(code3, 0, "{out3}");
        assert!(out3.contains("removed "), "{out3}");
        // mairc created all three -> all removed, dirs pruned
        assert!(!mcp.exists(), "mcp should be gone");
        assert!(!settings.exists());
        assert!(!skill.exists());
        assert!(
            !home.join(".claude").exists(),
            ".claude dir should be pruned"
        );
        // backup tree dropped too
        assert!(!home.join(".local/share/mairc/install-backup").exists());
    }

    #[test]
    fn install_preserves_user_content_and_backup_restores() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let mcp = home.join(".claude.json");
        std::fs::write(
            &mcp,
            "{\n  \"mcpServers\": {\"other\": {\"command\": \"x\"}},\n  \"theme\": \"dark\"\n}\n",
        )
        .unwrap();
        let mut o = base_opts(home);
        o.only = vec!["claude".to_string()];
        let (code, out) = run_opts(&mut o);
        assert_eq!(code, 0, "{out}");
        let text = std::fs::read_to_string(&mcp).unwrap();
        assert!(text.contains("\"other\""), "{text}");
        assert!(text.contains("\"theme\": \"dark\""), "{text}");
        assert!(text.contains("\"mairc\""), "{text}");
        // uninstall restores the original bytes exactly
        o.uninstall = true;
        let (code2, _) = run_opts(&mut o);
        assert_eq!(code2, 0);
        assert_eq!(
            std::fs::read(&mcp).unwrap(),
            b"{\n  \"mcpServers\": {\"other\": {\"command\": \"x\"}},\n  \"theme\": \"dark\"\n}\n"
        );
    }

    #[test]
    fn dry_run_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let mut o = base_opts(tmp.path());
        o.only = vec!["claude".to_string()];
        o.dry_run = true;
        let (code, out) = run_opts(&mut o);
        assert_eq!(code, 0, "{out}");
        assert!(out.matches("would update").count() >= 2, "{out}");
        assert!(!out.contains("\n\nwould update"), "{out}");
        assert!(!tmp.path().join(".claude.json").exists());
    }

    #[test]
    fn declined_confirm_changes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let mut o = base_opts(tmp.path());
        o.only = vec!["claude".to_string()];
        o.confirm = Some(Arc::new(|_| false));
        let (code, out) = run_opts(&mut o);
        assert_eq!(code, 1);
        assert!(out.contains("nothing changed"), "{out}");
        assert!(!tmp.path().join(".claude.json").exists());
    }

    #[test]
    fn accepted_confirm_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let mut o = base_opts(tmp.path());
        o.only = vec!["claude".to_string()];
        o.confirm = Some(Arc::new(|_| true));
        let (code, out) = run_opts(&mut o);
        assert_eq!(code, 0, "{out}");
        assert!(tmp.path().join(".claude.json").exists());
    }

    #[test]
    fn invalid_json_file_skips_cli_with_problem() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        std::fs::write(home.join(".claude.json"), "{broken").unwrap();
        let mut o = base_opts(home);
        o.only = vec!["claude".to_string()];
        let (code, out) = run_opts(&mut o);
        assert_eq!(code, 1);
        assert!(out.contains("cannot parse"), "{out}");
        assert!(out.contains("summary:"), "{out}");
        // the broken file is untouched
        assert_eq!(
            std::fs::read_to_string(home.join(".claude.json")).unwrap(),
            "{broken"
        );
    }

    #[test]
    fn shell_word_quotes() {
        assert_eq!(shell_word("/bin/mairc"), "/bin/mairc");
        assert_eq!(shell_word("/a b/mairc"), "'/a b/mairc'");
        assert_eq!(shell_word("/o'neil/mairc"), "'/o'\"'\"'neil/mairc'");
        assert_eq!(shell_word("C:\\mairc.exe"), "'C:\\mairc.exe'");
    }

    #[test]
    fn is_our_hook_recognizes_forms() {
        let mk = |command: &str, args: Option<&[&str]>| {
            let mut pairs = vec![("command", ordered::str_node(command))];
            if let Some(a) = args {
                pairs.push((
                    "args",
                    ordered::array(a.iter().map(|s| ordered::str_node(s)).collect()),
                ));
            }
            ordered::object(&pairs)
        };
        // exec form
        assert!(is_our_hook(&mk(
            "/bin/mairc",
            Some(&["hook", "--client", "claude"])
        )));
        // single-quoted shell form: only ours when the binary needs quoting
        // (a space), matching Go's shellWord round-trip.
        assert!(is_our_hook(&mk(
            "'/Users/a b/bin/mairc' hook --client claude",
            None
        )));
        assert!(!is_our_hook(&mk("'/bin/mairc' hook --client claude", None)));
        // double-quoted windows form
        assert!(is_our_hook(&mk(
            "\"C:\\mairc.exe\" hook --client claude",
            None
        )));
        // bare form
        assert!(is_our_hook(&mk("/bin/mairc hook --client claude", None)));
        // not ours
        assert!(!is_our_hook(&mk("/bin/other hook --client claude", None)));
        assert!(!is_our_hook(&mk("/bin/mairc2 hook", None)));
        assert!(!is_our_hook(&mk("echo hi", None)));
    }

    #[test]
    fn hook_ownership_forms() {
        let mk = |command: &str, args: Option<&[&str]>| {
            let mut pairs = vec![("command", ordered::str_node(command))];
            if let Some(a) = args {
                pairs.push((
                    "args",
                    ordered::array(a.iter().map(|s| ordered::str_node(s)).collect()),
                ));
            }
            ordered::object(&pairs)
        };
        for (name, h, ours) in [
            (
                "windows quoted",
                mk("\"C:\\Users\\a b\\mairc.exe\" hook --client claude", None),
                true,
            ),
            (
                "windows quoted, agy",
                mk(
                    "\"C:\\x\\mairc.exe\" hook --client agy --event BeforeAgent",
                    None,
                ),
                true,
            ),
            (
                "old exec form",
                mk(
                    "C:\\Users\\a b\\mairc.exe",
                    Some(&["hook", "--client", "claude"]),
                ),
                true,
            ),
            (
                "single-quoted",
                mk("'/Users/a b/bin/mairc' hook --client claude", None),
                true,
            ),
            (
                "bare unix path",
                mk("/opt/mairc/bin/mairc hook --client claude", None),
                true,
            ),
            (
                "another program, quoted",
                mk("\"C:\\x\\other.exe\" hook --client claude", None),
                false,
            ),
            (
                "quoted mairc, other subcommand",
                mk("\"C:\\x\\mairc.exe\" version", None),
                false,
            ),
            (
                "quoted mairc, hookish word",
                mk("\"C:\\x\\mairc.exe\" hooks", None),
                false,
            ),
            (
                "unterminated quote",
                mk("\"C:\\x\\mairc.exe hook --client claude", None),
                false,
            ),
        ] {
            assert_eq!(is_our_hook(&h), ours, "{name}");
        }
    }

    #[test]
    fn windows_lookup_obeys_path_and_pathext_order() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("one");
        let second = temp.path().join("two");
        for dir in [&first, &second] {
            std::fs::create_dir(dir).unwrap();
        }
        let lookup = |ext| {
            windows_lookup(
                "client",
                [first.clone(), second.clone()].into_iter(),
                ext,
                false,
            )
        };
        std::fs::write(second.join("client.exe"), []).unwrap();
        std::fs::write(first.join("client.cmd"), []).unwrap();
        assert_eq!(
            lookup("").unwrap(),
            first.join("client.cmd").to_string_lossy()
        );
        std::fs::write(first.join("client.exe"), []).unwrap();
        assert_eq!(
            lookup("").unwrap(),
            first.join("client.exe").to_string_lossy()
        );
        assert_eq!(
            lookup("CMD;.EXE").unwrap(),
            first.join("client.cmd").to_string_lossy()
        );
        assert_eq!(lookup(".bat"), None);
    }

    #[test]
    fn backup_root_per_os() {
        let mut o = base_opts(std::path::Path::new("/home/u"));
        o.goos = "linux".to_string();
        assert_eq!(
            backup_root(&o),
            join(&["/home/u", ".local", "share", "mairc", "install-backup"])
        );
        o.goos = "darwin".to_string();
        assert_eq!(
            backup_root(&o),
            join(&[
                "/home/u",
                "Library",
                "Application Support",
                "mairc",
                "install-backup"
            ])
        );
        o.goos = "windows".to_string();
        assert_eq!(
            backup_root(&o),
            join(&["/home/u", "AppData", "Local", "mairc", "install-backup"])
        );
        o.home = String::new();
        assert_eq!(backup_root(&o), "");
    }

    #[test]
    fn windows_binary_detection() {
        assert!(windows_binary("C:\\mairc.exe"));
        assert!(windows_binary("C:/mairc.exe"));
        assert!(windows_binary("\\\\server\\share\\mairc.exe"));
        assert!(!windows_binary("/bin/mairc"));
        assert!(!windows_binary("./mairc"));
    }

    #[test]
    fn temporary_and_download_directories_match_whole_components() {
        let temp = std::env::temp_dir();
        let home = temp.with_file_name("mairc-stable-home").join("tester");
        let test = |path: &Path| unstable_dir(path.to_str().unwrap(), home.to_str().unwrap());
        for path in [
            temp.join("mairc"),
            temp.join("x/mairc"),
            home.join("Downloads/mairc"),
            home.join("Downloads/dl/mairc"),
        ] {
            assert!(test(&path), "{}", path.display());
        }
        for path in ["go/bin/mairc", ".local/bin/mairc", "Downloads-mirror/mairc"] {
            assert!(!test(&home.join(path)), "{path}");
        }
    }

    #[test]
    fn binary_copy_skips_identical_bytes_and_replaces_an_open_program_safely() {
        use std::io::Read as _;
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("mairc");
        let dst = temp.path().join("new/dir/mairc");
        let copy = || copy_file(source.to_str().unwrap(), dst.to_str().unwrap(), 0o755);
        std::fs::write(&source, b"binary-bytes").unwrap();
        copy().unwrap();
        let mut old = std::fs::File::open(&dst).unwrap();
        copy().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                old.metadata().unwrap().ino(),
                std::fs::metadata(&dst).unwrap().ino()
            );
        }
        std::fs::write(&source, b"newer-binary").unwrap();
        if let Err(e) = copy() {
            #[cfg(not(windows))]
            panic!("replacing an open executable failed: {e}");
            #[cfg(windows)]
            {
                assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
                assert_eq!(std::fs::read(&dst).unwrap(), b"binary-bytes");
                drop(old);
                copy().unwrap();
            }
        } else {
            let mut bytes = Vec::new();
            old.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, b"binary-bytes");
        }
        assert_eq!(std::fs::read(&dst).unwrap(), b"newer-binary");
        assert!(!dst.with_extension("new").exists());
    }

    #[test]
    fn prepare_binary_copies_unstable() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().to_string_lossy().into_owned();
        // binary inside temp dir -> unstable
        let unstable = std::env::temp_dir().join(format!("mairc-test-{}", std::process::id()));
        std::fs::create_dir_all(&unstable).unwrap();
        let bin = unstable.join("mairc");
        std::fs::write(&bin, b"#!/bin/sh\n").unwrap();
        let stable = stable_binary_path(&home);
        copy_file(bin.to_str().unwrap(), &stable, 0o755).unwrap();
        assert_eq!(std::fs::read(&stable).unwrap(), b"#!/bin/sh\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&stable).unwrap().permissions().mode() & 0o777,
                0o755
            );
        }
        // unstable_dir sees temp dir
        assert!(unstable_dir(bin.to_str().unwrap(), &home));
        assert!(!unstable_dir("/usr/local/bin/mairc", &home));
        let _ = std::fs::remove_dir_all(&unstable);
    }

    #[test]
    fn top_missing_and_prune_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let s = |p: &std::path::Path| p.to_string_lossy().into_owned();
        let deep = base.join("a/b/c");
        // nothing exists: the outermost missing directory is reported
        assert_eq!(top_missing(&s(&deep)), s(&base.join("a")));
        std::fs::create_dir_all(base.join("a/b")).unwrap();
        // only the leaf is missing now
        assert_eq!(top_missing(&s(&deep)), s(&deep));
        std::fs::create_dir_all(&deep).unwrap();
        assert_eq!(top_missing(&s(&deep)), "");
        // pruneDirs removes each empty dir up to and including stop when it
        // is empty; keep a file so base itself survives.
        std::fs::write(base.join("keep.txt"), "x").unwrap();
        prune_dirs(&s(&deep), &s(base));
        assert!(!base.join("a").exists());
        assert!(base.exists());
    }

    #[test]
    fn short_diff_shows_changed_region() {
        let before = b"line1\nline2\nline3\n";
        let after = b"line1\nCHANGED\nline3\n";
        let d = short_diff(before, after);
        assert!(d.contains("- line2"), "{d}");
        assert!(d.contains("+ CHANGED"), "{d}");
        assert!(!d.contains("line1"), "{d}");
        assert!(!d.contains("line3"), "{d}");
    }
}

#[test]
fn ask_accepts_only_yes() {
    for (input, want) in [
        ("y\n", true),
        ("YES\n", true),
        ("yes\n", true),
        ("n\n", false),
        ("\n", false),
        ("", false),
        ("yep\n", false),
    ] {
        let mut input = std::io::Cursor::new(input.as_bytes().to_vec());
        let mut out: Vec<u8> = Vec::new();
        let got = ask(&mut input, &mut out, &["/h/.claude.json".to_string()]);
        assert_eq!(got, want, "ask({input:?})");
        assert_eq!(
            String::from_utf8_lossy(&out),
            "mairc will change:\n  /h/.claude.json\nProceed? [y/N] ",
            "ask({input:?}) prompt"
        );
    }
}

/// Check command quoting and byte-for-byte restoration after uninstall.
#[test]
fn platform_hook_paths_and_merge() {
    for (name, binary, command) in [
        (
            "linux unchanged",
            "/opt/mairc/bin/mairc",
            "/opt/mairc/bin/mairc hook --client claude",
        ),
        (
            "mac spaces",
            "/Users/a b/bin/mairc",
            "'/Users/a b/bin/mairc' hook --client claude",
        ),
        (
            "mac apostrophe",
            "/Users/O'Neil/bin/mairc",
            "'/Users/O'\"'\"'Neil/bin/mairc' hook --client claude",
        ),
        (
            "mac shell characters",
            "/Users/a $HOME & b/bin/mairc",
            "'/Users/a $HOME & b/bin/mairc' hook --client claude",
        ),
        (
            "windows drive",
            "C:\\Users\\a b\\bin\\mairc.exe",
            "\"C:\\Users\\a b\\bin\\mairc.exe\" hook --client claude",
        ),
        (
            "windows forward slash",
            "C:/Users/a b/bin/mairc.exe",
            "\"C:/Users/a b/bin/mairc.exe\" hook --client claude",
        ),
        (
            "windows shell characters",
            "C:\\Users\\a '$HOME & %TEMP%\\mairc.exe",
            "\"C:\\Users\\a '$HOME & %TEMP%\\mairc.exe\" hook --client claude",
        ),
        (
            "windows UNC",
            "\\\\server\\share\\a b\\mairc.exe",
            "\"\\\\server\\share\\a b\\mairc.exe\" hook --client claude",
        ),
        (
            "windows UNC forward slash",
            "//server/share/mairc.exe",
            "\"//server/share/mairc.exe\" hook --client claude",
        ),
    ] {
        let h = hook_handler(binary);
        let (got_command, ok) = h
            .get("command")
            .map(|n| n.string_value())
            .unwrap_or_default();
        assert!(ok, "{name}: no command");
        assert_eq!(got_command, command, "{name}");
        assert!(h.get("args").is_none(), "{name}: args present");
        let timeout = h.get("timeout").expect("no timeout");
        assert_eq!(timeout.kind, ordered::Kind::Scalar, "{name}: timeout kind");
        assert_eq!(
            String::from_utf8_lossy(&timeout.raw),
            "5",
            "{name}: timeout"
        );
    }
}

#[cfg(test)]
mod acceptance {
    //! Ports of the Go acceptance cases that need no subprocess: the golden
    //! vectors in testdata/vectors/install, merge/backup/uninstall and the
    //! per-OS rules. Every fixture lives in a fresh tempdir.
    use super::*;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    const TEST_BINARY: &str = "/opt/mairc/bin/mairc";
    const GOLD_USER_MCP: &str = include_str!("../testdata/vectors/install/user-claude.json");
    const GOLD_USER_SETTINGS: &str = include_str!("../testdata/vectors/install/user-settings.json");
    const GOLD_PROJECT_MCP: &str = include_str!("../testdata/vectors/install/project-mcp.json");
    const GOLD_PROJECT_SETTINGS: &str =
        include_str!("../testdata/vectors/install/project-settings.json");
    const GOLD_PRINT: &str = include_str!("../testdata/vectors/install/print.txt");
    const SKILL_MD: &str = include_str!("../skills/mairc/SKILL.md");

    /// otherMCP is a user config with another server, another top-level key
    /// and a non-trivial array.
    const OTHER_MCP: &str = r#"{
  "theme": "dark",
  "mcpServers": {
    "other": {
      "command": "/usr/bin/other",
      "args": [
        "serve"
      ]
    }
  },
  "zeta": [
    1,
    2.50
  ]
}
"#;

    /// otherSettings is a user settings file with other hooks on the same
    /// events mairc writes to.
    const OTHER_SETTINGS: &str = r#"{
  "model": "opus",
  "hooks": {
    "PostToolUse": [
      {
        "matcher": "Edit|Write",
        "hooks": [
          {
            "type": "command",
            "command": "/usr/local/bin/lint <files> & \"check\""
          }
        ]
      }
    ],
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "notify-send done"
          }
        ]
      }
    ]
  },
  "permissions": {
    "allow": []
  }
}
"#;

    fn opts(home: &Path, project: &Path) -> Options {
        Options {
            binary: TEST_BINARY.to_string(),
            scope: "user".to_string(),
            home: home.to_string_lossy().into_owned(),
            project: project.to_string_lossy().into_owned(),
            goos: "linux".to_string(),
            look_path: Some(Arc::new(|_| Err("nf".to_string()))),
            ..Default::default()
        }
    }

    fn run(o: &mut Options) -> (i32, String) {
        let mut buf = Vec::new();
        let code = run_install(o, &mut buf);
        (code, String::from_utf8_lossy(&buf).into_owned())
    }

    #[test]
    fn every_client_merges_and_restores_existing_files_in_both_scopes() {
        let sample = |format| match format {
            Format::Json => (
                "{\n  \"keep\": {\n    \"a\": 1\n  }\n}\n",
                "{\n  \"keep\": {\n    \"a\": 1\n  },\n",
            ),
            Format::Block => (
                "model = \"o4\"\n\n[mcp_servers.other]\ncommand = \"other\"\n",
                "model = \"o4\"\n\n[mcp_servers.other]\ncommand = \"other\"\n\n",
            ),
            Format::File => (
                "---\nname: mairc\ndescription: an old hand copy\n---\n",
                "---\nname: mairc\n",
            ),
        };
        for client in clis::clis() {
            for scope in ["user", "project"] {
                let tmp = tempfile::tempdir().unwrap();
                let mut o = opts(&tmp.path().join("home"), &tmp.path().join("project"));
                o.only = vec![client.name.into()];
                o.scope = scope.into();
                let files = (client.files)(scope, &o);
                if files.is_empty() {
                    continue;
                }
                for spec in &files {
                    let path = Path::new(&spec.path);
                    assert!(path.starts_with(tmp.path()));
                    write(path, sample(spec.format).0);
                }
                let (code, output) = run(&mut o);
                assert_eq!(code, 0, "{output}");
                assert_eq!(output.matches("updated ").count(), files.len(), "{output}");
                for spec in &files {
                    let content = std::fs::read_to_string(&spec.path).unwrap();
                    let marker = if let Some(block) = &spec.block {
                        block.begin.as_str()
                    } else if spec.format == Format::File {
                        spec.content.as_str()
                    } else {
                        TEST_BINARY
                    };
                    assert!(
                        content.starts_with(sample(spec.format).1) && content.contains(marker),
                        "{} {scope}: {content}",
                        client.name
                    );
                }
                assert_eq!(run(&mut o), (0, "already installed\n".into()));
                o.uninstall = true;
                assert_eq!(run(&mut o).0, 0);
                for spec in &files {
                    assert_eq!(
                        read(Path::new(&spec.path)),
                        sample(spec.format).0.as_bytes(),
                        "{}",
                        spec.path
                    );
                }
            }
        }
    }

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn read(path: &Path) -> Vec<u8> {
        std::fs::read(path).unwrap()
    }

    /// Use the native separators the installer prints for each output path.
    fn dp(p: &Path) -> String {
        p.components()
            .collect::<PathBuf>()
            .to_string_lossy()
            .into_owned()
    }

    /// tree lists every file and directory under root as a sorted,
    /// slash-separated relative path (directories end in '/'), like the Go
    /// helper of the same name.
    fn tree(root: &Path) -> Vec<String> {
        fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) {
            let Ok(rd) = std::fs::read_dir(dir) else {
                return;
            };
            let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            entries.sort();
            for p in entries {
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                let r = if rel.is_empty() {
                    name
                } else {
                    format!("{rel}/{name}")
                };
                if p.is_dir() {
                    out.push(format!("{r}/"));
                    walk(&p, &r, out);
                } else {
                    out.push(r);
                }
            }
        }
        let mut out = Vec::new();
        walk(root, "", &mut out);
        out.sort();
        out
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// TestFreshInstallMatchesGoldenFilesForBothScopes.
    #[test]
    fn fresh_install_matches_golden_files_for_both_scopes() {
        for project_scope in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("home");
            let project = tmp.path().join("proj");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&project).unwrap();
            let mut o = opts(&home, &project);
            if project_scope {
                o.scope = "project".to_string();
            }
            o.only = vec!["claude".to_string()];
            let (code, out) = run(&mut o);
            assert_eq!(code, 0, "{out}");
            let (mcp, set) = if project_scope {
                (
                    project.join(".mcp.json"),
                    project.join(".claude/settings.json"),
                )
            } else {
                (
                    home.join(".claude.json"),
                    home.join(".claude/settings.json"),
                )
            };
            let skill = home.join(".claude/skills/mairc/SKILL.md");
            let mut want = format!("updated {}\nupdated {}\n", dp(&mcp), dp(&set));
            if !project_scope {
                want += &format!("updated {}\n", dp(&skill));
            }
            assert_eq!(out, want, "scope project={project_scope}");
            let (gold_mcp, gold_set) = if project_scope {
                (GOLD_PROJECT_MCP, GOLD_PROJECT_SETTINGS)
            } else {
                (GOLD_USER_MCP, GOLD_USER_SETTINGS)
            };
            assert_eq!(read(&mcp), gold_mcp.as_bytes(), "{}", dp(&mcp));
            assert_eq!(read(&set), gold_set.as_bytes(), "{}", dp(&set));
            if !project_scope {
                assert_eq!(read(&skill), SKILL_MD.as_bytes());
            }
            #[cfg(unix)]
            for p in [&mcp, &set] {
                assert_eq!(mode_of(p), 0o600, "{}", dp(p));
            }
        }
    }

    /// TestPrintMatchesGoldenAndWritesNoFile.
    #[test]
    fn print_matches_golden_and_writes_no_file() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let mut o = opts(&home, &project);
        o.print = true;
        let (code, out) = run(&mut o);
        assert_eq!(code, 0);
        assert_eq!(out, GOLD_PRINT);
        assert!(tree(&home).is_empty());
        assert!(tree(&project).is_empty());
    }

    /// TestANewBinaryPathUpdatesOurEntriesInPlace.
    #[test]
    fn new_binary_path_updates_our_entries_in_place() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let mut o = opts(&home, &project);
        o.binary = "/old/place/mairc".to_string();
        o.only = vec!["claude".to_string()];
        let (code, _) = run(&mut o);
        assert_eq!(code, 0);
        o.binary = TEST_BINARY.to_string();
        let (code, out) = run(&mut o);
        assert_eq!(code, 0, "{out}");
        let mcp = home.join(".claude.json");
        let set = home.join(".claude/settings.json");
        // The skill carries no binary path, so it is not rewritten.
        assert_eq!(out, format!("updated {}\nupdated {}\n", dp(&mcp), dp(&set)));
        assert_eq!(read(&mcp), GOLD_USER_MCP.as_bytes());
        assert_eq!(read(&set), GOLD_USER_SETTINGS.as_bytes());
    }

    /// TestInstallIsIdempotent.
    #[test]
    fn repeated_install_is_byte_identical() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let mut o = opts(&home, &project);
        o.only = vec!["claude".to_string()];
        let (code, _) = run(&mut o);
        assert_eq!(code, 0);
        let mcp = home.join(".claude.json");
        let set = home.join(".claude/settings.json");
        let skill = home.join(".claude/skills/mairc/SKILL.md");
        let before = [read(&mcp), read(&set), read(&skill)];
        let backup_before = tree(&home.join(".local/share/mairc/install-backup"));
        let (code, out) = run(&mut o);
        assert_eq!(code, 0);
        assert_eq!(out, "already installed\n");
        assert_eq!(read(&mcp), before[0]);
        assert_eq!(read(&set), before[1]);
        assert_eq!(read(&skill), before[2]);
        assert_eq!(
            tree(&home.join(".local/share/mairc/install-backup")),
            backup_before,
            "the second run changed the backups"
        );
    }

    /// TestMergeKeepsOtherContentInOrderAndUninstallRestoresIt.
    #[test]
    fn merge_keeps_other_content_in_order_and_uninstall_restores_it() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let mcp = home.join(".claude.json");
        let set = home.join(".claude/settings.json");
        let skill = home.join(".claude/skills/mairc/SKILL.md");
        write(&mcp, OTHER_MCP);
        write(&set, OTHER_SETTINGS);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&mcp, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let mut o = opts(&home, &project);
        o.only = vec!["claude".to_string()];
        let (code, _) = run(&mut o);
        assert_eq!(code, 0);
        let got_mcp = String::from_utf8_lossy(&read(&mcp)).into_owned();
        let got_set = String::from_utf8_lossy(&read(&set)).into_owned();
        let ordered = |s: &str, words: &[&str]| {
            let mut last = -1i64;
            for w in words {
                let Some(i) = s.find(w) else { return false };
                if i as i64 <= last {
                    return false;
                }
                last = i as i64;
            }
            true
        };
        assert!(
            ordered(
                &got_mcp,
                &[
                    "\"theme\"",
                    "\"mcpServers\"",
                    "\"other\"",
                    "\"mairc\"",
                    "\"zeta\"",
                    "2.50"
                ]
            ),
            "mcp order lost:\n{got_mcp}"
        );
        let hook_word = format!("{TEST_BINARY} hook --client claude");
        assert!(
            ordered(
                &got_set,
                &[
                    "\"model\"",
                    "\"hooks\"",
                    "\"PostToolUse\"",
                    "\"Edit|Write\"",
                    "lint <files> & \\\"check\\\"",
                    &hook_word,
                    "\"Stop\"",
                    "notify-send",
                    "\"SessionStart\"",
                    "\"UserPromptSubmit\"",
                    "\"permissions\"",
                ]
            ),
            "settings order lost:\n{got_set}"
        );
        assert_eq!(got_set.matches("mairc hook").count(), 3, "{got_set}");
        #[cfg(unix)]
        assert_eq!(mode_of(&mcp), 0o644, "an existing file keeps its mode");

        o.uninstall = true;
        let (code, out) = run(&mut o);
        assert_eq!(code, 0, "{out}");
        assert_eq!(
            out,
            format!(
                "updated {}\nupdated {}\nremoved {}\n",
                dp(&mcp),
                dp(&set),
                dp(&skill)
            )
        );
        assert_eq!(read(&mcp), OTHER_MCP.as_bytes());
        assert_eq!(read(&set), OTHER_SETTINGS.as_bytes());
    }

    /// TestInvalidJSONIsReportedAndNothingIsTouched.
    #[test]
    fn invalid_json_is_reported_and_nothing_touched() {
        for bad in ["{ not json", "[1, 2]", "", "{\"a\": 1} trailing"] {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("home");
            let project = tmp.path().join("proj");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&project).unwrap();
            let set = home.join(".claude/settings.json");
            write(&set, bad);
            let mut o = opts(&home, &project);
            o.only = vec!["claude".to_string()];
            let (code, out) = run(&mut o);
            assert_eq!(
                out,
                format!(
                    "claude: skipped, cannot parse {}: fix it or use --print\nsummary: set up none; skipped claude\n",
                    dp(&set)
                ),
                "bad={bad:?}"
            );
            assert_eq!(code, 1, "bad={bad:?}");
            assert_eq!(read(&set), bad.as_bytes(), "bad={bad:?}");
            assert!(
                !home.join(".claude.json").exists(),
                "bad={bad:?}: the other file was written"
            );
        }
    }

    /// TestUninstallOfFilesWeCreatedRemovesThem (mairc-nlr).
    #[test]
    fn uninstall_of_files_we_created_removes_them() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let mut o = opts(&home, &project);
        o.only = vec!["claude".to_string()];
        let (code, _) = run(&mut o);
        assert_eq!(code, 0);
        let mcp = home.join(".claude.json");
        let set = home.join(".claude/settings.json");
        let skill = home.join(".claude/skills/mairc/SKILL.md");
        o.uninstall = true;
        let (code, out) = run(&mut o);
        assert_eq!(code, 0, "{out}");
        assert_eq!(
            out,
            format!(
                "removed {}\nremoved {}\nremoved {}\n",
                dp(&mcp),
                dp(&set),
                dp(&skill)
            )
        );
        assert!(tree(&home).is_empty(), "uninstall left: {:?}", tree(&home));
        // Uninstalling again, or with no files at all, changes nothing.
        let empty = tmp.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let mut o2 = opts(&empty, &project);
        o2.only = vec!["claude".to_string()];
        o2.uninstall = true;
        let (code, out) = run(&mut o2);
        assert_eq!(code, 0);
        assert_eq!(out, "");
        assert!(tree(&empty).is_empty());
    }

    /// TestBackupIsWrittenOnceAndNeverOverwritten, per GOOS.
    #[test]
    fn backup_is_written_once_and_never_overwritten() {
        for goos in ["linux", "darwin", "windows"] {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("home");
            std::fs::create_dir_all(&home).unwrap();
            let project = tmp.path().join("proj");
            std::fs::create_dir_all(&project).unwrap();
            let mcp = home.join(".claude.json");
            write(&mcp, OTHER_MCP);
            let mut o = opts(&home, &project);
            o.goos = goos.to_string();
            o.only = vec!["claude".to_string()];
            let root = backup_root(&o);
            let saved = backup_file(&root, &mcp.to_string_lossy());
            o.binary = if goos == "windows" {
                r"C:\first\mairc.exe"
            } else {
                "/first/mairc"
            }
            .into();
            let (code, _) = run(&mut o);
            assert_eq!(code, 0, "{goos}");
            assert_eq!(
                String::from_utf8_lossy(&read(Path::new(&saved))).into_owned(),
                OTHER_MCP,
                "{goos}: first backup"
            );
            o.binary = if goos == "windows" {
                r"C:\second\mairc.exe"
            } else {
                "/second/mairc"
            }
            .into();
            let (code, _) = run(&mut o);
            assert_eq!(code, 0, "{goos}");
            assert_eq!(
                String::from_utf8_lossy(&read(Path::new(&saved))).into_owned(),
                OTHER_MCP,
                "{goos}: backup overwritten"
            );
            o.uninstall = true;
            let (code, _) = run(&mut o);
            assert_eq!(code, 0, "{goos}");
            let entries = tree(&home);
            assert_eq!(
                entries,
                vec![".claude.json"],
                "{goos}: uninstall left {entries:?}"
            );
            assert_eq!(read(&mcp), OTHER_MCP.as_bytes(), "{goos}");
        }
    }

    /// Keep user files intact and remove only the installer's backups and stubs.
    #[test]
    fn uninstall_leaves_no_backups_and_no_stubs() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let mcp = home.join(".claude.json");
        write(&mcp, OTHER_MCP);
        for dir in [".grok", ".gemini/config", ".config/opencode"] {
            write(&home.join(dir).join("keep.txt"), "mine\n");
        }
        let before = tree(&home);
        let mut o = opts(&home, &project);
        o.only = vec![
            "claude".to_string(),
            "grok".to_string(),
            "agy".to_string(),
            "opencode".to_string(),
        ];
        let (code, out) = run(&mut o);
        assert_eq!(code, 0, "{out}");
        for p in tree(&home) {
            assert!(!p.ends_with(".mairc.bak"), "a backup beside a config: {p}");
        }
        let root = backup_root(&o);
        let saved = backup_file(&root, &mcp.to_string_lossy());
        assert_eq!(
            String::from_utf8_lossy(&read(Path::new(&saved))).into_owned(),
            OTHER_MCP
        );
        o.uninstall = true;
        let (code, out) = run(&mut o);
        assert_eq!(code, 0, "{out}");
        for want in [
            format!("updated {}\n", dp(&mcp)),
            format!("removed {}\n", dp(&home.join(".claude/settings.json"))),
            format!("removed {}\n", dp(&home.join(".grok/config.toml"))),
            format!(
                "removed {}\n",
                dp(&home.join(".gemini/config/mcp_config.json"))
            ),
            format!("removed {}\n", dp(&home.join(".config/opencode/AGENTS.md"))),
        ] {
            assert!(
                out.contains(&want),
                "uninstall output lacks {want:?}:\n{out}"
            );
        }
        assert_eq!(tree(&home), before, "uninstall changed the tree");
        assert_eq!(read(&mcp), OTHER_MCP.as_bytes());
    }

    #[test]
    fn uninstall_keeps_a_created_file_the_user_filled_in() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let mut o = opts(&home, &project);
        o.only = vec!["agy".to_string()];
        let (code, _) = run(&mut o);
        assert_eq!(code, 0);
        let path = home.join(".gemini/config/mcp_config.json");
        let hooks = home.join(".gemini/config/hooks.json");
        let skill = home.join(".gemini/config/skills/mairc/SKILL.md");
        // The user adds their own server to the file install created.
        let mut root = ordered::parse(&read(&path)).unwrap();
        let servers = root.get_mut("mcpServers").unwrap();
        servers.set(
            "mine",
            ordered::object(&[("command", ordered::str_node("/bin/mine"))]),
        );
        write(&path, String::from_utf8_lossy(&root.render()).as_ref());
        o.uninstall = true;
        let (code, out) = run(&mut o);
        assert_eq!(code, 0, "{out}");
        assert_eq!(
            out,
            format!(
                "updated {}\nremoved {}\nremoved {}\n",
                dp(&path),
                dp(&hooks),
                dp(&skill)
            )
        );
        let want = "{\n  \"mcpServers\": {\n    \"mine\": {\n      \"command\": \"/bin/mine\"\n    }\n  }\n}\n";
        assert_eq!(read(&path), want.as_bytes(), "{}", dp(&path));
        // No backup directory is left behind.
        assert!(!tree(&home).iter().any(|p| p.contains("install-backup")));
    }

    #[test]
    fn usage_errors_return_two() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        // A relative binary path is a usage error.
        let mut o = opts(&home, &project);
        o.binary = "mairc".to_string();
        let (code, out) = run(&mut o);
        assert_eq!(code, 2);
        assert!(out.contains("absolute path"), "{out}");
        // An unknown --only name is a usage error.
        let mut o = opts(&home, &project);
        o.only = vec!["vim".to_string()];
        let (code, out) = run(&mut o);
        assert_eq!(code, 2);
        assert!(out.contains("unknown CLI vim"), "{out}");
        // --scope project needs no project dir to fail; a bad scope value does.
        let mut o = opts(&home, &project);
        o.scope = "bogus".to_string();
        let (code, _) = run(&mut o);
        assert_eq!(code, 2);
        // Nothing was written anywhere.
        assert!(tree(&home).is_empty());
        assert!(tree(&project).is_empty());
    }
    #[test]
    fn binary_stays_says_the_program_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let stable = tmp.path().join("bin").join("mairc");
        let mut out: Vec<u8> = Vec::new();
        binary_stays(&stable.to_string_lossy(), &mut out);
        assert!(out.is_empty());
        std::fs::create_dir_all(stable.parent().unwrap()).unwrap();
        std::fs::write(&stable, "program").unwrap();
        binary_stays(&stable.to_string_lossy(), &mut out);
        assert_eq!(
            String::from_utf8_lossy(&out),
            format!(
                "the mairc program itself stays at {}: delete that file to remove mairc completely\n",
                dp(&stable)
            )
        );
        // A folder is not the program.
        out.clear();
        binary_stays(&stable.parent().unwrap().to_string_lossy(), &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn is_our_hook_rejects_unrelated_commands() {
        for command in [
            "echo /opt/mairc hook --client claude",
            "/usr/bin/other hook --client claude",
            "/opt/not-mairc hook",
        ] {
            let h = ordered::object(&[("command", ordered::str_node(command))]);
            assert!(!is_our_hook(&h), "{command}");
        }
        // An exec-form entry whose args do not start with hook is not ours.
        let h = ordered::object(&[
            ("command", ordered::str_node("C:\\Tools\\mairc.exe")),
            ("args", ordered::array(vec![ordered::str_node("version")])),
        ]);
        assert!(!is_our_hook(&h));
        let h2 = ordered::object(&[
            ("command", ordered::str_node("/opt/mairc/bin/mairc")),
            (
                "args",
                ordered::array(vec![
                    ordered::str_node("hook"),
                    ordered::str_node("--client"),
                    ordered::str_node("claude"),
                ]),
            ),
        ]);
        assert!(is_our_hook(&h2));
    }

    /// Exercise every supported CLI twice and restore the seeded tree on uninstall.
    #[test]
    fn install_on_a_machine_with_many_clis() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let project = tmp.path().join("proj");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        // Seed one detection marker per CLI so detect() finds all nine.
        for c in clis::clis() {
            for d in c.dirs {
                std::fs::create_dir_all(home.join(d)).unwrap();
            }
            for f in c.files_detect {
                write(&home.join(f), "{}\n");
            }
        }
        let before = tree(&home);
        let mut o = opts(&home, &project);
        let (code, out) = run(&mut o);
        assert_eq!(code, 0, "{out}");
        assert!(!out.contains("skipped"), "{out}");
        let mid = tree(&home);
        assert!(mid.len() > before.len(), "install wrote nothing");
        // Every CLI's files landed somewhere under home.
        let (code, out) = run(&mut o);
        assert_eq!(code, 0, "{out}");
        assert_eq!(out, "already installed\n");
        assert_eq!(tree(&home), mid, "second run changed files");
        o.uninstall = true;
        let (code, out) = run(&mut o);
        assert_eq!(code, 0, "{out}");
        assert_eq!(tree(&home), before, "uninstall left: {:?}", tree(&home));
    }
    #[test]
    fn opencode_install_moves_the_legacy_entry() {
        for (name, legacy_command, keeps_legacy) in [
            ("mairc's own legacy entry moves", "/old/place/mairc", false),
            (
                "a user's entry named mairc stays",
                "/usr/local/bin/other-server",
                true,
            ),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("home");
            let project = tmp.path().join("proj");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&project).unwrap();
            let path = home.join(".config/opencode/opencode.json");
            write(
                &path,
                &format!(
                    "{{\"theme\":\"dark\",\"mcp\":{{\"mairc\":{{\"type\":\"local\",\"command\":[\"{legacy_command}\",\"stdio\"]}},\"notes\":{{\"type\":\"local\",\"command\":[\"notes-mcp\"]}}}}}}"
                ),
            );
            let mut o = opts(&home, &project);
            o.only = vec!["opencode".to_string()];
            let (code, out) = run(&mut o);
            assert_eq!(code, 0, "{name}: {out}");
            let root = ordered::parse(&read(&path)).unwrap();
            let mcp = root.get("mcp").unwrap();
            assert!(
                mcp.get("servers").and_then(|s| s.get("mairc")).is_some(),
                "{name}"
            );
            assert!(mcp.get("notes").is_some(), "{name}");
            assert_eq!(
                root.get("theme").unwrap().string_value().0,
                "dark",
                "{name}"
            );
            assert_eq!(
                mcp.get("mairc").is_some(),
                keeps_legacy,
                "{name}: legacy mcp.mairc presence"
            );
            // Second install is byte-identical.
            let first = read(&path);
            let (code, _) = run(&mut o);
            assert_eq!(code, 0, "{name}");
            assert_eq!(
                read(&path),
                first,
                "{name}: second install changed the file"
            );
            o.uninstall = true;
            let (code, out) = run(&mut o);
            assert_eq!(code, 0, "{name}: uninstall {out}");
            let after = String::from_utf8_lossy(&read(&path)).into_owned();
            assert!(!after.contains("servers"), "{name}:\n{after}");
            assert!(after.contains("notes-mcp"), "{name}:\n{after}");
            assert_eq!(
                after.contains(legacy_command),
                keeps_legacy,
                "{name}:\n{after}"
            );
        }
    }

    #[test]
    fn gemini_install_merge_status_and_uninstall() {
        for project_scope in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let home = tmp.path().join("home");
            let project = tmp.path().join("proj");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&project).unwrap();
            let (base, scope) = if project_scope {
                (&project, "project")
            } else {
                (&home, "user")
            };
            let path = base.join(".gemini/settings.json");
            write(
                &path,
                "{\"theme\":\"dark\",\"mcpServers\":{\"other\":{\"command\":\"other\"}},\"hooks\":{\"AfterTool\":[{\"hooks\":[{\"type\":\"command\",\"command\":\"other\"}]}]}}",
            );
            let mut o = opts(&home, &project);
            o.scope = scope.to_string();
            o.only = vec!["gemini".to_string()];
            let (code, out) = run(&mut o);
            assert_eq!(code, 0, "{scope}: {out}");
            let first = read(&path);
            let text = String::from_utf8_lossy(&first).into_owned();
            for want in [
                "\"other\"",
                "\"mairc\"",
                "BeforeAgent",
                "AfterTool",
                "hook --client gemini",
                "5000",
            ] {
                assert!(text.contains(want), "{scope}: lacks {want:?}:\n{text}");
            }
            // Status sees both entries in the same file.
            let mut so = opts(&home, &project);
            so.scope = scope.to_string();
            so.only = vec!["gemini".to_string()];
            let s = status::statuses(&so)
                .into_iter()
                .find(|s| s.name == "gemini")
                .expect("no gemini status");
            assert!(s.mcp_present && s.hook_present, "{scope}: {s:?}");
            assert_eq!(Path::new(&s.mcp_path), path.as_path(), "{scope}");
            assert_eq!(Path::new(&s.hook_path), path.as_path(), "{scope}");
            // Repeat install is byte-identical.
            let (code, _) = run(&mut o);
            assert_eq!(code, 0, "{scope}");
            assert_eq!(read(&path), first, "{scope}: repeat changed the file");
            o.uninstall = true;
            let (code, out) = run(&mut o);
            assert_eq!(code, 0, "{scope}: uninstall {out}");
            let after = String::from_utf8_lossy(&read(&path)).into_owned();
            assert!(
                after.contains("\"theme\":\"dark\"") || after.contains("\"theme\": \"dark\""),
                "{scope}:\n{after}"
            );
            assert!(after.contains("\"other\""), "{scope}:\n{after}");
            assert!(!after.contains("\"mairc\""), "{scope}:\n{after}");
            if project_scope {
                assert!(
                    !home.join(".gemini/skills").exists(),
                    "project install wrote a user skill"
                );
            }
        }
    }
}
