# Isolated federation measurements

The [Linux capacity results](capacity-results.md) include successful and
failed observations, queue bounds, memory, journal size and fan-out at
three population sizes. They describe the staged build identified there.
Re-run after changes to persistence or delivery.

This harness runs staged Linux binaries in temporary homes. All transport uses a loopback SOCKS stand-in forwarding approved fixture destinations to loopback listeners. Noise authentication, application protocols, daemon SQLite storage, MCP shims and hook executables are real. The harness has no option for a public Tor endpoint or an existing hub.

Run from the repository root with Python 3.11 or newer and assertions enabled. Supply absolute paths to three reviewed binaries from the same staged build. Use a private output directory and run one size at a time on a quiet machine. Use a short temporary path such as `/tmp` for Linux Unix sockets. The loss fixture requires an executable temporary filesystem and `/usr/bin/python3` for its disposable controller wrapper.

```sh
python3 -B -m unittest scripts.federation.test_measure
umask 077
out=$(mktemp -d)
measure_size() {
  python3 -B -m scripts.federation.measure \
    --mairc "$stage/mairc" --maircd "$stage/maircd" --mairc-net "$stage/mairc-net" "$@"
}
measure_size --agents 100 --samples 3 > "$out/smoke.json"
for size in 100 1000 10000
do
  measure_size --agents "$size" --seed 42 --samples 30 --faults --spokes 8 \
    --readers "$size" --seconds 300 > "$out/$size.json" || break
done
```

Check the smoke result before proceeding. The CLI exits successfully only when `complete` is true. A watchdog stop or interruption sets `stop`. A fixture error or incomplete workload sets `failure` to a fixed label. Keep both fields with the report. The default run uses 32 sampled room readers, three repeats, no faults and no spokes. Each profile reaches the requested number of registered members in one room after optional spoke enrollment. The script seeds memberships in the base schema before daemon startup, leaving local reserved names unbound. Spokes claim new names before the room tests, then disconnect to isolate the writer and reader workloads. The reader count is capped by eligible seeded names. Exclude Alice, Carol when faults are enabled, and the enrolled machines. The loop above exercises 90, 990 and 9990 distinct readers respectively. The fixture explicitly enables room and private sends with zero sender cooldown and checks both channels every event. Only a bounded subset of the roster opens long-lived shims. A 10,000-member profile does not demonstrate 10,000 concurrent clients.

The parent samples the worker tree every 100 ms. The watchdog stops at the elapsed limit, above 48 processes, above 512 MiB summed RSS or above a one-minute load average of 1.5 per logical CPU by default. These are sampling guards, so short spikes can escape observation. Use a dedicated cgroup for hard host limits. The worker has a private process group, temporary HOME, application data, configuration, runtime and daemon directories. The parent escalates from TERM to KILL after two seconds and checks disappearance for another two seconds. A non-null `failure`, a non-null `stop`, a false `cleanup_ok`, a missing phase or an incomplete checkpoint disqualifies a complete run. Retain the partial report and state the first limit encountered. Fixture failures may carry a numeric workload source line. Raw exceptions and child output stay private.

## What each phase measures

| Phase | Offered work | Interpretation |
|---|---|---|
| quiet | One local hook process per repetition | End-to-end local hook wall time including process startup |
| writer | Four serial room sends per repetition | Committed message-row delta per second through one daemon, including MCP overhead |
| room | A new marker and up to four concurrent hook HTTP workers | Distinct member cursor advances per second, with the marker required in every successful response |
| paired | One initial send followed by repeated sends | Time to return queued, then time from queued to observed acceptance, polled every 50 ms |
| offline | Withhold one SOCKS destination, offer nine DMs from one sender and send to a healthy peer from another | Queue growth, admission refusal at the default eight-entry per-agent limit, and isolation of healthy traffic |
| recovery | Resume the held route and poll the admitted IDs | Time from each original queue return to observed drain, including the outage and sequential polling |
| loss | Drop a committed reply on the private controller pipe and restart the sender | Retry time including restart, requiring acceptance and exactly one additional remote receipt |
| spokes | Enroll up to eight machines, start concurrently, perform explicit reads, then offer a private message per machine | Cold process-to-ready, fresh hub read over an established transport, and successful buffered hook execution |
| reconnect | Cut all spoke streams, enqueue a new private message for each machine and release together | Time from route restoration to first observed marker per spoke, including retry and hook polling at 100 ms |

The writer phase measures an application path through SQLite's single writer. Fan-out includes HTTP, room history rendering and per-member cursor writes. Compare them independently. Repeated paired sends can open new connections. After each acceptance, the worker waits 2010 ms before the next paired send or offline burst. This restores one default peer token at 30 per minute. The paired phase includes the actual wait in `pacing_ms`, while enqueue and acceptance latencies exclude it. A complete offline phase requires eight successful admissions followed by the exact queue-full refusal, acceptance on the healthy route and a full drain before the reply-loss probe. Only the established spoke read is classified as warm. A buffered hook duration covers one successful invocation. Reconnect includes the wait for availability. Empty hook attempts are recorded separately. Poll intervals and scheduling add observation delay.

Add `--contention` for an additional bounded writer experiment. Four reserved writer identities are excluded from the fanout room and its eligible readers. After the fanout phase, four independent staged MCP clients each send `--samples` messages serially to a separate `#stress` room, starting together. The existing fixture's zero-cooldown synthetic configuration applies; this is not a production rate recommendation. The existing elapsed, process, RSS and load watchdogs remain in force. The maximum is 120 attempted messages. Record each response and latency as `contention_write`, plus the burst elapsed time, successful responses, aggregate message-row delta and committed rows per second. The row delta is observed across fixture hubs, not a direct SQLite transaction timer; mismatches, refusals and errors make the result incomplete. This measures one application path under a short burst, not the database's isolated maximum throughput or a sustained-load ceiling.

With the saturated reader loop above, eight spokes and fault exercises, the eligible counts with `--contention` are 86, 986 and 9,986, respectively; the phase records the actual count. Fixture client exceptions that do not expose a typed timeout are recorded as failures, not silently counted as successes.

After the burst, `contention_settle` takes four queue/message snapshots approximately 250 ms apart, then records whether message count, queued items and queued bytes remained constant with a zero queue. This queue is the federation outbox, not an instrumented SQLite writer queue. Missing snapshots or an unsettled tail make the opt-in experiment incomplete. This short quiet window is a bounded recovery observation, not proof of sustained steady state, stable memory or long-term backlog behavior. Older reports have no contention experiment and remain comparable for their original phases. Do not infer a first missed target without a predeclared target.

## Report format

A completed run must report every metric, including zero-count entries for
disabled phases. When spokes are configured, it must observe a successful
empty hook. Earlier incomplete runs provide diagnostic observations only.

One JSON document contains the binary SHA-256 values, workload, seed, host architecture, CPU and affinity counts, installed memory, Python version, starting and peak load, elapsed time and stop reason. Local executable paths, addresses, credentials, agent and message IDs, bodies and subprocess logs are excluded. Each `raw` array consists of pairs `[status, milliseconds]` measured on a monotonic clock. Missing observations have null duration. The `metrics` summaries use nearest rank over successful values only and report all attempts, successes, refusals, timeouts, failures and missing outcomes. Empty percentiles are null. An aborted run can omit unfinished attempts. Check the planned counts and stop reason before interpreting p99.

For each phase, `initial`, `peak` and `latest` sum SQLite counters across all fixture hubs. `queued_bytes` uses the stored queue charge. `attempts` counts retained outbox attempts, while `socks_attempts` counts actual proxy handshakes. WAL size is the physical file size, which can shrink at checkpoints. `wal_delta_bytes` is signed. Read-only snapshots run at phase boundaries and approximately every 250 ms. `missed_snapshots` records failed observations. Inspect the `sampler`, `status_probe` and `timer` distributions for instrumentation overhead. They do not estimate the full observer effect.

`rss_kib` aggregates resident memory by role within each phase. `rss_total_kib` summarizes the simultaneous sum of all sampled roles within each phase; it is not the sum of independent role peaks. The peaks are sampled and each tail median uses at most five final samples. Shared pages may be counted more than once. Short phases can have no memory samples. A tail median alone cannot establish steady memory. Repeat runs and check whether the queue returns to zero, receipts stabilize and resident memory levels off. A drained final queue is not proof of sustained steady state.

Snapshots also sum the physical SQLite main-file sizes as `db_bytes`; `db_delta_bytes` compares the phase's latest and initial snapshots. Together with WAL sizes these are sampled storage footprints, not cumulative writes or free-space requirements. The report comparator includes sanitized hardware/load facts, total RSS when present, main-file and WAL phase snapshots, observer timings and all outcomes. Old reports lack main-file and simultaneous-total RSS measurements: those values are unknown, not zero. The comparator marks missed snapshots incomplete. It does not infer a first missed deployment target when none was supplied, or declare recovery steady from a single drained sample.

Generate the comparison table locally from the private reports. Keep the individual metric names and counts with the percentile values.

```sh
python3 - "$out" <<'PY'
import json, pathlib, sys
print("agents\tmetric\tok/attempts\tp50_ms\tp95_ms\tp99_ms\trefused\ttimeout\tfailed\tmissing")
for path in sorted(pathlib.Path(sys.argv[1]).glob("[0-9]*.json")):
    d = json.loads(path.read_text())
    n = d["workload"]["agents"]
    for k, m in d["metrics"].items():
        print(n, k, f"{m['ok']}/{m['attempts']}", *(m[i] for i in (
            "p50_ms", "p95_ms", "p99_ms", "refusal", "timeout", "failed", "missing")), sep="\t")
    print(n, d["host"], d["peak_load_per_cpu"], d["stop"], d["failure"], d["complete"], d["cleanup_ok"])
    for name, p in d["phases"].items():
        print(n, name, p, d["rss_kib"].get(name, {}))
PY
```

## Evidence and limits

| Registered agents per hub | Full controlled workload | Approved Tor observations |
|---:|---|---|
| 100 | 86/86 room deliveries, four writers committed 120/120 | No public-network load test |
| 1,000 | 986/986 room deliveries, four writers committed 120/120 | No public-network load test |
| 10,000 | 9,986/9,986 room deliveries, four writers committed 120/120 | No public-network load test |

These [controlled measurements](capacity-results.md#durable-queue-and-concurrent-writes)
include `--contention` in addition to the command above. The
[repeat at `8e1f2de`](capacity-results.md#repeat-after-the-stream-and-recovery-changes)
reached the same counts. A separate smoke at that revision used
`--agents 100 --samples 3 --seed 42 --seconds 180`. It took 6.722 s
and confirmed cleanup. Eight status probes had p95 6.325 ms and
37 sampling passes had p95 6.791 ms. These process costs are part of
running the fixture.

See the [separate two-host comparison](spoke-comparison.md#hook-visibility-and-a-slow-reconnect)
for real Tor timings. It exercises one enrolled machine and supplies no
evidence about a large population's Tor traffic.

The [sizing model](sizing.md) gives synthetic examples. Keep loopback measurements separate from approved Tor staging. For sensitivity runs, convert independently measured cold and warm exchange percentiles to positive whole seconds by rounding up and pass them as `--cold` and `--warm` to the model's `run` command. Compare observed reconnect arrival windows against the model's reconnect scenarios. A delivery latency alone cannot establish a reconnect arrival distribution.

Predeclare deployment latency, delivery, memory and recovery targets. Flag the first missed target at each size and repeat near that boundary. Treat missed deliveries, a sustained backlog after recovery and repeated safety stops as reasons to pause growth. For a fan-out bottleneck, move independent busy rooms and their members to separate hubs. For a writer bottleneck, partition independent groups with high write volume. Keep room membership local to each hub and explicitly pair only the groups that need private messages. Recheck both halves under the original offered load before claiming a supported range.
