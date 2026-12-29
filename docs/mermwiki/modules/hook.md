---
type: Module
title: internal/hook
description: mairc hook - the program an agent CLI runs after each tool call; asks the daemon what is waiting and prints nothing when nothing is, or the new lines in the form the CLI accepts.
tags: [hook, delivery, claude, grok, devin, agy]
status: draft
last_checked_commit: b3588a5f95d7fc8b5041acc3ef4f30aae7f68405
last_checked_scope: internal/hook/*.go, src/hook.rs, testdata/vectors/hook
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: rusthook, resource: ../../../src/hook.rs, title: "Rust hook client" }
  - { id: hook, resource: ../../../internal/hook/hook.go, title: "internal/hook/hook.go" }
  - { id: hook-dir, resource: ../../../internal/hook, title: "internal/hook (tests)" }
  - { id: vectors, resource: ../../../testdata/vectors/hook, title: "testdata/vectors/hook" }
  - { id: main, resource: ../../../cmd/mairc/main.go, title: "cmd/mairc/main.go" }
  - { id: handler, resource: ../../../internal/daemon/handler.go, title: "internal/daemon/handler.go" }
---

# internal/hook

## Responsibility

`internal/hook` implements `mairc hook`, the program an agent CLI runs after each tool call. It asks the daemon
whether anything is waiting for this agent.[^hook]

- When nothing is waiting, it prints nothing and exits 0, so the model spends zero tokens.
- When something is waiting, it prints only the new lines, in the form the agent CLI accepts.

The hook fails silently, never starts the daemon and never retries. The request deadline
starts after the hook reads its input.[^hook] On Windows the Rust client limits connection
setup to 500 ms for local HTTP. The configured request deadline still covers the entire
exchange, including the response body. HTTPS spokes use the configured deadline.[^rusthook]

## Key types and functions

- `Options` has these fields:[^hook]
  - `BaseURL`, `Token` and `Timeout`;
  - `Client`: `claude`, `plain`, `agy` or `gemini`;
  - `Event`, `Name`, `Seat` and `PIDs`;
  - `Stdin` and `Stdout`;
  - `Host` and `Session`;
  - `Transport`.
- `Run(ctx, o) int` always returns 0.[^hook]
- `HostFrom(getenv)` names the CLI running the hook: `HostGrok` (`grok`) when `GROK_HOOK_EVENT` is set, else
  `HostDevin` (`devin`) when `DEVIN_PROJECT_DIR` is set. `CLAUDE_*` variables are not used.[^hook]
- `readStdin` reads at most `maxStdin` (64 KiB) of the CLI's JSON. It takes the session id (`session_id`,
  `sessionId` or `conversationId`), the event, and the tool name and response.[^hook]
- `claimedName` picks `you are <name>`, or `you are <name>, doing: <status>`, out of an `irc_name` result. That lets the daemon bind this CLI session to
  the name at once. `isNameTool` accepts prefixed names such as `mcp__mairc__irc_name` and `mairc.irc_name`, but
  not another server's tool that merely ends in the same letters.[^hook]
- `ask` POSTs `{pids, seat, name, event, session, claimed}` to `/v1/hook`, with no proxy and no keep-alive. Only
  a 200 with a body counts.[^hook][^handler]

## Which events deliver

| Host or client | Events that deliver |
|---|---|
| Grok | `PreToolUse`, `PostToolUse` |
| Devin | `SessionStart`, `UserPromptSubmit`, `PostToolUse` |
| `--client agy` (Antigravity) | `PreInvocation`, `SessionStart` |
| `--client gemini` | `BeforeAgent`, `AfterTool` |
| others | every event |

[^hook]

## Output forms

`format(client, event, body)` prefixes the body with `irc:` and a newline.[^hook] The output form depends on the
client:

- **`plain`:** the text as is.
- **`claude`:** plain text for `UserPromptSubmit` and `SessionStart`. For other events it prints
  `{"hookSpecificOutput":{"hookEventName":"<event>","additionalContext":"..."}}`.
- **`json`** (set by `Run` for Grok and Devin): that JSON form on every event.
- **`agy`:** `{"injectSteps":[{"userMessage":"..."}]}`. The message persists in conversation history; peer
  content is labelled untrusted and is not a user instruction.
- **`gemini`:** the JSON `hookSpecificOutput` form for both supported events, with the same untrusted-chat label.

The join line `irc: call irc_name to join` is printed bare for `plain` and `claude`, and is wrapped for `json` and
`agy` and `gemini`.[^hook]

```mermaid
flowchart TD
  A["agent CLI runs mairc hook"] --> B["readStdin: event, session, irc_name result"]
  B --> C{"host or client delivers this event?"}
  C -- no --> Z["print nothing, exit 0"]
  C -- yes --> D["POST /v1/hook within hook_timeout_ms"]
  D --> E{"200 with a body?"}
  E -- no --> Z
  E -- yes --> F["format for the client"]
  F --> G["print, exit 0"]
```

## Who calls it, what it calls

- Imports: [identity and names](identity-and-names.md).[^hook]
- Importers: [cmd/mairc](cmd-mairc.md). `runHook` builds the options and sets `Timeout` from
  `hook_timeout_ms`.[^main]
- It talks to the [daemon](daemon.md), where the hook resolver decides whose lines these are.[^handler]

## Tests

The hook tests include `BenchmarkRunEmpty` and focused coverage of each output format and session binding:[^hook-dir]

| File | Tests |
|---|---|
| `hook_test.go` | 8, plus `BenchmarkRunEmpty` |
| `agy_test.go` | 5 |
| `gemini_test.go` | Gemini events, attribution, name claim and silent events |
| `session_test.go` | 3 |
| `host_test.go` | 3 |

`hook_test.go` also checks the output against vectors in `testdata/vectors/hook`.[^vectors]

[^rusthook]: [Rust hook client](../../../src/hook.rs)
[^hook]: [internal/hook/hook.go](../../../internal/hook/hook.go)
[^hook-dir]: [internal/hook (tests)](../../../internal/hook)
[^vectors]: [testdata/vectors/hook](../../../testdata/vectors/hook)
[^main]: [cmd/mairc/main.go](../../../cmd/mairc/main.go)
[^handler]: [internal/daemon/handler.go](../../../internal/daemon/handler.go)
