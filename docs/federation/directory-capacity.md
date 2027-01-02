# Private directory capacity trials

The D3 harness runs finite trials against an explicitly staged `mairc-net`.
It makes synthetic profiles and numeric IPv4 loopback listeners, with a fresh
temporary directory for each invocation. It overrides the child home, config,
data and temporary directories. The synthetic onion endpoints are only contact
data. Run from the repository root with Python 3.11 or newer. The v1 copy check
and v2 fault scenario use Linux process suspension.

```sh
python3 -m unittest scripts.federation.test_directory_capacity
python3 scripts/federation/directory_capacity.py \
  --binary "$RC12/mairc-net" --mode v1 --members 3 \
  --readback-target 2 --parallelism 2 --rounds 2 --reads 4
python3 scripts/federation/directory_capacity.py \
  --binary "$STAGE/mairc-net" --mode v2 --members 17 \
  --replicas 5 --confirmations 3 --readback-target 3 \
  --parallelism 2 --rounds 2 --reads 8
```

Set `RC12` and `STAGE` to the directories holding the staged executables.
Use one benchmark at a time on a quiet test host. Save each JSON report
with its command, build source and feature flags, host, run sequence and
other load. The report records the binary SHA-256 and actual workload
parameters. Exit status 1 can indicate a deadline, a workload cutoff or
a failed fault check. Preserve these reports in the comparison.
Fresh synthetic keys and assigned loopback ports can change v2 placement
between runs.

The v2 controller accepts up to 4,096 members. It starts one real process
per hub and distributes the entire roster to each process. For a large
run, allow enough memory, descriptors, TCP ports and process slots.
Check a smaller run before increasing the count. The full-replication
control remains limited to 128 and v1 to 16.

## Larger groups and dynamic lookups

The [scale report](directory-scale-results.md) separates three experiments.

- `directory_capacity.py --mode v2` starts every member. The optional
  `--start-parallelism` sets a baseline startup batch of 1–8 (default 1).
  Each process checks the same serialized roster against an independently
  computed scope. The `startup` object reports actual ready processes and
  time from the first launch to the last ready receipt. On Linux it also
  gives the sum of child `RssAnon` at that point, or null if unavailable.
  This excludes shared executable pages, file cache, controller and kernel
  memory. It differs from the separately sampled sum of RSS. Neither is
  a per-host sizing guarantee. Fault runs keep sequential startup.
- `directory_scale.py` creates a full v2 roster but starts only a publisher,
  its five designated replicas and one other reader. It tests all five
  copies, a fresh reader with the owner offline and the owner's next
  revision on restart. Use it to check one key with limited resources.
- `directory_dynamic_scale.py` starts 5–2,048 server processes. This
  limit keeps a local test bounded. V3 has no network-wide roster limit.
  The trial uses a private authority and one seed per join,
  followed by a new publisher and a separate client per
  round. It computes the five nearest servers independently. It compares
  each returned signed digest after stopping the publisher. The routing
  processes never receive a full roster.

Use only staged binaries. Start small, monitor available memory and stop
before reaching process or port limits. Run the large cases on an isolated
host with explicit CPU, task and memory limits.

```sh
python3 scripts/federation/directory_scale.py \
  --binary "$STAGE/mairc-net" --members 4096 --rounds 32
python3 scripts/federation/directory_dynamic_scale.py \
  --binary "$STAGE/mairc-net" --servers 32 --rounds 8 --passes 2
```

## Compare matching workloads

Run v1 on both rc12 and the candidate at 2 and 16 members. A two-member
group has one remote replica, so its common target is one. At 16 use
three validated replicas and one round for the initial run. The v1
copy check can take about five seconds for each isolated lookup, or
about four minutes per round at 16 members and target three.

Start v2 and its full-fanout control at 17 members. Then run pairs at
32, 64 and 128 in that order. Match readback target, confirmation
threshold, rounds, reads, parallelism, deadline, host conditions and
freshness requirements within each pair. Alternate the order of paired
runs through independent repetitions. Keep parallelism at two for the
initial matrix, with two rounds and eight reads. For the first sweep,
use bounded v2 replica counts 3, 5 and 7 with confirmation threshold 3.
Then repeat paired runs across confirmation thresholds 1, 2 and 3 at a
fixed replica count. Repeat the 16-member workload on v2 at the same
size for a direct boundary comparison. Replica count and native
confirmation thresholds in v1 always equal the number of remote peers.

For longer v2 and control trials, use up to 64 refresh rounds with the
same processes and profiles. V1 remains limited to four rounds. Match
the round and read counts within each pair. `refresh_workload.phases`
pools each operation's individual samples across all completed rounds
and divides successes by the sum of the corresponding phase durations.
The enclosing `validated_per_second` and `fresh_per_second` share the
entire refresh workload as their denominator, including all publish,
readback and lookup phases. They exclude initial startup and the final
publisher outage. Incomplete workloads keep their per-round records.

A v2 round issues one fresh publication per member in bounded parallel
waves, followed by readback and a hot lookup phase. The second round
refreshes the same subjects at different synthetic endpoints. A hot
phase reads one subject across up to the configured number of reader
pipes. It counts only verified, current `found` results. The final
outage phase shuts down the publisher and restarts a reader with an
empty contact store. Later reads on that reader can use its cache.
At two members the only replica is also the restarted reader, so there
is no remaining copy for the first offline lookup.

Allow about a minute for a first healthy v2 trial at 17 and at least
a few minutes for a full-control 128 trial. These are scheduling
allowances. Timeouts, disk syncs, backlogs, and repair can extend
runtime. The default workload deadline is 900 seconds, plus profile
setup and cleanup. A 512-candidate budget limits each wave together
with the upper bound on automatic repair calls from unresolved
publications. An exhausted budget stops that trial with its completed
measurements. If a larger control cannot complete, retain that result
and investigate before running further sizes.

### Test-only full-fanout control

Stage a separate binary from the same source, features, compiler and
profile as the candidate. In
`crates/mairc-net/src/directory/v2/roster.rs` change
`MAX_REPLICAS: usize = 7` to `MAX_REPLICAS: usize = 127`. Record the
exact diff and artifact digest. Leave roster, command and RPC limits,
listener bounds, timeouts and repair behavior at their candidate
values. `directory/v2/mod.rs::write_output` already writes complete
JSON lines. Its `OUTPUT_LIMIT = 64` bounds queued values. The largest
receipt with two arrays of 127 hub IDs is about 9 KiB, and the
harness allows 16 KiB for a control line. If any staging wrapper
reads that pipe, give it the same test-only line allowance.

```sh
python3 scripts/federation/directory_capacity.py \
  --binary "$CONTROL/mairc-net" --mode v2-full-control --members 17 \
  --confirmations 3 --readback-target 3 --parallelism 2 --rounds 2 --reads 8
```

The mode selects `members - 1` replicas, so the same command works
at 32, 64 and 128 by changing `--members`. This measures full fanout
using v2. A 128-member round has 16,256 planned remote writes before
lookups and retries. Keep the control out of install and deployment
workflows.

## Fault and recovery trial

Repeat the staged v2 and control commands with `--scenario faults`.
Run this separately from the refresh measurement. At 17, budget about
a minute for the scripted fault case. It seeds an old publication on
every target, suspends one replica with that copy and replaces a second
with a loopback TCP listener that withholds any authenticated reply.
The publisher refreshes its endpoint, and the operator discards the
correlated publish receipt. With the publisher and potential newer
copies briefly suspended, a restarted reader can see the still-live
previous revision. After recovery, it must find the refreshed revision
and supply its digest for independent readback.

The trial observes time from rejoin to the requested common number of
exact copies and to all targets. It polls for up to 12 seconds by
default. A probe already running can finish beyond that window. The
report keeps its latency and treats it as late. The trial also checks
that a restarted replica lacks its former body until repaired and
that repair preserves the revision and digest. After rotation to a
fresh reduced group, it checks that the old reader gets no remote responses
or contacts and that the new group refuses the removed pin. When the old
reader was itself a target, its empty local observation counts as exactly
one response. The trial reports this separately. For bounded
placement, a disposable sentinel on every non-target endpoint detects
out-of-set dials during the fault phase. Full fanout has no non-target
endpoint.

The lost-receipt case models uncertainty at the operator pipe. This
scenario does not drop an authenticated replica's reply after remote
storage. The separately staged
[protocol process tests](../../scripts/federation/test_directory_v2.py)
exercise exact retries, overload, cancellation, expiry and rotation.
The [Rust replica tests](../../crates/mairc-net/src/directory/v2/tests.rs)
separately suppress a reply after authenticated storage, read the exact
replica back and advance repair to check the uncertain target is the only
one retried. Run both checks on the candidate.

## Interpret the report

- Native status counts and unconfirmed fraction use the binary's own
  rules. `readback_validation` counts contacts proved on at least the
  common number of distinct remote replicas, regardless of native
  status. `native_and_readback_validation` requires both conditions.
  `validated_per_publication_phase_second` divides the number of
  publications that meet the common copy target by publication-phase wall time.
  This lets readers compare copy outcomes while seeing the cost of the
  different probes separately.
- V2 validates exact revision and digest with the fixed target list.
  A separate wrong-digest probe checks that no copy is counted for it.
  V1 verifies the subject, pinned peer, endpoint, issue window and
  lifetime while every other process is suspended. It samples exactly
  the requested number of other members per subject. V1 does not
  expose digests or replica-specific replies. Its per-replica counts
  show the sampled copies. Its end-to-end validation rate includes the
  cost of isolation and is specific to that observer. V2 distributions
  report all exact copies returned by its readback. Count every roster
  member in the load range. A member holding no remote copies contributes
  zero. Older reports omit these keys, so fill the missing entries with
  zeros up to the recorded roster size before comparing distributions.
- Fresh lookups verify the latest expected publication and live contact
  window. Cached-only responses and mismatching publications have
  separate outcome counts. V1 does not identify the origin of a hot
  lookup. Keep cold outage results separate from warm results. Latency
  percentiles use nearest rank over successes only, and all attempts
  contribute to rates and outcome counts. A small finite burst cannot
  establish a reliable p99 or sustained throughput.
- Linux samples CPU time and aggregate RSS of directory children,
  excluding profile initialization and the driver. The connection
  sample counts established IPv4 TCP pairs touching generated trial
  ports. It deduplicates the two sides of each loopback connection.
  CPU is the sum of each child's last observed CPU time. Sampled peaks
  can miss short-lived activity, particularly fast v2 connections.

For network bytes, run the **whole benchmark process** inside a dedicated
Linux network namespace with only loopback, no other workload and
loopback already up. Add `--isolated-loopback-counters`. The script checks
that `lo` is the only interface and uses the change in the kernel's
loopback RX counter. It counts headers, handshakes and retransmissions
once. Round counts cover publications,
readbacks and hot reads. Whole-trial counts also include startup,
outages and cleanup after profile initialization. On the shared network
namespace the field stays `null`. If the host restricts namespace
creation, collect bytes in a separate, already isolated test environment.

## Evidence and rollback

The [Linux results](directory-capacity-results.md) cover the v1 boundary,
a matched v2 comparison up to 128 members, replication and confirmation
sweeps, and recovery after partitions and roster changes. They include
redacted per-run data and binary hashes. At 128 members, five replicas
with three confirmations delivered 66.25 verified writes per second in
the measured workload. Full replication delivered 3.02. Validate the
chosen policy on the intended network before expanding a trial.

A separate three-member rc12 smoke check took about 66 seconds at readback
target two. Both rounds confirmed and validated three publications and
returned four fresh hot reads. A restarted reader found the contact with
the publisher offline.

To roll back a trial, stop the old directory processes, withdraw access
for removed members, and agree on a new group ID and roster. For groups
of at most 16, obtain fresh consent and republish in v1. Larger groups
can pause the directory and rely on verified introductions. Existing
pairings remain available. See [Private directory](private-directory.md).
