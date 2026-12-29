# Synthetic federation sizing

Every number on this page is a **model result**. These exercises use no traffic, logs, credentials, binaries, SQLite databases or Tor observations. They establish reproducible workloads for staging. The model cannot establish production limits, memory use, service availability or a cutover decision.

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

Dispatch takes up to 12 ready attempts per peer/s in due-time then ID order. Each dispatched attempt counts once toward shared Tor demand. Attempts started during the outage fail after the configured deadline. Healthy attempts take four seconds cold and one second warm by default. The first successful arrival warms that route. Delay beyond the ten-second deadline fails without delivery. These delays are explicit inputs for future substitution with staged observations. Busiest-hub ingress counts arrived attempts before admission, including retries. The token bucket starts full at 24, refills by eight per second and spends one token per new acceptance. A replay of a committed ID uses the prior decision.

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
