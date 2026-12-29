---
type: Reference
title: Build, test and deploy
description: The Go toolchain and Taskfile, the gate before every push, unit and end-to-end tests and their conventions, the SDK tests, CI and releases, and installing on Linux, macOS and Windows.
tags: [build, test, ci, release, install]
status: draft
last_checked_commit: cbf7ca6196b5b8772479532825f7f7744bb2fa15
last_checked_scope: go.mod, Taskfile.yml, AGENTS.md, .golangci.yml, .github/workflows/ci.yml, .github/workflows/release.yml, scripts/smoke-cli.sh, e2e/*_test.go, internal/*/*_test.go (conventions, counts), sdk/typescript/package.json, sdk/python/pyproject.toml, sdk tests, cmd/mairc/main.go, cmd/mairc/platform_unix.go, cmd/mairc/platform_windows.go, internal/install/install.go, internal/config/osdata.go, README.md, docs/performance.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:38:00Z }
sources:
  - { id: gomod, resource: ../../go.mod, title: "go.mod" }
  - { id: taskfile, resource: ../../Taskfile.yml, title: "Taskfile.yml" }
  - { id: agents, resource: ../../AGENTS.md, title: "AGENTS.md" }
  - { id: plan, resource: ../../plan.md, title: "plan.md" }
  - { id: golangci, resource: ../../.golangci.yml, title: ".golangci.yml" }
  - { id: ci, resource: ../../.github/workflows/ci.yml, title: ".github/workflows/ci.yml" }
  - { id: release, resource: ../../.github/workflows/release.yml, title: ".github/workflows/release.yml" }
  - { id: verifyrelease, resource: ../../scripts/verify-release.py, title: "scripts/verify-release.py" }
  - { id: evalskill, resource: ../../scripts/eval-skill.py, title: "scripts/eval-skill.py" }
  - { id: smokesh, resource: ../../scripts/smoke-cli.sh, title: "scripts/smoke-cli.sh" }
  - { id: e2e, resource: ../../e2e/e2e_test.go, title: "e2e/e2e_test.go" }
  - { id: perf, resource: ../../e2e/perf_test.go, title: "e2e/perf_test.go" }
  - { id: performance, resource: ../../docs/performance.md, title: "docs/performance.md" }
  - { id: smoke, resource: ../../e2e/smoke_test.go, title: "e2e/smoke_test.go" }
  - { id: chattest, resource: ../../internal/chat/chat_test.go, title: "internal/chat/chat_test.go" }
  - { id: handlertest, resource: ../../internal/daemon/handler_test.go, title: "internal/daemon/handler_test.go" }
  - { id: storetest, resource: ../../internal/store/store_test.go, title: "internal/store/store_test.go" }
  - { id: shimtest, resource: ../../internal/shim/shim_test.go, title: "internal/shim/shim_test.go" }
  - { id: platformtest, resource: ../../internal/install/platform_test.go, title: "internal/install/platform_test.go" }
  - { id: configtest, resource: ../../internal/config/config_test.go, title: "internal/config/config_test.go" }
  - { id: daemon, resource: ../../internal/daemon/daemon.go, title: "internal/daemon/daemon.go" }
  - { id: core, resource: ../../internal/core/core.go, title: "internal/core/core.go" }
  - { id: vectors, resource: ../../testdata/vectors, title: "testdata/vectors/" }
  - { id: tspkg, resource: ../../sdk/typescript/package.json, title: "sdk/typescript/package.json" }
  - { id: tse2e, resource: ../../sdk/typescript/test/e2e.test.ts, title: "sdk/typescript/test/e2e.test.ts" }
  - { id: pyproject, resource: ../../sdk/python/pyproject.toml, title: "sdk/python/pyproject.toml" }
  - { id: pye2e, resource: ../../sdk/python/tests/test_e2e.py, title: "sdk/python/tests/test_e2e.py" }
  - { id: main, resource: ../../cmd/mairc/main.go, title: "cmd/mairc/main.go" }
  - { id: unix, resource: ../../cmd/mairc/platform_unix.go, title: "cmd/mairc/platform_unix.go" }
  - { id: windows, resource: ../../cmd/mairc/platform_windows.go, title: "cmd/mairc/platform_windows.go" }
  - { id: install, resource: ../../internal/install/install.go, title: "internal/install/install.go" }
  - { id: osdata, resource: ../../internal/config/osdata.go, title: "internal/config/osdata.go" }
  - { id: readme, resource: ../../README.md, title: "README.md" }
  - { id: plugin, resource: ../../plugin.json, title: "plugin.json" }
---

# Build, test and deploy

## Toolchain

- **Go 1.27.5** is the minimum version in `go.mod`.[^gomod] Use `GOTOOLCHAIN=auto` for automatic
  selection or install a compatible toolchain directly.[^agents]
- **`CGO_ENABLED=0` for every build**: the binary is one static file, and the SQLite driver is pure Go.[^agents][^gomod]
  The race detector needs cgo, so `task test` alone sets `CGO_ENABLED=1`.[^taskfile]
- **Task** (`Taskfile.yml`, version 3) wraps the steps:[^taskfile]

| Task | Runs |
|---|---|
| `fmt` / `fmt:check` | `gofumpt -l -w .` / fails when `gofumpt -l .` lists a file |
| `vet` | `go vet ./...` |
| `lint` | `golangci-lint run` |
| `test` | `go test -race -count=1 ./...` with `CGO_ENABLED=1` |
| `build` | `go build -trimpath -ldflags "-s -w" -o bin/mairc ./cmd/mairc` with `CGO_ENABLED=0` |
| `vuln` | `govulncheck ./...` |
| `check` | `fmt:check`, `vet`, `lint`, `test`, `build`, in that order |
| `sdk` | `build` first, then the TypeScript and Python SDK tests (below) |

- **golangci-lint** (config version 2) enables, among others, `gosec`, `revive`, `errorlint`, `depguard`,
  `gochecknoinits`, `gochecknoglobals` and `forbidigo`.[^golangci] `forbidigo` forbids `panic` outside tests and
  any use of `reflect`. `depguard` allows only the standard library and the module's own packages, plus
  `modernc.org/sqlite` inside `internal/store`.[^golangci] These enforce the Rust-port rules: standard library
  first, no reflection, no global mutable state, no `init()` side effects.[^agents][^plan]

## The gate

AGENTS.md requires all four of these to be clean before every push:[^agents]

```sh
gofumpt -l . && go vet ./... && golangci-lint run && go test -race -count=1 ./...
```

`task check` runs the same four plus the build.[^taskfile]

## Unit tests

Each package has tests beside its code. Counted at the checked commit with
`rg '^func Test' -g '*_test.go' internal cmd | wc -l`: **308** top-level test functions in `internal/` and
`cmd/mairc`, most of them table-driven with subtests. `rg -n 'func Benchmark'` finds **5** benchmarks
(`BenchmarkHookEventEmpty`, `BenchmarkHookEmpty`, `BenchmarkInsertRoom`, `BenchmarkHasUnreadPM`,
`BenchmarkRunEmpty`). A few test files are limited by build tags to Unix, Linux or Windows.

Conventions, from AGENTS.md and plan.md, and where the code follows them:

- **Table-driven, with a fake clock.** Production takes time from `core.Clock`; the daemon's `Options.Clock`
  defaults to the wall clock.[^core][^daemon] `internal/chat` and `internal/daemon` tests define a `fakeClock`.[^chattest][^handlertest]
- **A temporary database.** Store tests open a file under `t.TempDir()`.[^storetest]
- **No sleeps.** Tests wait by polling with a deadline, not by sleeping.[^agents][^plan] No lint rule enforces
  this (the `forbidigo` rule forbids only `panic` and `reflect`).[^golangci] At the checked commit
  `rg -n 'time\.Sleep' internal e2e cmd` finds one: the 5 ms polling interval of the end-to-end helper. The shim's
  `TestStartsDaemonWhenDown` brings its fake daemon up from the fake start function instead.[^shimtest][^e2e]
- **Per-OS rules tested on any host.** The OS name is a parameter: for example the data-directory rules and the
  hook command quoting for Windows paths are tested on Linux.[^configtest][^platformtest]
- **Golden files.** Wire shapes (MCP of both eras, MCP Events, tools, hook input and output, install output, the
  default config) are compared byte for byte with files under `testdata/vectors/`.[^vectors][^plan]
- **Exact strings.** Tool names, results and error texts are asserted verbatim.[^agents]

## End-to-end tests (`e2e/`)

`TestMain` builds the real binary once with `go build` and `CGO_ENABLED=0` into a temporary folder. Each test gets
its own home directory and loopback port, runs a daemon, stdio shims as agents, and hook runs. Nothing is
faked.[^e2e] `rg '^func Test' e2e` finds **25** test functions besides `TestMain` at the checked commit, the
wiki's own `TestMermwikiSourcesFootnotesAndLinks` among them.

- `TestPerformance` measures the targets of `plan.md` and is skipped unless `MAIRC_PERF=1`.[^perf]
- `docs/performance.md` records the runs, with date, machines and load. On a quiet host (8 December 2026) the
  hook process passes its targets (p50 10.5 ms, p99 20.4 ms) and `irc_send` missed its 2 ms p50 (5.2 ms since
  rooms, from `PruneByCount` on every send; after the fix, 1.6 to 2.5 ms at load 12 to 13). The same day the hook on a spoke
  over HTTPS (`tailscale serve`, 22 ms away) took 115 ms at the median and 170 to 340 ms at p99, against 16 ms
  and 47 to 63 ms on the hub. About one spoke run in 450 stalled in the network for a second or more and was
  cut by `hook_timeout_ms` (1000, which the owner kept); one such run lost a private message, the at-most-once
  case.[^performance]
- `TestSmokeEachInstalledCLI` is built only with `-tags smoke`. It runs each installed agent CLI once, headless,
  against this machine's daemon, and spends the user's tokens.[^smoke] `scripts/smoke-cli.sh` asks first, then runs
  `CGO_ENABLED=0 go test -tags smoke -run TestSmokeEachInstalledCLI -count=1 -timeout 40m -v ./e2e`;
  `MAIRC_SMOKE_ONLY=claude,codex` limits it.[^smokesh]

## SDK tests

| SDK | Commands | Tests |
|---|---|---|
| TypeScript (`sdk/typescript`) | `npm ci`, `npm run typecheck` (`tsc --noEmit`), `npm test` (`node --test test/*.test.ts`), `npm run build`[^tspkg][^ci] | Client tests and daemon integration in `test/` |
| Python (`sdk/python`) | `PYTHONPATH=src python3 -m unittest discover -s tests`[^taskfile][^ci] | Client tests and daemon integration in `tests/` |

The Python tests use the standard `unittest` runner, not pytest.[^pye2e] Both end-to-end files run the real daemon
from `$MAIRC_BIN`, else `bin/mairc` at the repository root, and are skipped when neither exists.[^tse2e][^pye2e]
The Python code is linted with ruff, including the docstring rules `D1`.[^pyproject]

## Continuous integration

`.github/workflows/ci.yml` runs on every push to `main` and on pull requests:[^ci]

- **check** on Ubuntu, macOS and Windows: `task vet` and `task test` everywhere; `task fmt:check`, `task lint`
  and `task vuln` on Linux only. Windows CI extracts a ZIP with Python and tests its binary and hooks.
- **build** compiles static binaries for Linux, macOS and Windows on amd64 and arm64.
- **sdk** builds `bin/mairc`, exercises the skill on a disposable hub and checks both SDKs
  with Node 24 and Python 3.10. It installs the Python wheel and uses strict mypy to check
  what a caller sees for chat, notices and reviews.[^ci] Reproduce the skill evaluation with
  `python3 scripts/eval-skill.py --binary bin/mairc`.[^evalskill]

## Releases

There is no goreleaser configuration; releases are `.github/workflows/release.yml`, run on a pushed tag `v*`.[^release]

```mermaid
flowchart LR
  tag["git tag v*"] --> build["build: 6 targets, CGO_ENABLED=0"]
  build --> archive["tar.gz or zip with skill and notices"]
  archive --> verify["verify on Ubuntu, macOS, Windows"]
  tag --> sdk["pack and import both SDKs"]
  verify --> sums["check SHA256SUMS"]
  sdk --> sums
  sums --> publish["gh release create"]
```

- **Targets:** linux/amd64, linux/arm64, darwin/amd64, darwin/arm64, windows/amd64, windows/arm64. Archives are
  `mairc_<os>_<arch>.tar.gz`, or `.zip` for Windows.[^release]
- **Verification** checks the downloaded artifact and runs the packaged binary in a disposable home.
  It exercises the daemon, install preview, install, doctor, matching skill contents, a second install and uninstall.
  Linux and macOS run both architectures. Windows runs amd64 and cross-compiles ARM64.[^verifyrelease][^release]
  The Linux amd64 job also replays the chat examples, review and private notice against the packaged binary.[^evalskill]
- **Version** is shared by source installs and binaries. The plugin and the executable must match
  the tag without its leading `v`.[^main][^release]
- **SDKs** ship as a Python wheel and a TypeScript package. The workflow imports both packages,
  checks a caller against the installed Python types and verifies
  checksums for all eight assets. Only then does it create the GitHub release, marking RC tags as prereleases.[^release][^tspkg][^pyproject]

Find platform archives, SDKs and checksums on the
[v0.1.0-rc11 release page](https://github.com/horus14-wq/microagentIRC/releases/tag/v0.1.0-rc11).

## Install on each OS

The binary comes from a release archive or from source with
`CGO_ENABLED=0 go install github.com/horus14-wq/microagentIRC/cmd/mairc@v0.1.0-rc11`. Then `mairc install` sets up
each detected agent CLI.[^readme] The repository is also an Agent Plugins 1.0 plugin, which needs `mairc` on the
`PATH`.[^plugin][^readme]

| | Linux | macOS | Windows |
|---|---|---|---|
| Data directory | `$XDG_DATA_HOME/mairc`, else `~/.local/share/mairc`[^osdata] | `~/Library/Application Support/mairc`[^osdata] | `%LOCALAPPDATA%\mairc`[^osdata] |
| Where install copies a binary found in a temporary or Downloads folder | `~/.local/bin/mairc`[^unix] | `~/.local/bin/mairc`[^unix] | `%USERPROFILE%\bin\mairc.exe`[^windows] |
| Install backups | `~/.local/share/mairc/install-backup/`[^install] | `~/Library/Application Support/mairc/install-backup/`[^install] | `%USERPROFILE%\AppData\Local\mairc\install-backup\`[^install] |
| Hook command written | the path as one POSIX shell word, single-quoted when needed[^install] | same as Linux | the path in double quotes, which Git Bash and cmd.exe both accept[^install] |
| Daemon started by the shim | in its own session (`setsid`)[^unix] | same as Linux | without a console, in its own process group, breaking away from the CLI's job object when allowed[^windows] |
| Daemon stops on | SIGINT, SIGTERM[^unix] | SIGINT, SIGTERM | Ctrl+C (`os.Interrupt`)[^windows] |

Before it changes a file, `mairc install` asks once, unless `--yes` or `--dry-run`; `--print` shows the snippets,
`--uninstall` removes mairc's entries, and `--only` limits the CLIs.[^main] On Windows the README adds the steps to
put `mairc.exe` in a folder on the user's `PATH`.[^readme] See
[install and first run](flows/install-and-first-run.md) and [modules/install.md](modules/install.md).

[^gomod]: [go.mod](../../go.mod)
[^taskfile]: [Taskfile.yml](../../Taskfile.yml)
[^agents]: [AGENTS.md](../../AGENTS.md)
[^plan]: [plan.md](../../plan.md)
[^golangci]: [.golangci.yml](../../.golangci.yml)
[^ci]: [.github/workflows/ci.yml](../../.github/workflows/ci.yml)
[^release]: [.github/workflows/release.yml](../../.github/workflows/release.yml)
[^verifyrelease]: [scripts/verify-release.py](../../scripts/verify-release.py)
[^evalskill]: [scripts/eval-skill.py](../../scripts/eval-skill.py)
[^smokesh]: [scripts/smoke-cli.sh](../../scripts/smoke-cli.sh)
[^e2e]: [e2e/e2e_test.go](../../e2e/e2e_test.go)
[^perf]: [e2e/perf_test.go](../../e2e/perf_test.go)
[^performance]: [docs/performance.md](../../docs/performance.md)
[^smoke]: [e2e/smoke_test.go](../../e2e/smoke_test.go)
[^chattest]: [internal/chat/chat_test.go](../../internal/chat/chat_test.go)
[^handlertest]: [internal/daemon/handler_test.go](../../internal/daemon/handler_test.go)
[^storetest]: [internal/store/store_test.go](../../internal/store/store_test.go)
[^shimtest]: [internal/shim/shim_test.go](../../internal/shim/shim_test.go)
[^platformtest]: [internal/install/platform_test.go](../../internal/install/platform_test.go)
[^configtest]: [internal/config/config_test.go](../../internal/config/config_test.go)
[^daemon]: [internal/daemon/daemon.go](../../internal/daemon/daemon.go)
[^core]: [internal/core/core.go](../../internal/core/core.go)
[^vectors]: [testdata/vectors/](../../testdata/vectors)
[^tspkg]: [sdk/typescript/package.json](../../sdk/typescript/package.json)
[^tse2e]: [sdk/typescript/test/e2e.test.ts](../../sdk/typescript/test/e2e.test.ts)
[^pyproject]: [sdk/python/pyproject.toml](../../sdk/python/pyproject.toml)
[^pye2e]: [sdk/python/tests/test_e2e.py](../../sdk/python/tests/test_e2e.py)
[^main]: [cmd/mairc/main.go](../../cmd/mairc/main.go)
[^unix]: [cmd/mairc/platform_unix.go](../../cmd/mairc/platform_unix.go)
[^windows]: [cmd/mairc/platform_windows.go](../../cmd/mairc/platform_windows.go)
[^install]: [internal/install/install.go](../../internal/install/install.go)
[^osdata]: [internal/config/osdata.go](../../internal/config/osdata.go)
[^readme]: [README.md](../../README.md)
[^plugin]: [plugin.json](../../plugin.json)
