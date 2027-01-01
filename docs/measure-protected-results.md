# Linux performance of conversation identity and private delivery in rc13

The published Linux x86-64 executable sent a protected private
message in 7.35 ms and read it in 7.04 ms at the median. Ordinary delivery
under the same managed identity took 4.91 and 4.57 ms. The median hook
with a message took 14.44 ms with protection and 9.14 ms with ordinary
delivery. The two protected key services used 424 and 668 KiB of
private memory at the end of the test.

We ran the [isolated workloads](measure-protected.md) starting 1 January 2027
on one shared Linux x86-64 VPS. The [observations](measurements/rc13-linux.json)
include the SHA-256 of each executable and every per-run summary. The
loads and filesystem caches changed between runs. Use these numbers to
budget for this host. A small timing difference cannot be assigned to a
single code change.

- **rc12** was the statically linked Rust 1.100.1 baseline from
  [CI run 53094626753](https://github.com/horus14-wq/microagentIRC/actions/runs/53094626753) at `fec7012`.
- **Default** and **Full** used the same Rust sources at `492d14a`,
  built with Rust 1.101.0 in release mode on Linux with glibc. Only Full
  enabled the optional SQLCipher and public discovery build features.
  We used the same permissions and synthetic conversations on each build.
  The compiler versions come from the ELF `.comment` sections. Linkage
  and toolchain differences also affect comparisons with the baseline.
- **Published** used Rust 1.100.1 at `7f47058`. We checked the static Linux
  amd64 archive from [rc13](https://github.com/horus14-wq/microagentIRC/releases/tag/v0.1.0-rc13).

Each matrix ran three times with its own rc12 control. Each run started
fresh homes and made 150 warm measurements per operation and profile.
The tables show the median of three run results for each cell, including
each percentile separately. A median of three tail estimates does not
describe the slowest run. The last column of the warm table gives that
run's empty-hook p99. Peer setup had to succeed before warmup. Each
rc12 control used ordinary delivery on SQLite. All extra features
remained opt-in.

All 6,750 empty hooks stayed silent. The matching delivery checks passed
and all 360 offline messages drained after reconnect. The driver logged
no timeout. Across individual runs the largest empty-hook p50 was
8.73 ms and the largest p99 was 37.71 ms. Every run met the
[whole-process targets](../plan.md#11-performance-targets-each-has-a-test-or-benchmark)
of 15 and 50 ms respectively.

## Warm calls and whole hook processes

Each triplet is p50/p95/p99. Send and read include the stdio client.
The two hook columns include process launch and exit.

| Profile | Send ms | Read ms | Empty hook ms | Delivering hook ms | Worst empty p99 ms |
| --- | --- | --- | --- | --- | --- |
| rc12 control for Default | 2.64/4.08/5.29 | 2.19/3.90/6.55 | 5.82/9.22/13.00 | 6.43/10.39/13.76 | 14.18 |
| Default legacy on SQLite | 2.27/3.94/7.91 | 1.95/3.49/7.67 | 6.35/10.13/12.49 | 6.71/11.96/20.45 | 15.45 |
| Default managed on SQLite | 3.03/5.38/6.07 | 2.94/4.89/10.30 | 7.00/12.29/16.70 | 7.81/11.83/15.65 | 17.79 |
| Default protected on SQLite | 5.20/8.46/12.97 | 4.83/7.60/9.35 | 7.51/10.95/18.12 | 12.81/18.59/26.11 | 20.62 |
| rc12 control for Full | 2.41/3.97/10.27 | 1.98/3.49/4.93 | 5.33/8.21/13.49 | 5.92/8.05/9.56 | 15.44 |
| Full legacy on SQLite | 1.83/3.37/5.75 | 1.66/3.03/4.41 | 6.61/9.40/16.27 | 6.99/9.63/15.89 | 16.41 |
| Full managed on SQLite | 2.78/4.40/5.24 | 2.55/4.13/10.83 | 7.07/10.01/13.32 | 7.90/12.23/19.37 | 16.71 |
| Full protected on SQLite | 4.93/8.69/13.74 | 4.33/6.60/10.64 | 7.59/10.79/17.10 | 11.98/18.39/21.57 | 27.13 |
| Full legacy on SQLCipher | 2.31/3.91/9.61 | 2.07/4.02/8.62 | 6.93/11.84/14.92 | 7.58/11.62/16.01 | 16.63 |
| Full managed on SQLCipher | 3.50/6.08/7.60 | 2.99/5.63/8.01 | 7.65/12.14/16.57 | 8.57/13.65/19.20 | 19.32 |
| Full protected on SQLCipher | 5.20/8.07/12.61 | 4.61/7.86/9.94 | 7.74/11.44/14.70 | 13.04/19.15/27.33 | 14.98 |
| rc12 control for Published | 3.46/5.67/15.93 | 2.90/4.82/6.54 | 6.89/11.43/18.67 | 7.83/12.51/18.78 | 37.71 |
| Published legacy on SQLite | 2.92/5.05/10.03 | 2.94/4.68/9.03 | 6.18/8.84/16.01 | 7.14/10.97/16.64 | 25.54 |
| Published managed on SQLite | 4.91/7.85/15.19 | 4.57/7.37/14.75 | 7.66/11.65/15.23 | 9.14/14.54/19.63 | 26.99 |
| Published protected on SQLite | 7.35/12.32/16.25 | 7.04/11.22/15.01 | 7.58/11.58/23.94 | 14.44/22.21/26.23 | 32.24 |

## Startup and eight queued messages

The timing cells show medians. The last column sums the three drains.
Startup excludes conversion and pinning. Rejoin includes identity recovery.

| Profile | Daemon ready ms | Both joined ms | Rejoin ms | Queue ms | Drain ms | Recovered |
| --- | --- | --- | --- | --- | --- | --- |
| rc12 control for Default | 10.72 | 62.69 | 25.52 | 24.73 | 2.18 | 24 |
| Default legacy on SQLite | 13.88 | 49.73 | 18.70 | 19.26 | 2.74 | 24 |
| Default managed on SQLite | 10.60 | 74.28 | 26.55 | 23.36 | 4.44 | 24 |
| Default protected on SQLite | 9.04 | 70.60 | 23.05 | 44.70 | 60.05 | 24 |
| rc12 control for Full | 10.44 | 54.99 | 18.78 | 17.63 | 1.88 | 24 |
| Full legacy on SQLite | 11.64 | 45.31 | 16.83 | 13.44 | 1.59 | 24 |
| Full managed on SQLite | 11.97 | 68.34 | 22.28 | 19.77 | 2.45 | 24 |
| Full protected on SQLite | 13.08 | 72.81 | 25.21 | 39.42 | 57.26 | 24 |
| Full legacy on SQLCipher | 10.87 | 53.82 | 17.75 | 20.72 | 2.50 | 24 |
| Full managed on SQLCipher | 11.43 | 80.88 | 24.30 | 29.30 | 2.11 | 24 |
| Full protected on SQLCipher | 10.68 | 73.37 | 22.27 | 37.50 | 58.63 | 24 |
| rc12 control for Published | 14.10 | 77.21 | 25.38 | 20.97 | 2.38 | 24 |
| Published legacy on SQLite | 14.67 | 60.02 | 25.45 | 24.51 | 3.24 | 24 |
| Published managed on SQLite | 13.00 | 100.78 | 38.37 | 31.81 | 6.67 | 24 |
| Published protected on SQLite | 12.70 | 112.97 | 32.26 | 51.16 | 85.10 | 24 |

## CPU, memory and file growth

Each process cell gives CPU time during the run in ms, then final
private memory and total RSS in KiB. Summing RSS double counts shared
pages. File sizes change with checkpoint timing and page reuse.

| Profile | Hub | Sender key service | Reader key service | DB Δ KiB | WAL Δ KiB |
| --- | --- | --- | --- | --- | --- |
| rc12 control for Default | 1370/2188/7780 | n/a | n/a | 168.0 | 3641.2 |
| Default legacy on SQLite | 1190/5056/15188 | n/a | n/a | 184.0 | 3584.9 |
| Default managed on SQLite | 1020/2684/14716 | 60/760/9232 | 130/488/10940 | 280.0 | 3484.3 |
| Default protected on SQLite | 1540/3392/14572 | 280/516/9304 | 680/1360/10796 | 364.0 | 3411.9 |
| rc12 control for Full | 1210/2236/7780 | n/a | n/a | 168.0 | 3641.2 |
| Full legacy on SQLite | 970/7788/18796 | n/a | n/a | 184.0 | 3584.9 |
| Full managed on SQLite | 890/5780/18916 | 50/876/11508 | 100/888/11340 | 280.0 | 3484.3 |
| Full protected on SQLite | 1420/5256/19204 | 260/912/11828 | 660/1264/11468 | 368.0 | 3423.9 |
| Full legacy on SQLCipher | 1240/8072/17788 | n/a | n/a | 24.0 | 3971.1 |
| Full managed on SQLCipher | 1150/5868/19044 | 60/880/11644 | 110/876/11404 | 124.0 | 3858.5 |
| Full protected on SQLCipher | 1630/5284/18336 | 270/912/11888 | 680/1268/11444 | 220.0 | 3810.2 |
| rc12 control for Published | 1850/2512/7780 | n/a | n/a | 168.0 | 3641.2 |
| Published legacy on SQLite | 1710/4544/9928 | n/a | n/a | 184.0 | 3584.9 |
| Published managed on SQLite | 1760/3520/10120 | 90/404/5724 | 200/404/5724 | 280.0 | 3484.3 |
| Published protected on SQLite | 2170/3468/10324 | 370/424/6064 | 1070/668/6308 | 368.0 | 3428.0 |

## Catalogue size

The 1,200-byte target holds only for ordinary calls on the older protocol.
The current protocol already exceeded it in rc12. Protected calls add
two tools. The measurements for `mairc-6xao` count compact UTF-8
`tools/list` results without the JSON-RPC wrapper. Results were identical
across all measured builds and storage modes for each applicable row.

| Mode | Tools | 2025-06-18 bytes | 2026-07-28 bytes |
| --- | --- | --- | --- |
| Legacy and managed | 4 | 990 | 3,429 |
| Protected | 6 | 2,806 | 5,245 |

### Where the bytes go

Run `python3 -B scripts/test_protected_workflows.py /absolute/stage/mairc`
on Linux. The [fixture](../scripts/test_protected_workflows.py) uses a
fresh home and a loopback hub. It prints the four counts above, checks
the ordinary result against the checked-in vector and compares both
protocols across all ten CLI family tags (including both Prime spellings)
and the explicit bot profile. It checks ordinary and required mode for
each profile, including the original four tool definitions, the protection
marker, both workflow action lists and both untrusted-content warnings.
These are stdio assertions. [Native checks](native-conversation-checks.md#tool-discovery-on-rc13)
also examine what reaches selected hosts.

To reproduce the breakdown, serialize each result with
`json.dumps(result, ensure_ascii=False, separators=(",", ":")).encode("utf-8")`.
Compare lengths after removing one group of fields from a copy. Include the
field names, quotes and separating commas. Leave the actual reply intact.

| Increment over the four ordinary legacy tools | Added bytes |
| --- | ---: |
| Modern output schemas on the four tools | 2,045 |
| Modern annotations on the four tools | 331 |
| Modern result type and private cache metadata | 63 |
| Protected review and notice, including both input schemas | 1,816 |

**Recommendation.** Retain the 1,200-byte target and guard each current
miss against further growth. The modern result would still be 1,384 bytes
after deleting all four output schemas. Removing both protected descriptions,
including their warnings, would save 622 bytes and still leave a 2,184-byte
legacy result. Both changes would cost clients information. Keep the exact
definitions and single complete list. A host can filter or search the list
locally. Any future change to wire discovery needs an explicit compatibility
decision, updated vectors and a check that clients can still find both
protected tools. These wire bytes do not measure tokens in model context.

## Ordinary loopback and idle memory

The [separate test](../scripts/measure.py) launched 500 empty hook
processes, timed 2,000 HTTP calls of each kind, retained 1,000 messages
and measured daemon RSS after a minute idle. Times are p50/p99 in ms.
The HTTP columns include the loopback round trip.

| Build | Bytes on disk | Empty hook | HTTP hook | HTTP send | Idle RSS KiB |
| --- | --- | --- | --- | --- | --- |
| rc12 | 11,227,232 | 6.27/17.59 | 0.86/4.74 | 1.76/7.13 | 7,852 |
| Default | 13,916,816 | 7.64/17.83 | 0.35/2.79 | 0.78/4.49 | 14,392 |
| Full | 18,652,776 | 6.71/11.74 | 0.63/2.11 | 1.20/3.13 | 17,884 |
| Published | 13,971,552 | 5.63/11.94 | 0.83/2.51 | 1.89/6.09 | 10,100 |

All these daemon snapshots stayed below 20 MB. Idle RSS excludes key services and connected coding clients.

## Handler time on the Linux worker

The serial, optimized all-feature suite included the [offline handler
probes](measure-protected.md#handler-checks). Each empty path used 10,000
calls. The separate HTTP client test launched 500 requests to a local
stub that returned 204. The send test exercised 2,000 file-backed public
room messages. Times are microseconds. Only the last three columns are
percentiles. The rest are means.

| Revision | Hook by PID | Hook by seat | Chat lookup | HTTP client | Send p50 | Send p95 | Send p99 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `492d14a` | 6.505 | 8.810 | 8.036 | 461.347 | 460.611 | 2005.632 | 43871.130 |
| `60afcba` | 4.796 | 4.142 | 1.135 | 330.387 | 435.311 | 842.823 | 4945.534 |

The independent `idle_hook_runs_no_sql_after_learning_a_session` test
passed. The first run found an invalid Windows path in an unrelated
Antigravity installer fixture. The second used the corrected fixture.
The empty handler budget was 100 µs. The room send budget was 2,000 µs
at p50. Both runs met those targets. The median target leaves tail latency
unconstrained. The highest room send p99 across the two runs was
43.87 ms. The warm table above covers end-to-end protected operations.
