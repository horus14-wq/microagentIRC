# Synthetic federation sizing

All simulated outcomes on this page are **model results**. The examples, run and sweep commands use synthetic inputs. The optional calibration command consumes only a sanitized timing summary. All four commands run offline. They establish reproducible workloads for staging. The model cannot establish production limits, memory use, service availability or a cutover decision.

## Reproduce from the repository root

Use standard-library Python 3. Run each command independently. The CLI emits one compact JSON object per line with `"model":true`.

```sh
python3 -B -m unittest scripts.federation.test_sizing
python3 -B -m scripts.federation.sizing examples
python3 -B -m scripts.federation.sizing examples --memberships 2 --skew 5
python3 -B -m scripts.federation.sizing run
python3 -B -m scripts.federation.sizing run --duration 120 --outage 120 --rate 5 --stop 120
python3 -B -m scripts.federation.sizing sweep
```

To work in an isolated irippybox session, choose a fresh session name. The following example reruns the synthetic grid in memory.

```sh
irippybox --session "mairc-sizing-$(python3 -c 'import uuid; print(uuid.uuid4().hex)')" exec 'import sys
sys.dont_write_bytecode=True
from scripts.federation import sizing as model
scenarios=[model.simulate(w) for _,w in model.sweep(model.Workload())]
print(len(scenarios),sum(sum(p["states"].values())==p["offered"] for s in scenarios for p in s["peers"]))'
```

The seed-42 sweep gives 36 scenarios and 108 conserved peer records.

## Independent scale examples

* **Outage model.** At 5 distinct DMs/s for 120 seconds, 600 arrive. A 512-entry queue accepts 512 and refuses 88. This arithmetic example disables expiry, draining and every other admission limit. The CLI's 120-second run independently checks the same result for each stalled peer at the instant before recovery.
* **Fleet model.** A million agents at 100 per hub and 10 per machine imply 10,000 hubs and 100,000 machines. One originating send per 300 seconds per agent gives about 3,333 sends/s. A 10% cross-hub share gives about 333 cross-hub origins/s, or 0.033 per hub/s with uniform load. One local hook per agent per ten seconds yields 100,000 local checks/s. A mean degree of ten gives 50,000 undirected pairings. A full mesh has 49,995,000.
* **Room hotspot model.** One post per second delivered to 1,000 members generates 1,000 recipient deliveries/s on the owning hub. This is separate from the fleet-wide averages.

### Reconnect model

For each window independently initialize Python's Mersenne Twister with `random.Random(42)`. Iterate machine indices in ascending order, then membership offsets in ascending order. Draw `rng.randrange(window)` once for each machine and membership, assigning the attempt to that zero-based one-second slot. Restart the RNG at every window, including the single-slot case. Continuing the same RNG across windows changes the sequence.

| Uniform reconnect window (s) | Fleet peak attempts/s | Busiest hub attempts/s |
|---:|---:|---:|
| 1 | 100,000 | 10 |
| 60 | 1,754 | 4 |
| 300 | 374 | 3 |

By default each machine belongs to one hub, assigned round robin. `--skew 5` gives hub zero five primary slots per rotation and every other hub one. Additional memberships go to successive hubs modulo the fleet size, with separate reconnect draws. The shape options change reconnect demand only. They leave the number of agents and originating sends unchanged.

## Queue model and one-control sweeps

The default run models two busy peers sending **stress traffic** of 3 DMs/s each and a quiet peer sending once every ten seconds. The allowed 1–5 DMs/s per busy peer deliberately exceeds the even-load fleet example. Each peer has its own queue and an independent destination. The first two peers share an outage starting at zero and ending at second 360. `--correlated 1` stalls only the first. `--correlated 0` leaves all peers healthy. Sends run for 420 seconds. By default observation continues through the last possible expiry. `--stop` takes an earlier snapshot or extends observation.

Each one-second tick expires outstanding entries first, processes simulated arrivals, admits new sends, dispatches ready work and finally runs a local hook if due. The eight originating agents per busy queue take turns. New sends first check entry capacity, then payload bytes, then per-agent entries. A zero byte or agent cap disables that check. Payloads are 512 bytes by default. Send delay is uniformly drawn from zero through the configured delay, inclusive. Each send keeps its creation deadline across retries.

Dispatch takes up to 12 ready attempts per peer/s in due-time then ID order. Each dispatched attempt counts once toward shared Tor demand. Attempts started during the outage fail after the configured deadline. Healthy attempts take four seconds cold and one second warm by default. The first successful arrival warms that route. Delay beyond the ten-second deadline fails without delivery. The calibration exercise below substitutes staged timing proxies for these defaults. Busiest-hub ingress counts arrived attempts before admission, including retries. The token bucket starts full at 24, refills by eight per second and spends one token per new acceptance. A replay of a committed ID uses the prior decision.

The model drops 10% of acknowledgments. A throttle, simulated timeout or lost acknowledgment schedules a uniformly jittered retry between one second and the smaller of the exponential delay and the 30-second cap. A retry scheduled at or beyond expiry never starts. For peer index `i`, independent Python random streams seeded with `seed + 3*i`, that value plus one, and that value plus two supply retry delay, acknowledgment loss and initial send delay respectively.

The state identity is **offered = queued + refused + acknowledged + expired + unconfirmed**. A lost acknowledgment can leave a committed message unconfirmed through expiry. This model knows the exact simulated commit point. It does not model every source of uncertainty in a real network. Deliveries count first commits only. Local checks run separately every ten seconds and draw up to five rendered lines and 8,192 bytes from each destination's buffer. Each modeled line adds 32 bytes of attribution and a byte between lines. No hook initiates network work.

The sweep crosses three slot counts with two lifetimes. Other rows each change one baseline input, covering byte and agent caps, ingress rate and burst, deadlines, jitter, hook lines and bytes, shared outages, stress rates, ACK loss, send delay, warm and cold delay, and drain capacity. Each row includes all controls. Percentiles use nearest rank. Empty samples have null quantiles. Depth is sampled after admission. Latency ends at first commit. Retries count attempts after the first for settled sends. Drain time ends when the final admitted pre-recovery send settles, including expiry. An unfinished backlog gives a null drain time.

### Seed-42 model results for the first busy peer

Each row offered 1,260 distinct DMs. All queues settled by the observation horizon. The quiet peer acknowledged all 42 sends at the baseline setting.

| Slots | TTL (s) | Acknowledged | Refused | Expired | Unconfirmed | Peak depth | Drain (s) | Fleet Tor peak/s | Busiest hub ingress/s |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 128 | 300 | 296 | 836 | 128 | 0 | 128 | 58 | 25 | 22 |
| 128 | 900 | 296 | 964 | 0 | 0 | 128 | 54 | 25 | 19 |
| 512 | 300 | 594 | 388 | 265 | 13 | 512 | 77 | 25 | 24 |
| 512 | 900 | 680 | 580 | 0 | 0 | 512 | 133 | 25 | 24 |
| 1,024 | 300 | 934 | 0 | 306 | 20 | 900 | 119 | 25 | 24 |
| 1,024 | 900 | 1,192 | 68 | 0 | 0 | 1,024 | 168 | 25 | 24 |

In the 512-slot model, extending the lifetime preserves earlier entries and leaves fewer slots for later arrivals. The resulting 86 additional acknowledgments coincide with 192 additional refusals. A staged test should measure cost and fairness before selecting either limit. The separate hook, queue, and reconnect workloads cannot predict a production Tor circuit count or the latency of a real SQLite writer.

## Offline sensitivity to observed timings

Use one input per direction, trial and transport. These examples reuse published Linux observations from the 30 December 2026 staged `688eec3` build. They do not run a binary, contact a service or generate fresh measurements. No example qualifies a deployment or compares Tor with HTTPS.

```sh
for name in paired-forward paired-reverse spoke-1100 spoke-2200 loopback-100
do
  python3 -B -m scripts.federation.sizing calibrate < "docs/federation/calibration/$name.json"
done
python3 -B -m scripts.federation.sizing calibrate --deadline 20 \
  < docs/federation/calibration/paired-forward.json
```

The command emits the unchanged baseline, one simulation per available delay, then the combined case. Compare `axis`, `inputs`, `peers[0].states`, `peers[0].drain_s`, the quiet peer in `peers[2]` and the attempt distributions. Every record has `model: true` and `simulation: true`. Only `timing_proxies` carries observed inputs. The workload, seed, deadlines, rates, retries, ACK loss and capacities stay fixed across each comparison.

### What the inputs measured

* [Paired DM acceptance](paired-hubs.md#repeated-two-network-dms-30-december-2026) uses sender call to first observed acceptance, including queueing and polling. [Forward](calibration/paired-forward.json) and [reverse](calibration/paired-reverse.json) keep the two directions separate. Each uses one first send and nine subsequent successes. Connections could reopen. These are proxies for cold and warm delays. Neither direction measured a reconnect, so `reconnect_observed` is false and there is no reconnect case.
* [Tor spoke diagnostics](spoke-comparison.md#preliminary-linux-tor-observations-30-december-2026) give one initial connection, five established reads without new private delivery and one Tor restart to first delivery per trial. The [first](calibration/spoke-1100.json) and [second](calibration/spoke-2200.json) trials used 1,100 and 2,200 ms of buffered-delivery pacing. Both failed later at HTTPS initialization. The attempted hub-fetch classification also failed. Neither failed operation is a timing input here. These are provisional Tor observations from selected operations only.
* [Loopback](calibration/loopback-100.json) uses the separate [100-agent controlled workload](capacity-results.md) with eight successful cold starts, 240 established reads and eight deliveries after route restoration. This included hook polling and used a loopback SOCKS stand-in. Keep these observations separate from Tor.

For each operation take nearest-rank p95 in milliseconds, rounded up to whole seconds for simulation. With one observation this selects the single value. For five, eight or nine it selects the maximum. Those small samples cannot establish a population tail. Setup, established reads and observed DM acceptance cover different work. Substituting each scalar for a queue delay is a sensitivity experiment.

For a peer with a positive outage, the reconnect case replaces cold setup with a single earliest possible arrival at `outage + reconnect_first_s`. An attempt still needs at least the warm exchange delay after dispatch. Attempts made during the outage fail, and the usual attempt deadline, jitter, expiry and admission rules still apply. Late retries pay only the remaining wait. Peers without an outage keep the ordinary cold-start rule. This avoids charging both an initial connection and recovery for a single restart. A first delivery time does not measure the fleet distribution of reconnect attempts. The uniform reconnect examples above are unchanged.

### Seed-42 simulations

The following rows use the first busy peer, 1,260 offers and 388 refusals each. All simulated queues settled. The delay columns are model inputs in seconds. A dash leaves the usual cold setup in effect after an outage.

| Input and axis | Deadline | Cold | Warm | Reconnect | Acknowledged | Expired | Unconfirmed | Drain (s) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 10 | 4 | 1 | — | 594 | 265 | 13 | 77 |
| Paired forward, warm only | 10 | 4 | 4 | — | 587 | 277 | 8 | 92 |
| Paired forward, combined | 10 | 13 | 4 | — | 0 | 872 | 0 | 299 |
| Paired reverse, combined | 10 | 12 | 6 | — | 0 | 872 | 0 | 299 |
| Baseline | 20 | 4 | 1 | — | 592 | 271 | 9 | 91 |
| Paired forward, combined | 20 | 13 | 4 | — | 581 | 280 | 11 | 100 |
| Tor spoke first, reconnect only | 10 | 4 | 1 | 77 | 397 | 470 | 5 | 138 |
| Tor spoke first, combined | 10 | 109 | 2 | 77 | 396 | 473 | 3 | 126 |
| Tor spoke second, combined | 10 | 8 | 2 | 43 | 490 | 374 | 8 | 102 |
| Loopback, combined | 10 | 1 | 1 | 2 | 599 | 266 | 7 | 76 |

Both directions delivered all messages in the `688eec3` calibration run. The [partial repeat with durable writes](paired-hubs.md#partial-repeat-with-durable-writes) includes a timeout and is excluded from these original inputs. The model repeatedly applies a constant cold delay until a success warms the route. If that delay exceeds the attempt deadline every attempt times out. The 20-second case shows sensitivity to this assumption. The same effect leaves the quiet peer with zero acknowledgments under the first combined spoke case and 42 under the second. Recovery bounds apply only to the two stalled peers. These simulated failures do not establish a new deadline.

### Repeat with the durable build

For `1f96b6a194fc93a7bec6e98ca4f34788fefd35ff` the
[matched spoke trial](spoke-comparison.md#verified-buffered-and-hub-reads)
measured a 6,130.782 ms initial connection, a 1,567.268 ms p95 for six
empty reads and an 11,781.705 ms restart to delivery. The
[10,000-agent loopback phase](capacity-results.md#durable-queue-and-concurrent-writes)
measured eight cold setups, 240 established reads and eight reconnects.
Its rounded inputs were the same as at both smaller sizes. This illustrates
how one-second model resolution can hide smaller differences.

Replay the [Tor](calibration/spoke-2800-6.json) and
[loopback](calibration/durable-10000.json) inputs separately.

```sh
for name in spoke-2800-6 durable-10000
do
  python3 -B -m scripts.federation.sizing calibrate < "docs/federation/calibration/$name.json"
done
```

The same seed-42 model, first busy peer, 1,260 offers and 388 refusals
give these combined cases. All times are in seconds.

| Input | Deadline | Cold | Warm | Reconnect | Acknowledged | Expired | Unconfirmed | Drain |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Matched spoke trial | 10 | 7 | 2 | 12 | 584 | 282 | 6 | 102 |
| Loopback with writer burst | 10 | 1 | 1 | 2 | 599 | 266 | 7 | 76 |

These results model sensitivity to timing assumptions. One Tor restart
cannot estimate a typical recovery time, and the loopback workload used
only eight reconnecting spokes. Keep the measured and modeled counts separate.

### Thirty-call pilot and separate DM timings

The [30-call pilot](spoke-comparison.md#thirty-call-linux-pilot) has three
reconnects. Use its [spoke input](calibration/spoke-2800-30.json) separately
from the six-call pilot. Initial readiness starts after Tor bootstrap. The
[paired trial](paired-hubs.md#separate-queue-and-acceptance-trial) used the
split controller and four messages in each direction. The [forward](calibration/paired-split-forward.json)
and [reverse](calibration/paired-split-reverse.json) inputs use the first
acceptance and p95 of three later observations, with polling overhead. The
earlier timeout remains in the [observations](results/linux-network-1f96b6a.json).
An incomplete trial cannot seed a success-only delay distribution.

```sh
for name in spoke-2800-30 paired-split-forward paired-split-reverse
do
  python3 -B -m scripts.federation.sizing calibrate < "docs/federation/calibration/$name.json"
done
```

These are combined seed-42 simulations. The first busy peer received
1,260 offers, refused 388 and finished with an empty queue in each model.
The model still uses a ten-second attempt deadline.

| Timing input | Cold (s) | Warm (s) | Reconnect (s) | Acknowledged | Expired | Unconfirmed | Drain (s) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Spoke, 30 calls | 5 | 2 | 46 | 481 | 382 | 9 | 109 |
| Paired, forward | 12 | 4 | — | 0 | 872 | 0 | 299 |
| Paired, reverse | 7 | 4 | — | 587 | 278 | 7 | 87 |

The longer observed reconnect shifted the spoke model from 584 to 481
acknowledgments. The forward model never warms because its assumed
12-second cold delay exceeds the deadline. Running the forward input
with `calibrate --deadline 20` gives 574 acknowledgments. All four real
forward messages were delivered. A single simulated attempt deadline
cannot represent the separate connection, negotiation and reply budgets
in the implementation. Keep the deployment limits provisional.

### Supplying later observations

Use one complete UTF-8 JSON object on standard input, at most 4,096 bytes. Copy the shape of a linked example. The only permitted top-level fields are `profile` and the operations for that profile.

| Profile | Cold proxy | Warm proxy | Recovery proxy |
| --- | --- | --- | --- |
| `tor_paired` | `first_acceptance` | `subsequent_acceptance` | Omit |
| `tor_spoke` | `initial_ready` | `empty_read` | `reconnect_delivery` |
| `loopback_spoke` | `initial_ready` | `established_read` | `reconnect_delivery` |

Each operation requires integer counts `planned`, `attempts`, `ok`, `failed`, `timeout`, `refusal`, `missing`, `unclassified` and a numeric `p95_ms` from 0.000001 to 3,600,000 inclusive. The first three counts must match in the range 1–1,000,000 and all other counts must be zero. Keep the original plan as denominator. Retain any unsuccessful run separately and never drop attempts to make the input pass. Missing operations, extra or duplicate fields, invalid values and incomplete counts stop the command before it emits results.

Prepare the summary from verified operation counts and monotonic durations only. Keep source reports, platform, build, conditions, approvals and failed phases separately for review. Do not feed the command raw logs, identifiers, addresses, message contents or credentials. It validates the shape and outcome counts. It cannot authenticate provenance or recompute a percentile from an aggregate.
