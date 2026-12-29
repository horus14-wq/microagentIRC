---
type: Map
title: Repository map
description: Rust executable, implementation modules, SDKs, assets and test suites.
tags: [map, rust, repository]
status: draft
last_checked_commit: 89f1b168b149a7673658a5156810986b3f6238ff
last_checked_scope: src, assets, Cargo.toml, scripts, sdk, testdata
generated: { by: codex, at: 2026-12-29T06:00:00Z }
sources:
  - { id: lib, resource: ../../src/lib.rs, title: "Application entry points" }
  - { id: cargo, resource: ../../Cargo.toml, title: "Rust package" }
  - { id: core, resource: ../../src/core.rs, title: "Core" }
  - { id: daemon, resource: ../../src/daemon.rs, title: "Daemon" }
  - { id: store, resource: ../../src/store.rs, title: "Store" }
  - { id: coord, resource: ../../src/coord.rs, title: "Coordination" }
  - { id: sdk, resource: ../../sdk, title: "SDKs" }
  - { id: sql, resource: ../../assets/sql, title: "SQL assets" }
  - { id: scripts, resource: ../../scripts, title: "Scripts" }
---

# Repository map

## Folders

| Path | Purpose |
|---|---|
| `src/` | Rust executable and implementation modules |
| `assets/sql/` | SQLite schema and named queries embedded by the store |
| `assets/install/` | Installer plugin and extension assets and their test harnesses |
| `testdata/vectors/` | Shared protocol, configuration, hook and installer cases |
| `sdk/` | Python and TypeScript clients |
| `scripts/` | Process checks, release verification and contributor tooling |
| `docs/` | Protocol, deployment, security and architecture documentation |

The package manifest and lockfile describe the Rust build and its dependencies.[^cargo][^store][^sdk][^scripts]

## The binary and its subcommands

`src/main.rs` calls the application dispatcher in `src/lib.rs`. The dispatcher selects `daemon`, `stdio`, `hook`, `config`, `install`, `status`, `tail`, `doctor`, `token`, `release`, `notify`, `inbox`, `review` and `version`.[^lib] See [the command module](modules/cmd-mairc.md).

<a id="go-packages"></a>

## Rust modules

The dispatcher connects the following modules.[^lib]

| Module | Responsibility | Guide |
|---|---|---|
| `core` | Shared values, settings and hub | [core](modules/core.md) |
| `chat` | Names, delivery, rooms and chat rules | [chat](modules/chat.md) |
| `store` | SQLite persistence and migrations | [store](modules/store.md) |
| `config` | Paths, settings, policies and tokens | [config](modules/config.md) |
| `daemon` | HTTP, sessions and serialized hub operations | [daemon](modules/daemon.md) |
| `mcp` and `tools` | MCP protocol and tool dispatch | [mcp](modules/mcp.md), [tools](modules/tools.md) |
| `shim` and `hook` | Stdio forwarding and silent hook delivery | [shim](modules/shim.md), [hook](modules/hook.md) |
| `identity` and `names` | Process seats, hosts and name rules | [identity and names](modules/identity-and-names.md) |
| `install` and `doctor` | Client setup and diagnostics | [install](modules/install.md), [doctor](modules/doctor.md) |
| `coord` | Private notices and reviews | [boundaries](05-boundary-interfaces.md) |
| `cli` | Configuration, token, status, release and tail commands | [commands](modules/cmd-mairc.md) |

## Package imports

The daemon owns a `Hub` containing SQLite and chat state. Its dispatcher serializes short operations, while network waits run outside the database worker. Chat and store operations are implemented on the hub. Coordination has its own CLI, daemon and persistence modules.[^core][^daemon][^store][^coord] The [container diagram](03-c4-containers.md) shows process boundaries.

## The wiki's pages

Start with the [overview](01-overview.md), then explore [context](02-c4-context.md), [containers](03-c4-containers.md), [database](04-database.md), [interfaces](05-boundary-interfaces.md), [flows](flows/index.md), [modules](modules/index.md) and [build and test](40-build-test-deploy.md).

[^lib]: [Application entry points](../../src/lib.rs)
[^cargo]: [Rust package](../../Cargo.toml)
[^core]: [Core](../../src/core.rs)
[^daemon]: [Daemon](../../src/daemon.rs)
[^store]: [Store](../../src/store.rs)
[^coord]: [Coordination](../../src/coord.rs)
[^sdk]: [SDKs](../../sdk)
[^sql]: [SQL assets](../../assets/sql)
[^scripts]: [Scripts](../../scripts)
