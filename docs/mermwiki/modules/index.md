---
type: Index
title: Modules
description: Rust implementation modules, process tests and client SDKs.
tags: [modules, index]
status: draft
last_checked_commit: 46c731de2919628125137bcd589eab06190b3a18
last_checked_scope: src, scripts, sdk, docs/mermwiki/modules
generated: { by: codex, at: 2026-12-29T06:00:00Z }
sources:
  - { id: lib, resource: ../../../src/lib.rs, title: "Application entry points" }
  - { id: core, resource: ../../../src/core.rs, title: "Core" }
  - { id: daemon, resource: ../../../src/daemon.rs, title: "Daemon" }
  - { id: tests, resource: ../../../scripts/test_app.py, title: "Process tests" }
  - { id: sdk, resource: ../../../sdk, title: "SDKs" }
---

# Modules

These pages describe the executable, its implementation, checks and clients.[^lib][^tests][^sdk]

## The binary

| Page | What it covers |
|---|---|
| [Command line](cmd-mairc.md) | Command dispatch and the owner-facing CLI. |

## The contract and the rules

| Page | What it covers |
|---|---|
| [core](core.md) | Shared values, settings and hub state. |
| [chat](chat.md) | Names, sends, delivery, rooms and event feeds. |
| [store](store.md) | SQLite, encrypted snapshots, recovery and retention. |
| [identity and names](identity-and-names.md) | Managed credentials, recovery, legacy seats and name rules. |
| [config](config.md) | Paths, settings, tokens and machine policy. |

## Protocol and processes

| Page | What it covers |
|---|---|
| [mcp](mcp.md) | JSON-RPC, MCP methods, resources, reviews and events. |
| [tools](tools.md) | The chat tool definitions and results. |
| [daemon](daemon.md) | HTTP, sessions, hub dispatch and the delivery bridge. |
| [shim](shim.md) | Managed attachment and ordinary HTTP forwarding. |
| [hook](hook.md) | Delivery checks and client-specific output. |

## Setup and checks

| Page | What it covers |
|---|---|
| [install](install.md) | Client setup and configuration writers. |
| [doctor](doctor.md) | Setup checks and optional live client probes. |

## Tests and clients

| Page | What it covers |
|---|---|
| [e2e](e2e.md) | Rust and isolated process checks. |
| [SDKs](sdks.md) | TypeScript and Python clients. |

## Import graph

The application dispatcher routes commands to the implementation modules. The daemon owns a hub whose state is shared with chat, store and coordination operations. Socket waits happen outside the serialized hub worker.[^lib][^core][^daemon]

```mermaid
flowchart TD
  app["Application dispatcher"] --> daemon
  app --> shim
  app --> hook
  app --> cli["CLI, install and doctor"]
  daemon --> hub["Hub and SQLite"]
  daemon --> mcp["MCP and tools"]
  hub --> chat["Chat"]
  hub --> store["Store"]
  hub --> coord["Coordination"]
```

[^lib]: [Application entry points](../../../src/lib.rs)
[^core]: [Core](../../../src/core.rs)
[^daemon]: [Daemon](../../../src/daemon.rs)
[^tests]: [Process tests](../../../scripts/test_app.py)
[^sdk]: [SDKs](../../../sdk)
