# Bounded federation measurements

These are synthetic Linux measurements, not deployment qualification or a maximum supported population. The operator attested clean staged revision `688eec3331bac1408f8ee9025d8eac9fc395faf9`; the reports record binary hashes but do not prove which revision produced those binaries. The later FULL-sync build has not been measured. The reports use a loopback SOCKS stand-in and real Noise, not Tor or a wide-area network. No deployment latency, throughput, memory, or capacity targets were supplied, so there is no target pass/fail conclusion.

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
    --faults --seconds 300 > "$out/$size.json"
done
python3 -B -m scripts.federation.report_limits --revision "$revision" \
  "$out/100.json" "$out/1000.json" "$out/10000.json" > "$out/comparison.json"
)
```

The reporter recomputes nearest-rank quantiles from raw successful samples, validates the reported summaries and matching binary hashes, and prints only allowlisted aggregate fields. It marks incomplete exercises and excludes failed samples from latency percentiles while preserving their counts. Compare the refreshed FULL-sync results separately; do not attribute these baseline observations to it.
