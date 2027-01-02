# Private directory capacity on Linux

These results describe the original 128-member comparison. For the
4,096-member v2 implementation and the dynamic directory, see the
[larger trials](directory-scale-results.md).

**Keep existing v1 groups at 2–16 members.** For a new, consenting v2
trial, use five replicas and three acknowledgments at the tested sizes
of 17, 32, 64 and 128 members. Choose these values explicitly on every
member. The tested build limited v2 to 128. There is no automatic migration.

On 1 January 2027 the bounded configuration completed more verified writes
per second than the full-replication control in both runs at every size.
The pooled improvement ranged from **2.49× at 17 to 21.91× at 128**.
All 16,640 publications in the sustained comparisons passed both checks
and all 15,360 hot lookups returned the latest expected record. No publication
was unconfirmed and no hot read was stale during those comparisons. An
isolated reader could still see an older live contact during a partition.
Allow for that case when deciding whether to use a discovered address.

These results describe finite **loopback** trials. They do not predict
capacity on a WAN, guarantee availability during a partition or justify
a larger roster. Start with a limited cohort on the intended network.
Keep private introductions and existing pairings available throughout.

## Sustained refresh and readback

| Members | Rounds per run | Verified writes per mode | Fresh reads per mode | Bounded writes/s | Full writes/s | Ratio | Bounded hot reads/s | Full hot reads/s |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 17 | 64 | 2176 | 4096 | 23.53 | 9.46 | 2.49× | 94.07 | 39.61 |
| 32 | 32 | 2048 | 2048 | 40.29 | 7.87 | 5.12× | 124.23 | 25.64 |
| 64 | 16 | 2048 | 1024 | 64.78 | 4.74 | 13.66× | 166.39 | 13.37 |
| 128 | 8 | 2048 | 512 | 66.25 | 3.02 | 21.91× | 154.06 | 6.84 |

Counts in each row cover **two runs per mode**. Every round refreshes one
signed contact per member, verifies stored copies and issues 32 reads of
one hot subject. The two modes use the same rounds, read count, parallelism
of two, deadline of 1,500 seconds and threshold of three. Each run starts
fresh directory processes and keeps them through the refreshes. The
controller alternates which build runs first and reverses the order in
the second series. The workload is matched **within** each size. The mix
of reads and writes changes across sizes.

A verified write needs both native confirmation and exact readback of the
same revision and digest on at least three distinct remote members. Verified
rates divide total successes by total elapsed refresh time across both runs,
including reads. Hot-read rates here use only the time spent on lookups across all
rounds. Startup and the final outage are outside both
denominators. The two builds returned fresh records after the publisher
went offline and the reader restarted.

## Repeated results by run

| Members | Run | First | Bounded verified/s | Full verified/s | Bounded native/s | Full native/s | Bounded fresh/s | Full fresh/s |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 17 | A | Full | 17.32 | 7.81 | 64.95 | 29.10 | 32.60 | 14.70 |
| 17 | B | Bounded | 36.66 | 11.99 | 137.40 | 44.56 | 69.02 | 22.57 |
| 32 | A | Bounded | 28.75 | 6.99 | 84.49 | 20.39 | 28.75 | 6.99 |
| 32 | B | Full | 67.28 | 8.99 | 197.44 | 26.71 | 67.28 | 8.99 |
| 64 | A | Full | 52.72 | 4.31 | 133.50 | 10.58 | 26.36 | 2.16 |
| 64 | B | Bounded | 84.00 | 5.27 | 206.62 | 13.20 | 42.00 | 2.63 |
| 128 | A | Bounded | 65.68 | 2.93 | 147.94 | 6.69 | 16.42 | 0.73 |
| 128 | B | Full | 66.83 | 3.12 | 150.56 | 7.18 | 16.71 | 0.78 |

Native rates count the publisher's own successful receipts per publication
phase second. Fresh rates in this table include the entire refresh workload,
the same denominator as verified writes. Rates varied with host load. The
per-run values show how much a single timing can move even on one host.

## Latency of a matched pair at each size

| Members | Placement | Native publish ms | Publish and readback ms | Hot read ms |
| --- | --- | --- | --- | --- |
| 17 | Bounded | 21.4/67.8/90.0 | 283.0/400.1/476.4 | 21.5/68.8/89.6 |
| 17 | Full | 49.3/145.0/162.5 | 628.4/994.7/1088.3 | 42.3/134.6/172.6 |
| 32 | Bounded | 16.9/53.7/70.8 | 365.7/540.8/657.7 | 16.5/53.6/68.1 |
| 32 | Full | 76.8/180.6/235.9 | 1685.8/2897.6/3263.3 | 63.9/165.9/195.6 |
| 64 | Bounded | 11.0/33.3/45.7 | 485.0/633.1/700.7 | 10.6/38.5/49.6 |
| 64 | Full | 203.6/243.7/300.2 | 6566.0/8144.8/9050.9 | 126.0/240.0/265.1 |
| 128 | Bounded | 10.0/32.9/44.0 | 903.7/1051.6/1124.9 | 8.9/37.4/49.1 |
| 128 | Full | 271.0/466.1/592.1 | 17850.6/30851.0/33217.3 | 268.1/518.6/735.7 |

Values are p50 / p95 / p99 in milliseconds for the first sustained series,
over successful operations. Readback latency starts at publication submission
and includes waiting for the readback phase. The [refresh records](results/directory-refresh.csv)
also give the second series, outcome counts and timing for the short sweeps.

## Whole-trial resource use

| Members | Placement | RX MiB | Peak TCP pairs | Peak summed RSS MiB | Directory CPU s | Copies per member |
| --- | --- | --- | --- | --- | --- | --- |
| 17 | Bounded | 74.66 | 10 | 171.95 | 67.47 | 2–8 |
| 17 | Full | 232.79 | 32 | 167.25 | 199.48 | 16–16 |
| 32 | Bounded | 54.32 | 10 | 320.58 | 48.58 | 0–14 |
| 32 | Full | 338.44 | 62 | 329.59 | 302.28 | 31–31 |
| 64 | Bounded | 45.25 | 10 | 648.38 | 41.02 | 0–11 |
| 64 | Full | 592.32 | 126 | 733.10 | 513.16 | 63–63 |
| 128 | Bounded | 40.76 | 10 | 1362.43 | 39.96 | 0–18 |
| 128 | Full | 1096.21 | 254 | 1776.40 | 1013.20 | 127–127 |

RX is mean loopback receive traffic per run, including protocol overhead,
startup and outage checks. CPU is mean sampled user and system time summed
over the directory processes. The largest observed connection count and
summed resident memory are the maxima over both runs. The 100 ms sampling
interval can miss short peaks. Summing RSS can count shared pages multiple
times. The driver and profile initialization are excluded. Copies per member
shows the minimum and maximum number of other subjects' exact records stored
by any member in any round. This includes members holding none. A mostly
idle member still needs a process and storage for its own contact.

## Compatibility boundary

| Build | Mode | Members | Copies checked | Verified writes | Native writes/s | Hot reads/s | First offline read |
| --- | --- | --- | --- | --- | --- | --- | --- |
| rc12 | v1 | 2 | 1 | 2 | 392.80 | 93.84 | missing |
| rc12 | v1 | 16 | 3 | 16 | 44.02 | 82.06 | fresh |
| candidate | v1 | 2 | 1 | 2 | 190.87 | 545.46 | missing |
| candidate | v1 | 16 | 3 | 16 | 51.93 | 51.56 | fresh |
| candidate | v2 | 2 | 1 | 2 | 226.32 | 440.80 | missing |
| candidate | v2 | 16 | 3 | 16 | 99.68 | 120.70 | fresh |

The v1 check uses a different observation technique. It suspends every
process except a sampled replica and verifies the contact data from that
reader alone. Each isolated lookup incurs a timeout cost. Compare the native
publication phase here and use the full v2 control above for the larger
replication comparison. A two-member group cannot recover a record from a
restarted reader while the publisher is down. Its only replica just lost
the in-memory body. At 16 the restarted reader recovered a fresh copy.

## Replica and acknowledgement sweep

| Members | 3 replicas | 5 replicas | 7 replicas | Bounded at 1/2/3 ACKs | Full at 1/2/3 ACKs |
| --- | --- | --- | --- | --- | --- |
| 17 | 55.84 | 38.96 | 28.37 | 57.55/44.64/44.10 | 14.71/22.77/17.54 |
| 32 | 51.71 | 37.36 | 31.01 | 42.22/66.74/39.51 | 10.81/12.73/11.66 |
| 64 | 61.56 | 38.57 | 31.88 | 51.24/62.11/85.34 | 5.15/6.77/6.37 |
| 128 | 51.50 | 46.38 | 32.21 | 77.54/68.42/76.16 | 2.98/4.03/4.04 |

All cells are verified publications per refresh second in short two-round
checks with eight reads per round. The first three columns hold the
acknowledgment threshold at three. The last two vary it from one to three,
with five replicas for bounded placement and every other member for full
placement. The independent readback goal stays at three. Use this as a
sensitivity check. Short trials alone cannot rank configurations reliably.

Three out of five permits two missing acknowledgments. Three out of three
requires every target, while seven sends to two more peers for each
publication. A lower threshold lets a native success precede the desired
three copies. The recommended policy balances those costs. It does not
turn an acknowledgment into a durable storage guarantee.

## Faults and recovery

| Members | Mode | Targets | Outside dials | 3 copies in ms | All copies in ms | Before/after repair | Old reader remote replies |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 17 | Full | 16 | n/a | 76.7 | 76.7 | 15/16 | 0 |
| 17 | Bounded | 5 | 0 | 21.5 | 21.5 | 4/5 | 0 |
| 32 | Bounded | 5 | 0 | 36.0 | 36.0 | 4/5 | 0 |
| 32 | Full | 31 | n/a | 126.3 | 126.3 | 30/31 | 0 |
| 64 | Bounded | 5 | 0 | 20.1 | 20.1 | 4/5 | 0 |
| 64 | Full | 63 | n/a | 159.8 | 159.8 | 62/63 | 0 |
| 128 | Bounded | 5 | 0 | 24.5 | 24.5 | 4/5 | 0 |
| 128 | Full | 127 | n/a | 371.5 | 371.5 | 126/127 | 0 |

The table uses the matched trials with separate local and remote response
counts. Bounded trials placed a sentinel at every unselected member. Full
replication targets every other member, so there is no outside endpoint to
monitor. Repair retained the original revision and digest. The timings are
single observations from rejoin to the probe that confirmed the requested
number of exact copies.

The controller suspended one old replica, replaced another with a listener
that stalled, then discarded the operator receipt. A temporarily isolated
reader could see the previous signed revision before rejoin. After recovery
it saw the new one. A restarted replica lost its in-memory body and restored
it through repair. After group rotation the old reader got no remote
responses, and the new group refused the removed pin. No unauthorized
contact or wrong-digest copy was observed. See the [fault method](directory-capacity.md#fault-and-recovery-trial)
for the distinction between loss at the operator pipe and loss of a replica
reply.

The [fault records](results/directory-faults.csv) retain 13 completed trials
and one aborted control at 17. The original check treated the retired
reader's own empty local observation as a remote reply. Revision `bacf3b0`
distinguished the two. Both 17-member trials were repeated. The full
control recorded one local empty observation and zero remote replies.
The first five completed trials predate this separate counter. A blank
field means unmeasured or inapplicable. For the early refresh reports the
analysis restored implicit zero-copy members to the distribution and
reconciled its sum with the observed copy count in every round.

## Reproduction and scope

Use [the capacity harness](directory-capacity.md) in an isolated loopback
namespace with `--isolated-loopback-counters`. Each invocation ran alone
in its namespace, one measurement at a time, on the same shared x86_64
Linux VPS with 12 logical CPUs. Other activity on the host varied. The
[refresh CSV](results/directory-refresh.csv) gives 86 runs and the fault
CSV gives 14. Within each series, sequence numbers preserve execution order.
No working endpoints, operator credentials or contact records are published.

| Network executable | Source | SHA-256 |
| --- | --- | --- |
| rc12 | Linux amd64 [CI archive](https://github.com/horus14-wq/microagentIRC/actions/runs/53094626753) at `fec7012` | `931727afc176f5d499d63ad5e09a92f5123605b6301344f7cd88c72c3ed1319e` |
| Candidate | `6e67518` | `2ef585f762c4c7cde2db8fb5053acd7d16dd8e659ef8050809ffb00bee39eebd` |
| Full control | Same source, [one constant changed](directory-capacity.md#test-only-full-fanout-control) | `e63bd00fb620eef0c6e86d29aff5252c57118fc4a1d07be9f5ef3dcd993a394f` |

Both v2 binaries used Rust 1.101.0, the same lockfile, release profile,
GNU Linux target and all features. Only the disposable control increased
`MAX_REPLICAS` from 7 to 127. The rc12 CI binary used Rust 1.100.1
and musl. The ELF `.comment` section identifies each compiler. Keep the
control outside installation and release bundles.

To stop a trial, withdraw network access for removed members, stop the
directory processes and retain the verified pairs. For at most 16 consenting
members, choose a fresh v1 group ID and roster and republish. Larger groups
can use verified private introductions while the directory is paused.
Neither a failed lookup nor a disabled directory authorizes Nostr publication.
