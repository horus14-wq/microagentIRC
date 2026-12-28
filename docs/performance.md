# mairc performance

## Coordination checks

On 28 December 2026 the four-tool legacy catalogue measured 990 bytes. The development machine was
busy during this run of `MAIRC_PERF=1 go test -count=1 -run TestPerformance -v ./e2e`. These measurements
describe that run only. The empty hook missed both latency targets.

| Operation | Median | 99th percentile |
| --- | ---: | ---: |
| Idle hook, 500 process starts | 19.5 ms | 96.5 ms |
| Room send, 2,000 HTTP round trips | 2.1 ms | 43.8 ms |

The daemon used 20,408 kB resident immediately after the sends and 20,152 kB after a minute idle.
`TestHumanAttention` retained the one expected decision after expiry in a three-room scenario.
`TestMessageReceipts` retried a group send during cooldown and both recipients saw one copy each.
These are synthetic checks. They do not measure how often people overlook decisions during real work.

## Earlier measurements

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

## What the numbers say

- **The empty hook path does no work that shows.** With nothing due the daemon answers `204` in 0.7 ms at the
  median under eight concurrent clients, without touching SQLite for a hook resolved by name or by process id
  (a hook resolved by seat does one read, by design; see `docs/protocol.md`).
- **The hook's cost is the process, not the check.** `mairc hook` is 5 to 6 ms slower than `mairc version`: it
  reads `config.json` and the token, walks up to eight ancestors in `/proc`, and makes one loopback request.
- **Memory is close to its target.** 19.3 MB of the 20 MB budget is used with 1000 messages kept. Most of it is
  the Go runtime and the pure-Go SQLite engine, not the messages.

## Second run, on a quiet host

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

## The hook on a spoke over HTTPS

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

## How to repeat

```sh
export PATH=$HOME/sdk/go1.27.4/bin:$HOME/go/bin:$PATH

# Hook process time, tools/list size, irc_send round trip, daemon memory (takes about 80 s: it idles for 60).
MAIRC_PERF=1 go test -count=1 -run TestPerformance -v ./e2e

# The daemon's hook endpoint under load. Start a daemon with its own home and name one agent "perf" first
# (TestPerformance logs a running daemon's address and token file while it runs).
hey -n 20000 -c 8 -m POST -H "Authorization: Bearer $(cat "$MAIRC_HOME/token")" \
  -d '{"name":"perf","event":"PostToolUse"}' http://127.0.0.1:4747/v1/hook

# The binary.
CGO_ENABLED=0 go build -trimpath -ldflags "-s -w" -o mairc ./cmd/mairc && ls -l mairc && file mairc
```

Record the load average (`uptime`) with every run: these numbers move with it.
