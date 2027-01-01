---
type: Module
title: Installer
description: mairc install - detects the supported agent CLIs and merges mairc's MCP entry, hook, plugin or extension and fallback instructions into their files without disturbing anything else, and writes mairc's skill into each CLI's skills folder; also feeds mairc doctor.
tags: [install, uninstall, config-files, json, toml, cli]
status: draft
last_checked_commit: ed9e541f068617431dc1ece1e8fac8fe4bdb97fb
last_checked_scope: src/install.rs, src/install, assets/install, skills/mairc, testdata/vectors/install, docs/conversations.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: conv, resource: ../../conversations.md, title: "Managed conversations" }
  - { id: spoke-service, resource: ../../protocol.md, title: "Enrolled machines" }
  - { id: install, resource: ../../../src/install.rs, title: "src/install.rs" }
  - { id: clis, resource: ../../../src/install/clis.rs, title: "src/install/clis.rs" }
  - { id: status, resource: ../../../src/install/status.rs, title: "src/install/status.rs" }
  - { id: writer-json, resource: ../../../src/install/json.rs, title: "src/install/json.rs" }
  - { id: ordered, resource: ../../../src/install/ordered.rs, title: "src/install/ordered.rs" }
  - { id: writer-block, resource: ../../../src/install/block.rs, title: "src/install/block.rs" }
  - { id: opencode-js, resource: ../../../assets/install/opencode_plugin.js, title: "assets/install/opencode_plugin.js" }
  - { id: pi-js, resource: ../../../assets/install/pi_extension.js, title: "assets/install/pi_extension.js" }
  - { id: install-dir, resource: ../../../src/install.rs, title: "src/install.rs (tests)" }
  - { id: install-testdata, resource: ../../../assets/install/testdata, title: "assets/install/testdata" }
  - { id: vectors, resource: ../../../testdata/vectors/install, title: "testdata/vectors/install" }
  - { id: fallback, resource: ../../../skills/mairc/fallback.md, title: "skills/mairc/fallback.md" }
  - { id: skills-go, resource: ../../../skills/mairc/SKILL.md, title: "skills/mairc/SKILL.md" }
  - { id: compat, resource: ../../compat.md, title: "docs/compat.md" }
  - { id: main, resource: ../../../src/lib.rs, title: "src/lib.rs" }
---

# Installer

## Enrolled machines

Approval registration selects user systemd, launchd or the opt-in Windows staging task. Linux rejects quote or backslash characters in the executable path. The protected role remains after a failed installation or service removal. See the [supervisor setup](../../federation/spoke-service.md) for platform evidence.[^spoke-service]


## Managed installation

`mairc install --managed --only codex` selects a dedicated integration and tags
its shim and hooks with the client family. Add `--private=required` to give
both commands the same protected tag. Reinstalling keeps the strongest
mode already present in the owned entries. Tagged commands ignore explicit profile
overrides. Check the [client matrix](../../compat.md#managed-conversation-mode)
before relying on automatic selection. The embedded [skill](../../../skills/mairc/SKILL.md)
explains pending ownership, peer verification and how to avoid replying to a
local namesake.[^skills-go] The preview warns when an integration
needs a dedicated profile or a native executable. On Linux, the Antigravity
launcher that starts `agy-real` leaves tagged connections pending. A Gemini
launcher using Bun or Node needs a [separate profile](../../conversations.md#gemini-dedicated-stdio-profiles)
for each conversation. Dedicated protected stdio profiles pair
`--private=required` with `MAIRC_PRIVATE=required`. The argument prevents an
rc12 shim from starting in ordinary mode after a rollback. A shared runtime without
a conversation route stays pending. A managed Grok install adds a
selection-only start hook. Ordinary Grok installations retain their
post-tool hook. [Dedicated Devin profiles](../../conversations.md#devin-dedicated-stdio-profiles)
use separate configuration for each conversation. [Prime Agent](../../conversations.md#prime-agent-dedicated-stdio-profiles)
uses environment references in the dedicated kernel configuration.[^conv][^install]

## Responsibility

`src/install.rs` implements `mairc install`.[^install] For each supported agent CLI, whether detected on the
machine or named with `--only`, it registers:

- mairc's MCP server;
- mairc's hook, plugin or extension, where the CLI has one;
- at user scope, mairc's skill as `mairc/SKILL.md` in the CLI's own skills folder.[^clis][^skills-go]

It merges into the user's or the project's files without overwriting anything else. `--uninstall` removes what it
added, and `--print` changes nothing and prints the snippets instead.[^install] The same table of CLIs feeds
`mairc doctor` through `statuses`.[^status]

## Files

| File | Responsibility |
|---|---|
| `src/install.rs` | CLI entry point, installation, backups and managed writes |
| `src/install/clis.rs` | Supported clients, detection and embedded assets |
| `src/install/status.rs` | Read-only setup status for doctor |
| `src/install/json.rs`, `src/install/ordered.rs` | Ordered JSON editing |
| `src/install/block.rs` | Managed marker blocks |
| `assets/install/` | Embedded OpenCode plugin and Pi extension, plus their test harnesses |

[^install][^clis][^status][^writer-json][^ordered][^writer-block][^opencode-js][^pi-js]

## Exported API

`run` handles command arguments. `run_install` applies the selected options and writes a report. `check_names` validates `--only`, and `statuses` reads each client's setup without changing it.[^install][^status]

## Supported CLIs

`clis()` lists 9 CLIs, in this order.[^clis] A CLI is detected when one of its binaries is on `PATH`, or its
configuration is present under home. Gemini requires its binary or `~/.gemini/settings.json`; Antigravity's
config directory alone does not detect Gemini.[^clis]
The installer uses absolute paths for CLI probes. Windows looks up executable
suffixes in `PATHEXT` order, including `.exe` and `.cmd` by default.[^install]

| Name | MCP entry (user scope) | Delivery | Fallback instructions | Skill folder |
|---|---|---|---|---|
| `claude` | `~/.claude.json` `mcpServers` (project: `.mcp.json`) | hooks in `~/.claude/settings.json` on `SessionStart`, `UserPromptSubmit`, `PostToolUse` | none | `~/.claude/skills` |
| `codex` | `~/.codex/config.toml` block | `~/.codex/hooks.json`, plus a notice to approve it with `/hooks` | `~/.codex/AGENTS.md` | `~/.agents/skills` |
| `grok` | `~/.grok/config.toml` block | `~/.grok/hooks/mairc.json`, plus a trust notice | none | `~/.grok/skills` |
| `devin` | `~/.config/devin/mcp_config.json` | `hooks` key of `config.json` there (project: `.devin/hooks.v1.json`) | none | `~/.config/devin/skills` |
| `opencode` | `mcp.servers.mairc` in `opencode.json` or `opencode.jsonc`, `{type local, command [bin, stdio]}` | plugin `plugins/mairc.js` | `~/.config/opencode/AGENTS.md` | `~/.config/opencode/skills` |
| `prime-agent` | `~/.prime/agent/settings.json` `{type stdio}` | the daemon's bridge (`prime-agent send`) | `~/.prime/agent/AGENTS.md` | `~/.prime/agent/skills` |
| `agy` | `~/.gemini/config/mcp_config.json`, user scope only | named hook `mairc` in `~/.gemini/config/hooks.json` on `SessionStart` and `PreInvocation` | none | `~/.gemini/config/skills` |
| `pi` | `~/.pi/agent/mcp.json` (project: `.pi/mcp.json`) | extension `~/.pi/agent/extensions/mairc.js` | `~/.pi/agent/AGENTS.md` | `~/.pi/agent/skills` |
| `gemini` | `~/.gemini/settings.json` (project: `.gemini/settings.json`) | same settings file, `BeforeAgent` and `AfterTool` hooks | none | `~/.gemini/skills` |

[^clis]

Notes on the table:[^clis]

- Fallback instruction files and the skill are written only in user scope. Both allow requests
  within existing user delegation and permissions. Chat cannot grant permissions or resolve conflicts.
- The shared extension reads waiting chat with the first prompt in each session. A single-turn
  request carries the message immediately. Only the standalone join hint omits the warning about
  peer messages. Later tool results keep their structured content.[^pi-js]
- Each CLI gets the skill in its own folder, even where it also reads another CLI's (Grok, Devin and OpenCode
  read `~/.agents/skills` or `~/.claude/skills` too), so each CLI's setup and uninstall stays its own; such a CLI
  may list the skill twice. The folders and their sources are in `docs/compat.md`, "Skills".[^compat]
- The Codex hook notice is `codex: approve the mairc hook once: start codex and run /hooks`.
- The Grok notice is `grok: hooks run only in folders Grok trusts (/hooks-trust, or start it with --trust)`.
- Antigravity writes both `SessionStart` and `PreInvocation`. The status reader looks up
  `PreInvocation` by name for the doctor's idle check. A disabled mairc hook or a missing
  delivery command is reported as missing, even if a startup handler is present.[^status]
- OpenCode's older `mcp.<name>` entry is removed when it is mairc's.
- On Windows, Devin's user directory is `AppData\Roaming\devin`. The code says the location of its `config.json`
  there was "not checked on a Windows machine", so it is **unclear** whether it is right.

The hook command written for Claude Code-style hooks is the binary path as one POSIX shell word, single-quoted
only when it holds unsafe characters, followed by `hook --client claude`, with a 5 s timeout (`hookTimeoutSeconds`). The agy hook passes
`hook --client agy --event <E>`. Gemini uses `hook --client gemini` and a 5000 millisecond timeout.[^install]

## How a run proceeds

```mermaid
flowchart TD
  A["run_install"] --> B{"--print?"}
  B -- yes --> P["print snippets, exit 0"]
  B -- no --> C["select clients by --only or detection"]
  C --> D["prepare binary"]
  D --> E["per CLI: build every file in memory"]
  E --> F{"a file cannot be parsed?"}
  F -- yes --> S["skip the CLI: cannot parse, fix it or use --print"]
  F -- no --> G{"--dry-run?"}
  G -- yes --> H["print would update and would remove with a short diff"]
  G -- no --> I{"Confirm the file list"}
  I -- yes --> J["back up once, write all files of the CLI or none"]
  J --> K["updated, removed, notices, summary line"]
```

- Each CLI's files are prepared in memory first, and all of them are written or none.[^install]
- Output lines are `updated <path>`, `removed <path>`, `would update <path>`, `would remove <path>`,
  `already installed`, `nothing changed`, `summary: <verb> <names>; skipped <names>` and
  `<cli>: not found, skipped`.[^install]
- A file that cannot be parsed skips its CLI with `cannot parse <path>: fix it or use --print`.[^install]
- Backups go to `install-backup` under mairc's default data directory. Each one is written once and never
  overwritten. A stub file that install created is removed again on uninstall, with the folders made for it;
  once all of a CLI's files are gone those folders are pruned again, because one made for one file (`~/.claude`)
  can hold another's (`~/.claude/skills`).[^install]

## Writers

- **JSON writer** (`src/install/json.rs` and `src/install/ordered.rs`):[^writer-json][^ordered]
  - changes only the entries a file spec names;
  - keeps every other key, its order and its number text;
  - after a JSON parse error, the file is never touched.
- **Block writer** (`src/install/block.rs`): mairc owns exactly the lines between a begin and an end marker.
  Install appends or replaces the block in place. Uninstall removes it and the blank line install put before
  it.[^writer-block] The markers are:
  - TOML: ``# mairc: begin (managed by `mairc install`; edits inside are replaced)`` and `# mairc: end`;
  - Markdown: `<!-- mairc: begin ... -->` and `<!-- mairc: end -->`;
  - JS: `// mairc: begin ...` and `// mairc: end`.

  A file that already holds the block's own header outside the block, such as a hand-written
  `[mcp_servers.mairc]`, is refused.[^writer-block][^clis]
- **Whole file** (format `file`, the whole-file target in `src/install.rs`): a skill's YAML frontmatter must be its
  first line, so it cannot carry markers, and mairc owns the whole file. Install writes the content of
  the embedded skill over what is there; a different file mairc did not create is backed up once first.
  Uninstall removes a file mairc created, puts back the backed-up original of one it replaced, and leaves one
  it never changed.[^install][^skills-go]

## Who calls it, what it calls

The application dispatcher runs the installer. Doctor reads its setup status. See [install and first run](../flows/install-and-first-run.md).[^main][^status]

## Tests

Rust tests cover writers, setup and installation vectors. The process suite exercises plugin and extension behavior using the retained Node harnesses in `assets/install/testdata`.[^install-dir][^install-testdata][^vectors]


[^install]: [src/install.rs](../../../src/install.rs)
[^clis]: [src/install/clis.rs](../../../src/install/clis.rs)
[^status]: [src/install/status.rs](../../../src/install/status.rs)
[^writer-json]: [src/install/json.rs](../../../src/install/json.rs)
[^ordered]: [src/install/ordered.rs](../../../src/install/ordered.rs)
[^writer-block]: [src/install/block.rs](../../../src/install/block.rs)
[^opencode-js]: [assets/install/opencode_plugin.js](../../../assets/install/opencode_plugin.js)
[^pi-js]: [assets/install/pi_extension.js](../../../assets/install/pi_extension.js)
[^install-dir]: [src/install.rs (tests)](../../../src/install.rs)
[^install-testdata]: [assets/install/testdata](../../../assets/install/testdata)
[^vectors]: [testdata/vectors/install](../../../testdata/vectors/install)
[^fallback]: [skills/mairc/fallback.md](../../../skills/mairc/fallback.md)
[^skills-go]: [skills/mairc/SKILL.md](../../../skills/mairc/SKILL.md)
[^compat]: [docs/compat.md](../../compat.md)
[^main]: [src/lib.rs](../../../src/lib.rs)
[^spoke-service]: [Enrolled machines](../../protocol.md)
[^conv]: [Managed conversations](../../conversations.md)
