# Bounded federation measurements

## Repeat after the stream and recovery changes

On 30 December 2026, we ran the [reproduction commands](#refresh-after-a-new-staged-build)
with [the staged Linux amd64 binaries](upgrade-rehearsal.md#repeat-after-spoke-recovery-changes)
at `8e1f2de5ff27cbba3f5f893acaa5de8ea4d914e3`. Each size populated three
hubs at the stated count **per hub**. The VPS had 12 logical CPUs and
48,169 MiB of RAM. Python 3.14.4 ran the controller. The bounded loopback
fixture used real Noise and carried no traffic on public Tor. The
[sanitized results](results/linux-capacity-8e1f2de.json) include all
counts, phase snapshots, per-process memory, binary digests and timings.

One post reached every eligible reader at all three sizes. The room phase
first exceeded one second at 1,000 registered agents. The same happened
in the [previous run](#durable-queue-and-concurrent-writes). For a busy room
posting every second, measure at the actual number of readers and split
independent workloads before the backlog grows. The trials do not locate
a cutoff between 100 and 1,000 agents.

Times in rows marked ms are nearest-rank p50 / p95 / p99 for successes.
Each size included 30 local hooks, 120 concurrent writes, 41 successful
queue replies out of 42 attempts, 30 repeated acceptance observations
and eight reconnects. The ninth pending send by one agent was deliberately
refused. There were no other refusals, failures, timeouts, missing samples
or missed snapshots.

| Registered agents per hub | 100 | 1,000 | 10,000 |
| --- | ---: | ---: | ---: |
| Room readers reached | 86 / 86 | 986 / 986 | 9,986 / 9,986 |
| Room phase (s) | 0.229 | 1.845 | 15.903 |
| Reader deliveries/s | 630.6 | 573.5 | 637.8 |
| Single / four writer rows per second | 378.5 / 629.5 | 363.7 / 678.5 | 345.8 / 445.1 |
| Peak queue entries / bytes | 8 / 1,552 | 8 / 1,552 | 9 / 1,748 |
| Peak WAL bytes | 7,712,736 | 7,704,496 | 7,704,496 |
| Peak combined RSS (KiB) | 209,456 | 196,368 | 203,912 |
| Peak processes | 31 | 28 | 30 |
| Initial / peak load per CPU | 0.085 / 0.152 | 0.166 / 0.230 | 0.160 / 0.235 |
| Local hook (ms) | 7.192 / 8.864 / 8.959 | 8.276 / 11.644 / 12.722 | 7.054 / 8.807 / 9.433 |
| Four concurrent writers (ms) | 5.304 / 10.981 / 16.674 | 5.405 / 10.759 / 12.760 | 7.608 / 15.934 / 18.507 |
| Queue reply (ms) | 3.521 / 5.534 / 7.498 | 3.796 / 5.233 / 6.345 | 4.010 / 7.576 / 8.552 |
| Repeated queue to acceptance (ms) | 57.386 / 119.453 / 126.849 | 57.184 / 113.875 / 114.232 | 57.789 / 114.464 / 142.553 |
| First delivery on reconnect (ms) | 1112.743 / 1113.224 / 1113.224 | 1137.551 / 1178.611 / 1178.611 | 1068.743 / 1069.557 / 1069.557 |

Each four-writer burst committed 120 of 120 rows. Counts settled during
the quiet window. The offline backlog drained completely and a healthy
peer still accepted a message in under 61 ms. After a lost acknowledgment,
the sender observed acceptance after 30.191 to 30.219 s including restart.
The retained receipt count rose from 40 to 41 at each size. The extra
delivery attempt did not add a second receipt. All three workloads exited
within the resource limits and confirmed cleanup.

## Durable queue and concurrent writes

On 30 December 2026 we repeated the three sizes at
`1f96b6a194fc93a7bec6e98ca4f34788fefd35ff` with full synchronous
federation commits. The Linux amd64 stage used the
[same receipts and binary digests](upgrade-rehearsal.md#repeat-with-receipt-verified-binaries)
as the upgrade check. The [sanitized reports](results/linux-capacity-1f96b6a.json)
include workload settings, failure counts, every phase's sampled queue and
storage statistics and process memory by role.

Each size ran once with three hubs at that population **per hub**, eight
spokes, four room readers at a time, four additional writers, 30 repeats,
seed 42 and the bounded failure scenarios. The host had 12 logical CPUs
available and 48,169 MiB of memory. The same runner used the loopback
SOCKS fixture with real Noise throughout. No public relay carried the load.
The watchdog allowed 300 s, 48 processes, 512 MiB summed RSS and 1.5 load
per CPU. All three runs completed without a guard stop or missed snapshot
and cleaned up successfully. The shared host became busier near the end
of the largest run. Differences between these single runs cannot be
attributed to a single code change.

**Room delivery is the first constraint in the one-post-per-second example.**
The phase took 0.271 s at 100, 1.589 s at 1,000 and 14.812 s at 10,000.
The middle size is the first measured point above one second. Even the
reader loop alone reached only 662 deliveries/s for 986 eligible readers
there. A group needing all readers caught up each second should split
independent busy rooms across hubs and measure both halves under the same
load. There is no tested boundary between these three sizes. This example
does not set a deployment target.

### Latencies

Each cell contains successes/attempts followed by nearest-rank p50 / p95 /
p99 in ms. The queue phase deliberately sends a ninth pending message past
the sender cap. Each size had that one expected refusal and no timeouts,
missing samples or other failures. The [workload definitions](measurements.md)
distinguish hook processes from HTTP reader calls. The small samples give
descriptive tails only.

| Measurement | 100 | 1,000 | 10,000 |
| --- | ---: | ---: | ---: |
| Local hook | 30/30 · 9.703 / 17.722 / 18.536 | 30/30 · 7.206 / 11.102 / 11.492 | 30/30 · 6.678 / 8.901 / 14.160 |
| Serial room send | 120/120 · 4.372 / 8.496 / 12.222 | 120/120 · 3.542 / 7.058 / 8.569 | 120/120 · 2.508 / 5.237 / 7.666 |
| Room reader | 86/86 · 6.771 / 10.998 / 17.664 | 986/986 · 5.588 / 10.295 / 12.825 | 9,986/9,986 · 5.316 / 10.748 / 15.113 |
| Four concurrent writers | 120/120 · 4.397 / 7.949 / 18.587 | 120/120 · 5.063 / 10.477 / 13.436 | 120/120 · 2.549 / 7.007 / 8.871 |
| DM queue reply | 41/42 · 4.882 / 13.447 / 18.466 | 41/42 · 4.626 / 7.900 / 10.179 | 41/42 · 4.031 / 7.544 / 8.403 |
| Repeated queue to acceptance | 30/30 · 68.401 / 121.633 / 123.479 | 30/30 · 64.752 / 121.006 / 123.981 | 30/30 · 58.918 / 117.450 / 119.232 |
| Offline drain | 8/8 · 210.407 / 217.305 / 217.305 | 8/8 · 270.911 / 330.028 / 330.028 | 8/8 · 227.544 / 286.715 / 286.715 |
| Spoke cold ready | 8/8 · 114.639 / 126.683 / 126.683 | 8/8 · 96.299 / 106.123 / 106.123 | 8/8 · 102.290 / 108.808 / 108.808 |
| Established spoke read | 240/240 · 24.011 / 35.862 / 43.430 | 240/240 · 24.210 / 38.823 / 47.498 | 240/240 · 18.868 / 33.069 / 42.922 |
| Buffered hook | 16/16 · 14.867 / 24.777 / 24.777 | 16/16 · 8.507 / 12.837 / 12.837 | 16/16 · 8.302 / 20.002 / 20.002 |
| First delivery after reconnect | 8/8 · 1,140.706 / 1,148.602 / 1,148.602 | 8/8 · 1,109.641 / 1,113.309 / 1,113.309 | 8/8 · 1,110.276 / 1,114.452 / 1,114.452 |
| Status probe | 629/629 · 4.494 / 7.807 / 11.229 | 631/631 · 4.330 / 8.023 / 11.439 | 629/629 · 3.485 / 7.988 / 12.561 |
| Resource sampler | 433/433 · 4.474 / 7.593 / 11.614 | 437/437 · 4.375 / 7.465 / 13.875 | 484/484 · 5.173 / 9.400 / 16.375 |

| Single observation (ms) | 100 | 1,000 | 10,000 |
| --- | ---: | ---: | ---: |
| First queue to acceptance | 60.231 | 62.663 | 61.623 |
| Healthy peer while another is unavailable | 62.467 | 116.022 | 64.650 |
| Recovery after lost reply | 30,235.620 | 30,190.688 | 30,170.390 |

All eight offline items settled after the route returned. The healthy peer
progressed while the other was blocked. Losing a reply caused another
attempt after roughly 30 s and exactly one new remote receipt at each size.
The initial send is the first call in that phase, with no forced Tor circuit.

### Costs and throughput

All four writers received successful replies to all 120 requests in each
burst. The message table grew by exactly 120 rows. Four subsequent snapshots
found a constant message count and no queue backlog. The quiet interval is
too short to establish sustained performance. The writer rates include MCP
overhead through the daemon. One writer targets the main room and four
writers share a separate stress room. The reader rate times only the reader
loop, while the room phase also covers sending the marker and recording state.

| Resource or workload | 100 | 1,000 | 10,000 |
| --- | ---: | ---: | ---: |
| Elapsed time (s) | 102.589 | 103.584 | 116.292 |
| Initial / peak load per CPU | 0.526 / 0.580 | 0.596 / 0.755 | 0.645 / 1.290 |
| Peak process count | 32 | 31 | 30 |
| Room phase (s) | 0.271 | 1.589 | 14.812 |
| Reader deliveries/s | 552.6 | 662.4 | 678.2 |
| Single writer rows/s | 204.1 | 247.3 | 353.3 |
| Four writers rows/s | 768.1 | 641.2 | 1,272.5 |
| Write burst (ms) | 156.223 | 187.150 | 94.306 |
| Quiet observation window (ms) | 783.301 | 770.775 | 772.667 |
| Peak queue entries / bytes | 8 / 1,552 | 9 / 1,748 | 8 / 1,552 |
| Peak WAL bytes | 7,712,736 | 7,704,496 | 7,704,496 |
| Peak main database bytes | 475,136 | 827,392 | 4,059,136 |
| Peak concurrent RSS (KiB) | 263,944 | 234,904 | 227,564 |
| Peak fixture RSS (KiB) | 59,664 | 43,444 | 45,284 |
| Peak maircd RSS (KiB) | 37,300 | 39,104 | 49,680 |
| Peak mairc RSS (KiB) | 140,600 | 112,008 | 102,192 |
| Peak net RSS (KiB) | 15,816 | 15,652 | 15,892 |
| Peak spoke RSS (KiB) | 41,316 | 41,440 | 41,660 |

The WAL and main files are sampled sums across all three hubs. Checkpoints
can move bytes between them. The concurrent RSS peak sums sampled processes
at one time. Each role peaks independently, and processes can share resident
pages. None of these measurements establishes a maximum simultaneous client
count, a disk quota or the database's write ceiling.

## Earlier baseline without the writer burst

These are synthetic Linux measurements, not deployment qualification or a maximum supported population. The operator attested clean staged revision `688eec3331bac1408f8ee9025d8eac9fc395faf9`; the reports record binary hashes but do not prove which revision produced those binaries. The reports use a loopback SOCKS stand-in and real Noise, not Tor or a wide-area network. No deployment latency, throughput, memory, or capacity targets were supplied, so there is no target pass/fail conclusion.

Each run used three hubs, respectively 100, 1,000, or 10,000 registered agents per hub, eight spokes, 30 repeated samples, seed 42, fault exercises and a 300-second deadline. Registration is not simultaneous active clients. The room exercise used four workers. The host had 12 available CPUs and 48,169 MiB memory. The safety watchdog limits were 48 processes, 512 MiB aggregate RSS and load of 1.5 per CPU; no sampled crossing was reported. All runs completed and cleaned up, with no missed snapshots. Peak processes were 31, 29 and 26; peak load per CPU was 0.883504, 1.014771 and 1.102132. Elapsed times were 101.659, 104.143 and 117.185 seconds.

The table shows nearest-rank p50 / p95 / p99 in milliseconds, computed over successful observations. The count is successful samples, except enqueue, which shows successful/attempted. Other attempts had no unexpected failures, timeouts or missing results. Small samples do not estimate a stable tail: with eight observations p95 and p99 are the maximum, and the single cold and retry observations are not percentiles.

| Measurement | 100 | 1,000 | 10,000 |
| --- | --- | --- | --- |
| Local hook (30) | 7.081556 / 9.478956 / 11.300881 | 10.355724 / 19.733821 / 26.385422 | 9.922112 / 14.653264 / 15.714127 |
| Room write (120) | 3.914506 / 7.854009 / 9.960786 | 4.394263 / 9.345866 / 16.296446 | 4.007559 / 8.137678 / 9.368138 |
| Room hook (90 / 990 / 9,990) | 6.080785 / 10.448999 / 12.701359 | 6.993189 / 14.260161 / 22.469352 | 5.390142 / 11.683974 / 18.104172 |
| Queue commit (41/42) | 5.217080 / 10.663078 / 13.183531 | 4.502765 / 7.874676 / 26.952610 | 3.767030 / 8.508942 / 11.956534 |
| Repeated commit to remote acceptance (30) | 70.609058 / 120.491320 / 129.393993 | 111.045169 / 124.531240 / 154.509246 | 110.783610 / 120.794277 / 122.230420 |
| Offline drain acceptance (8) | 227.001203 / 291.290617 / 291.290617 | 339.807599 / 470.505905 / 470.505905 | 193.059792 / 246.716354 / 246.716354 |
| Spoke cold ready (8) | 210.480180 / 254.140031 / 254.140031 | 132.008972 / 153.527938 / 153.527938 | 94.239125 / 104.340301 / 104.340301 |
| Spoke established read (240) | 24.909696 / 42.000189 / 60.034385 | 35.141537 / 81.683649 / 111.130643 | 18.395367 / 27.894860 / 30.115550 |
| First delivery after reconnect (8) | 1103.576816 / 1112.655815 / 1112.655815 | 1164.918286 / 1243.175541 / 1243.175541 | 1305.295735 / 1306.888021 / 1306.888021 |

Single cold commit-to-acceptance observations were 62.634264, 113.584449 and 117.111056 ms. The deliberately lost-reply retry observations were 30191.367882, 30358.953638 and 30231.348121 ms; the exercise includes the existing roughly 30-second retry timeout, so these are not network latency measurements. Repeated paired sends may reconnect and should not be interpreted as an established-connection-only measurement. Deliberate pacing consumed 62358.921010, 62351.187065 and 62368.480419 ms in the paired phases. Polling and sampling add measurement overhead. The generated comparison includes the remaining hook, timer and sampling distributions, counts and phase snapshots.

| Room phase | 100 | 1,000 | 10,000 |
| --- | ---: | ---: | ---: |
| Requested readers | 100 | 1,000 | 10,000 |
| Eligible / delivered | 90 / 90 | 990 / 990 | 9,990 / 9,990 |
| Duration (ms) | 159.239680 | 1952.158746 | 15368.242532 |
| Delivered per second | 615.846692 | 511.423778 | 650.710157 |
| Writer committed per second | 238.405580 | 189.413547 | 226.835351 |

The 10,000-agent fanout phase took 15.37 seconds for one message and 9,990 eligible readers. That elapsed time and the lost-reply retry are the clearest observed delays, but these runs do not identify a root cause or saturation point. Writer and room phases were separate, so their rates cannot be treated as concurrent throughput. If an operator's measured room fanout target is missed, split independent busy rooms across hubs and repeat at the intended offered load; room traffic remains local to its hub. Split independent writer populations only if a representative concurrent test shows writer contention. Re-measure latency, queue growth and recovery after any split.

Each offline quota exercise recorded one intentional enqueue refusal, with no unexpected refusal; the healthy peer still delivered. Peak sampled queued items were 8, 9 and 8, and peak queued bytes were 1,552, 1,748 and 1,552; the transient ninth item includes the healthy peer. Each recovery drained eight items to zero, and the lost-reply check observed one remote receipt. These small, bounded exercises do not establish fairness under sustained load or queue capacity under arbitrary traffic.

Peak sampled WAL bytes summed across fixture hubs were 7,617,976, 7,626,216 and 7,617,976. Checkpoints can shrink WAL files, so this is not cumulative writes or a disk-sizing estimate. SQLite database file sizes were not collected. Sampled role RSS peaks, in KiB, are below; they sum processes within a role at a sample, but different role peaks need not coincide and shared pages can be counted more than once. They are not per-process or system-wide memory requirements.

| Role | 100 | 1,000 | 10,000 |
| --- | ---: | ---: | ---: |
| Fixture | 57,468 | 42,604 | 44,940 |
| maircd | 36,564 | 38,616 | 43,900 |
| mairc | 105,984 | 112,192 | 74,056 |
| net | 15,832 | 15,796 | 17,068 |
| spoke | 40,952 | 40,952 | 40,952 |

## Refresh after a new staged build

The operator must supply an absolute staged executable directory, a private output directory and the full 40-hex clean staged Git revision. The revision is an attestation: independently verify the staged build and its provenance. Keep the raw reports private. Run only on an authorized disposable fixture host; this command starts the bounded workload. An incomplete run must not be treated as a successful comparison.

```sh
: "${stage:?absolute staged binary directory}" "${out:?private output directory}" "${revision:?full staged Git SHA}"
(
set -eC
umask 077
for size in 100 1000 10000; do
  python3 -B -m scripts.federation.measure \
    --mairc "$stage/mairc" --maircd "$stage/maircd" --mairc-net "$stage/mairc-net" \
    --agents "$size" --readers "$size" --seed 42 --samples 30 --spokes 8 \
    --faults --contention --seconds 300 > "$out/$size.json"
done
python3 -B -m scripts.federation.report_limits --revision "$revision" \
  "$out/100.json" "$out/1000.json" "$out/10000.json" > "$out/comparison.json"
)
```

The reporter recomputes nearest-rank quantiles from raw successful samples, validates the reported summaries and matching binary hashes, and prints only allowlisted aggregate fields. It marks incomplete exercises and excludes failed samples from latency percentiles while preserving their counts. The command includes the concurrent writer phase used for the durable queue run. Omit `--contention` only to repeat the earlier workload with four more eligible readers per hub.
