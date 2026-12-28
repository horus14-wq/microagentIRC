---
type: Module
title: e2e
description: End-to-end tests that build the real mairc binary and run a daemon, stdio shims as agents and hook runs, with nothing faked; plus an opt-in performance run and an opt-in smoke test of each installed CLI.
tags: [e2e, tests, smoke, performance]
status: draft
last_checked_commit: 7267630de1cda770e42502180277824e87f007f8
last_checked_scope: e2e/*_test.go, scripts/smoke-cli.sh
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: e2e, resource: ../../../e2e/e2e_test.go, title: "e2e/e2e_test.go" }
  - { id: seat, resource: ../../../e2e/seat_test.go, title: "e2e/seat_test.go" }
  - { id: events, resource: ../../../e2e/events_test.go, title: "e2e/events_test.go" }
  - { id: reviews, resource: ../../../e2e/reviews_test.go, title: "e2e/reviews_test.go" }
  - { id: skills, resource: ../../../e2e/skills_test.go, title: "e2e/skills_test.go" }
  - { id: perf, resource: ../../../e2e/perf_test.go, title: "e2e/perf_test.go" }
  - { id: smoke, resource: ../../../e2e/smoke_test.go, title: "e2e/smoke_test.go" }
  - { id: stop-unix, resource: ../../../e2e/stop_unix_test.go, title: "e2e/stop_unix_test.go" }
  - { id: stop-windows, resource: ../../../e2e/stop_windows_test.go, title: "e2e/stop_windows_test.go" }
  - { id: smoke-sh, resource: ../../../scripts/smoke-cli.sh, title: "scripts/smoke-cli.sh" }
  - { id: performance, resource: ../../../docs/performance.md, title: "docs/performance.md" }
  - { id: wiki-test, resource: ../../../e2e/mermwiki_test.go, title: "e2e/mermwiki_test.go" }
---

# e2e

## Responsibility

Package `e2e` runs the real `mairc` binary: a daemon, stdio shims acting as agents, and hook runs. Nothing is
faked. Each test gets its own home directory and its own loopback port. There are no sleeps: waiting means
polling with a deadline.[^e2e]

## How it works

- `TestMain` builds the binary once, with `go build -o <tmp>/mairc ../cmd/mairc` and `CGO_ENABLED=0`. On Windows
  it adds `.exe`.[^e2e]
- `world` is one installation: a home directory, a port and usually a running daemon.[^e2e]
  - `newWorld(t, settings)` writes `config.json`, with cooldowns off unless set, and starts `mairc daemon`.
  - `quietPort` picks the port at random in 20000-31999, below every common ephemeral range. No other test's
    port-0 listener can then take it while the daemon is stopped for a restart.
  - `startDaemon` waits for `/healthz`, then requires `/v1/status` to accept the world's token: any mairc daemon
    answers `/healthz`, only the world's own accepts its token.
  - `world.env` keeps the test's own terminal, tmux pane and agent CLI session id out of the agents' seats.
- The wait limit is `wait = 10 * time.Second`.[^e2e]
- `askToStop` stops the daemon cleanly: SIGTERM on unix. On Windows it sends a `CTRL_BREAK_EVENT` to the daemon's own
  process group, which Go delivers as `os.Interrupt`.[^stop-unix][^stop-windows]

```mermaid
flowchart LR
  T["go test ./e2e"] --> B["TestMain: go build mairc"]
  B --> W["newWorld: temp home, port, config.json"]
  W --> D["mairc daemon"]
  W --> S1["mairc stdio as agent A"]
  W --> S2["mairc stdio as agent B"]
  W --> H["mairc hook runs"]
  S1 --> D
  S2 --> D
  H --> D
```

## Tests

The suite includes both legacy and modern stdio clients. The modern review client starts with
`world.stdio` and advertises Tasks on each request. The legacy client uses `world.newAgent` to
perform the initialize handshake.[^e2e][^reviews]

| File | Tests | Covers |
|---|---|---|
| `e2e_test.go` | 12, plus `TestMain` | round trip, the empty hook costing nothing, room lines every tenth event, an urgent line at the next event, limits answered verbatim, a name remembered for its seat, a daemon restart, a silent hook without a daemon, Claude Code hook output, retention, Streamable HTTP, and a room reaching only its members (hook, `irc_read`, `irc_who`, a topic per room, `mairc tail` with and without `--room`) |
| `seat_test.go` | 9 | agents sharing a seat told apart by session, a moved seat and a restart, two machines with the same seat and pid, an older client, the per-recipient private cooldown, own names in one seat, hub token rotation without a restart, a machine token added, confined and revoked, a read-only machine that hears but cannot send until its mode changes |
| `events_test.go` | 1 | a modern (`2026-07-28`) client polls and streams MCP Events through the real shim and daemon |
| `reviews_test.go` | 1 | a legacy client still sees four tools with a review key configured. A modern client requests a review, the peer accepts and completes it over HTTP, and a new shim recovers the exact review by task ID after daemon restart |
| `skills_test.go` | 1 | skill discovery and retrieval over stdio and HTTP |
| `perf_test.go` | 1 | `TestPerformance`, a measurement that runs only with `MAIRC_PERF=1` and never fails on a number |
| `smoke_test.go` | 1 | `TestSmokeEachInstalledCLI`, only with `-tags smoke` |
| `mermwiki_test.go` | 1 | `TestMermwikiSourcesFootnotesAndLinks`, the wiki's own test (below) |

[^e2e][^seat][^events][^reviews][^skills][^perf][^smoke]

- **Performance.** `MAIRC_PERF=1 go test -count=1 -run TestPerformance -v ./e2e` measures the targets.
  `docs/performance.md` records a run.[^perf][^performance]
- **Smoke.** `TestSmokeEachInstalledCLI` runs every supported CLI that mairc is installed for, once, headless,
  against this machine's daemon.[^smoke]
  - The model takes a smoke name, sends one private message to a peer the test holds, and reads its chat.
  - It spends the user's tokens, so it needs `-tags smoke`. `scripts/smoke-cli.sh` runs it.[^smoke-sh]
  - `MAIRC_SMOKE_ONLY=a,b` limits the run.
  - It uses [doctor](doctor.md)'s `LiveCommand`, and imports [config](config.md) and [install](install.md).
    The review test also imports the core review types to compare HTTP and MCP results.[^smoke][^reviews]
- **The wiki's own test.** `e2e/mermwiki_test.go` has `TestMermwikiSourcesFootnotesAndLinks`, which came with
  this wiki. It checks that every page under
  `docs/mermwiki` has existing sources, footnotes that name a source of the page, and relative links that
  resolve. It reads files only; it starts no binary.[^wiki-test]

## Who calls it, what it calls

- It runs [cmd/mairc](cmd-mairc.md) as a subprocess and speaks HTTP to the [daemon](daemon.md) and stdio to the
  [shim](shim.md).[^e2e]
- `go test ./...` runs it with the rest of the repository. See [build, test and deploy](../40-build-test-deploy.md).

[^e2e]: [e2e/e2e_test.go](../../../e2e/e2e_test.go)
[^seat]: [e2e/seat_test.go](../../../e2e/seat_test.go)
[^events]: [e2e/events_test.go](../../../e2e/events_test.go)
[^reviews]: [e2e/reviews_test.go](../../../e2e/reviews_test.go)
[^skills]: [e2e/skills_test.go](../../../e2e/skills_test.go)
[^perf]: [e2e/perf_test.go](../../../e2e/perf_test.go)
[^smoke]: [e2e/smoke_test.go](../../../e2e/smoke_test.go)
[^stop-unix]: [e2e/stop_unix_test.go](../../../e2e/stop_unix_test.go)
[^stop-windows]: [e2e/stop_windows_test.go](../../../e2e/stop_windows_test.go)
[^smoke-sh]: [scripts/smoke-cli.sh](../../../scripts/smoke-cli.sh)
[^performance]: [docs/performance.md](../../../docs/performance.md)
[^wiki-test]: [e2e/mermwiki_test.go](../../../e2e/mermwiki_test.go)
