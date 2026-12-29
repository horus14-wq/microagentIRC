# Rewriting mairc in Rust and retiring Go

**Implementation in progress · 29 December 2026 · `mairc-k83`**

Ship one Rust executable named `mairc`. Existing installations should be able to
replace the executable, restart the daemon and keep their names, unread messages,
settings and clients. Keep Go as the shipping implementation and comparison
reference while Rust is under development. Switch all six release archives
together. After a successful Rust release candidate and rollback rehearsal,
remove Go from the active tree and keep the final Go release available by tag.

| Milestone | What must work | Shipping binary |
| --- | --- | --- |
| Reference | Go agrees with a second Go run on isolated inputs | Go |
| Client | Rust hook and shim work with an existing hub | Go |
| Hub | Both client generations work with Rust and the database reopens in Go | Go |
| Candidate | Six archives, SDKs, pilot and rollback pass | Rust prerelease |
| Retirement | A clean machine without Go can reproduce the release | Rust only |

First, run the Rust hook and stdio client against the Go daemon in
a temporary home. This exercises the most frequently invoked code, measures
startup cost and proves the protocol boundary before Rust touches anyone's data.
Never mirror live traffic to two daemons. Reading a PM or invoking a hook can
consume it.

## 1. Establish the reference

This plan uses `main` at `16a0948`. The implementation matches `v0.1.0-rc11`
there. The two later commits add Ensemble and related documentation. At the
start of the port, record the actual Go reference commit and artifact hashes.
If a Go fix ships during the port, add its regression case to both suites and
refresh the reference explicitly.

The starting inventory is 62 Go source files and 70 Go test files, with
456 `Test…(t *testing.T)` functions across build tags, six benchmarks, one
fuzz target and 51 files under `testdata/vectors/`. These are source counts.
Platform guards, subtests and opt-in runs need separate accounting.

- Start with [the original design](../plan.md) §§9–11, `internal/core/*.go`,
  [the protocol](protocol.md), [security](security.md) and the Go tests. The
  contract includes `envelope.go`, `policy.go`, `notices.go` and `reviews.go`.
  Where they disagree, capture the shipping behavior in a reproducer and
  record the discrepancy before deciding on any change.
- The first implementation bead must amend the port exclusion in `plan.md` §1,
  §§9–12 and [AGENTS.md](../AGENTS.md) together. Define the temporary two-language
  gates, Rust dependencies and ownership of the contract. Keep the Go contract
  in force through the transition. At retirement, make the Rust core and the
  shared vectors authoritative in the same commit that removes Go. Keep `main`, the `mairc` bead prefix and this
  repository's commit conventions.
- Keep the protocol revisions, defaults, SQLite layout, plugin, SDK APIs and
  support matrix fixed. Defer unrelated fixes, storage redesign, new tools,
  a Rust SDK and new distribution channels. The Python and TypeScript SDKs,
  JavaScript integrations, skills and Ensemble remain independent consumers.

## 2. Build the comparison harness first

1. Allow the Go `e2e` runner to use an explicit absolute executable path.
   Its `TestMain` currently builds `../cmd/mairc`. Keep that default for Go,
   fail on a missing explicit path, and allow separate paths for daemon, shim
   and hook. Replace the Go store writes in `TestSkillOverStdioAndHTTP` with
   client-created members. Keep the 50+2 pagination assertion.
2. Give each run its own home, port, synthetic credentials, working directory
   and controlled CLI environment. Run the same scenario against two Go copies
   first to identify nondeterminism. Capture raw stdin/stdout/stderr, exit codes,
   HTTP status, meaningful headers and bodies, stream order, resulting files
   and logical database state. Keep private test material out of logs.
3. Reuse all existing vectors unchanged, including LF endings. The MCP fixtures
   use fake tools and a fixed server version. Recreate that harness separately
   from checks of the actual catalogue. Add missing examples from Go for
   policy, reviews, notices, receipts, malformed input and upgrade paths.
   Compare specified bytes directly. For generated IDs, times, names and paths,
   verify shape, relationships and ordering before substituting stable labels.
   Never normalize away whitespace, omitted fields, error strings or ordering.
4. Start a porting ledger keyed by Go package and test name. For each slice,
   map the public contract and port its tests before its implementation. Track
   subcases, race scenarios, benchmarks, `FuzzHandle` seeds, platform coverage
   and opt-in tests. Record the Rust test or independent executable check and
   any reviewed difference. A skipped test cannot establish parity.

Run the following matrix as each side becomes available. Continue running
the Go suite with its race detector throughout coexistence.

| Client | Daemon | Evidence required |
| --- | --- | --- |
| Go | Go | Reproducible baseline and comparison fixtures |
| Rust | Go | Existing hubs accept the new shim, hook and CLI |
| Go | Rust | Installed hooks, running shims and older clients survive a hub upgrade |
| Rust | Rust | Full suite, restart, failure and concurrency cases |
| Both existing SDKs | Each | Real HTTP, acting sessions, events, reviews, notices and typed sends |

Set `MAIRC_BIN` explicitly for both SDK suites and check that daemon tests ran.
Both suites can skip them if the binary is absent. Reuse `scripts/eval-skill.py`
and `scripts/verify-release.py`. Keep paid live CLI checks opt-in and separate
from offline CI.

## 3. Proposed Rust design

Use one unpublished Cargo package at the repository root, edition 2024, with a thin
`src/main.rs`, a library for application modules and tests, and one
`[[bin]]` named `mairc`. Keep helpers private. Expose only the entry points
needed by the executable. Commit `Cargo.lock`. During coexistence, stage the
two builds in separate directories under their real filename. Some installer
checks depend on that name.

| Rust modules | Responsibility and design |
| --- | --- |
| `core`, `names`, `config` | Typed names, room keys, IDs, durations, error variants with exact display text, settings and policy. Inject clock, randomness and OS probes. Preserve absent, empty and null where the protocol distinguishes them. |
| `chat`, `store` | Keep chat rules separate from SQL. Use narrow interfaces for clocks, storage, bindings, feeds and coordination. Keep the daemon as the sole production database owner. |
| `mcp`, `tools` | Pure request handling and ordered output shared by HTTP and stdio paths. Preserve raw JSON-RPC IDs, duplicate-key detection, field case, escaping and exact schemas. |
| `daemon` | Loopback HTTP, sessions, credentials, audit, policy, retention, streams and the Prime Agent bridge. Pass caller identity and permissions explicitly. |
| `identity`, `shim`, `hook` | Isolate OS probes and process management. Dispatch hooks before initializing daemon services. Keep a single writer for concurrent stdio replies and events. |
| `cli`, `install`, `doctor` | Preserve argument handling, prompts, exit codes, display modes, safe file edits and per-client detection. Embed the existing skill and both JavaScript files from their original sources. |

**Concurrency.** Start with a single owner for synchronous chat state and the
SQLite connection. Serialize short state transitions, including budget
reservation, commit and cache updates. Keep HTTP, watch, long poll, SSE, tail,
subprocess and stdout waits outside that owner. Use bounded internal requests
and wake waiting readers after commit. Register interest before checking the
cursor to avoid missed events. Recheck authorization before emission. Cancel
waiters on disconnect, revocation or shutdown. Measure queue delay under load
before adding parallelism.

**Dependency budget.** Prefer the standard library for CLI parsing, file
operations and domain logic. Evaluate `rusqlite` with bundled SQLite,
`serde`/`serde_json` with explicit wire serializers, a small Tokio/Hyper
HTTP/1 stack with rustls and system trust for HTTPS spokes, and maintained
libraries for random bytes, SHA-256, constant-time comparison and platform
calls. Keep runtime setup local to commands that need it. No ORM, generated
protocol, global runtime or mutable globals. Isolate any unavoidable OS FFI
behind documented safe functions. Review the locked dependency tree, licences,
advisories, native build requirements and binary size before adopting it.
Bundled SQLite introduces a C build step even though users should need no
separate SQLite installation.

## 4. Work order and acceptance criteria

These are proposed work packages. Split each into self-contained beads with
owned paths, prerequisite IDs, exact fixtures and named acceptance tests when
implementation begins. Land the comparison harness and build setup first.
After A, start B and C in parallel. E can start with installer fixtures
and finish once B and D are available. Integrate the daemon only after the store and chat checks pass.

### A. Toolchain and packaging feasibility

Prove the locked dependencies, embedded assets, process handling and HTTPS
client can build for every release target early. Run the hook against an
isolated Go hub. Check executable dependencies on clean machines. A missing
target, required external SQLite library or unacceptable cold start should
trigger a dependency review before porting the server.

### B. Client and identity

- Port the 16 settings, sparse config writes, path resolution, token files and
  reload behavior. Preserve `MAIRC_HOME`, platform defaults, Unix 0700/0600
  permissions and Windows profile ACLs. Check non-ASCII paths and spaces.
- Preserve machine-qualified seats, environment/tmux/TTY/cwd priority, Linux
  `/proc`, macOS `/bin/ps`, Windows console/process snapshots and reused PID
  detection. Exercise ambiguous parents, nested agents, SDK acting sessions,
  simultaneous agents in one place, moved seats and reverse reconnect order.
- Verify plain, Claude, Antigravity and Gemini hook output, host-specific event
  filters, stdin limits, terminal handling, claims and session precedence.
  An idle or failed hook must exit 0 with empty stdout and stderr. Suppressed
  events must leave unread messages untouched. Hooks never start a daemon.
- Verify local stdio auto-start, the HTTPS hub exception, watch lifetime,
  hidden legacy initialization for modern clients, changed-token retry on
  401 and session recovery on 404. **Never replay a structured send across
  a session change.** Return the existing unavailable error for that case.
  Test EOF, cancellation and ordinary requests during a stream.

Exit with Rust clients passing the applicable Go daemon scenarios, including
`TestNothingNewCostsNothing`, `TestADaemonRestartIsSurvived` and the
ported `TestStructuredSendDoesNotReplayAcrossSessions`.

### C. SQLite compatibility and chat

Embed the existing `internal/store/sql/{schema,queries}.sql` directly via
`include_str!`. Inventory the additional SQL in `store.go`, `receipts.go`,
`notices.go` and `reviews.go`. The two SQL files alone do not describe all
12 tables, triggers or migrations.

- Match the single connection, WAL, synchronous NORMAL, foreign keys ON and
  2,000 ms busy timeout. Check required SQLite features including `json_each`
  and `RETURNING`. Preserve NOCASE, NULL seats, Unix milliseconds, indexes,
  cascades, monotonic IDs and `sqlite_sequence` after pruning.
- Reproduce startup order from `open` in `internal/store/store.go`. Apply the schema, move
  one-room data **before** the case-insensitive rebuild, add columns and room
  index, apply notice schema and origin upgrade, then reviews. Exercise fresh,
  historical, current, interrupted and repeated opens. Preserve the current
  schema throughout the rollback window.
- Port name generation and collision retries, Unicode character limits,
  per-recipient cooldowns, group delivery, subscriptions, topic ordering,
  urgent demotion, mentions, pagination, skipped lines and retention.
  Preserve the 20-PM hook batch, the 500-unread ceiling per recipient and
  dropped counts. Race two readers and verify one consumption. Polling
  events and tailing rooms must leave delivery state alone.
- Preserve atomic sends and receipts, normalized destinations, one-hour replay
  scope, quotas and conflicting retries. A post-commit prune failure cannot
  turn an accepted send into a reported failure.

Exit with independent Go → Rust → Go and Rust → Go → Rust reopen tests on
synthetic stores. Check logical rows, sequence values, next observable results,
`integrity_check` and `foreign_key_check` at each handoff. Include committed
WAL recovery and a failure during migration. Compare via isolated copies with
only one daemon active per home.

### D. Daemon, protocol and authorization

Bring up a private loopback daemon. First demonstrate name → send → hook →
silent second hook → restart using the Go client. Then cover every endpoint.

| Boundary | Required cases |
| --- | --- |
| Lifecycle and controls | `/healthz`, `/v1/status`, `/v1/reload`, `/v1/release`, `/v1/watch`, `/v1/hook`, `/v1/tail`. Check port races, stale PID, 64 KiB request cap, timeouts, disconnects, signals, minute maintenance, log flush and shutdown with open watches. |
| `/mcp` | Legacy `2025-06-18` and modern `2026-07-28`. Check sessionful and request-only calls, headers, Origin refusals, notifications, invalid input, response codes, four default tools, typed results, discovery, skills, resource digests and roster pages. |
| Events | Poll and SSE filters, gap detection, empty advancing pages, heartbeats, wake on send, slow readers, cancellation and revocation. Preserve visibility boundaries and cursors across pruning. |
| Authority | Hub and machine tokens, grace and immediate rotation, read and restricted PM modes, optional roles, hidden rooms, budgets, redacted audit and last use. A broken policy reload must retain restrictions while allowing token revocation. |
| Private coordination | `/v1/reviews`, capability-gated `irc_review` and tasks, `/v1/notices`. Check binding, issuer and key isolation, revision races, terminal states, expiry, quotas, replay, resume before rename, release, hook offers versus acknowledgements and redirect refusal. |

Test persisted retry records **across languages**. For example, Go hashes the
JSON encoding of ordered review fields and stores the original result.
An escaping difference for `<`, `>` or `&` could make a valid retry conflict.
Have Go create an operation, Rust retry it after a later transition and Go
read a Rust-created result in the reverse test. Include pending notices and
restarted review tasks. Distinguish durable bindings from memory-only MCP
sessions and budgets.

Exit with `TestMessageReceipts`, `TestRoomStreamEndsOnRoleChange`,
`TestReviewTaskSurvivesRestart`, `TestNoticesSurviveReverseSeatReconnect`
and the rest of the applicable comparison matrix green.

### E. Commands, installation and host integrations

Use the dispatch table in `cmd/mairc/main.go` to cover all 14 commands.
Include `notify`, `inbox`, `review`, `doctor --notices`, token administration
and `tail --human` with digest and quiet hours alongside plain and screen
modes. Test usage errors, stdin credentials, private key files, terminal
restoration and exit codes. Tail must never expose PMs.

Exercise Claude Code, Codex, Grok, Devin, OpenCode, Prime Agent,
Antigravity, Pi and Gemini in synthetic user and project homes. Preserve
ordered JSON edits, TOML and Markdown blocks, JSONC refusals, symlinks,
shell quoting, stable binary paths and first-write backups. Test the Pi
extension and OpenCode plugin with Node and the Prime Agent bridge with a
controlled executable. Keep prompts and trust steps intact.

Exit when Go install → Rust dry run → Rust reinstall twice → Rust uninstall
and the reverse preserve unrelated bytes, recover originals and respect
post-install user edits. Include Windows open-executable handling, partial
failures, paths with spaces and offline doctor results. Preserve the coverage
distinctions in [CLI compatibility](compat.md).

## 5. Rust workflow on the shared VPS

Adapt the VPS workflow to this small package. The local reference at
`56872beb7` documents it in `AGENTS.md`, `ops/README.md`, `.cargo/config.toml`
and `scripts/{rch_isolated,rch_kache,rch_artifact_guard,local_clippy,prepush_check}.sh`.
That checkout uses `master`, dedicated build lanes, a large workspace and database-specific
scripts. Keep this repository self-contained and use `origin/main` as its
shared baseline. Ordinary CI and source builds must work without RCH, kache,
a particular home directory or a private checkout.

- Pin a tested stable Rust toolchain with rustfmt and Clippy on CI, host and
  worker. The VPS reference uses `nightly-2026-11-01` for `-Z threads=4`.
  Start with stable language features and LLVM. If needed, use the matched
  dated toolchain on the VPS while maintaining a stable CI build. Keep mold,
  parallel frontend flags and experimental Cranelift out of portable defaults.
- Add a small project wrapper for VPS use. Require remote execution, clear an
  inherited `CARGO_TARGET_DIR`, and forward `RUSTC_WRAPPER` and `KACHE_CONFIG`
  for the installed kache on each machine. Use `CARGO_INCREMENTAL=0` for cold
  builds and release binaries. Allowlist only the intended build variables.
  Keep separate targets per checkout. Do not copy another project's lanes,
  credentials, database setup or global cache paths.
- Exclude build output, `.beads`, dependency directories and private state
  from sync. Confirm that SQL, vectors, skill, JS, manifests and wiki sources
  actually reach the worker. Keep mixed Go/Rust process tests in CI or run
  them against explicitly staged binaries. Never depend on an ignored
  `bin/mairc` being present remotely.
- Check `rch check` and `rch queue` before long work. Submit one long job
  at a time in the background. Record the remote worker, base, overlay,
  actual exit status and tests exercised. For detached jobs preserve the
  host's queue wait and timing settings. Respect focused-only windows.

Use `scripts/rch-mairc` to issue RCH commands one at a time. These examples show the underlying commands.
The overlay example assumes the crate already exists and only one file changed.
`idle_hook` is a proposed test name.

```sh
rch exec --require-remote -- cargo check --locked -p mairc --lib
rch exec --require-remote -- cargo test --locked -p mairc --lib
rch exec --require-remote -- cargo test --locked -p mairc --test parity idle_hook -- --exact
rch exec --require-remote --base origin/main --clean-overlay --overlay-path src/chat.rs -- cargo clippy --locked --workspace --all-targets -- -D warnings
rch exec --require-remote --base HEAD --clean-overlay --no-overlay -- cargo build --release --locked --bin mairc
```

For a pre-push result, pin the refreshed base SHA and name **every** owned
addition, change and deletion in the overlay, including manifests and fixtures.
Include unpublished prerequisite commits in the base or overlay. Reject stale
paths that would overwrite upstream edits. Use a clean committed SHA with
`--no-overlay` for release evidence.

Keep `cargo` immediately after `--`. Through RCH, avoid shell wrappers, bare
`rustc`, unnamed builds, `run`, `doc`, `rustdoc`, `package` and `publish`.
These can trigger a full target transfer. Never kill or time out a running
RCH client. On ordinary admission exit 103, back off 30–60 seconds and retry
a bounded number of times. Escalate persistent failures or unconfirmed
source ownership to the coordinator. Leave worker state and locks alone.

The reference setup has a managed local Clippy slot and a limited fallback
for queues over five minutes. Use remote checks here until a project wrapper
can honor those host controls. For an enabled fallback, use one low-priority
job per agent, `nice -n 15`, the slot's job cap and a private target under
`/data/btrfs/targets` when mounted and writable. Keep full suites, database
stress and release builds off the shared VPS.

**Push checks.** Retain the four current Go gates until retirement.
For Rust changes add workspace Clippy with warnings denied, `cargo fmt --check`,
library tests and one focused regression test by exact name. Clippy includes
the compiler check. CI runs the wider matrix, including the Go race suite,
offline SDK and packaging checks, Rust concurrency tests and dependency
audits. Use fake time, barriers, temporary SQLite files and loopback.
Replace timing sleeps with observable readiness and bounded deadlines.

## 6. Switch releases, then retire Go

### Evidence before the first Rust candidate

- Close every gap in the ledger for the shipping surface. Exercise real
  processes on Linux, macOS and Windows. Include concurrent session claims,
  simultaneous PM reads, receipt retries, budget exhaustion, a stalled stream
  during revocation and shutdown during a long poll. Require zero unexplained
  differences in delivery, authority, stored state, wire output or installation.
- Repeat the [performance procedure](performance.md) with paired, optimized
  Go and Rust binaries on the same quiet host. Alternate runs and record
  machine load, versions, binary size, 500 hook launches, 2,000 sends and
  resident memory after a minute idle with 1,000 messages retained. Use
  `mairc version` as the process startup control. Time HTTPS spokes separately.
- Keep the original targets visible. Idle hook p50 ≤ 15 ms and p99 ≤ 50 ms,
  warm handler ≤ 100 µs with no SQL when resolved from memory, send p50
  ≤ 2 ms, idle RSS ≤ 20 MB and legacy catalogue ≤ 1,200 bytes (currently
  990). Count the seat lookup separately. Go has missed some targets on busy
  runs. Repeat misses on a quiet host and require a documented decision on
  any remaining miss or repeatable regression before switching.

### Packaging and rollout

1. Keep the existing Go publisher active while building Rust archives in
   nonpublishing CI. Use the same `mairc_<os>_<arch>` names, `amd64` and
   `arm64` for each OS. Prove static Linux musl builds, native Darwin builds
   and Windows MSVC builds with bundled SQLite and no extra runtime to
   install. Use target-appropriate runners and C toolchains. Check Linux
   linkage and platform imports directly.
2. Keep tar.gz for Linux and Darwin and ZIP with `mairc.exe` for Windows.
   Include LICENSE, NOTICE and the exact embedded `skills/mairc/SKILL.md`.
   Verify the tag, Cargo version, `mairc version`, discovery and
   `plugin.json` agree. Preserve the wheel, npm tarball, installed SDK
   import/type checks and eight entries in `SHA256SUMS`. Run the existing
   five native archive checks. Windows ARM64 is currently build-only.
   Record that gap and obtain a native smoke result before promotion, or explicitly document
   a decision to retain build-only coverage.
3. Preserve a verified final Go tag and checksums. Switch the one release
   workflow to Rust for the next unused `vX.Y.Z-rcN` tag. The current
   `v*` trigger publishes, so use untagged dry runs first. Keep the old
   release immutable. Publish upgrade, rollback and source-install directions.
4. Rehearse on a disposable hub, then a designated pilot. Exercise both client
   generations, one restart, reconnects, a complete 24-hour retention cycle
   and the rollback below. Test longer expiry boundaries with fake time.
   Promote only after the evidence above passes and the pilot has no
   unresolved loss, duplicate delivery, access leak or installer damage.

### Upgrade and rollback rehearsal

1. Record the installed path, `version`, daemon `status`, configuration and
   pending work. Pause auto-starting shims and service restarts. Drain writes,
   stop the daemon gracefully and verify it has released the listener.
2. Take a protected, consistent backup of the home, including any SQLite
   sidecars, token and machine files, policy and installer backups. Save the
   executable and affected client files separately. Verify the snapshot on
   an isolated copy. Do not rotate credentials as part of this change.
3. Replace the executable at the same path, start exactly one daemon and
   compare binary and daemon versions. Preview and refresh managed integrations,
   reconnect clients and run offline doctor. Check synthetic unread PMs,
   subscriptions, scoped access, pending reviews and notice replay. Make
   fresh writes under Rust and record their IDs.
4. On failure, quiesce Rust and preserve its state. If the database is healthy,
   restart the saved Go binary on the **current** compatible home. Confirm
   Rust-era writes remain visible and delivered PMs stay consumed. Restore
   changed integration files as needed. If integrity or compatibility fails,
   keep writes paused, retain both copies and reconcile newer data before
   restoring a snapshot. A blind restore would lose accepted work.

### Final retirement commit

Before deleting Go, finish moving all remaining Go-based checks to Rust or
the existing Python harness. Run the replacements alongside the originals
and compare results. Include the wiki source, footnote and link
validator, the optional live smoke runner, performance probes and fuzz
coverage. Retain portable fixtures and the comparison baseline. Routine
verification must work with Go absent.

Remove the Go command, packages, test harness, `skills/skills.go`, module
files, Go lint configuration and Go setup steps. Preserve the SQL, JS,
skills, SDKs and vectors before removing directories. Replace Go-based
Taskfile actions, including the CI installation of Task through `go install`.
Update the README, source build path, contributor gates, original plan,
dependency notices, release notes and affected wiki pages with valid
sources and `last_checked_commit`.

Make the retirement change independently revertible. Run a clean release
rehearsal on that commit before tagging the Rust release.

**Done** means a clean checkout without Go can build, check, package and
install the Rust release. All six binaries and both SDK packages pass their
declared checks. Existing clients can upgrade in place, the final Go tag
remains recoverable, and no normal build, test, installation or release step
invokes Go.
