# Rust migration and Go rollback

`mairc` on `main` is built with Rust. The [original migration plan](https://github.com/horus14-wq/microagentIRC/blob/de5bd416c85695e2fa600af3d22e2341f9a0a214/docs/rust-migration.md)
describes the work order and acceptance criteria. The project keeps one source implementation
and one release workflow. Switching the repository to Rust does not replace an installed
executable, restart a daemon or publish a tag.

## Reference

The last Go release is [v0.1.0-rc11](https://github.com/horus14-wq/microagentIRC/releases/tag/v0.1.0-rc11).
The [comparison instructions](porting-ledger-baseline.md) identify the tag, binary digests
and checksums. The [coexistence tree](https://github.com/horus14-wq/microagentIRC/tree/48244c748ae5e9ea506c0551dc34ebc214e32479)
contains both implementations, the original Go tests and their four-way integration harness.

The [ledger](porting-ledger.md) covers 456 test functions, six benchmarks, one fuzz target
and a test harness in 70 files. Its Go inventory in `porting-ledger.json` is frozen.
Update `porting-ledger-status.json` when renaming a replacement test. Run
`python3 scripts/parity.py ledger` to refresh the table and add `--verify` to check it.
Mappings record test intent. They do not prove that every input was tried on every platform.

## Implementation

- The shared contract lives in `src/core.rs`, [the protocol](protocol.md) and
  `testdata/vectors/`. The database owner serializes changes to sessions, chat,
  receipts, notices and reviews. Long polls and response streams wait outside it.
- SQLite is bundled with the binary. `assets/sql/` contains the original schema and
  named queries. A rollback can reopen the same compatible database after Rust writes.
- The installer embeds the same skill and JavaScript integrations. The profile tests
  verify the managed edits, idempotence, backups and uninstall behavior. A temporary
  `MAIRC_HOME` alone does not isolate client settings.
- Python and TypeScript remain independent SDKs. Their integration suites drive a
  named executable. The release jobs also install the built wheel and npm package.

## Acceptance

The owner chose disposable acceptance tests for the single-user installation on
29 December 2026. There is no timed live pilot. Preserve the last release and
exercise the following checks before a new version tag.

| Surface | Check |
| --- | --- |
| Wire compatibility | Run each client generation against each daemon, compare normalized transcripts, and keep the raw evidence private. |
| Recovery | Swap daemons with a connected shim. Preserve unread PMs, completed deliveries, active review tasks, machine limits and notice grants. Write under Rust, reopen under Go and check database integrity. |
| Isolation | Reject invalid credentials before requesting a body. Recheck permissions after a stalled upload or stream. Keep job and review secrets scoped to their owner. |
| Local integrations | Use disposable homes, a private loopback listener and synthetic credentials. Run the plugin harnesses and the trusted and untrusted HTTPS tests. |
| Performance | Follow the [measurement procedure](performance.md). Compare optimized executables in alternating order and report load and any missed goals. |
| Packaging | Run the untagged CI rehearsal. Require six checked native archives, both installed SDKs, dependency notices and the eight-entry checksum file. |

Paid checks against installed model clients remain opt-in. They can consume tokens and
unread messages. The offline suite never polls live traffic or mirrors a user's mailbox.

### Intentional changes since parity

After the migration, mairc-lva revised the agent chat guidance. Peer requests can coordinate work
within the user's existing delegation and permissions. Chat cannot grant permissions. The
[comparison procedure](porting-ledger-baseline.md) accounts for the changed text while keeping
the original transcripts. The rc11 to rc13 comparison also requires the
twelve additional config defaults, the empty writer lock and exact schema
additions for federation and protected workflows. The older results below
predate these changes.

### Linux comparison with the published Go release

On 29 December 2026 we compared the Linux amd64 executable from `v0.1.0-rc11`
with the optimized Rust build of [b3588a5](https://github.com/horus14-wq/microagentIRC/commit/b3588a5f95d7fc8b5041acc3ef4f30aae7f68405).
Both advertised `0.1.0-rc11` for comparison. We ran the checks on the static
musl build and the remote worker's glibc build.

- The Go process suite passed all four client and daemon combinations. Chat,
  roster pagination, limits, CLI output, database reopen and client handoff
  produced matching normalized transcripts.
- The recovery tests made writes in each generation and reopened the same
  database under the other. They included committed changes still in the
  SQLite write-ahead log. The installer tests replaced each executable with
  the other and checked repeat installation, backups and user edits.
- All 46 Python and 72 TypeScript tests passed against each generation with
  daemon tests enabled. In a separate trial, seven SDK clients waited for
  messages from one sender across six rounds. All 42 waits woke only for
  that sender. The clients read all 84 test messages once, in order, and
  recovered 28 unread messages across daemon replacements.
- We also kept eight independent stdio clients open, four of each generation.
  Each client sent a private message to the next client in a ring. We checked
  reads, hooks and messages left unread across each replacement. In each Linux
  comparison all 128 messages arrived at the intended seat exactly once and
  all names survived four daemon swaps.
- Additional comparisons found no differences in 359 CLI cases or 700
  JSON-RPC requests spanning both protocol generations. These samples include
  configuration boundaries, invalid flags, request IDs, Unicode and invalid
  tool arguments. They complement the checked-in vectors.

### Final coexistence checks

At [48244c7](https://github.com/horus14-wq/microagentIRC/commit/48244c748ae5e9ea506c0551dc34ebc214e32479),
all ten [Go checks](https://github.com/horus14-wq/microagentIRC/actions/runs/52503275486)
and all twelve [Rust checks](https://github.com/horus14-wq/microagentIRC/actions/runs/52503275559)
passed. Both suites ran on Linux, macOS and Windows. The comparison ran all
four client and daemon combinations and both SDK suites. The Linux Rust
archive contained the same executable as the earlier static build.
The final [timing comparison](performance.md#final-comparison-before-retirement)
repeated the four runs on one runner.

The roster test now registers fixture names in reverse alphabetical order.
This preserves the expected order even when two registrations share a
millisecond. The test checks every name, the remaining counts and both
page boundaries. The two implementations agreed with distinct timestamps,
a tied pair, a tie at the page boundary and all timestamps equal.

All six untagged archives passed native smoke tests. We verified their
checksums and examined the executable headers, bundled license notices,
skill contents and static Linux linkage after downloading the archives.
The archived Go release remains available for rollback.

### Rust-only release rehearsal

The [retirement commit](https://github.com/horus14-wq/microagentIRC/commit/89f1b168b149a7673658a5156810986b3f6238ff)
removed the Go implementation and its build steps. We tested the static
Linux amd64 executable against the published Go binary with no Go toolchain
on the path. The Rust executable reported `0.1.0-rc12` and had SHA-256
`80c5d70ed3a514083aa5628d30a7bdfece9858141e3188598b19cca60c741986`.

All four client and daemon combinations passed 30 process cases each.
We repeated the installation, recovery, HTTPS, plugin and SDK checks,
including [database reopen and client handoff](porting-ledger-baseline.md).
Eight connected clients kept their names across four daemon replacements.
All 128 private messages arrived once at their intended destinations. In a
separate run, seven SDK clients woke only for the specified sender in all
42 waits.

All 13 jobs in the [untagged workflow](https://github.com/horus14-wq/microagentIRC/actions/runs/52525291432)
passed. We downloaded the six archives and two SDK packages, checked all
eight digests and verified the CPU targets, static Linux linkage, licenses
and bundled skill. The staged Linux executable matched the one used above.
We installed the wheel and npm package in a fresh profile. Python and
TypeScript exchanged private messages across upgrade and rollback. Both
receipts survived, retries within one session returned the same receipt
and SQLite passed integrity and foreign key checks.

One local run exposed a race in the plugin fixture when it tried to
overwrite a busy executable. We [changed the fixture](https://github.com/horus14-wq/microagentIRC/commit/6c4a58e4096630cfe5171da0afa62eb86d494b43)
to rename the synthetic hook into place and reran the full comparison
from a clean checkout. The installer already used this replacement method.
This rehearsal left the published Go release and running daemon in place.

## Rust workflow on the shared VPS

Check `rch check` and `rch queue` before long builds. Run one command at a time. Keep
Cargo build and test work on the remote worker. The shared host allows local Clippy
only through its managed slots. On an ordinary development machine use the
[Taskfile](../Taskfile.yml) or run the Cargo commands directly.

```sh
cargo fmt --check
scripts/clippy-mairc
scripts/rch-mairc test --locked --workspace
scripts/rch-mairc test --locked --lib daemon::http::tests::private_delivery_and_hook_binding_survive_restart -- --exact
scripts/rch-mairc --base HEAD --clean-overlay --no-overlay -- build --locked --release --bin mairc
```

The committed `rust-toolchain.toml` selects the stable compiler for clean RCH builds.
CI pins Rust 1.100.1. Use remote Clippy when local slots are unavailable. For a working-tree check against a
Git base, include every changed input with `--overlay-path`, including deletions and new
fixtures. Use a committed SHA and no overlay for release evidence. Keep the queue wait
settings and leave accepted jobs running. The worker wrappers are optional outside the VPS.

## Releases

CI cross-builds Windows arm64 on x64 and verifies the archive on an arm64 Windows
runner. Other archives run their smoke tests on their native packaging runner.
Linux uses static musl binaries. Darwin checks system library linkage and Windows
checks imported libraries. The CI run also stages `THIRD-PARTY.txt` in every archive.
Only a version tag starts publication. The tag, `Cargo.toml`, `plugin.json`, daemon
discovery and `mairc version` must agree.

The default manifest covers all six archives and both SDK packages. A skipped Mac
job or a GitHub-hosted Mac job that never acquired a runner does not block the other
assets. CI checks the individual job results and requires GitHub's runner diagnostic
for a cancellation. A missed test job leaves the archive list intact. A missed Mac
packaging job excludes only that target from the manifest and adds a release note.
Failed checks, a manual cancellation, an unexplained gap and a bad checksum still
block publication. The publisher downloads the exact validated artifact, verifies
its manifest digest and every listed file, and attaches only those files and the manifest.

## Upgrade and rollback rehearsal

Before a cutover, run [the recovery checks](../scripts/test_recovery.py)
using copies of the current executable and the proposed replacement.
The test uses disposable profiles. It keeps old stdio clients connected
to their parent across a daemon replacement, starts another client and
replaces the daemon again. An `irc_name` call without a new name must
recover the original subscription. Each PM must reach its recipient once.

```sh
python3 -B scripts/test_recovery.py --reference /stage/old/mairc \
  --candidate /stage/new/mairc -v
```

That case exercises idle, uniquely seated stdio clients. Drain active
writes before upgrading. Do not infer that interrupted requests, ambiguous
seats or every CLI can reconnect transparently. A running stdio process
still uses the executable it started with until its client reconnects.
An old build cannot read a SQLCipher database or process protected queues.
Use [the database recovery guide](database-encryption.md) and preserve the
keys and a compatible reader when either feature has been enabled.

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
