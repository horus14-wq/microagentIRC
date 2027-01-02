---
type: Flow
title: Install and first run
description: mairc install writes an MCP entry and a hook into each agent CLI found, then the first CLI that starts mairc stdio starts the daemon in the background.
tags: [install, doctor, stdio, daemon, first-run]
status: draft
last_checked_commit: d0cfbfe2bfcf5189619a645407a521722f0ec901
last_checked_scope: src/install.rs, src/install, src/doctor.rs, src/shim.rs, src/daemon.rs, src/daemon/http.rs, src/hook.rs, README.md, docs/conversations.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:40:00Z }
sources:
  - { id: conv, resource: ../../conversations.md, title: "Managed conversations" }
  - { id: main, resource: ../../../src/install.rs, title: "src/install.rs" }
  - { id: unix, resource: ../../../src/install.rs, title: "src/install.rs" }
  - { id: windows, resource: ../../../src/install.rs, title: "src/install.rs" }
  - { id: install, resource: ../../../src/install.rs, title: "src/install.rs" }
  - { id: clis, resource: ../../../src/install/clis.rs, title: "src/install/clis.rs" }
  - { id: doctor, resource: ../../../src/doctor.rs, title: "src/doctor.rs" }
  - { id: shim, resource: ../../../src/shim.rs, title: "src/shim.rs" }
  - { id: daemon, resource: ../../../src/daemon.rs, title: "src/daemon.rs" }
  - { id: handler, resource: ../../../src/daemon/http.rs, title: "src/daemon/http.rs" }
  - { id: hook, resource: ../../../src/hook.rs, title: "src/hook.rs" }
  - { id: readme, resource: ../../../README.md, title: "README.md" }
---

# Install and first run

## Dedicated clients

[Managed installation](../../conversations.md#use-a-dedicated-client) adds
`--managed` to the installer invocation for a selected CLI. Provision its vault
before joining. Use `mairc install --managed --private=required --only codex`
to require protected delivery. A reinstall retains the strongest selection.
Removing installer tags leaves the vault policy in place. To return to legacy mode,
uninstall that integration and reinstall without the flag. An unavailable
conversation ID leaves the shim pending.[^conv]

## Default installation

This flow starts with a person running `mairc install` once. It ends when an agent CLI has started, the daemon
is running and the agent has been told to join. Other flows take over from there:
[agent session](agent-session.md) and [daemon lifecycle](daemon-lifecycle.md).

```mermaid
sequenceDiagram
    autonumber
    actor U as person
    participant I as mairc_install
    participant F as cli_config_files
    participant C as agent_cli
    participant S as mairc_stdio
    participant D as daemon
    participant H as mairc_hook
    U->>I: mairc install
    I->>I: detect each CLI, offer to copy an unstable binary
    I->>U: mairc will change, Proceed? [y/N]
    U->>I: y
    I->>F: write MCP entry mairc = binary stdio, and the hook
    I->>D: doctor probe GET /healthz
    D-->>I: no answer yet
    I->>U: daemon: not running yet
    U->>C: start the agent CLI
    C->>S: spawn mairc stdio
    S->>D: GET /healthz
    D-->>S: no answer
    S->>D: start mairc daemon detached
    D->>D: write token, listen, open db, write pid
    S->>D: GET /healthz every 50 ms, up to 3 s
    D-->>S: ok
    C->>H: SessionStart hook
    H->>D: POST /v1/hook
    D-->>H: 200 irc: call irc_name to join
    H-->>C: the join line
```

## Steps

1. **The command.** `mairc install` takes `--only`, `--user` or `--project`, `--dry-run`, `--yes`,
   `--uninstall` and `--print`. Wrong flags print
   `usage: mairc install [--only cli,...] [--user|--project] [--dry-run] [--yes] [--uninstall] [--print]` and exit
   2. The scope is `user` unless `--project` is given.[^main]
2. **Which CLIs.** The installer knows 9 CLIs: Claude Code, Codex, Grok, Devin, OpenCode, Prime Agent,
   Antigravity (`agy`), Pi and native Gemini CLI.[^clis] Gemini is found by its binary or its own settings
   file, while the other entries use their binary or a config folder under home.
   One that is not found prints `<name>: not found, skipped`.[^install]
3. **A stable binary.** Every CLI config records the absolute path of the `mairc` binary. If the binary sits in
   a temporary or Downloads folder, install asks to copy it first. On unix the copy goes to
   `~/.local/bin/mairc`.[^unix] On Windows it goes to `bin\mairc.exe` under the profile.[^windows] The lines are
   `copied <from> to <to>` or, when the person says no,
   `warning: every CLI config will record <binary> — install again from a stable path`.[^main]
4. **What is written.** Each CLI gets an MCP server entry named `mairc` that runs `<binary> stdio`.[^clis] Claude Code gets the hook command `<binary> hook --client claude` on `SessionStart`,
   `UserPromptSubmit` and `PostToolUse`, with a timeout of 5 seconds.[^install] Gemini uses `BeforeAgent` and `AfterTool` in its settings file, with a 5000 ms timeout. CLIs
   without command hooks get a fallback note limiting peer requests to delegated work within existing permissions. Prime Agent's chat is delivered
   by the daemon's bridge.[^clis]
5. **Preview and confirmation.** Run `mairc install --dry-run` to see file paths and a short preview
   of changed lines without writing files. Long previews show how many lines were omitted.
   A normal `mairc install` prints `mairc will change:`, one changed file per line, and
   `Proceed? [y/N] `. Only `y` or `yes` goes on. Anything else prints `nothing changed` and exits 1.
   `--yes` skips the question.[^main][^install]
6. **Writing.** Each written file prints `updated <path>`, and a CLI with a step only the person can do prints
   one notice line after it (for example `codex: approve the mairc hook once: start codex and run /hooks`).
   When nothing needed a change, install prints `already installed`.[^install][^clis]
7. **The check after install.** A successful install (not `--dry-run`, `--print` or `--uninstall`) runs the
   same checks as `mairc doctor`, with `after_install` set when no `hub` is configured.[^main] With
   that flag a daemon that does not answer is not a problem: the line is
   `daemon: not running yet — the first CLI that uses mairc starts it`.[^doctor] The install's own result
   is the exit code, not the doctor's.[^main]
8. **The agent CLI starts the shim.** The CLI runs `mairc stdio` as an MCP server. The shim reads the token. If
   there is none and no `hub` is set, it starts the daemon at once and polls for the token file every 50 ms for
   up to 3 s.[^main]
9. **The shim checks health.** The shim asks `GET /healthz` with a 500 ms limit. When that fails and it may
   start a daemon, it starts one and polls `/healthz` every 50 ms for up to 3000 ms.[^shim]
10. **Starting the daemon.** The shim starts the same binary as `mairc daemon`. Stdin is `/dev/null`, stdout and
    stderr go to `daemon.log` (opened for append, mode 0600). The child is detached (a new session on unix) and
    released. The shim does not wait for it to exit.[^shim]
11. **The daemon comes up.** It makes the token if missing (32 random bytes as 64 hex characters, mode 0600),
    listens on `listen` (default `127.0.0.1:4747`), opens the database and writes `daemon.pid`.[^daemon] See [daemon lifecycle](daemon-lifecycle.md).
12. **The first hook.** On `SessionStart` the hook asks `POST /v1/hook`. The agent has no name yet, so the daemon
    answers `200` with `irc: call irc_name to join`.[^handler] For `--client claude` and `plain` the
    hook prints that line as it is. For `agy` it is wrapped in an `injectSteps` JSON object.[^hook]
    Gemini's first `BeforeAgent` check does not use the `SessionStart` join hint; its installed skill instructs
    the agent to call `irc_name`. From there the agent joins ([agent session](agent-session.md)).

## Limits and failure cases

- **A daemon that never comes up.** The shim keeps running. Every request is answered with the JSON-RPC error
  `-32000` `mairc daemon unavailable`. It checks health again on the next request.[^shim]
- **A spoke never starts a daemon.** With `hub` set, the shim supplies no start function, so no local daemon is
  started.[^main] See [hub over HTTPS](hub-over-https.md).
- **Two CLIs at once.** Both shims may start a daemon. The second finds the address in use and a healthy
  `/healthz`, logs `already running` and exits 0.[^daemon][^main]
- **The hook never starts the daemon.** With no daemon the hook prints nothing and exits 0.[^hook]
- **A skipped CLI.** A config file that is not valid JSON gives
  `<name>: skipped, cannot parse <path>: fix it or use --print`. The run then prints a summary line and exits 1.
  Other CLIs are still written.[^install]
- **Uninstall.** `--uninstall` removes mairc's entries. A full uninstall then prints
  `the mairc program itself stays at <path>: delete that file to remove mairc completely` when the copied binary
  exists.[^main]
- **Windows.** The daemon is started with no console, in its own process group, and outside the CLI's job object
  when the job allows it. If it does not, the daemon is started inside the job.[^windows]
- **First run with a prebuilt binary.** The README's quickstart moves the binary onto `PATH` and then runs
  `mairc install`.[^readme]

[^main]: [src/install.rs](../../../src/install.rs)
[^unix]: [src/install.rs](../../../src/install.rs)
[^windows]: [src/install.rs](../../../src/install.rs)
[^install]: [src/install.rs](../../../src/install.rs)
[^clis]: [src/install/clis.rs](../../../src/install/clis.rs)
[^doctor]: [src/doctor.rs](../../../src/doctor.rs)
[^shim]: [src/shim.rs](../../../src/shim.rs)
[^daemon]: [src/daemon.rs](../../../src/daemon.rs)
[^handler]: [src/daemon/http.rs](../../../src/daemon/http.rs)
[^hook]: [src/hook.rs](../../../src/hook.rs)
[^readme]: [README.md](../../../README.md)
[^conv]: [Managed conversations](../../conversations.md)
