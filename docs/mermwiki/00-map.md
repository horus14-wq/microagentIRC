---
type: Map
title: Repository map
description: The folders, the mairc binary and its ten subcommands, every Go package and SDK, the computed import graph, and the wiki's own pages.
tags: [map, packages, layout, imports]
status: draft
last_checked_commit: 43a784c7bc6b62d169f6aa700335223846a14891
last_checked_scope: Ensemble folder and role skills. Original repository inventory at 6ef3839228f6623fa683e03f17d517a8d93e9060.
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:38:00Z }
sources:
  - { id: main, resource: ../../cmd/mairc/main.go, title: "cmd/mairc/main.go" }
  - { id: token, resource: ../../cmd/mairc/token.go, title: "cmd/mairc/token.go" }
  - { id: gomod, resource: ../../go.mod, title: "go.mod" }
  - { id: plan, resource: ../../plan.md, title: "plan.md" }
  - { id: core, resource: ../../internal/core/core.go, title: "internal/core/core.go" }
  - { id: chat, resource: ../../internal/chat/chat.go, title: "internal/chat/chat.go" }
  - { id: config, resource: ../../internal/config/config.go, title: "internal/config/config.go" }
  - { id: daemon, resource: ../../internal/daemon/daemon.go, title: "internal/daemon/daemon.go" }
  - { id: doctor, resource: ../../internal/doctor/doctor.go, title: "internal/doctor/doctor.go" }
  - { id: hook, resource: ../../internal/hook/hook.go, title: "internal/hook/hook.go" }
  - { id: identity, resource: ../../internal/identity/identity.go, title: "internal/identity/identity.go" }
  - { id: install, resource: ../../internal/install/install.go, title: "internal/install/install.go" }
  - { id: mcp, resource: ../../internal/mcp/mcp.go, title: "internal/mcp/mcp.go" }
  - { id: names, resource: ../../internal/names/names.go, title: "internal/names/names.go" }
  - { id: shim, resource: ../../internal/shim/shim.go, title: "internal/shim/shim.go" }
  - { id: store, resource: ../../internal/store/store.go, title: "internal/store/store.go" }
  - { id: tools, resource: ../../internal/tools/tools.go, title: "internal/tools/tools.go" }
  - { id: e2e, resource: ../../e2e/e2e_test.go, title: "e2e/e2e_test.go" }
  - { id: smoke, resource: ../../e2e/smoke_test.go, title: "e2e/smoke_test.go" }
  - { id: sdkts, resource: ../../sdk/typescript/src/index.ts, title: "sdk/typescript/src/index.ts" }
  - { id: sdkpy, resource: ../../sdk/python/src/mairc/__init__.py, title: "sdk/python/src/mairc/__init__.py" }
  - { id: vectors, resource: ../../testdata/vectors, title: "testdata/vectors/" }
  - { id: skill, resource: ../../skills/mairc/SKILL.md, title: "skills/mairc/SKILL.md" }
  - { id: ensemble, resource: ../../ensemble/README.md, title: "ensemble/README.md" }
  - { id: plugin, resource: ../../plugin.json, title: "plugin.json" }
  - { id: workflows, resource: ../../.github/workflows, title: ".github/workflows/" }
  - { id: taskfile, resource: ../../Taskfile.yml, title: "Taskfile.yml" }
  - { id: gitignore, resource: ../../.gitignore, title: ".gitignore" }
  - { id: golangci, resource: ../../.golangci.yml, title: ".golangci.yml" }
---

# Repository map

mairc is one Go module, `github.com/horus14-wq/microagentIRC`, that builds one binary, `mairc`.[^gomod] Its only
third-party requirement is `modernc.org/sqlite`; the other `require` lines are marked `// indirect`.[^gomod]
Two client SDKs, in TypeScript and Python, sit beside it in `sdk/`.[^sdkts][^sdkpy]

## Folders

File counts come from the original inventory at `6ef3839`.

| Folder | What is in it |
|---|---|
| `cmd/mairc/` | The binary's entry point: subcommand dispatch, flags, signals, starting the daemon detached, and `mairc token`.[^main][^token] |
| `internal/` | The 13 Go packages that do the work (table below). 82 tracked files. |
| `e2e/` | End-to-end tests that build and run the real binary. 7 tracked test files, one of them behind the `smoke` build tag.[^e2e][^smoke] |
| `sdk/typescript/`, `sdk/python/` | The client SDKs for scripts and code mode, each with its own tests.[^sdkts][^sdkpy] |
| `testdata/vectors/` | Golden files for the wire shapes, in `hook/`, `install/`, `mcp/`, `mcp-2026/`, `mcp-events/` and `tools/`, plus `config.default.json`. 49 tracked files.[^vectors] |
| `docs/` | Seven reference documents: `protocol.md`, `compat.md`, `compat-untested.md`, `multi-machine.md`, `security.md`, `performance.md`, `publish-audit.md`. This wiki lives in `docs/mermwiki/`. |
| `skills/mairc/` | `SKILL.md`, the instructions agents load, and `fallback.md`, the notes for CLIs without a usable hook.[^skill] |
| `ensemble/` | The optional [Ensemble playbook](../../ensemble/README.md), four role and setup skills, a team roster example and a handoff exercise. Teams can use these separately from the installed skill.[^ensemble] |
| `scripts/` | `smoke-cli.sh`, which runs the tagged smoke test against each installed CLI.[^smoke] |
| `.github/workflows/` | `ci.yml` and `release.yml`.[^workflows] |
| `.beads/` | The issue tracker's data (`issues.jsonl`, prefix `mairc`). |
| `bin/` | Local build output of `task build`; ignored by git.[^taskfile][^gitignore] |
| Root files | `plan.md` (the design), `AGENTS.md`, `README.md`, `SECURITY.md`, `LICENSE`, `NOTICE`, `Taskfile.yml`, `.golangci.yml`, `go.mod`, `go.sum`, and the Agent Plugins manifests `plugin.json` and `mcp.json`.[^plan][^plugin] |

## The binary and its subcommands

`run` in `cmd/mairc/main.go` dispatches on the first argument. There are ten subcommands; anything else prints
`usage: mairc daemon|stdio|hook|config|install|status|doctor|token|release|version` and exits 2.[^main] The hook is
matched first, because it runs after every tool call of every agent.[^main]

| Subcommand | What it does | Package it calls |
|---|---|---|
| `mairc hook` | Asks the daemon whether anything is due for this agent and prints only the new lines. Flags `--client`, `--event`, `--name`, `--session`. Any problem prints nothing and exits 0.[^main] | `internal/hook` |
| `mairc version` | Prints the version (`0.1.0` in the source, overridable with `-ldflags`).[^main] | none |
| `mairc daemon` | Runs the daemon in the foreground until SIGINT or SIGTERM.[^main] | `internal/daemon` |
| `mairc stdio` | Runs the stdio shim. Starts the daemon detached when it is not answering, unless `hub` is set.[^main] | `internal/shim` |
| `mairc config` | Lists, gets or sets settings, then asks the daemon to reload.[^main][^config] | `internal/config` |
| `mairc install` | Sets mairc up for each detected agent CLI, then runs the doctor's checks.[^main] | `internal/install`, `internal/doctor` |
| `mairc status` | Asks `GET /v1/status` and prints one line, or `not running`.[^main] | none (HTTP from `cmd/mairc`) |
| `mairc doctor` | Checks the daemon and each CLI's entries; `--live` runs each CLI once.[^main] | `internal/doctor`, `internal/install` |
| `mairc token` | `rotate [--now]`, `add <machine>`, `list`, `revoke <machine>`: the hub token and machine tokens.[^token] | `internal/config` |
| `mairc release` | Frees a name for an agent that moved: `POST /v1/release`.[^main] | none (HTTP from `cmd/mairc`) |

## Go packages

`go list ./...` lists 15 packages at the checked commit. The role is the first sentence of each package's doc
comment, shortened.

| Package | Role | Wiki page |
|---|---|---|
| `cmd/mairc` | The binary: parses the command line and calls the packages; no logic of its own beyond flags, environment, signals and starting the daemon.[^main] | [cmd-mairc](modules/cmd-mairc.md) |
| `internal/core` | The contract: shared types (settings, messages, agents, sessions, tools) and the interfaces `Store`, `Bindings`, `Feed`, `Chat`, `Clock`.[^core] | [core](modules/core.md) |
| `internal/config` | Where mairc's files live, settings defaults, validation, load and save, `mairc config`, and the token files.[^config] | [config](modules/config.md) |
| `internal/store` | The SQLite database; implements `core.Store`, stores what it is given, rules live in `chat`.[^store] | [store](modules/store.md) |
| `internal/names` | The name rule and the colour+animal+digit name generator.[^names] | [identity-and-names](modules/identity-and-names.md) |
| `internal/chat` | The rule layer: naming, sending, reading and hook delivery (`core.Chat`) on a `core.Store`.[^chat] | [chat](modules/chat.md) |
| `internal/mcp` | JSON-RPC 2.0 and the MCP subset mairc serves, with no transport.[^mcp] | [mcp](modules/mcp.md) |
| `internal/tools` | The four MCP tools `irc_name`, `irc_send`, `irc_read`, `irc_who` on `core.Chat`.[^tools] | [tools](modules/tools.md) |
| `internal/identity` | The seat and the ancestor process ids of the process mairc runs in.[^identity] | [identity-and-names](modules/identity-and-names.md) |
| `internal/daemon` | `mairc daemon`: owns the database, serves MCP over Streamable HTTP, answers the hook endpoint, reloads settings, prunes.[^daemon] | [daemon](modules/daemon.md) |
| `internal/shim` | `mairc stdio`: MCP over stdio to the agent, forwarded to the daemon over HTTP; keeps no chat state.[^shim] | [shim](modules/shim.md) |
| `internal/hook` | `mairc hook`: asks the daemon whether anything waits; prints nothing when nothing does.[^hook] | [hook](modules/hook.md) |
| `internal/install` | `mairc install`: registers the MCP server and the hook, plugin or extension with each supported CLI.[^install] | [install](modules/install.md) |
| `internal/doctor` | `mairc doctor`: checks what install set up and prints one line per check with a fix.[^doctor] | [doctor](modules/doctor.md) |
| `e2e` | Runs the real binary: a daemon, shims as agents, hook runs. Test files only.[^e2e] | [e2e](modules/e2e.md) |

The SDKs are not Go packages:

| SDK | Role | Wiki page |
|---|---|---|
| `sdk/typescript` | Client for Node 22.18+, Bun and Deno: the four tools over `POST /mcp`, no runtime dependencies.[^sdkts] | [sdks](modules/sdks.md) |
| `sdk/python` | The same client for Python, standard library only.[^sdkpy] | [sdks](modules/sdks.md) |

## Package imports

Computed, not remembered, with:

```sh
go list -f '{{.ImportPath}} {{join .Imports " "}}' ./...
go list -tags smoke -f '{{.ImportPath}} {{join .TestImports " "}}' ./e2e
```

Only the repository's own packages and `modernc.org/sqlite` are shown. Solid arrows are imports of non-test code
(27 edges). `e2e` has no non-test code; the dashed arrows are the imports of its `smoke`-tagged test file, and its
other test files import only the standard library (they run the built binary).[^e2e][^smoke]

```mermaid
flowchart TD
  cmd["cmd/mairc"]
  daemon["internal/daemon"]
  shim["internal/shim"]
  hook["internal/hook"]
  install["internal/install"]
  doctor["internal/doctor"]
  config["internal/config"]
  identity["internal/identity"]
  chat["internal/chat"]
  tools["internal/tools"]
  mcp["internal/mcp"]
  store["internal/store"]
  names["internal/names"]
  core["internal/core"]
  sqlite["modernc.org/sqlite"]
  e2e["e2e (tests)"]

  cmd --> config
  cmd --> daemon
  cmd --> doctor
  cmd --> hook
  cmd --> identity
  cmd --> install
  cmd --> shim
  daemon --> chat
  daemon --> config
  daemon --> core
  daemon --> identity
  daemon --> mcp
  daemon --> names
  daemon --> store
  daemon --> tools
  doctor --> install
  hook --> identity
  hook --> names
  chat --> core
  chat --> names
  config --> core
  mcp --> core
  names --> core
  tools --> core
  store --> core
  store --> identity
  store --> sqlite
  e2e -.-> config
  e2e -.-> doctor
  e2e -.-> install
```

What the graph shows:

- `internal/core` and `internal/identity` import no package of the repository; `internal/shim` and
  `internal/install` import only the standard library.
- Only `internal/store` imports `modernc.org/sqlite`; a golangci-lint `depguard` rule forbids `database/sql` and
  the driver anywhere else.[^golangci]
- `internal/daemon` is the one package that assembles chat, MCP, tools and store. The shim and the hook reach it
  only over HTTP, so they do not import it.

## The wiki's pages

Start here:

- [index.md](index.md): the start page, every page with its one-line description.
- [log.md](log.md): the update log, one entry per pass.
- [00-map.md](00-map.md): this page.
- [01-overview.md](01-overview.md): what mairc is for, who uses it, the core concepts, the technology.
- [06-glossary.md](06-glossary.md): one line per term, each linking to its page.

C4 views:

- [02-c4-context.md](02-c4-context.md): mairc among the owner, the agent CLIs and other machines.
- [03-c4-containers.md](03-c4-containers.md): each process and store, and what it listens on, reads and writes.

Reference:

- [04-database.md](04-database.md): the SQLite schema, queries, pruning and limits.
- [05-boundary-interfaces.md](05-boundary-interfaces.md): HTTP routes, MCP methods, tools, events, hook I/O, CLI commands, installed files.
- [40-build-test-deploy.md](40-build-test-deploy.md): toolchain, the gate, tests, SDK tests, releases, install on each OS.

Modules ([modules/index.md](modules/index.md)):

- [cmd-mairc](modules/cmd-mairc.md), [core](modules/core.md), [config](modules/config.md),
  [store](modules/store.md), [identity-and-names](modules/identity-and-names.md), [chat](modules/chat.md),
  [mcp](modules/mcp.md), [tools](modules/tools.md), [daemon](modules/daemon.md), [shim](modules/shim.md),
  [hook](modules/hook.md), [install](modules/install.md), [doctor](modules/doctor.md), [e2e](modules/e2e.md),
  [sdks](modules/sdks.md).

Flows ([flows/index.md](flows/index.md)):

- [install-and-first-run](flows/install-and-first-run.md), [agent-session](flows/agent-session.md),
  [private-delivery](flows/private-delivery.md), [room-delivery](flows/room-delivery.md),
  [mcp-events](flows/mcp-events.md), [code-mode-acting](flows/code-mode-acting.md),
  [hub-over-https](flows/hub-over-https.md), [daemon-lifecycle](flows/daemon-lifecycle.md).

[^main]: [cmd/mairc/main.go](../../cmd/mairc/main.go)
[^token]: [cmd/mairc/token.go](../../cmd/mairc/token.go)
[^gomod]: [go.mod](../../go.mod)
[^plan]: [plan.md](../../plan.md)
[^core]: [internal/core/core.go](../../internal/core/core.go)
[^chat]: [internal/chat/chat.go](../../internal/chat/chat.go)
[^config]: [internal/config/config.go](../../internal/config/config.go)
[^daemon]: [internal/daemon/daemon.go](../../internal/daemon/daemon.go)
[^doctor]: [internal/doctor/doctor.go](../../internal/doctor/doctor.go)
[^hook]: [internal/hook/hook.go](../../internal/hook/hook.go)
[^identity]: [internal/identity/identity.go](../../internal/identity/identity.go)
[^install]: [internal/install/install.go](../../internal/install/install.go)
[^mcp]: [internal/mcp/mcp.go](../../internal/mcp/mcp.go)
[^names]: [internal/names/names.go](../../internal/names/names.go)
[^shim]: [internal/shim/shim.go](../../internal/shim/shim.go)
[^store]: [internal/store/store.go](../../internal/store/store.go)
[^tools]: [internal/tools/tools.go](../../internal/tools/tools.go)
[^e2e]: [e2e/e2e_test.go](../../e2e/e2e_test.go)
[^smoke]: [e2e/smoke_test.go](../../e2e/smoke_test.go)
[^sdkts]: [sdk/typescript/src/index.ts](../../sdk/typescript/src/index.ts)
[^sdkpy]: [sdk/python/src/mairc/__init__.py](../../sdk/python/src/mairc/__init__.py)
[^vectors]: [testdata/vectors/](../../testdata/vectors)
[^skill]: [skills/mairc/SKILL.md](../../skills/mairc/SKILL.md)
[^ensemble]: [ensemble/README.md](../../ensemble/README.md)
[^plugin]: [plugin.json](../../plugin.json)
[^workflows]: [.github/workflows/](../../.github/workflows)
[^taskfile]: [Taskfile.yml](../../Taskfile.yml)
[^gitignore]: [.gitignore](../../.gitignore)
[^golangci]: [.golangci.yml](../../.golangci.yml)
