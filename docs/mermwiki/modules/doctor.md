---
type: Module
title: Diagnostics
description: mairc doctor - checks the daemon and each configured CLI's MCP entry and hook, one line per check with a plain fix, and with --live runs each CLI once headless.
tags: [doctor, diagnostics, install]
status: draft
last_checked_commit: 46c731de2919628125137bcd589eab06190b3a18
last_checked_scope: src/doctor.rs, src/doctor/smoke.rs, src/install/status.rs, src/lib.rs, docs/protected-mail.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: mail, resource: ../../protected-mail.md, title: "Protected private mail" }
  - { id: doctor, resource: ../../../src/doctor.rs, title: "src/doctor.rs" }
  - { id: live, resource: ../../../src/doctor.rs, title: "src/doctor.rs" }
  - { id: doctor-test, resource: ../../../src/doctor.rs, title: "src/doctor.rs" }
  - { id: smoke, resource: ../../../src/doctor/smoke.rs, title: "Installed client smoke test" }
  - { id: status, resource: ../../../src/install/status.rs, title: "Installed hook selection" }
  - { id: main, resource: ../../../src/lib.rs, title: "src/lib.rs" }
---

# Diagnostics

## Managed diagnostics

`mairc doctor --managed` checks local policy and hub pin syntax and reports
registration counts from a running key service. It makes no hub request.
Use ordinary doctor separately for connectivity and installation checks.[^mail]

## Responsibility

`src/doctor.rs` implements `mairc doctor`. It checks what `mairc install` set up: the daemon, and each
configured CLI's MCP entry and hook. It prints one line per check, each with a plain-language fix.[^doctor]

`--live` also runs each CLI once, headless. Only that shows whether a tool call actually reaches the daemon. It is
opt-in because it spends the user's tokens, and the caller asks before each run.[^doctor]

The module decides nothing by itself about the daemon or the CLIs. Every probe is a function, so every failure
message can be tested without a daemon, a CLI or a network.[^doctor]

For Antigravity, the static check runs the recorded `PreInvocation` command with empty input.
That event is quiet when the inbox is empty. The startup hook can legitimately print
`irc: call irc_name to join` on a fresh seat.[^status][^doctor]

On Windows, doctor launches the recorded mairc program directly with
literal hook arguments. It recognizes the quoted paths written by the
installer and earlier absolute exec-form paths. Spaces and shell characters
inside a filename stay part of that filename. The check runs without a
POSIX shell and rejects extra commands. Unix keeps its shell invocation.[^doctor]

## Key types and functions

`Probes` supplies health, status, hook and optional live checks. `Options` carries the selected CLIs, daemon address and live-run settings. `run_checks` prints the report and returns zero when every checked item is healthy. The default prompt asks for one `irc_who` call.[^doctor]

`live_command(cli, prompt)` returns the recorded headless command for each CLI.[^live]

  | CLI | Command |
  |---|---|
  | agy | `agy --no-server --settings '{"permissions":{"allow":["mcp(mairc/irc_who)"]}}' -p <prompt>` |
  | claude | `claude -p <prompt> --model haiku --allowedTools mcp__mairc` |
  | codex | `codex exec --skip-git-repo-check --dangerously-bypass-approvals-and-sandbox <prompt>` |
  | grok | `grok -p <prompt> --always-approve` |
  | devin | `devin --respect-workspace-trust false --permission-mode dangerous -p <prompt>` |
  | opencode | `opencode run <prompt>` |
  | prime-agent | `prime-agent -p <prompt>` |
  | pi | `pi -p --yolo <prompt>` (trust mairc's MCP server once) |

Antigravity runs its server in the CLI process and grants `irc_who` for that session.
The separate opt-in smoke test needs `irc_name`, `irc_send` and `irc_read` to deliver a
private message, so its command grants those three tools. Both use the configured model.[^live][^smoke]

Doctor reports clients with no recorded command, including Gemini CLI, as "not checked".[^live]

## Output

Each run starts with `mairc doctor: N CLI(s)`. Then come the daemon line, one line per CLI, and the closing
lines. The possible closing lines, verbatim (`%d` is the number of problems):[^doctor]

```text
nothing is set up yet — run `mairc install`
not checked: whether a tool call reaches the daemon — `mairc doctor --live` runs each CLI once (spends your tokens)
everything checked is healthy
1 problem: the fix is on its line above
%d problems: the fix is on each line above
```

Daemon lines include `daemon: ok (...)`, `daemon: not running yet — the first CLI that uses mairc starts it` and
`daemon: the token was rejected — ...`.[^doctor]

```mermaid
flowchart TD
  A["run_checks"] --> B["daemon: Health, then Status"]
  B --> C["each CLI: MCP entry, hook entry, run the hook command"]
  C --> D{"--live and Spend says yes?"}
  D -- yes --> E["Live: whoCalls before and after one headless run"]
  D -- no --> F["not checked line"]
  E --> G["summary line, exit 0 only if healthy"]
  F --> G
```

## How a live run is judged

The doctor module supplies the live probe.[^doctor]

1. It reads `who_calls` from `/v1/status`.
2. It runs the CLI in a fresh empty temporary folder, with a 3-minute limit.
3. It reads `who_calls` again. A higher count means the tool call reached the daemon.

The session count cannot show this, because a headless run's session ends with the run.[^main]

## Who calls it, what it calls

The application dispatcher invokes doctor. The installer also runs setup checks after installation.[^main][^doctor]

## Tests

Tests in `src/doctor.rs` use injectable probes to cover reports and failures without a daemon, CLI or network.
The argument tests check both Antigravity allowlists byte for byte.[^doctor-test][^smoke]

[^doctor]: [src/doctor.rs](../../../src/doctor.rs)
[^live]: [src/doctor.rs](../../../src/doctor.rs)
[^doctor-test]: [src/doctor.rs](../../../src/doctor.rs)
[^smoke]: [Installed client smoke test](../../../src/doctor/smoke.rs)
[^status]: [Installed hook selection](../../../src/install/status.rs)
[^main]: [src/lib.rs](../../../src/lib.rs)
[^mail]: [Protected private mail](../../protected-mail.md)
