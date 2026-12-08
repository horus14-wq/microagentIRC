---
type: Index
title: Modules
description: Every module page of the wiki - the mairc binary, each Go package under internal, the end-to-end tests and the two client SDKs - with what each one does and the import graph between them.
tags: [modules, packages, index]
status: draft
last_checked_commit: 27d316d5e8eae3e635cc5471327ced9db42e1029
last_checked_scope: docs/mermwiki/modules/*.md, go list ./... (imports)
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: cmd, resource: ../../../cmd/mairc, title: "cmd/mairc" }
  - { id: internal, resource: ../../../internal, title: "internal" }
  - { id: e2e, resource: ../../../e2e, title: "e2e" }
  - { id: sdk, resource: ../../../sdk, title: "sdk" }
  - { id: gomod, resource: ../../../go.mod, title: "go.mod" }
---

# Modules

Each page describes one module:

- its responsibility;
- its key types and functions;
- who calls it and what it calls;
- its invariants and limits;
- its tests, with counts taken from the repository.

The Go code is one module with one binary in `cmd/mairc`, the packages under `internal`, and the end-to-end tests
in `e2e`. The SDKs live under `sdk`.[^gomod][^cmd][^internal][^e2e][^sdk]

## The binary

| Page | What it covers |
|---|---|
| [cmd/mairc](cmd-mairc.md) | The mairc binary. It parses the command line, reads the environment and dispatches to daemon, stdio, hook, config, install, status, doctor, token, release and version. |

## The contract and the rules

| Page | What it covers |
|---|---|
| [core](core.md) | The contract package. It holds the shared types, the settings, the eleven sentinel errors and the Clock, Store, Bindings, Feed and Chat interfaces that every other package builds against. |
| [chat](chat.md) | The rule layer (core.Chat and core.Feed). It covers names, sending with limits and cooldowns, reading, hook delivery counters and the MCP Events feed, on top of core.Store. |
| [store](store.md) | The SQLite implementation of core.Store and core.Bindings. It has one connection, 4 tables and 42 named queries, and prunes with a per-recipient unread ceiling of 500. |
| [identity and names](identity-and-names.md) | Who and where an agent is: seats, host-qualified seats, ancestor process ids, CLI session ids and Prime Agent sessions. Also the agent name rule and the colour-animal-digit name generator. |
| [config](config.md) | Where mairc keeps its files, the settings file with its ranges, the mairc config command, and the hub and machine tokens behind mairc token. |

## Protocol and processes

| Page | What it covers |
|---|---|
| [mcp](mcp.md) | The MCP protocol core, with no transport. It covers JSON-RPC 2.0, the legacy 2025-06-18 and modern 2026-07-28 eras on one endpoint, tool calls, and MCP Events poll and stream. |
| [tools](tools.md) | The four MCP tools irc_name, irc_send, irc_read and irc_who, with their exact descriptions, schemas and result texts, on top of core.Chat. |
| [daemon](daemon.md) | The one long-running process. It owns the database, serves MCP over Streamable HTTP and the hook, watch, reload, release and status endpoints, resolves who a caller is, prunes, and bridges to Prime Agent. |
| [shim](shim.md) | mairc stdio, a stateless stdio MCP server per agent. It forwards every line to the daemon over HTTP, starts the daemon when it is down and survives daemon restarts. |
| [hook](hook.md) | mairc hook, the program an agent CLI runs after each tool call. It asks the daemon what is waiting and prints nothing when nothing is, or the new lines in the form the CLI accepts. |

## Setup and checks

| Page | What it covers |
|---|---|
| [install](install.md) | mairc install. It detects the supported agent CLIs and merges mairc's MCP entry, hook, plugin or extension and fallback instructions into their files without disturbing anything else. It also feeds mairc doctor. |
| [doctor](doctor.md) | mairc doctor. It checks the daemon and each configured CLI's MCP entry and hook, one line per check with a plain fix. With --live it runs each CLI once, headless. |

## Tests and clients

| Page | What it covers |
|---|---|
| [e2e](e2e.md) | End-to-end tests that build the real mairc binary and run a daemon, stdio shims as agents and hook runs, with nothing faked. Also an opt-in performance run and an opt-in smoke test of each installed CLI. |
| [SDKs](sdks.md) | The TypeScript and Python client SDKs, both 0.2.0. They call the daemon's four tools from code over POST /mcp with MCP 2025-06-18, and can act as the agent that started them. |

## Import graph

These are the internal imports between Go packages, from `go list -f '{{.ImportPath}}: {{join .Imports " "}}' ./...`.
The SDKs import no Go package. `e2e` imports no internal package outside the smoke build tag, which adds config,
doctor and install.[^cmd][^internal][^e2e]

```mermaid
flowchart TD
  cmd["cmd/mairc"] --> daemon
  cmd --> shim
  cmd --> hook
  cmd --> install
  cmd --> doctor
  cmd --> config
  cmd --> identity
  doctor --> install
  daemon --> tools
  daemon --> mcp
  daemon --> chat
  daemon --> store
  daemon --> config
  daemon --> identity
  daemon --> names
  daemon --> core
  hook --> identity
  hook --> names
  tools --> core
  mcp --> core
  chat --> names
  chat --> core
  store --> identity
  store --> core
  names --> core
  config --> core
```

`shim`, `install`, `identity` and `core` import no other internal package.[^internal]

[^cmd]: [cmd/mairc](../../../cmd/mairc)
[^internal]: [internal](../../../internal)
[^e2e]: [e2e](../../../e2e)
[^sdk]: [sdk](../../../sdk)
[^gomod]: [go.mod](../../../go.mod)
