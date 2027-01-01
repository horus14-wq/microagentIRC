# Measure staged conversation and private delivery builds

The [rc13 Linux results](measure-protected-results.md) include measurements
for both build configurations, the rc12 controls and the observed catalogue
size miss. Reproduce them on your own machine before sizing a rollout.

Use a quiet Linux host with Python 3.11 or newer, executable private temporary
directories under `/tmp`, and read access to the child processes' procfs
`smaps_rollup`. Supply two distinct, trusted, verified release builds by absolute
path. The candidate needs managed conversations, key services and protected
delivery. The full matrix also requires SQLCipher. Never use a live home,
external hub or real client.

```sh
python3 -B -m unittest scripts.test_measure_protected
python3 -B scripts/measure_protected.py \
  --baseline /absolute/stage/rc12/mairc \
  --candidate /absolute/stage/candidate/mairc --samples 2
python3 -B scripts/measure_protected.py \
  --baseline /absolute/stage/rc12/mairc \
  --candidate /absolute/stage/default/mairc --samples 2 --sqlite-only
```

Start with two cycles for a functional smoke check. The default is 20 cycles
per case. For tail measurements use 100–200 on an otherwise idle host and
repeat the command for independent cold starts. Save stdout as JSON. Check
both binary SHA-256 values against the staging record. The version check
alone cannot distinguish a development build that still reports rc12.

## Workload

The driver copies Python into a temporary directory as a synthetic Codex
parent so a managed reader and its hooks share an OS-visible owner. No actual
coding CLI runs. Each case has fresh application and home paths, an allowlisted
environment, a loopback listener and zero private cooldown. The driver starts
the hub and each applicable key service directly to account for its own PID.
All operations are serial. There are no readiness sleeps, load generators or
retries of failed sends.

The reference is rc12 legacy on plaintext SQLite. The candidate runs legacy,
managed ordinary mail and protection-required mail on both SQLite and
SQLCipher. For a default build, `--sqlite-only` skips database conversion
and runs all three delivery modes on SQLite. Record these results separately
so that binary build overhead is visible. In the full matrix, a new database
is converted before each encrypted run. A failed
conversion or plaintext header fails that row. Managed clients have distinct
explicit profiles and vaults. Protected shims require both the flag and
environment policy, the negotiated protection marker, refusal before pinning
and mutual pinning before warmup.

After one untimed send/read pair each cycle checks an empty hook, a timed
send and read, then a second send for a timed delivered hook. The driver
checks exact message attribution and text, both empty output streams, and an
empty read after hook delivery. Only the first send contributes to the send
distribution. After the reader exits, eight serial sends build an offline
backlog. A replacement shim must recover the same name, drain every accepted
message in order and leave no residue. This probes modest queue pressure and
client reconnect on a running hub. It does not establish saturation capacity,
daemon restart time or packet loss behaviour.

## Interpret a row

| Fields | Meaning |
| --- | --- |
| `daemon_ready_ms`, `cold_pair_ms` | One observation each, from process launch to the matching daemon PID file and to both named shims, respectively. Pair startup includes the key services where applicable. File preparation, database conversion and peer pinning are outside the interval. OS caches stay warm across rows. |
| `catalogues` | Compact UTF-8 result size and tool count for both protocol versions, excluding the JSON-RPC wrapper. These checks run after startup timing and before warmup. They report the 1,200-byte target independently. Modern schemas and protected workflows can add bytes. |
| `warm` | End-to-end milliseconds. Send and read include stdio MCP, hooks include the whole process. Sorted zero-based rank is `floor(n × percentile / 100)` as in `scripts/measure.py`. At small n several ranks select the maximum. |
| `silent_hooks_verified`, `empty_hook_target_met` | Verified silent launches and comparison to the [whole-hook targets](../plan.md#11-performance-targets-each-has-a-test-or-benchmark) of p50 ≤ 15 ms and p99 ≤ 50 ms. Record every miss before proposing a default change. |
| `services` | Per-process measurements immediately before warm cycles and after queue drain. CPU is the user plus system tick delta in milliseconds. Short runs can round to zero ticks. RSS and private clean plus private dirty pages are KiB snapshots, excluding client processes. |
| `storage_bytes` | Live hub DB and WAL lengths at the same boundaries, with signed growth. Missing WAL counts as zero. Checkpointing and page reuse affect file length. |
| `queue`, `reconnect_ms` | Accepted and drained counts, enqueue and drain times, and replacement shim launch through identity recovery. |
| `phase`, `timeouts`, `error` | A case stops at the first detected failure. A driver deadline counts once. A silent internal hook timeout cannot be distinguished from idle silence, so a paired delivered-hook check is mandatory. |

The process exits nonzero for any failed row. Compare complete rows only.
Timing misses remain visible in JSON without failing functional checks.
These timings cannot establish handler-only latency, idle memory after a
minute, SQL statement counts or zero CPU polling. Keep the separate checks
in [the performance plan](../plan.md#11-performance-targets-each-has-a-test-or-benchmark).

## Handler checks

Use a clean commit on the shared worker for the [offline timing probes](../src/daemon/http/tests/performance.rs).
Run the probes serially and record the machine, build profile and revision.

```sh
scripts/rch-mairc --base HEAD --clean-overlay --no-overlay -- \
  test --locked --release --lib daemon::http::tests::performance:: -- \
  --ignored --nocapture --test-threads=1
```

The idle probes average 10,000 operations for each path. The session test
`idle_hook_runs_no_sql_after_learning_a_session` checks SQLite activity in
the regular suite. The send probe times 2,000 synchronous public room sends
on a file-backed fixture with the cooldown disabled. It reports p50, p95
and p99 in nanoseconds, excluding HTTP transport and request preparation.
It verifies every reply after stopping the timer. The hook and send probes
measure the ordinary local handlers. Report protected end-to-end results
separately. Use [the loopback workload](../scripts/measure.py) on each
staged binary to check HTTP costs and resident memory after a minute idle.
