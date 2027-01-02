# Federation rollout record

**Retain the current transport and credentials for every group.** The
measurements below use staged binaries and disposable identities. No
production installation, named deployment group or operator approval
appears in this record. A new binary or a different route needs its own
matched observations.

## What has been demonstrated

- [Two-network transport](transport-proof.md) exercised Tor client authorization,
  Noise pinning, address changes and reconnect between two Linux hosts.
- [Paired private messages](paired-hubs.md#repeated-two-network-dms-30-december-2026)
  reached both recipients and retained outcomes after restart. Only the two
  approved hubs participated. Median warm queue replies and observed remote
  acceptance differed by seconds. A [later run](paired-hubs.md#partial-repeat-with-durable-writes)
  delivered five of six attempted messages. One timed out waiting for
  acceptance. Fourteen planned messages were never sent. A [separate trial](paired-hubs.md#separate-queue-and-acceptance-trial)
  recorded all eight queue, acceptance and receipt results and verified restart.
  A [repeat with the new deadline](paired-hubs.md#repeat-with-the-longer-stream-opening-budget)
  also passed eight of eight. The [packaged Linux repeat](paired-hubs.md#packaged-linux-repeat)
  verified delivery and restart once in each direction. The earlier timeout
  remains unexplained.
- [Linux authorization](auth-lifecycle.md) verified approval and revocation
  with Tor 0.4.9.11. The [service checks](supervisor-checks.md) cover a
  private systemd user manager and a simulated local Tor controller.
- [Offline measurements](capacity-results.md) cover bounded room delivery,
  queue pressure, a lost acknowledgment and reconnect at three sizes.
  See [operating limits](../performance.md#federation-sizing) before estimating
  a deployment size. The [calibration inputs](sizing.md#offline-sensitivity-to-observed-timings)
  are sensitivity tests and cannot qualify a group.
- [Upgrade and rollback](upgrade-rehearsal.md) exercised a populated home
  with the published Go archive and staged Rust binaries. The Linux fixtures
  use disposable data and verify the published Go archive digest.

## Native checks and staged archives

On 30 December 2026 the native Rust suites at `027f237` passed on
[Linux](https://github.com/horus14-wq/microagentIRC/actions/runs/52689667859/job/163070007883)
and [macOS](https://github.com/horus14-wq/microagentIRC/actions/runs/52689667859/job/163070007543)
with 655 tests each, and on
[Windows](https://github.com/horus14-wq/microagentIRC/actions/runs/52689667859/job/163070007334)
with 656 tests. Each suite ignored four tests. The Unix jobs exercised
paired delivery, spoke enrollment and route recovery. The Windows job
exercised private pipes, spoke enrollment and paired delivery.

The [Intel Mac archive](https://github.com/horus14-wq/microagentIRC/actions/runs/52689667859/job/163072104915)
also passed its native startup and shutdown checks. The previous Intel
packaging attempt at `9dda937` timed out. The release gate treats a job
that started and timed out as a failure. An unstarted Mac packaging job
can omit only its own target when GitHub reports a skip or no runner.

[Staging at `027f237`](https://github.com/horus14-wq/microagentIRC/actions/runs/52689667859/job/163079199459)
validated seven files. The Linux and Windows archives for both CPUs,
the Intel Mac archive and both SDK packages passed. The [native Windows
ARM64 check](https://github.com/horus14-wq/microagentIRC/actions/runs/52689667859/job/163078815699)
and [installed package checks](https://github.com/horus14-wq/microagentIRC/actions/runs/52689667859/job/163078815679)
passed. GitHub had no runner for the ARM64 Mac archive. It marked the
run unsuccessful for that cancellation even though staging passed.

The independently rebuilt manifest matched the staged `SHA256SUMS` byte
for byte. Its SHA-256 was
`2c14dfbd445c8136fc919b3d5fa6dbdf00ba3a94d96c770478b6208e16caf6e6`.
The [earlier Mac ARM64 smoke test](https://github.com/horus14-wq/microagentIRC/actions/runs/52679721586/job/163035964695)
used `61f79df`. No earlier artifact was substituted for a missing target.
[The complete run at `364310b`](https://github.com/horus14-wq/microagentIRC/actions/runs/52692096173)
passed all 13 verification jobs. The SDK tests and native Windows ARM64
check both finished while Mac packaging was still underway.
[Release staging](https://github.com/horus14-wq/microagentIRC/actions/runs/52692096173/job/163084530878)
verified both architectures on all three systems and both SDKs. The
eight-file manifest rebuilt from the individual artifacts matched the
staged manifest. Its SHA-256 was
`099b365f8218c179c919268875b85f36715e0d6983593a9c3a81c761dd23a1ac`.

An offline repeat using these same artifacts verified the four allowed
sets of Mac targets. It rejected an incorrect omission list or a missing
Windows ARM64 archive, Linux amd64 archive or Python wheel in each case.
These were untagged checks. They did not publish or change a deployment.

### rc13 publication

The [untagged build](https://github.com/horus14-wq/microagentIRC/actions/runs/53188374703)
at `7f47058` verified six archives and both SDK packages. All six
[optional native checks](../optional-native.md#rc13-results) passed on the
same source. GitHub could not assign a runner to the ARM64 Mac test or
packaging job during the [tag run](https://github.com/horus14-wq/microagentIRC/actions/runs/53191375981).
The aggregate run is marked failed. [Validation](https://github.com/horus14-wq/microagentIRC/actions/runs/53191375981/job/164725113531)
confirmed that neither job had started and [publication](https://github.com/horus14-wq/microagentIRC/actions/runs/53191375981/job/164725216019)
succeeded.

The [rc13 release](https://github.com/horus14-wq/microagentIRC/releases/tag/v0.1.0-rc13)
has both Linux architectures, both Windows architectures, Intel macOS,
the Python wheel, the npm package and `SHA256SUMS`. The ARM64 Mac archive
is absent. We checked the downloaded files against their GitHub digests,
the separate build checksums and the release manifest. The SHA-256 of
the published `SHA256SUMS` is
`5ccc26ffd81721d2c3e7835c936575fb4f809a85ccee1648b2c6011ae8319445`.

All three Linux amd64 executables and the unpacked SDK contents matched
the tested untagged copies. The published Linux archive passed the
[paired retry trials](protected-pair-trial.md#published-rc13-on-two-linux-hosts)
and [local workloads](../measure-protected-results.md). Those tests used
disposable profiles. Group transport decisions still require matched
measurements on the intended networks.

### rc14 publication

The [rc14 tag](https://github.com/horus14-wq/microagentIRC/releases/tag/v0.1.0-rc14)
points to [`b1cece2`](https://github.com/horus14-wq/microagentIRC/commit/b1cece23a806cc8bc8daa6f6f50a3c966b546233).
On 2 January 2027 the [release run](https://github.com/horus14-wq/microagentIRC/actions/runs/53327170774)
published Linux and Windows builds for x86-64 and ARM64, an Intel Mac
build, the Python wheel, the npm package and `SHA256SUMS`. GitHub could
not assign a runner for either macOS ARM64 job. Those cancellations mark
the run as failed. [Validation](https://github.com/horus14-wq/microagentIRC/actions/runs/53327170774/job/165158203429)
confirmed neither job started. [Publication](https://github.com/horus14-wq/microagentIRC/actions/runs/53327170774/job/165158363832)
succeeded and named the missing target.

Each native archive contains `mairc`, `maircd`, `mairc-net` and
`mairc-discovery`. We compared the downloads with the individual build
checksums, the staged files and GitHub’s asset digests. The SHA-256 of the
published `SHA256SUMS` is
`b58810d34434958d07a60a9d4e0616adcce727eb87cc3f00674d1aad22356f9c`.

The [Linux x86-64 job](https://github.com/horus14-wq/microagentIRC/actions/runs/53327170774/job/165151412940)
unpacked and tested the archive. The same source passed
[SQLCipher and discovery checks](https://github.com/horus14-wq/microagentIRC/actions/runs/53327170774/job/165149078299).
In disposable profiles we used the download to convert a database created
by the published rc13 client, rotate the key, recover and export the data. A protected
DM reached its recipient after both hubs converted and restored their
pending queues. Both [packaged SDKs](https://github.com/horus14-wq/microagentIRC/actions/runs/53327170774/job/165153934657)
also exchanged protected mail after installation. Discovery used temporary
local relays. These tests made no public Nostr listing.

The [directory trials](directory-scale-results.md#published-rc14-binaries)
used the same `mairc-net` binary as the public download. Tests with
[unequal hub limits](protected-dm.md#message-length-and-cooldowns)
used agents on separate loopback hubs. With a 512-character origin and a
256-character destination, a 300-character ordinary message queued and then
showed `rejected`. The protected equivalent showed `accepted` at the origin
and was quarantined by the recipient. Exactly 256 non-ASCII characters
passed both ways in ordinary DMs, including with one rc13 hub.

With the sending cooldown disabled and the receiving hub’s own send
cooldown set to 60 seconds, two messages arrived in 0.15 seconds.
An incoming burst allowance of two and a refill rate of 30 per minute
delayed the third. The original ID reached `accepted` on attempt three
at 2.99 seconds. The recipient read all three messages exactly once.
These timings describe one local run.

## Per-group decisions

| Staged platform and route | Warm send, read and roster | Hooks and recovery | Decision |
| --- | --- | --- | --- |
| Linux amd64 VPS and worker, stdio over Tor vs HTTPS over a private SSH reverse forward | Unknown for every operation. The [30-call pilot](spoke-comparison.md#thirty-call-linux-pilot) and the [five-call repeat](spoke-comparison.md#five-call-repeat-after-spoke-recovery-changes) verified both Tor delivery paths. Observed p95 deltas for send, empty read and roster exceeded 250 ms. Empty read p99 exceeded the provisional delta too. | Matched local hook available. One disconnected hook took 352 ms. The [visibility run](spoke-comparison.md#hook-visibility-and-a-slow-reconnect) delivered all five hook messages but took 141.166 s to recover, exceeding the 120 s diagnostic threshold. Recovery p95 is unknown. | Keep the previous forward and token. |
| Linux local process fixtures | Synthetic traffic only. No external HTTPS comparison. | [Hook visibility](hook-latency.md) and [process canary on two builds](cutover.md#two-linux-builds-of-the-same-revision) passed separately. The old forward and both original seats were restored. | Retain. No live group was selected. |
| macOS, either architecture | Unknown for each operation and network. | Native LaunchAgent login, restart and package-specific [Tor checks](macos.md) still needed. | Retain. |
| Windows, either architecture | Unknown for each operation and network. | [Task Scheduler](windows-supervisor.md), separate-account and [Tor](windows-tor.md) checks still needed on the intended runner. | Retain. |
| Other Linux architectures, agent runners or networks | Unknown for each operation. | No matched recovery series. | Retain. |

### What the Linux comparison can decide

Use the [30-call pilot](spoke-comparison.md#thirty-call-linux-pilot) for
the matched deltas below. Keep the smaller runs at the later revision
separate. An observed miss is a reason to keep the working path. None of
these sample counts establishes a passing cohort.

| Check | Observation | Decision for cutover |
| --- | --- | --- |
| Warm send | p95 +423 ms, p99 +578 ms | Observed p95 miss |
| Empty read | p95 +1,247 ms, p99 +1,267 ms | Observed p95 and p99 misses |
| Roster | p95 +676 ms, p99 +731 ms | Observed p95 miss |
| Buffered and forced hub reads | All 30 Tor calls of each kind delivered by the intended path. The HTTPS workload has no corresponding cache classification. | Unknown for both comparisons |
| Federated queue commit and remote acceptance | [Separate timings](paired-hubs.md#repeat-with-the-longer-stream-opening-budget) with no equivalent matched legacy trial | Unknown for both comparisons |
| Errors and timeouts | Zero in the matched pilot. The [earlier paired trial](paired-hubs.md#partial-repeat-with-durable-writes) includes one acceptance timeout. | Unknown at a 0.1 percentage point allowance |
| Cold, connected and disconnected hooks | Local, pre-start and disconnected measurements varied across trials. The [loopback control](hook-latency.md) also held the SOCKS handshake open. | Unknown without a qualifying matched series and reviewed hook limits |
| Reconnect to delivery | [One 141.166 s observation](spoke-comparison.md#hook-visibility-and-a-slow-reconnect) exceeded the 120 s diagnostic threshold | Observed diagnostic miss, recovery p95 unknown |

Keep the provisional allowances unchanged. All three warm p95 misses
recurred on `8e1f2de`. A [two-call diagnostic on `9dda937`](spoke-comparison.md#timing-a-reconnect-by-phase)
again showed a slow empty read. Its single reconnect took 10.100 s. The
earlier 141.166 s recovery remains unexplained. These short trials cannot
establish new limits. For every other
runner, OS or network in the table, each operation remains unknown until
measured under its own conditions.

## How to reassess

1. Record a clean candidate SHA, the three binary digests, operator-approved
   group and the real previous route. Repeat [the comparison](spoke-comparison.md)
   on the same machines, runner, payload, offered load and network. Keep SSH
   in the reference if that group uses it. Record hook timings on the spoke
   host and distinguish buffered delivery, hub fetch and remote acceptance.
2. The provisional warm limits remain HTTPS p95 plus 250 ms, p99 plus
   750 ms, and at most 0.1 percentage points more errors and timeouts.
   The [assessment](cutover.md) requires the configured sample count,
   at least 1,000 successes per metric. A short comparison can reveal a
   miss or missing coverage but cannot qualify a route. An attempt with
   missing data stays in the denominator. Keep reconnect observations
   separate. The 120 s diagnostic threshold is for follow-up during staging.
3. Verify a fresh backup and rehearse restoration and receipt recovery
   with the intended release. Check identity, membership and unread state
   against the working connection. Get explicit approval for that exact
   group before transitioning. The [retirement gate](retirement.md)
   documents the independent controls for removing a named transport.

A failed assessment for one group leaves other groups unchanged.
There is no time-based override.
