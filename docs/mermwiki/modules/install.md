---
type: Module
title: internal/install
description: mairc install - detects the supported agent CLIs and merges mairc's MCP entry, hook, plugin or extension and fallback instructions into their files without disturbing anything else, and writes mairc's skill into each CLI's skills folder; also feeds mairc doctor.
tags: [install, uninstall, config-files, json, toml, cli]
status: draft
last_checked_commit: bfe86dfad049bf607c9804a16a9f980687fb5cf8
last_checked_scope: src/install.rs, internal/install/*.go, internal/install/*.js, internal/install/testdata, testdata/vectors/install
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: rust-install, resource: ../../../src/install.rs, title: "Rust installer" }
  - { id: install, resource: ../../../internal/install/install.go, title: "internal/install/install.go" }
  - { id: clis, resource: ../../../internal/install/clis.go, title: "internal/install/clis.go" }
  - { id: status, resource: ../../../internal/install/status.go, title: "internal/install/status.go" }
  - { id: writer-json, resource: ../../../internal/install/writer_json.go, title: "internal/install/writer_json.go" }
  - { id: ordered, resource: ../../../internal/install/ordered.go, title: "internal/install/ordered.go" }
  - { id: writer-block, resource: ../../../internal/install/writer_block.go, title: "internal/install/writer_block.go" }
  - { id: opencode-js, resource: ../../../internal/install/opencode_plugin.js, title: "internal/install/opencode_plugin.js" }
  - { id: pi-js, resource: ../../../internal/install/pi_extension.js, title: "internal/install/pi_extension.js" }
  - { id: install-dir, resource: ../../../internal/install, title: "internal/install (tests)" }
  - { id: install-testdata, resource: ../../../internal/install/testdata, title: "internal/install/testdata" }
  - { id: vectors, resource: ../../../testdata/vectors/install, title: "testdata/vectors/install" }
  - { id: fallback, resource: ../../../skills/mairc/fallback.md, title: "skills/mairc/fallback.md" }
  - { id: skills-go, resource: ../../../skills/skills.go, title: "skills/skills.go" }
  - { id: compat, resource: ../../compat.md, title: "docs/compat.md" }
  - { id: main, resource: ../../../cmd/mairc/main.go, title: "cmd/mairc/main.go" }
---

# internal/install

## Responsibility

`internal/install` implements `mairc install`.[^install] For each supported agent CLI, whether detected on the
machine or named with `--only`, it registers:

- mairc's MCP server;
- mairc's hook, plugin or extension, where the CLI has one;
- at user scope, mairc's skill as `mairc/SKILL.md` in the CLI's own skills folder.[^clis][^skills-go]

It merges into the user's or the project's files without overwriting anything else. `--uninstall` removes what it
added, and `--print` changes nothing and prints the snippets instead.[^install] The same table of CLIs feeds
`mairc doctor` through `Statuses`.[^status]

## Files

| File | Holds |
|---|---|
| `install.go` | `Options`, `Run`, `CheckNames`, CLI selection, the all-or-nothing write, backups, Claude Code hook entries |
| `clis.go` | the table of supported CLIs, detection, the fallback instruction snippets, the embedded plugin and extension, the skill file per CLI |
| `status.go` | `Status` and `Statuses`, the read-only view for doctor |
| `writer_json.go`, `ordered.go` | the JSON writer, which keeps key order and number text |
| `writer_block.go` | the marker-block writer for TOML, instruction files and JS files |
| `opencode_plugin.js`, `pi_extension.js` | embedded with `go:embed` and written as managed blocks |

[^install][^clis][^status][^writer-json][^ordered][^writer-block][^opencode-js][^pi-js]

## Exported API

- `Options` has these fields:[^install]
  - `Binary`, `Scope` (`user` or `project`), `Home` and `Project`;
  - `Print`, `Uninstall`, `DryRun` and `Only`;
  - `Out` and `Confirm`;
  - `LookPath`, `Exec` and `GOOS`;
  - `PrepareBinary`, which [cmd/mairc](cmd-mairc.md) uses to copy a binary out of a temporary or Downloads
    directory first.[^main]
- `Run(o) int` returns 0 on success, 1 on error and 2 on usage.[^install]
- `CheckNames(names)` returns `usage: unknown CLI %s (supported: %s)` for an unknown `--only` name.[^install]
- `Statuses(o) []Status` reads the files and changes nothing. `Status` has `Name`, `Detected`, `Binary`,
  `MCPPath`, `MCPPresent`, `MCPCommand`, `HookPath`, `HookPresent`, `HookCommand`, `HookNotice`, `FallbackPath`,
  `FallbackPresent`, `Bridge` and `Problem`.[^status]

## Supported CLIs

`clis()` lists 9 CLIs, in this order.[^clis] A CLI is detected when one of its binaries is on `PATH`, or its
configuration is present under home. Gemini requires its binary or `~/.gemini/settings.json`; Antigravity's
config directory alone does not detect Gemini.[^clis]
The installer uses absolute paths for CLI probes. Windows looks up executable
suffixes in `PATHEXT` order, including `.exe` and `.cmd` by default.[^rust-install]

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

- Fallback instruction files and the skill are written only in user scope.
- The shared extension reads waiting chat with the first prompt in each session. A single-turn
  request carries the message immediately. Only the standalone join hint omits the warning about
  peer messages. Later tool results keep their structured content.[^pi-js]
- Each CLI gets the skill in its own folder, even where it also reads another CLI's (Grok, Devin and OpenCode
  read `~/.agents/skills` or `~/.claude/skills` too), so each CLI's setup and uninstall stays its own; such a CLI
  may list the skill twice. The folders and their sources are in `docs/compat.md`, "Skills".[^compat]
- The Codex hook notice is `codex: approve the mairc hook once: start codex and run /hooks`.
- The Grok notice is `grok: hooks run only in folders Grok trusts (/hooks-trust, or start it with --trust)`.
- OpenCode's older `mcp.<name>` entry is removed when it is mairc's.
- On Windows, Devin's user directory is `AppData\Roaming\devin`. The code says the location of its `config.json`
  there was "not checked on a Windows machine", so it is **unclear** whether it is right.

The hook command written for Claude Code-style hooks is the binary path as one POSIX shell word, single-quoted
only when it holds unsafe characters, followed by `hook --client claude`, with a 5 s timeout (`hookTimeoutSeconds`). The agy hook passes
`hook --client agy --event <E>`. Gemini uses `hook --client gemini` and a 5000 millisecond timeout.[^install]

## How a run proceeds

```mermaid
flowchart TD
  A["install.Run"] --> B{"--print?"}
  B -- yes --> P["print snippets, exit 0"]
  B -- no --> C["selectCLIs: --only, else detect"]
  C --> D["PrepareBinary"]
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

- **JSON writer** (`writer_json.go` and `ordered.go`):[^writer-json][^ordered]
  - changes only the entries a file spec names;
  - keeps every other key, its order and its number text;
  - after `errNotJSON`, the file is never touched.
- **Block writer** (`writer_block.go`): mairc owns exactly the lines between a begin and an end marker.
  Install appends or replaces the block in place. Uninstall removes it and the blank line install put before
  it.[^writer-block] The markers are:
  - TOML: ``# mairc: begin (managed by `mairc install`; edits inside are replaced)`` and `# mairc: end`;
  - Markdown: `<!-- mairc: begin ... -->` and `<!-- mairc: end -->`;
  - JS: `// mairc: begin ...` and `// mairc: end`.

  A file that already holds the block's own header outside the block, such as a hand-written
  `[mcp_servers.mairc]`, is refused.[^writer-block][^clis]
- **Whole file** (format `file`, `target.wholeFile` in `install.go`): a skill's YAML frontmatter must be its
  first line, so it cannot carry markers, and mairc owns the whole file. Install writes the content of
  `skills.Mairc()` over what is there; a different file mairc did not create is backed up once first.
  Uninstall removes a file mairc created, puts back the backed-up original of one it replaced, and leaves one
  it never changed.[^install][^skills-go]

## Who calls it, what it calls

- Imports: the standard library and `skills` (the embedded `SKILL.md`).[^install][^skills-go]
- Importers: [cmd/mairc](cmd-mairc.md) and [doctor](doctor.md).[^main]
- See [install and first run](../flows/install-and-first-run.md).

## Tests

There are 63 test functions (`grep -c '^func Test'`):[^install-dir]

| File | Tests |
|---|---|
| `clis_test.go` | 23 |
| `status_test.go` | 11 |
| `install_test.go` | 10 |
| `platform_test.go` | 6 |
| `format_test.go` | 3 |
| `backup_test.go` | 2 |
| `plugin_test.go` | 2 |
| `acceptance_test.go` | 2 |
| `opencode_plugin_unix_test.go` | 2 |
| `shell_unix_test.go` | 1 |
| `pi_extension_unix_test.go` | 1 |

Notes on the tests:

- `TestFallbackSnippetsMatchSkill` keeps the fallback snippets equal to `skills/mairc/fallback.md`.[^fallback]
- `TestEveryRowInstallsTheSkillInItsOwnFolder` pins each CLI's skill folder, and
  `TestSkillFileInstallReplaceAndUninstall` the whole-file rules: created, replaced and restored, left alone,
  and upgraded.[^install-dir]
- The unix-only plugin and extension tests run Node harnesses from `internal/install/testdata`.[^install-testdata]
- `install_test.go` compares against vectors in `testdata/vectors/install`.[^vectors]

[^rust-install]: [Rust installer](../../../src/install.rs)
[^install]: [internal/install/install.go](../../../internal/install/install.go)
[^clis]: [internal/install/clis.go](../../../internal/install/clis.go)
[^status]: [internal/install/status.go](../../../internal/install/status.go)
[^writer-json]: [internal/install/writer_json.go](../../../internal/install/writer_json.go)
[^ordered]: [internal/install/ordered.go](../../../internal/install/ordered.go)
[^writer-block]: [internal/install/writer_block.go](../../../internal/install/writer_block.go)
[^opencode-js]: [internal/install/opencode_plugin.js](../../../internal/install/opencode_plugin.js)
[^pi-js]: [internal/install/pi_extension.js](../../../internal/install/pi_extension.js)
[^install-dir]: [internal/install (tests)](../../../internal/install)
[^install-testdata]: [internal/install/testdata](../../../internal/install/testdata)
[^vectors]: [testdata/vectors/install](../../../testdata/vectors/install)
[^fallback]: [skills/mairc/fallback.md](../../../skills/mairc/fallback.md)
[^skills-go]: [skills/skills.go](../../../skills/skills.go)
[^compat]: [docs/compat.md](../../compat.md)
[^main]: [cmd/mairc/main.go](../../../cmd/mairc/main.go)
