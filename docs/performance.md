# mairc performance

## Federation sizing

Start with the [controlled Linux measurements](federation/capacity-results.md).
Three hubs were populated with 100, 1,000 and 10,000 registered agents **each**.
The durable queue tests used eight reconnecting spokes. The highest sampled
process count across the three sizes was 32, including fixture processes.
The upper point exercises a large directory and room. It gives no assurance
that a hub can serve 10,000 simultaneous connections.

| Question | What to measure |
| --- | --- |
| How fast is an idle hook? | Compare [local and disconnected hook wall time](federation/hook-latency.md) on the same host. Time from posting to visibility separately. |
| Will the room keep up? | Compare eligible readers per post times posts per second with measured deliveries per second at that size. Track the growing backlog and missed deliveries. |
| Will writes keep up? | Compare the [single-client and four-writer phases](federation/measurements.md) with message-row growth, response time, database size and WAL peaks. |
| What happens in an outage? | Measure time to the local queue reply, remote acceptance and first delivery on reconnect. Include refusals, slow peers, retries and expiry. |
| Should a group switch? | Use the [same-host comparison](federation/spoke-comparison.md) and [current decisions](federation/rollout-status.md). |

For example, one post each second to 1,000 active readers would require
about 1,000 deliveries each second. In the 1,000-agent fixture, the two
runs with four seats reserved for a later writer burst took 1.59 s and
[1.845 s](federation/capacity-results.md#repeat-after-the-stream-and-recovery-changes)
to reach all 986 eligible readers. In the earlier run, 990 readers took
1.95 s. All three missed a one-second fan-out budget. The
[sizing example](federation/sizing.md) gives the offered load.
Each run measures a single burst and cannot establish a sustained rate.
Split independent high-volume rooms across owning hubs and repeat with
the expected traffic mix before adding another group.

### Backlog and delivery costs

The default pending limits are eight DMs per sender, 128 per peer and 512
per hub. Only available entries **and** bytes count as headroom. The limits
on queued payload are 256 KiB per peer and 1 MiB per hub. At a 4 KiB payload
a peer can hit the byte limit with at most 64 such payloads, before the
128-entry ceiling. Allow space for database rows, indexes, status, receipts,
buffers and WAL in addition to queued text.

An immediate `outbound queue full` response has no ID. A successful
`queued <id>` means the issuing hub committed a row. Check `irc_dm_status`
before retrying. A receiver may store a message even if its acknowledgment
is lost. An `unconfirmed` outcome cannot establish non-delivery. The
[observed timings](federation/paired-hubs.md#repeated-two-network-dms-30-december-2026)
include status polling. The [operator controls](federation/controls.md)
describe the 300 s default lifetime, independent ingress credit, bounded
retry jitter and how shrinking a limit affects existing work. If retries
consume a busy peer's capacity, slow admission there and check progress
on healthy peers before raising any limit.

### Spoke delivery observations

A fast, empty hook only measures how long the local check took. It does not
measure the time before a message becomes visible. In the [Linux loopback
trial](federation/hook-latency.md#repeat-with-the-durable-queue-build)
with 30 observations per condition, the disconnected hook p95 was 6.493 ms
and buffered visibility p95 was about 2.06 s. The proxy in this test ran
locally. A separate [two-network check](federation/spoke-comparison.md#hook-visibility-and-a-slow-reconnect)
verified five hook deliveries with a median of 1.461 s and maximum of
3.267 s, including controller overhead. Recovery in that trial took
141.166 s, exceeding the 120 s diagnostic threshold.

On the [two-network pilot](federation/spoke-comparison.md#thirty-call-linux-pilot)
the disconnected hook p95 was 10.882 ms versus 73.391 ms for the more variable
local reference. Send, empty read and roster p95 exceeded the HTTPS reference
by about 423, 1,247 and 676 ms respectively. The [DM timing trial](federation/paired-hubs.md#separate-queue-and-acceptance-trial)
measured a different operation. The queue reply took milliseconds and observed
acceptance took seconds. Keep the [earlier timeout](federation/paired-hubs.md#partial-repeat-with-durable-writes)
in the assessment. None of these pilots qualifies a deployment.

A [five-call repeat](federation/spoke-comparison.md#five-call-repeat-after-spoke-recovery-changes)
with the [next staged binaries](federation/upgrade-rehearsal.md#repeat-after-spoke-recovery-changes)
also exceeded all three warm p95 allowances. Reconnecting to the first
delivery took 75.040 s in one trial. An empty hook on this disconnected
spoke took 11.679 ms at p95 against 16.308 ms for the local control.
In the separate [30-call loopback check](federation/hook-latency.md#repeat-after-spoke-recovery-changes)
the slowest buffered delivery appeared within 2.064 s.

For an empty read, the [spoke request handler](../crates/mairc-net/src/spoke_service/link.rs)
normally makes two sequential requests. The [hub handles room state](../src/federation/machine.rs)
first. When the private [buffer has no items](../crates/mairc-net/src/buffer.rs),
the spoke then fetches pending private deliveries and notices. An empty
room response alone cannot establish that there is no new private mail.
Send and roster requests can finish after the first exchange. This accounts
for an extra round trip in the read path. The pilot measured complete tool
calls and cannot attribute a specific fraction of latency to either request.

## Measuring Rust

Measure an optimized build on a quiet development machine. These checks use temporary
homes, synthetic credentials and private loopback listeners. The release test filter
selects only the three offline timing probes. Running every ignored test also selects
the paid client smoke test.

```sh
cargo build --locked --release --bin mairc
python3 scripts/measure.py --binary "$PWD/target/release/mairc"
cargo test --locked --release --lib measure_ -- --ignored --nocapture --test-threads=1
# Linux only
python3 scripts/test_spoke.py --measure --binary "$PWD/target/release/mairc"
```

The process study launches the hook and version command 500 times each, measures 2,000
warm HTTP requests and 2,000 room sends, then waits one minute and checks that 1,000
room lines remain. The in-process timing probes measure the daemon without the network,
the hook client separately and SQLite work. The idle hook test also counts SQLite
instructions to catch an unexpected query on the fast path. Report the two measurements
separately. Compare unchanged builds in alternating order and keep the load averages,
binary digests and versions with the results.

## Migration measurements

The first paired runs on 29 December used the optimized Linux amd64 build before
statement caching and the additional HTTP authorization check. Load on the 12-core
machine varied from 20 to 32 at the start of each sample. The timing targets remain
15 ms median and 50 ms p99 for hook startup, 2 ms median for sends and 20 MB idle RSS.

| Order | Build | Hook median | Hook p99 | Send median | Idle RSS |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 | Go | 29.67 ms | 180.09 ms | 2.54 ms | 21,452 KiB |
| 2 | Rust | 12.58 ms | 76.41 ms | 2.72 ms | 10,180 KiB |
| 3 | Rust | 16.99 ms | 149.90 ms | 2.14 ms | 9,288 KiB |
| 4 | Go | 27.37 ms | 208.76 ms | 1.91 ms | 21,296 KiB |

Both implementations missed the hook p99 target under load. Both kept the legacy
tool catalogue at 990 bytes. The Rust build used less resident memory and started
faster. Go had a lower send median in both pairs. The [migration record](rust-migration.md)
links to the checks for the cutover build.

### Published Go release and updated Linux build

The same machine ran the published Go executable and then the worker's optimized
Rust build at [b3588a5](https://github.com/horus14-wq/microagentIRC/commit/b3588a5f95d7fc8b5041acc3ef4f30aae7f68405).
Both reported `0.1.0-rc11`, retained 1,000 lines and returned the 990-byte catalogue.
Each latency pair below gives median and p99 in milliseconds. Load is the one-minute
average at the start and end of the local process test.

| Build | Load | Version | Hook | Warm HTTP | Send | Idle RSS |
| --- | --- | --- | --- | --- | --- | ---: |
| Go | 17.4 to 19.1 | 15.82 / 181.67 | 23.06 / 227.05 | 0.44 / 13.41 | 2.86 / 44.22 | 21,240 KiB |
| Rust | 19.1 to 26.2 | 6.92 / 53.57 | 11.76 / 100.37 | 0.40 / 7.62 | 1.01 / 79.87 | 11,568 KiB |

The Go executable was 12,812,448 bytes ([published digest](porting-ledger-baseline.md)).
The glibc Rust executable was 9,074,696 bytes, SHA-256
`896600012ec4699893f7a642038a30bb41cb30651e2a712a3254f1255ab8c78e`.
Both missed the process hook p99 target. The Rust send median improved and
its send p99 increased. The load changed during the run.

We also launched each hook 500 times against a temporary HTTPS listener on
loopback. Each launch established a fresh connection and printed one expected
private message. The Go median was 77.65 ms and its p99 was 547.36 ms.
Rust measured 25.00 ms and 373.07 ms. These samples include process startup
and a local TLS handshake. They exclude wide-area network latency.

### Quiet Linux runner

The [comparison job](https://github.com/horus14-wq/microagentIRC/actions/runs/52484688889/job/162379883771)
on 29 December 2026 ran the optimized Go build from the comparison tree and the
static Rust archive on one Linux amd64 runner. Each reported `0.1.0-rc11`.
Go ran first and last. Both versions kept 1,000 lines and returned the 990-byte
catalogue on every run. Times are median / p99 in milliseconds. The warm HTTP
measurement includes the loopback round trip.

| Order | Build | Load | Version | Hook | Warm HTTP | Send | Idle RSS |
| --- | --- | --- | --- | --- | --- | --- | ---: |
| 1 | Go | 3.26 to 1.19 | 2.56 / 3.82 | 3.37 / 4.06 | 0.21 / 0.27 | 0.72 / 1.04 | 20,684 KiB |
| 2 | Rust | 1.19 to 0.65 | 0.55 / 0.71 | 1.53 / 1.74 | 0.22 / 0.29 | 0.77 / 1.08 | 6,712 KiB |
| 3 | Rust | 0.65 to 0.33 | 0.55 / 0.71 | 1.55 / 1.75 | 0.22 / 0.29 | 0.77 / 1.18 | 6,712 KiB |
| 4 | Go | 0.33 to 0.39 | 3.28 / 4.12 | 3.61 / 5.30 | 0.22 / 0.26 | 0.74 / 1.14 | 20,248 KiB |

| Build | Bytes | SHA-256 |
| --- | ---: | --- |
| Go | 12,812,448 | `9e1c6656921fe3168d9fe1035a5225c267c452a57b56216bdfa7d9a6b64d2c94` |
| Rust | 9,192,672 | `66caafcbc25262348d66665e5c141231c6a483a6ea5ee498d4008c67cec0186b` |

Both Rust runs met the process, send, memory and catalogue targets. The hook
p99 miss under load did not recur. The Rust send median was 0.03 to 0.05 ms
higher than Go's. We accept that small difference for this release. Both
Rust medians were below 0.8 ms against a 2 ms budget, and the process
startup and memory improvements apply to this installation's frequent
hook calls and long-running daemon. Keep the same targets for later checks.

### Final comparison before retirement

The [final comparison](https://github.com/horus14-wq/microagentIRC/actions/runs/52503275559/job/162462613091)
at `48244c7` repeated the same procedure on Linux amd64. Latency pairs are
median / p99 in milliseconds. Both executables reported `0.1.0-rc11`.
Every run returned the 990-byte catalogue and retained 1,000 room messages.

| Order | Build | Load | Version | Hook | Warm HTTP | Send | Idle RSS |
| --- | --- | --- | --- | --- | --- | --- | ---: |
| 1 | Go | 3.26 to 1.33 | 2.54 / 3.59 | 3.01 / 4.36 | 0.14 / 0.23 | 0.58 / 1.17 | 20,044 KiB |
| 2 | Rust | 1.33 to 0.49 | 0.41 / 0.58 | 1.20 / 1.55 | 0.19 / 0.27 | 0.66 / 1.02 | 6,712 KiB |
| 3 | Rust | 0.49 to 0.30 | 0.40 / 0.57 | 1.19 / 1.50 | 0.19 / 0.27 | 0.67 / 1.09 | 6,712 KiB |
| 4 | Go | 0.30 to 0.23 | 2.31 / 3.47 | 3.03 / 3.49 | 0.14 / 0.22 | 0.58 / 1.16 | 20,004 KiB |

The 12,812,448-byte Go build had SHA-256
`431094e8b493c1196b9838416f328437957a9adf5f21d61d46e31611caf51c99`. The 9,192,672-byte Rust build
matched the preceding run's digest. We accepted the Rust build. Hook startup
and memory usage improved. The median send took 0.08 to 0.09 ms longer,
still below one millisecond against a 2 ms target. Both warm HTTP p99
measurements were below 0.3 ms. The in-process handler times are measured
separately below.

### Optimized Rust probes

On 29 December the remote Linux worker ran the three timing probes from
[1815469](https://github.com/horus14-wq/microagentIRC/commit/1815469bd021d6e0ed56b0076399cce6c816d853)
sequentially in a release build. The measurements below are means. They exclude
process startup and use a different host from the paired process tests.

| Path | Calls | Mean |
| --- | ---: | ---: |
| Warm chat lookup | 10,000 | 1.175 µs |
| Empty hook handler using PID | 10,000 | 4.663 µs |
| Empty hook handler using seat | 10,000 | 3.817 µs |
| Hook client construction and loopback 204 response | 500 | 432.100 µs |
| Room insert | 1,000 | 450.526 µs |
| Room insert and retention pruning | 1,000 | 1,227.531 µs |
| Unread PM lookup | 10,000 | 11.466 µs |

Both handler paths met the 100 µs target. The independent
`idle_hook_runs_no_sql_after_learning_a_session` regression checks the in-memory
path by counting SQLite instructions. A lookup by seat can still reach SQLite.

## Earlier Go measurements

The observations below describe the archived implementation, including the network
spoke experiment. They predate the Rust rewrite.

### Coordination checks

On 28 December 2026 the four-tool legacy catalogue measured 990 bytes. The development machine was
busy during this run of the Go performance suite. These measurements
describe that run only. The empty hook missed both latency targets.

| Operation | Median | 99th percentile |
| --- | ---: | ---: |
| Idle hook, 500 process starts | 19.5 ms | 96.5 ms |
| Room send, 2,000 HTTP round trips | 2.1 ms | 43.8 ms |

The daemon used 20,408 kB resident immediately after the sends and 20,152 kB after a minute idle.
`TestHumanAttention` retained the one expected decision after expiry in a three-room scenario.
`TestMessageReceipts` retried a group send during cooldown and both recipients saw one copy each.
These are synthetic checks. They do not measure how often people overlook decisions during real work.

### Earlier measurements

Measured on 17 November 2026 against commit `c2548dc` plus the end-to-end tests, on the development host
(12 cores, Linux), with the static binary (`CGO_ENABLED=0`, `-trimpath -ldflags "-s -w"`).

**The host was busy during every measurement: load average 19 to 22** (other agents' builds). Three targets are
missed below. For scale, the bare process start of the same binary (`mairc version`) took 11.4 ms at the median
and 60.5 ms at the 99th percentile in the same minutes, so most of the hook's time here is the operating system
starting a process on a loaded machine. The misses are reported as misses; bead `mairc-perf-901` asks for a
second run on a quiet host before anything is changed.

| What | Target | Measured | Result |
|---|---|---|---|
| `mairc hook`, nothing to deliver, whole process | p50 ≤ 15 ms, p99 ≤ 50 ms | p50 16.2 ms, p99 109 ms (500 runs, in-test); p50 17.7 ms, p99 89.0 ms (300 runs, separate script) | **miss** (p50 by 1 to 3 ms; p99 by about 2x) |
| daemon `POST /v1/hook`, nothing to deliver | p99 ≤ 2 ms | p50 0.7 ms, p99 9.2 ms, 5,818 requests/s, 20,000 of 20,000 answered `204` (8 concurrent clients) | **miss** at p99; p50 and p90 (2.8 ms) show the handler itself is fast |
| `tools/list` result | ≤ 1200 bytes | 604 bytes | pass |
| `irc_send` to the room, HTTP round trip, cooldown 0 | p50 ≤ 2 ms | p50 1.43 ms, p99 23.8 ms (2000 sends, one session) | pass |
| daemon resident memory after 2000 sends (1000 kept) and 60 s idle | ≤ 20 MB | 19.3 MB (19,272 kB right after the sends, 19,320 kB after the idle minute) | pass, with little room |
| binary | one static file | 11,825,312 bytes, `statically linked` (`file`) | pass |

Package-level numbers reported by the beads that own them, for reference: `chat` `BenchmarkHookEventEmpty`
100.8 ns/op with 0 allocations; `store` `InsertRoom` 312 µs/op (file-backed) and `HasUnreadPM` 14 µs/op.

### What the numbers say

- **The empty hook path does no work that shows.** With nothing due the daemon answers `204` in 0.7 ms at the
  median under eight concurrent clients, without touching SQLite for a hook resolved by name or by process id
  (a hook resolved by seat does one read, by design; see `docs/protocol.md`).
- **The hook's cost is the process, not the check.** `mairc hook` is 5 to 6 ms slower than `mairc version`: it
  reads `config.json` and the token, walks up to eight ancestors in `/proc`, and makes one loopback request.
- **Memory is close to its target.** 19.3 MB of the 20 MB budget is used with 1000 messages kept. Most of it is
  the Go runtime and the pure-Go SQLite engine, not the messages.

### Second run, on a quiet host

Measured on 8 December 2026 (bead `mairc-perf-901`) at commit `4cdc3e5` (`v0.1.0-rc5`), on the same host
(12 cores, Linux), **load average 1.97 when it started** (2.6 a minute later, the test's own load). Commands as in
"How to repeat"; `hey` ran against a daemon of its own on `127.0.0.1:47391` with one agent named `perf`.

| What | Target | Measured | Result |
|---|---|---|---|
| `mairc hook`, nothing to deliver, whole process | p50 ≤ 15 ms, p99 ≤ 50 ms | p50 10.5 ms, p99 20.4 ms (500 runs) | pass |
| daemon `/v1/hook`, nothing to deliver, handler time (`plan.md` §11: ≤ 100 µs) | p99 ≤ 2 ms over HTTP (this file's proxy) | handler 13.0 to 14.5 µs a request through `ServeHTTP` (`BenchmarkHookEmpty`); over loopback HTTP with `hey`, 20,000 of 20,000 answered `204`: p50 0.5 ms, p99 2.7 ms with 1 client; p50 0.6 to 0.7 ms, p99 3.4 to 5.8 ms with 8 | handler: pass; HTTP p99: **miss** |
| `tools/list` result | ≤ 1200 bytes | 990 bytes | pass |
| `irc_send` to the room, HTTP round trip, cooldown 0 | p50 ≤ 2 ms | p50 5.2 ms, p99 13.6 ms (2000 sends, one session); after the `mairc-zou` fix 1.6 to 2.5 ms at load 12 to 13 | **miss**, fixed since |
| daemon resident memory after 2000 sends (1000 kept) and 60 s idle | ≤ 20 MB | 18,048 kB; in two later runs at load 2.3 to 2.6, 20,264 and 20,552 kB | pass once, **miss** twice, by under 3% |
| binary | one static file | 12,443,808 bytes, `statically linked` (`file`) | pass |

- **The hook passes.** With the host quiet, the whole `mairc hook` process takes 10.5 ms at the median and 20 ms at
  p99: the first run's misses were the load. Nothing in the hook needs trimming.
- **The daemon's hook handler is fast; the HTTP p99 is the machine.** The handler takes 13 to 15 µs, under the
  100 µs `plan.md` asks for; `chat` `BenchmarkHookEventEmpty` is 340 ns with 1 allocation. The p99 of 2.7 ms with one
  client is the loopback round trip and the scheduler, with `hey` on the same host.
- **`irc_send` is slower since rooms, and the cause is measured.** The same test at `b1cd104` (just before rooms)
  gave p50 2.0 and 2.1 ms in two runs; at this commit 5.9 and 5.5 ms, run back to back with them (load 2.2 to 3.7). Each send stores the line,
  then prunes. A store benchmark with 1000 kept lines (one insert plus `Prune`, as `chat.Send` does) takes
  0.73 to 0.81 ms before rooms and 4.2 to 4.4 ms now; the insert alone is 0.15 ms in both. Of the statements in
  `Prune`, `PruneByCount` takes 5.8 to 6.2 ms on its own: since rooms it numbers every kept line with
  `ROW_NUMBER() OVER (PARTITION BY room)` on every send, where it used to read one row by offset. **Fixed** in
  `9dcba4a` (bead `mairc-zou`): it now walks each room's index down to its cut. The store benchmark
  (`BenchmarkSendAndPrune`) then takes 0.84 to 0.90 ms at load 16, and `TestPerformance` gave `irc_send` p50
  2.5 and 1.6 ms (p99 17 and 9 ms) in two runs at load 13 and 12, so it should pass on a quiet host.
- **Memory sits at the limit.** Before rooms the same test gave 19,344 and 20,020 kB after the idle minute; now
  18,048 to 20,552 kB. The run-to-run spread (2.5 MB) is larger than any difference rooms made.

### The hook on a spoke over HTTPS

Measured on 8 December 2026 (bead `mairc-1ko`) with a binary built from `9cd3704`. **Hub:** the development host
(12 cores, Linux, load average 13 to 17), a daemon with its own home on loopback, put on the tailnet by
`tailscale serve` on port 8447. **Spoke:** a laptop (8 cores, Linux, load average under 0.4) with `hub` set to
that `https://` address and its own machine token. **Network:** a direct tailnet path, 22 ms ping. Each run is
one `mairc hook` process resolved by seat, timed from start to exit, so every spoke run makes a fresh TCP and TLS
connection. Five warm-up runs are left out of each round. In "PMs waiting" one private message was sent before
each run, outside the timed span, and the run had to print it.

| Where | What | Runs | p50 | p95 | p99 | Slowest | Over 300 ms | Over 1000 ms |
|---|---|---|---|---|---|---|---|---|
| spoke | nothing to deliver | 200 | 113.7 ms | 129.3 ms | 338.7 ms | 5004 ms | 3 | 1 |
| spoke | nothing to deliver | 200 | 116.6 ms | 154.3 ms | 200.0 ms | 5007 ms | 1 | 1 |
| spoke | PMs waiting | 200 | 114.9 ms | 147.5 ms | 232.8 ms | 758.5 ms | 2 | 0 |
| spoke | PMs waiting | 200 | 115.8 ms | 148.0 ms | 169.4 ms | 195.2 ms | 0 | 0 |
| spoke | PMs waiting, `hook_timeout_ms` 1000 | 1000 | 114.9 ms | 134.7 ms | 330.8 ms | 1004 ms | 12 | 2 |
| hub | nothing to deliver | 200 | 16.0 ms | 36.1 ms | 47.1 ms | 64.0 ms | 0 | 0 |
| hub | PMs waiting | 200 | 15.5 ms | 36.3 ms | 63.3 ms | 116.7 ms | 0 | 0 |

The first four spoke rounds ran with `hook_timeout_ms` 5000, so that no run was cut short; the fifth ran with the
default, 1000.

- **A spoke pays about 100 ms a hook.** That is one TCP connection and one TLS handshake across the tailnet
  (about 4 round trips of 22 ms) plus the request. On the hub the same hook takes 16 ms.
- **About one run in 450 stalls for a second or more.** 4 of the 1,800 spoke runs went past 1000 ms. The two that
  ran with a 5000 ms limit used all of it, so those stalls last at least 5 seconds. A separate probe of 1,000
  `curl` requests from the spoke to the hub's address put the stalls in the network, not in the daemon: one TCP
  connect took 1.02 s (a lost SYN, sent again after a second) and one TLS handshake 3.1 s; once connected, no
  request took longer than 320 ms.
- **A cut-off hook can lose a message.** In the 1,000-run round, the two runs that reached the 1000 ms limit
  printed nothing, and one of their private messages never arrived, because the daemon had already marked it
  delivered. That is the designed at-most-once case (`docs/protocol.md`). In the same round two `irc_send` calls
  from the spoke failed with `mairc daemon unavailable`, the same stalls seen by a tool call.
- **What 300 ms would cost.** 18 of the 1,800 spoke runs (1%) took over 300 ms; with a 300 ms limit each of them
  would have printed nothing, and lost its messages when it had some.
- **What a higher limit would buy.** Little: the stalls seen last 5 seconds or more, so any limit under that still
  cuts them, and every agent tool call waits for the hook. A stalled hook holds up the tool call for the whole
  limit, once in several hundred calls; the usual 115 ms is small next to a model's turn.
- **Decided:** `hook_timeout_ms` stays at 1000 for spokes and the hub (the owner, 9 December 2026).
