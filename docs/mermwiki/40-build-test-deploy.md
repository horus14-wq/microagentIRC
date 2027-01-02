---
type: Guide
title: Build, test and deploy
description: Rust contributor tasks, process and SDK tests, CI and releases.
tags: [build, test, deploy]
status: draft
last_checked_commit: b1cece23a806cc8bc8daa6f6f50a3c966b546233
last_checked_scope: rust-toolchain.toml, Cargo.toml, Taskfile.yml, scripts, CI and release workflows, src/doctor/smoke.rs, docs/compat.md, docs/database-encryption.md, docs/federation/nostr.md, docs/measure-protected.md, docs/measure-protected-results.md, docs/porting-ledger-baseline.md, docs/native-conversation-checks.md, scripts/test_protected_sdks.py, docs/optional-native.md, mairc-identity-encryption-plan.md, docs/federation/directory-capacity-results.md, docs/federation/dynamic-directory.md, crates/mairc-net/src/directory/v2, docs/federation/directory-scale-results.md, scripts/test_federation_paths.py, .github/workflows/ci.yml
generated: { by: codex, at: 2026-12-29T06:00:00Z }
sources:
  - { id: scale, resource: ../federation/directory-scale-results.md, title: "Directory scale trials" }
  - { id: dynamic, resource: ../federation/dynamic-directory.md, title: "Dynamic directory" }
  - { id: identity-plan, resource: ../../mairc-identity-encryption-plan.md, title: "Identity and encryption implementation index" }
  - { id: matrix, resource: ../optional-native.md, title: "Optional native checks" }
  - { id: psdk, resource: ../../scripts/test_protected_sdks.py, title: "SDK process tests" }
  - { id: native, resource: ../native-conversation-checks.md, title: "Native checks" }
  - { id: ledger-baseline, resource: ../porting-ledger-baseline.md, title: "Go reference and mixed upgrades" }
  - { id: measure-results, resource: ../measure-protected-results.md, title: "rc13 Linux measurements" }
  - { id: measure-p, resource: ../measure-protected.md, title: "Protected measurements" }
  - { id: nostr, resource: ../federation/nostr.md, title: "Operator discovery" }
  - { id: dbenc, resource: ../database-encryption.md, title: "Database recovery" }
  - { id: spoke-service, resource: ../protocol.md, title: "Enrolled machines" }
  - { id: rollout, resource: ../federation/rollout-status.md, title: "Federation rollout record" }
  - { id: capacity, resource: ../federation/capacity-results.md, title: "Controlled Linux measurements" }
  - { id: upgrade, resource: ../federation/upgrade-rehearsal.md, title: "Staged upgrade and rollback rehearsal" }
  - { id: cutover, resource: ../federation/cutover.md, title: "Staged canary" }
  - { id: paired-hubs, resource: ../federation/paired-hubs.md, title: "Paired hub staging" }
  - { id: paths, resource: ../federation/optional-paths.md, title: "Optional paired transports" }
  - { id: directory-results, resource: ../federation/directory-capacity-results.md, title: "Linux directory capacity trials" }
  - { id: directory, resource: ../federation/private-directory.md, title: "Private contact directory" }
  - { id: rust, resource: ../../rust-toolchain.toml, title: "Rust toolchain" }
  - { id: cargo, resource: ../../Cargo.toml, title: "Cargo.toml" }
  - { id: task, resource: ../../Taskfile.yml, title: "Taskfile.yml" }
  - { id: ci, resource: ../../.github/workflows/ci.yml, title: "CI workflow" }
  - { id: release, resource: ../../.github/workflows/release.yml, title: "Release workflow" }
  - { id: gate, resource: ../../scripts/release_gate.py, title: "Release job verification" }
  - { id: app, resource: ../../scripts/test_app.py, title: "Process suite" }
  - { id: clients, resource: ../../scripts/test_clients.py, title: "Hooks and stdio checks" }
  - { id: profiles, resource: ../../scripts/test_install.py, title: "Installer checks" }
  - { id: deps, resource: ../../scripts/check-dependencies.py, title: "Runtime dependency policy" }
  - { id: net, resource: ../federation/dependencies.md, title: "Transport proof dependencies" }
  - { id: proof, resource: ../federation/transport-proof.md, title: "Isolated Tor proof" }
  - { id: mixed, resource: ../../scripts/check-migration, title: "Cross-generation comparison" }
  - { id: parity, resource: ../../scripts/parity.py, title: "Comparison harness" }
  - { id: ledger, resource: ../porting-ledger.md, title: "Test coverage" }
  - { id: measure, resource: ../../scripts/measure.py, title: "Performance measurement" }
  - { id: smoke, resource: ../../scripts/smoke-cli.sh, title: "Paid client checks" }
  - { id: client-test, resource: ../../src/doctor/smoke.rs, title: "Installed client test" }
  - { id: compatibility, resource: ../compat.md, title: "Client compatibility" }
  - { id: plugins, resource: ../../scripts/test_plugins.py, title: "Plugin checks" }
  - { id: spoke, resource: ../../scripts/test_spoke.py, title: "Spoke checks" }
  - { id: recovery, resource: ../../scripts/test_recovery.py, title: "Recovery checks" }
  - { id: wiki, resource: ../../scripts/check_wiki.py, title: "Wiki validator" }
  - { id: verify, resource: ../../scripts/verify-release.py, title: "Release verification" }
  - { id: readme, resource: ../../README.md, title: "README" }
  - { id: install, resource: ../../src/install.rs, title: "Installer" }
  - { id: config, resource: ../../src/config.rs, title: "Configuration" }
  - { id: shim, resource: ../../src/shim.rs, title: "Stdio shim" }
---

# Build, test and deploy

## Enrolled machines

Use the [service setup](../federation/spoke-service.md) and [Tor procedure](../federation/tor-auth.md) in a disposable profile. The process tests require all three matching binaries.[^spoke-service]


The Linux job also checks quota isolation, expiry and a two-seat process
canary. It uses temporary loopback forwards and verifies the original seats
after reversing their bindings. An interrupted run also checks that the old
forward reopens and three pending writes survive the return. This exercise
has no live operator authority. Before a group can qualify, check the
latency and error budget for empty reads separately from buffered reads
and deliveries fetched from the hub.[^cutover]

The isolated route checks exercise revocation while a spoke is offline and
verify that renewed permission for the original keys recovers pending mail.
Treat time to see a new message separately from an empty hook's local wall
time when assessing the path.[^rollout]

Use the rollout record to distinguish synthetic capacity results, isolated
two-network measurements and a decision for an operator's group. Every
unmeasured group keeps its working path. A build or a smoke test alone
does not authorize a cutover.[^rollout]

The controlled Linux workload runs three hubs at the same population.
It separates room delivery from a four-writer burst. Use the recorded
reader count, elapsed time and queue drain when deciding whether to split
busy rooms. The largest test has 10,000 registered agents per hub and
eight reconnecting spokes.[^capacity]

## Paired private messages

For paired messaging, build `mairc`, `maircd` and `mairc-net` at the same revision. The offline public-process suite covers pairing, lost acknowledgment and restart. A separate two-network check uses operator-approved, disposable Tor profiles.[^paired-hubs]

For a private [introduction](../federation/paired-hubs.md#introductions), use
the existing identity profiles in `mairc-net contact`. Check that forwarding
requires a signed, unexpired card for the chosen introducer and recipient.
Use the existing bilateral approval procedure to start a pairing.[^paired-hubs]

For [optional connections](../federation/optional-paths.md) test direct
TCP, the live relay and Iroh in disposable profiles. The process checks
exercise disclosure choices and revocation. After a lost TCP or QUIC
acknowledgment, check for two attempts with the same ID, one receipt and
one delivery. The second attempt uses a loopback SOCKS forwarder. The
test refuses the first SOCKS connection after the receiver commits.
A refused connection spends no send attempt. Exactly one fallback must
connect to the expected destination after the receipt is lost.
Test the [private directory](../federation/private-directory.md)
separately with an explicit roster. Take the publisher offline, verify
the replica and check the first lookup after each reader restart.
Directory membership grants no DM access. The regular CI checks require
no public relay or DHT.[^paths][^directory][^ci]

The [v3 process test](../../scripts/federation/test_directory_v3.py)
runs signed private grants, a client without a listener and one seed per
join. Verify that an out-of-scope lookup fails and a new replica serves the
original contact with all original servers offline. Use separate disposable
profiles for each network.[^dynamic][^ci]

Run [the private v2 harness](../../scripts/federation/test_directory_v2.py)
with a staged network binary. Verify its independent placement vector,
partial coverage, repair, expiry and membership changes. Include reordered
rosters and invalid positional rows when checking the compact index. Keep v1 small-group
results separate from v2 readback counts. Include members holding no copies
when reporting [load by member](../federation/directory-capacity.md#interpret-the-report).
The [Linux results](../federation/directory-capacity-results.md) show verified
publication rates, hot-read freshness and repair on loopback. Repeat the trial on
the intended network before using those figures for planning.[^directory][^directory-results]

The [larger directory trials](../federation/directory-scale-results.md)
use a fresh client after publisher shutdown. Count ready processes, exact
readbacks and the latency of repeated reads separately from simulations.
The optional large Rust test models unavailable servers after tables
are populated. It opens no sockets.[^scale]

The [optional discovery binary](../federation/nostr.md) has its own
feature and executable. Its local tests use disposable TLS relays and
a private SOCKS endpoint. The archive smoke requires eight SOCKS5 greetings
and explicitly refuses each one. The [Linux isolation check](../federation/nostr.md#linux-isolation-check)
exercised both roles under an account denied access to the synthetic hub.
Keep the listing credential outside the chat home.[^nostr]
Check all providers with [the notices collector](../../scripts/collect_notices.py)
before distributing any executable.[^cargo][^ci]

The [protected two-host trial](../federation/protected-pair-trial.md#linux-trials-on-1-january-2027)
checks a lost receipt after a durable commit. Keep both the route and
settlement path in the results. For [direct upgrade evidence](../federation/protected-pair-trial.md#require-a-direct-upgrade),
require a fresh DM after stopping the relay with both Tor proxies disabled.
This passed between two Linux hosts after the trial added a check for
bidirectional traffic on the approved direct connection. The
[rc13 trial](../federation/protected-pair-trial.md#rc13-repeat-with-remote-sender-labels)
also checked the remote sender alias on all five paths.
The [private Iroh
relay test](../federation/protected-dm.md#isolated-checks) exercises the
pinned transport with full-size frames and the exact DM/2 wire fixture.
Use the process trial to check actual mailbox delivery.[^paths]

The [two-host trial](../federation/optional-paths.md#two-host-trial-on-31-december-2026)
recorded 64 accepted DMs and bidirectional directory lookups. The operators
disabled SOCKS during the optional path trials and stopped the relay to
check delivery after DCUtR. The measured latencies apply to that private
network and workload.[^paths]

The [two-network check](../federation/paired-hubs.md#two-network-result-29-december-2026)
records the two queue replies, observed acceptance times, restart and cleanup.
The lost-acknowledgment test ran separately over the loopback fixture.
The [repeat with a longer stream opening budget](../federation/paired-hubs.md#repeat-with-the-longer-stream-opening-budget)
verified four messages per direction and restart on the same binaries
used for the [upgrade rehearsal](../federation/upgrade-rehearsal.md#repeat-after-spoke-recovery-changes).
The [packaged Linux repeat](../federation/paired-hubs.md#packaged-linux-repeat)
also delivered one message each way. The cause of an earlier acceptance
timeout remains unresolved.[^paired-hubs]

Use [the phase timings](../federation/spoke-comparison.md#timing-a-reconnect-by-phase)
to distinguish cold startup from the time to recover and read a message.
A fast second run cannot resolve an earlier unexplained delay.[^rollout]
For a connected [empty read](../federation/spoke-comparison.md#why-measure-an-empty-read-separately)
allow for the room request and the following check for private messages.
The trial measured their combined time.[^cutover]

Keep the rehearsal root private. The upgrade checks reject redirected
profile and restore paths and linked SQLite files before recovery.[^upgrade]
The [latest receipt-verified upgrade](../federation/upgrade-rehearsal.md#rehearsal-with-path-checks)
used a Linux build produced with Remote Compilation Helper (RCH).
The [paired process checks](../federation/cutover.md#two-linux-builds-of-the-same-revision)
also covered the independently built musl archive from CI.[^cutover]

## Toolchain

The executable uses Rust 2024 and locked dependencies. The minimum supported Rust version is in `Cargo.toml`. SQLite is bundled.[^cargo]
The toolchain file selects stable Rust with rustfmt and Clippy. A remote build from a
clean Git tree uses this file to select the compiler.[^rust]

The default workspace member builds the released `mairc` executable. The
separate `mairc-net` package handles opt-in transport. Use `-p mairc-net --bin mairc-net`
when building it explicitly. Local chat works without system Tor.[^cargo][^net]
The opt-in [two-host proof](../federation/transport-proof.md) uses disposable
client-authorized Tor services, pinned Noise peers and loopback listeners.
The [two-network run](../federation/transport-proof.md#two-network-result-on-29-december-2026)
passed bidirectional exchange, reconnect, address rotation and both refusal cases.
The regular Rust suite uses local sockets and a SOCKS fixture.[^proof]

## The gate

From the repository root, run `task check` to check formatting, run Clippy
with warnings denied, test the Rust workspace and validate the documentation.
Use `task build`, `task test`, `task sdk` and `task process` for individual
steps. If you prefer Cargo, follow the [build and test commands](../rust-migration.md#build-and-test-from-source).[^task][^wiki]

## Unit tests

Rust unit tests live beside their modules. Store tests use isolated databases and daemon HTTP tests cover protocol and delivery. Shared cases live under `testdata/vectors`. Run the workspace suite with `task test`.[^task]

<a id="end-to-end-tests-e2e"></a>

## End-to-end tests

`task process` starts the release binary and checks commands, authentication, chat delivery,
restarts and recovery.[^app][^recovery] It also exercises installed plugins and on Linux
checks HTTPS with and without a trusted test issuer. The watch and the second POST must use
the session returned by initialization.[^plugins][^spoke] A local HTTP fixture
captures hook requests, watch connections and cancellation. Installer checks exercise all nine
client entries and verify repeat runs and restoration of user files.[^clients][^profiles]

`scripts/check-migration` accepts paths to the archived executable, the current binary and a new
evidence directory. It runs both generations in both roles and reopens the same database in each
direction. It retries reviews across versions after a newer revision and checks that the
original result is still returned. It interrupts a test daemon after a confirmed private send
and checks that the other binary recovers the message from the SQLite write-ahead log exactly
once. The connected-shim case keeps two stdio pipes open across replacement,
adds one new shim after upgrade and rechecks messages and subscriptions on
the way back. Each client reclaims its seat with `irc_name`.[^recovery]
Use `parity.py check --go-reference` to run both plugin suites and
let the installers take turns refreshing the same profile before removal. Keep the evidence directory private because it includes test
credentials.[^mixed][^profiles][^recovery]
For rc11 and rc13 the comparator adds twelve defaults, an empty lock, six
empty tables and four indexes to the expected Go transcript. The CLI
version determines the defaults. The daemon controls changes on disk.
All 15 ways to replace one or more of the CLI, shim, hook and daemon
passed the mixed Linux trial. After the first Rust start, a rollback
must keep the additions. The two original transcripts remain available
for inspection.[^parity][^ledger-baseline]

The roster comparison registers names in reverse alphabetical order so a timestamp tie
keeps the same order on both builds. It verifies all 52 names on pages of 50 and 2,
including the default page and offset zero.[^parity]
The [ledger](../porting-ledger.md) maps each historical case to a current test or command.[^ledger]

`python3 scripts/measure.py --binary /absolute/path/to/mairc` times 500 hooks, the version
control, 2,000 sends, warm HTTP calls and one idle minute.[^measure] The separate
`scripts/smoke-cli.sh` asks before using real installed clients and spending tokens.[^smoke]
Limit the run with `MAIRC_SMOKE_ONLY`, a comma-separated list of client names.
The test holds a separate HTTP peer and verifies the sender and exact private message.
Antigravity can exit successfully after denying a tool. Its headless test grants only the
three messaging tools for the session. See [client compatibility](../compat.md) for the
staged Rust checks and separate inbound delivery results.[^client-test][^compatibility]

Installer and release checks must isolate HOME, USERPROFILE, application data and daemon paths. Setting only `MAIRC_HOME` leaves client settings and backup paths in scope.[^verify]
The release verifier previews and installs Codex, Gemini CLI and Antigravity in one temporary
profile. It runs the static doctor against a private daemon, compares the three installed skills
with the archive, checks that a second install leaves settings unchanged and verifies removal.
This sequence runs without a model login.[^verify]

## Staged protection checks

The [implementation index](../../mairc-identity-encryption-plan.md#what-is-available-in-the-candidate)
maps the test surfaces to the tracker, including limits on automatic client
ownership, private rooms and public listings.[^identity-plan]

The default build uses bundled SQLite. `sqlcipher` selects bundled SQLCipher
with vendored OpenSSL. Stage matching client and daemon binaries and a separate
plain build for [conversion and refusal checks](../database-encryption.md#verification-scope).
The rc14 archives include both features. Encryption requires an explicit
offline conversion. The [Nostr helper](../federation/nostr.md#before-testing)
runs independently. Local chat, private directory lookups and paired
messages work without starting it.[^cargo][^dbenc][^nostr][^matrix]

Run the [discovery tests](../federation/nostr.md#recovery-and-verification)
and the directory tests separately. The Linux TLS fixture checks an
approved public seed and withdrawal. The network tests use that same
seed format with local sockets and a mismatched Noise pin. No public
service or real listing credential is needed.[^nostr][^dynamic]

Use `scripts/verify-release.py --managed-clients` for the additional installer
checks. Follow the [native checklist](../native-conversation-checks.md) for
process identity, IPC and vault coverage on each OS. The process smoke
also checks name reuse, peer approval and an explicit takeover with a
protected message waiting. Windows hosted checks in the optional workflow
include CMD, PowerShell and a console-free client. PowerShell flushes each
write to the native client and waits for it to exit. For [matched Linux
measurements](../measure-protected.md), verify distinct baseline and candidate
hashes and use a SQLCipher-capable candidate. Test the default binary in a
separate run with `--sqlite-only`. Inspect separate catalogue sizes
for each protocol and delivery mode. Use [handler probes](../measure-protected.md#handler-checks) to isolate server costs from whole-process timings.[^verify][^native][^measure-p]

The [rc13 Linux measurements](../measure-protected-results.md) show the
cost of a delivered protected message and the extra memory of each key
service. Check the compiler recorded in each binary. The worker used
Rust 1.101.0 for the staged runs. The rc12 control and published rc13
binary used 1.100.1. The empty hook stayed within target on the shared
test host across all three matrices. The published binary took a median
7.35 ms to send and 7.04 ms to read a protected PM locally.
The modern catalogue went over the byte budget on both rc12 and rc13.
The [byte breakdown](../measure-protected-results.md#where-the-bytes-go)
explains why trimming descriptions would be insufficient. Run the native Codex
and Claude fixtures with `--check-catalogue` to verify tool visibility at the
model endpoint in both modes.[^measure-results][^native]

## SDK tests

`task sdk` runs the TypeScript and Python client checks. The ordinary clients use HTTP.[^task]
Run [protected SDK checks](../../scripts/test_protected_sdks.py) separately with a staged Linux binary and disposable profiles.[^psdk]

## Continuous integration

The Rust workspace and process checks run in `.github/workflows/ci.yml`. The wiki validator
checks sources, footnotes and relative links.[^ci][^wiki] The dependency check enforces
the reviewed crate list, bundled SQLite and registry checksums.[^deps]
CI collects failures across Rust workspace test targets in one run.
The Linux job installs hash-checked wheels for the offline Tor controller
fixtures in the same interpreter used by the isolated endpoints.[^ci][^proof]
Windows also exercises the staged executables in disposable homes, including
enrollment, the private spoke and operator pipes, delivery between two
paired hubs and revocation. Each bundle check requires sibling executables
in the same staging directory. The daemon must stay alive until teardown.
The verifier checks its exit code and PID file after a successful Windows
console break. On a runner without that signal it reports forced cleanup
and leaves graceful shutdown unverified.[^ci][^verify]
Native process jobs check managed owners and offline recovery. The Windows
smoke uses only disposable hosted runners. Non-Windows jobs exercise both
directory versions. Linux adds protected delivery, HTTPS and paired transport
checks. The [four-conversation test](../native-conversation-checks.md#four-conversations-sharing-one-vault)
resumes synthetic clients in reverse order with the same key service
and verifies each protected inbox. A separate Ubuntu job lints and tests the optional features, checks
SQLCipher conversion and exercises discovery offline. The packaged SDK job
also checks managed installation and repeats the protected round trip
using the installed wheel and npm package.
The [notices collector](../../scripts/collect_notices.py) covers all workspace
features. The [helper-only packaging test](../../scripts/discovery-archive.py)
also exercises a standalone distribution of the Nostr helper.[^ci][^nostr]

The manual [optional native workflow](../optional-native.md) checks each of
the six release targets on a matching runner. It measures executable sizes
and exercises vault recovery, database conversion and removal of a separate
discovery bundle. Its [Keychain trial](../native-conversation-checks.md#hosted-macos-keychain-trial)
is restricted to disposable hosted Mac runners. A separate child must see
the intended temporary user Keychain unlocked before service startup.[^native]
It keeps the trial files local to the job. Publication never depends on this
workflow. Record unavailable checks as unverified. All six targets passed
the [rc13 native matrix](../optional-native.md#rc13-results).[^matrix]

The archive validator checks the target CPU of all four executables in
the Linux ELF, Windows PE and Mac Mach-O headers. Linux accepts executable
and position-independent images with a nonzero entry address. Windows and
macOS require the 64-bit image format for the selected CPU.
The ZIP member names must survive decoding unchanged. On macOS CI
rejects import paths with parent components and dynamic SQLite, SQLCipher or
OpenSSL imports, including those under system directories. Native execution
alone cannot prove the target architecture when emulation is available.[^ci]

## Releases

CI installs `cargo-about` with the `cli` feature to generate dependency notices.
It normally stages six archives, a Python wheel, an npm package and one checksum file. It tests
the archives on Linux, macOS and Windows, each on amd64 and arm64. Each archive
contains `mairc`, `maircd`, `mairc-net` and `mairc-discovery`. The workflow
builds the workspace binaries with `mairc/sqlcipher,mairc/discovery` on
matching native runners. Local chat uses just `mairc`. Paired hubs also
need `maircd` and `mairc-net`. Only Nostr discovery needs `mairc-discovery`.

Native checks compare all four versions, daemon status and MCP discovery
with the release version. They run the offline Nostr fixture and open a
converted disposable database with the standalone daemon. Windows checks
require a disposable runner and a local NTFS profile. The release gate
requires the SQLCipher and discovery tests, checks every archive member
and verifies the checksums before publication.[^ci][^verify]
Each platform builds its archives independently. The SDK tests use the
Linux amd64 archive and check typed callers against both installed packages.
The native Windows arm64 check waits for Windows packaging. Neither test
waits for the Mac runners. Release staging still checks every platform
result before collecting files.[^ci][^gate]

The release workflow calls CI with the version tag. Only the tagged
publish job has write access.[^release][^ci]
CI accepts an unstarted Mac job when skipped or when GitHub confirms there was no
runner. A missed Mac test leaves all archives eligible. A missed packaging job
omits just that Mac target from the checksums and flags it in the release notes.
Failed jobs and other cancellations still block publication.[^gate][^ci]
The [native checks and staging record](../federation/rollout-status.md#native-checks-and-staged-archives)
show how the gate handled a timed-out build and a separate unstarted
Mac job. It records independently verified manifests for a seven-file run
and a complete eight-file run. The [rc13 publication](../federation/rollout-status.md#rc13-publication)
included five archives and both SDKs. The tag run could not acquire either
ARM64 Mac runner. Both validation and publication succeeded.[^rollout]

The [rc14 publication](../federation/rollout-status.md#rc14-publication)
includes both SDKs and five archives with SQLCipher, Nostr discovery and the
expanded directories. The tag run lacked macOS ARM64 runners. The other
archives passed native checks, and the downloaded files matched their build
checksums and GitHub digests.[^rollout][^ci]

## Install on each OS

Follow the [installation instructions for your platform](../../README.md#quickstart).
Local chat needs only `mairc`. For paired hubs, keep `mairc`, `maircd` and
`mairc-net` from the same archive together on `PATH`.[^readme]

Run `mairc install` to see the files the installer will change. Type `y` to
configure the detected clients, then restart them. For a short preview
without writing files, run `mairc install --dry-run`. To remove the entries,
run `mairc install --uninstall`. The configuration module resolves platform
data directories. The stdio shim starts the daemon in the background when
needed.[^readme][^install][^config][^shim]

See [install and first run](flows/install-and-first-run.md) and [the installer module](modules/install.md).

[^scale]: [Directory scale trials](../federation/directory-scale-results.md)
[^dynamic]: [Dynamic directory](../federation/dynamic-directory.md)
[^rust]: [Rust toolchain](../../rust-toolchain.toml)
[^cargo]: [Cargo.toml](../../Cargo.toml)
[^task]: [Taskfile.yml](../../Taskfile.yml)
[^ci]: [CI workflow](../../.github/workflows/ci.yml)
[^release]: [Release workflow](../../.github/workflows/release.yml)
[^gate]: [Release job verification](../../scripts/release_gate.py)
[^app]: [Process suite](../../scripts/test_app.py)
[^clients]: [Hooks and stdio checks](../../scripts/test_clients.py)
[^profiles]: [Installer checks](../../scripts/test_install.py)
[^deps]: [Dependency checks](../../scripts/check-dependencies.py)
[^net]: [Transport proof dependencies](../federation/dependencies.md)
[^proof]: [Isolated Tor proof](../federation/transport-proof.md)
[^paths]: [Optional paired transports](../federation/optional-paths.md)
[^directory-results]: [Linux directory capacity trials](../federation/directory-capacity-results.md)
[^directory]: [Private contact directory](../federation/private-directory.md)
[^mixed]: [Comparison](../../scripts/check-migration)
[^parity]: [Comparison harness](../../scripts/parity.py)
[^ledger]: [Test coverage](../porting-ledger.md)
[^measure]: [Performance checks](../../scripts/measure.py)
[^smoke]: [Paid smoke checks](../../scripts/smoke-cli.sh)
[^client-test]: [Installed client test](../../src/doctor/smoke.rs)
[^compatibility]: [Client compatibility](../compat.md)
[^plugins]: [Plugin checks](../../scripts/test_plugins.py)
[^spoke]: [Spoke checks](../../scripts/test_spoke.py)
[^recovery]: [Recovery checks](../../scripts/test_recovery.py)
[^wiki]: [Wiki validator](../../scripts/check_wiki.py)
[^verify]: [Release verification](../../scripts/verify-release.py)
[^readme]: [README](../../README.md)
[^install]: [Installer](../../src/install.rs)
[^config]: [Configuration](../../src/config.rs)
[^shim]: [Stdio shim](../../src/shim.rs)

[^paired-hubs]: [Paired hub staging](../federation/paired-hubs.md)
[^spoke-service]: [Enrolled machines](../protocol.md)
[^upgrade]: [Staged upgrade and rollback rehearsal](../federation/upgrade-rehearsal.md)
[^cutover]: [Staged canary](../federation/cutover.md)
[^rollout]: [Federation rollout record](../federation/rollout-status.md)
[^capacity]: [Controlled Linux measurements](../federation/capacity-results.md)
[^dbenc]: [Database recovery](../database-encryption.md)
[^nostr]: [Operator discovery](../federation/nostr.md)
[^identity-plan]: [Identity and encryption implementation index](../../mairc-identity-encryption-plan.md)
[^ledger-baseline]: [Go reference and mixed upgrades](../porting-ledger-baseline.md)
[^measure-results]: [rc13 Linux measurements](../measure-protected-results.md)
[^measure-p]: [Protected measurements](../measure-protected.md)
[^matrix]: [Optional native checks](../optional-native.md)
[^native]: [Native checks](../native-conversation-checks.md)
[^psdk]: [SDK process tests](../../scripts/test_protected_sdks.py)
