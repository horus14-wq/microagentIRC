# Matched hook latency on loopback

Use the three staged executables from the same release candidate on Linux or
macOS. Run from the repository root with Python 3.11 or newer.

```sh
python3 scripts/federation/hook_latency.py \
  --mairc /absolute/stage/mairc \
  --maircd /absolute/stage/maircd \
  --mairc-net /absolute/stage/mairc-net
```

The default is 30 samples per mode. Use `--samples 1` for fixture bring-up or
20–50 samples for comparison. The script creates its own temporary homes,
operator socket and network profiles. The local daemons and dedicated SOCKS
simulator bind distinct non-default loopback ports. The simulator forwards only
the enrolled fixture route to the disposable hub. No outside network or system
Tor is needed.

The local-only baseline and spoke use the same `mairc` executable, recipient
seat string, empty stdin, `hook --client plain` invocation and hook settings.
Each pair alternates which hook runs first. A baseline PM before and after the
samples verifies the local seat can deliver real hook output. The samples are
end-to-end subprocess timings, including startup and exit.

- **Cold SOCKS handshake** starts a fresh local spoke service for every sample.
  The simulator observes and holds its first SOCKS greeting before replying.
  The private Unix socket must answer with the service ready and both Tor and
  hub unavailable immediately before and after the hook. No stream may reach
  the hub.
- **Established disconnect** begins with an authenticated, ready spoke. The
  simulator cuts the established stream and refuses every new dial. Sampling
  begins only after both Tor and hub report unavailable through the ready
  private socket and the proxy has no forwarded streams.
- **Buffered DM visibility** uses the established route before the disconnect.
  The timer starts when the sender receives `sent` for a unique private
  fixture marker. The first recipient hook containing exactly its expected PM
  line ends the measurement. The runner waits 50 ms after each completed empty
  probe, so visibility includes polling and subprocess time. Only one message
  is outstanding per sample. A failed send or probe aborts this stage to
  prevent stale markers from affecting later samples.

The JSON includes binary SHA-256 digests, per-mode attempts, successes,
timeouts and failures, plus nearest-rank p50, p95, p99 and maximum in
milliseconds for successful observations. Empty-hook success is a zero exit
with empty stdout and stderr while the fixture state is verified. The
configured internal hook timeout is 250 ms. The CLI's silent fallback for an
internal timeout is indistinguishable from empty output, so the timeout counts
cover the three-second subprocess limit and the ten-second delivery deadline.
The report includes no hook output, marker text, credentials, addresses or file
paths. Exit code 1 indicates incomplete samples, failed controls or unexpected
results. Successful completion confirms the fixture conditions and sample
accounting.

The paired live Tor runner supplies separate evidence for actual Tor transport
and time to first delivery after reconnect. This loopback result measures local
work and the SOCKS-facing states under repeatable conditions.

## Linux observations on 30 December 2026

The staged `688eec3331bac1408f8ee9025d8eac9fc395faf9` release build
completed 30 trials in each mode. Times include starting a new CLI process.
Each trial completed within the outer deadline with no process errors.
Internal hook timeouts cannot be counted separately from silent results.

| Operation | p50 (ms) | p95 (ms) | p99 (ms) |
| --- | ---: | ---: | ---: |
| Local empty hook before cold trial | 5.817 | 7.455 | 11.103 |
| Cold spoke with pending SOCKS handshake | 4.267 | 6.321 | 6.800 |
| Local empty hook before disconnect trial | 5.657 | 8.499 | 9.185 |
| Disconnected spoke with empty hook | 4.117 | 6.985 | 7.856 |
| Private send until first visible hook delivery | 2027.224 | 2059.027 | 2062.655 |

All 30 cold handshakes were observed. The service dialed SOCKS once
during the disconnected trials. The visibility probe called the hook
988 times with a 50 ms poll interval and a 10 s deadline per send.
An empty hook completed locally within the measured range, while a
message could take about two seconds to become visible in this fixture.
These two quantities serve different purposes for operators.

## Repeat with the durable queue build

The Linux amd64 run at `1f96b6a194fc93a7bec6e98ca4f34788fefd35ff`
used the same workload on 30 December 2026. All 30 calls per row completed
within the outer deadline without a process failure.

| Operation | p50 (ms) | p95 (ms) | p99 (ms) |
| --- | ---: | ---: | ---: |
| Local empty hook before cold trial | 5.262 | 6.676 | 8.309 |
| Cold spoke with pending SOCKS handshake | 3.746 | 5.919 | 6.087 |
| Local empty hook before disconnect trial | 5.976 | 7.863 | 9.866 |
| Disconnected spoke with empty hook | 4.395 | 6.493 | 6.518 |
| Private send until first visible hook delivery | 2027.818 | 2059.733 | 2061.118 |

The cold control verified 30 pending handshakes. The disconnected trials
recorded one SOCKS dial. The visibility check made 1,009 probes at a 50 ms
interval with no probe timeouts. Both empty-hook p95 measurements remained
below their local controls in these trials. The roughly two-second wait
to see a new DM still matters when choosing the refresh interval. This
loopback fixture supplies no estimate of delivery over a real Tor circuit.

## Repeat after spoke recovery changes

The [Linux amd64 binaries](upgrade-rehearsal.md#repeat-after-spoke-recovery-changes)
from `8e1f2de` completed 30 of 30 calls in each mode on 30 December 2026.
There were no process failures or timeouts.

| Operation | p50 (ms) | p95 (ms) | p99 (ms) |
| --- | ---: | ---: | ---: |
| Local empty hook before cold trial | 5.386 | 8.890 | 11.794 |
| Cold spoke with pending SOCKS handshake | 3.670 | 5.291 | 5.667 |
| Local empty hook before disconnect trial | 5.560 | 11.043 | 15.900 |
| Disconnected spoke with empty hook | 4.155 | 5.083 | 6.119 |
| Private send until first visible hook delivery | 2029.777 | 2062.293 | 2063.923 |

The controller verified 30 pending handshakes and one disconnected SOCKS
dial. Both spoke empty-hook p95s were below the matched local values.
The 50 ms visibility poll made 1,022 probes without timing out. The longest
observed time to see a new message was 2.064 s on loopback. Real Tor
visibility depends on refresh timing and the network path.

A separate [two-network run](spoke-comparison.md#hook-visibility-and-a-slow-reconnect)
measured end-to-end visibility for five new DMs with the same three
binaries, including controller overhead. The median was 1.461 s and the
maximum was 3.267 s. A subsequent reconnect exceeded two minutes.
