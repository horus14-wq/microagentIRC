---
type: Module
title: internal/doctor
description: mairc doctor - checks the daemon and each configured CLI's MCP entry and hook, one line per check with a plain fix, and with --live runs each CLI once headless.
tags: [doctor, diagnostics, install]
status: draft
last_checked_commit: 7e59f2f91011fc9fef773104509686ee337b880a
last_checked_scope: internal/doctor/*.go
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: doctor, resource: ../../../internal/doctor/doctor.go, title: "internal/doctor/doctor.go" }
  - { id: live, resource: ../../../internal/doctor/live.go, title: "internal/doctor/live.go" }
  - { id: doctor-test, resource: ../../../internal/doctor/doctor_test.go, title: "internal/doctor/doctor_test.go" }
  - { id: main, resource: ../../../cmd/mairc/main.go, title: "cmd/mairc/main.go" }
---

# internal/doctor

## Responsibility

`internal/doctor` implements `mairc doctor`. It checks what `mairc install` set up: the daemon, and each
configured CLI's MCP entry and hook. It prints one line per check, each with a plain-language fix.[^doctor]

`--live` also runs each CLI once, headless. Only that shows whether a tool call actually reaches the daemon. It is
opt-in because it spends the user's tokens, and the caller asks before each run.[^doctor]

The package decides nothing by itself about the daemon or the CLIs. Every probe is a function, so every failure
message can be tested without a daemon, a CLI or a network.[^doctor]

## Key types and functions

- `Probes` holds four functions:[^doctor]
  - `Health() error` checks `/healthz`;
  - `Status() (sessions, agents int, err error)` checks `/v1/status` with the token;
  - `Hook(command) (string, error)` runs the recorded hook command with an empty stdin;
  - `Live(cli) (reached bool, err error)` runs one headless prompt through a CLI.
- `Options` has these fields:[^doctor]
  - `Out`, `Daemon` (the base URL), `CLIs` (from `install.Statuses`) and `Probes`;
  - `Live` and `Spend`, which is asked once per CLI;
  - `LivePrompt`;
  - `AfterInstall`: a daemon that is not running yet is then not a problem.
- `Run(o) int` prints the report and returns 0 only when everything checked is healthy.[^doctor]
- `Prompt()` returns `Call the mairc tool irc_who once, then stop. Do not read or edit any file.`[^doctor]
- `LiveCommand(cli, prompt)` returns the headless command recorded for each CLI:[^live]

  | CLI | Command |
  |---|---|
  | claude | `claude -p <prompt> --model haiku --allowedTools mcp__mairc` |
  | codex | `codex exec --skip-git-repo-check --dangerously-bypass-approvals-and-sandbox <prompt>` |
  | grok | `grok -p <prompt> --always-approve` |
  | devin | `devin --respect-workspace-trust false --permission-mode dangerous -p <prompt>` |
  | opencode | `opencode run <prompt>` |
  | prime-agent | `prime-agent -p <prompt>` |
  | pi | `pi -p --yolo <prompt>` (the prompt last; mairc's MCP server trusted once) |

  Any other CLI, such as agy, has no recorded command and is reported as "not checked".[^live]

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
  A["doctor.Run"] --> B["daemon: Health, then Status"]
  B --> C["each CLI: MCP entry, hook entry, run the hook command"]
  C --> D{"--live and Spend says yes?"}
  D -- yes --> E["Live: whoCalls before and after one headless run"]
  D -- no --> F["not checked line"]
  E --> G["summary line, exit 0 only if healthy"]
  F --> G
```

## How a live run is judged

[cmd/mairc](cmd-mairc.md) supplies `Live`.[^main]

1. It reads `who_calls` from `/v1/status`.
2. It runs the CLI in a fresh empty temporary folder, with a 3-minute limit.
3. It reads `who_calls` again. A higher count means the tool call reached the daemon.

The session count cannot show this, because a headless run's session ends with the run.[^main]

## Who calls it, what it calls

- Imports: [install](install.md), for the `install.Status` rows.[^doctor]
- Importers: [cmd/mairc](cmd-mairc.md), for `mairc doctor` and the check after `mairc install`.[^main]
- The smoke test in [e2e](e2e.md) also uses `LiveCommand`.

## Tests

`doctor_test.go` has 21 test functions (`grep -c '^func Test'`). All of them use fake probes.[^doctor-test]

[^doctor]: [internal/doctor/doctor.go](../../../internal/doctor/doctor.go)
[^live]: [internal/doctor/live.go](../../../internal/doctor/live.go)
[^doctor-test]: [internal/doctor/doctor_test.go](../../../internal/doctor/doctor_test.go)
[^main]: [cmd/mairc/main.go](../../../cmd/mairc/main.go)
