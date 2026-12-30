# Staged spoke comparison

Use this procedure to collect matched measurements ahead of the [per-group decision](cutover.md). It compares a joined machine over its system Tor client with the existing HTTPS client on the same two authorized hosts and the same disposable hub. The HTTPS path is TLS over an SSH reverse forward between loopback listeners. It includes the SSH transport and must not be presented as direct HTTPS, Tailscale HTTPS, or as a standalone SSH baseline. It does not modify host trust stores or production homes, and it opens no non-loopback application listeners.

Use the owner-approved staged hosts, Tor distributions and release candidate. Place identical `mairc`, `maircd`, `mairc-net`, and `app/usr/bin/tor` files in both private staging directories, along with `tor_stage.py`, `proof_endpoint.py`, `application_endpoint.py`, `paired_proof.py`, and `spoke_endpoint.py`. Run `paired_spoke.py` on the hub host with those helper modules alongside it. Both Python environments need the `cryptography` package used by the existing Tor proof and the hub host needs `openssl`. The endpoint parent directories must satisfy the private-directory and socket-path checks in `tor_stage.py`, and each `session` child must not already exist. The SSH identity must be explicitly authorized for the remote host. The HTTPS forward uses `ssh -F /dev/null` with strict existing host-key verification, so the host argument must work without user SSH aliases. Choose an otherwise unused high port on remote loopback. The script removes session profiles and stops its own child processes during normal teardown.

For example, with owner-supplied absolute staging directories, SSH host, identity and port, first omit `--online` to check binary hashes and public approval facts without enabling Tor networking. Add `--online` only for the authorized session:

```sh
python3 paired_spoke.py --local-dir /absolute/hub-stage \
  --remote-dir /absolute/spoke-stage --ssh-host user@example \
  --identity /absolute/key --https-port 45123 --samples 5
```

The application phase generates an enrollment request on the spoke, verifies its peer and Tor authorization public key against the protected exchange, and installs the hub approval via the normal stdin command. Tor's authorization file is derived from that joined profile's actual private key. Each side uses its own staged Tor process. Before the application backend is started, an independent unapproved Tor client must receive the missing-authorization reply and the loopback backend guard must see no accepted connection. This is an actual Tor authorization control, not a SOCKS-stand-in result. The controller exchanges approvals, TLS trust material and the disposable client credential only over its protected local or strictly verified SSH control channels. The temporary TLS certificate is trusted only by the comparison client process via `SSL_CERT_FILE`.

For a short online visibility check, add `--visibility-samples 3` to the
approved online command. The default is zero, and the maximum is five.
After the connected Tor workload the controller sends one numbered private
message at a time. The spoke polls its local plain hook every 100 ms until
the hook returns exactly that message from the intended sender. The
`hook_visibility` row times the entire observation from the controller's
send request through validation, including control-channel round trips,
polling and process startup. It stays separate from the warm tool-call
comparison. The hook has 15 s per message. A failed check stops the trial
to avoid mixing a late message into the next sample. Inspect the planned,
attempted and missing counts before interpreting any percentile.

The local reference runs on the same machine as the spoke. A separate
staged daemon binds a private loopback port in its own temporary home.
The controller registers a local session before timing empty hooks and
reaps both reference processes before starting the spoke. The local,
enrolled and HTTPS homes do not share configuration or credentials.

After offline approval, online runs reserve the requested number of slots
for each workload. In each `sample`, `planned` and `count` include every
requested slot. `attempted` counts slots entered, including a failed
preparation. An unstarted or unrecorded slot counts as `missing`. A failed
preparation has its own result and leaves the associated read missing.
The per-workload `complete` flag indicates whether its loop finished.
A finished workload may contain failures. The final `measurement_collection`
event covers the entire collection, including the count requested for
reconnects. Check it and the separate final cleanup event before using any
row. A report cut short by process termination cannot qualify.

The `reconnect_diagnostic` event reports the attempt number and three
controller timings in ms. `tor_start_ms` measures the dedicated Tor restart
through bootstrap. `spoke_ready_ms` then measures the wait for an
authenticated hub connection. `send_read_ms` measures sending a fresh
message and reading it on the spoke. The times include the corresponding
controller exchanges. Check `failed_phase` for a failed attempt. An unstarted
phase has a null duration. Losing Tor or checking the disconnected hook
during preparation does not add time to the recovery interval. Keep the
original `reconnect_to_first_delivery` summary for the outcome and total
duration, including failed and missing attempts.

The provisional comparison uses only matching warm send, empty read and
roster workloads. An HTTPS delivery lacks the spoke's cache diagnostics,
so both delivery workloads report `unmatched_baseline`. Compare hooks with
the same-host local hook. Earlier results below predate these completeness
and matching checks.

The report contains attempted and successful counts, p50, p95 and p99 for successful calls, errors, timeouts, missing deliveries and unclassified reads. Every unsuccessful or unclassified attempt stays in the error-rate denominator. Calls use equal-sized synthetic payloads, one hub and one recipient per path, and the controller drains the hub inbox after each send. It samples the first send after initialization separately from warm calls, also records initial spoke connection time, an empty hook before the service starts, disconnected-Tor hooks, local hooks, and up to three restart-to-first-delivery attempts. Initialization has already established the circuit, so this first send is not a cold-circuit send. The service-not-started hook is a fail-closed cold-start observation, not a measurement with a running service on a fresh circuit. For each sample class, `controller_overhead` reports the control-channel round trip less the endpoint's locally timed operation. It includes controller and SSH framing plus diagnostic reads, and is not a measurement of Tor network overhead by itself.

For each read workload a hub sends a distinct synthetic DM and the spoke makes one normal `irc_read`. For `read_buffered` the controller waits for the send and the configured pacing interval before starting the read. For `read_hub` a successful display report can wake a background refresh that holds the seat through acknowledgment and prefetch. Both transports first call `irc_who` on the same seat to let this work finish. The controller reports those calls in `read_preparation`, outside the timed read and roster samples. A failed prerequisite stops the run and records the missing read. After this step the controllers start the send and read concurrently. The read can still race ahead of the send or find data already buffered. Both paths use the same scheduling policy. Each `read_workload` entry records the chosen schedule and interval. The isolated `mairc-net spoke` child alone receives `MAIRC_STAGE_READ_METRICS=1`. A same-user local diagnostic returns a sequence and whether that read delivered a prefetch-buffered DM or requested a delivery refresh. The controller accepts a Tor classification only when the sequence advanced exactly once and the expected DM appeared. A read that satisfies both flags is `mixed`, not attributed to either exclusive latency cohort. Missing, mixed, wrong-class and unavailable-diagnostic attempts remain in the attempted count; a missing DM is drained before the next attempt, or the run stops. Every read still makes an MCP request to the issuing hub for room state, including a buffered-delivery read. `--buffer-pace-ms` applies the same bounded workload pacing on both paths to create opportunities for prefetch; pacing is not evidence that buffering occurred. HTTPS reference reads are labeled `reference` because the legacy client has no equivalent diagnostic. Do not treat them as independently observed cache classifications.

This topology has one hub, so its ordinary sends have no federated outbox ID or remote-hub acceptance state. Use the separately staged two-hub D14 proof for queue commit and acceptance timings. This procedure also does not establish supervisor restart, pending-inbox race, or production rollout criteria by itself.

The default is five samples per operation and ordinary runs are capped at 30. An explicitly approved online staging study may add `--extended-staging --samples 1000 --max-seconds 7200`; no run may exceed 1,000 requested samples per operation. `--buffer-pace-ms` is limited to 5,000 and `--reconnect-samples` to three. These caps are safety limits, not a recommendation to load public Tor; an extended run needs separate workload authorization. The wall budget is checked between operations, so an already-started operation can run until its own bounded deadline before cleanup. Partial phase counts are printed when the budget stops a run. Normal endpoint teardown is confirmed; forced controller or SSH termination is reported as cleanup unconfirmed, and the remote process must not be assumed reaped.

Percentiles from the default short run are descriptive only. The comparator requires at least 1,000 successful observations in each cohort before applying provisional warm differences of HTTPS p95 plus 250 ms, p99 plus 750 ms, and 0.1 percentage points extra error or timeout rate. An extended run can still be insufficient because failures, missing deliveries and mixed or unclassified reads do not become successes. Record the executable digests, sample counts, host platform and network cohort, date, failures, observed bounds and unknowns alongside any evidence. The printed platform fields do not identify the hosts or record network conditions automatically.

The observations below apply only to the staged Linux hosts. Untested platforms, actual Tor supervisor behavior, a distinct direct HTTPS baseline, unavailable read diagnostics, mixed classifications and any failed stage remain unresolved. The limits are provisional and are not measured production guarantees.

## Cold connection diagnostic, 30 December 2026

Two preliminary trials on the Linux VPS and Linux worker reached the staged
hub over a private HTTPS reverse forward, but the Rust `688eec3` stdio client
could not initialize. The same client, certificate procedure and proxy
initialized locally. The first remote trial also exposed a missing key-usage
extension on the temporary CA. The fixture now validates both the CA and
the loopback certificate without changing the client's trust policy.

A separate run over that forward timed six fresh connections to `/healthz`.
One 500 ms socket timeout failed after 504.2 ms. With a two-second socket
timeout the five successes took 765.0–785.9 ms overall, including
507.5–527.8 ms to connect and negotiate TLS. These are Python diagnostic
timings, outside the operation samples. The original Rust request deadline
of 500 ms could expire before the first HTTP byte.

Configured HTTPS health probes now have a two-second deadline. An unreachable
hub can use two such probes at startup and one more while handling a request.
Local HTTP still uses 500 ms. Neither warm MCP calls nor hook deadlines changed.
Record results on either side of this change separately.

## Preliminary Linux Tor observations, 30 December 2026

The Linux VPS and worker ran staged release binaries at
`688eec3331bac1408f8ee9025d8eac9fc395faf9` with Tor 0.4.9.11.
These two diagnostic runs ended before warm HTTPS measurements. Each
attempt to initialize the HTTPS client failed. Their Tor observations
can guide the next experiment but cannot establish a latency difference.

Each cell shows p50 / p95 / p99 in milliseconds for five successful calls
unless marked unknown. With five samples the two tail values are the same
maximum. The first trial allowed 1,100 ms for the buffered delivery and
the second allowed 2,200 ms. Both used the original sequential read schedule.

| Operation | First trial | Second trial |
| --- | ---: | ---: |
| Hook before service start | 7.095 / 17.556 / 17.556 | 19.436 / 28.888 / 28.888 |
| `irc_send` | 681.079 / 930.540 / 930.540 | 583.606 / 1028.174 / 1028.174 |
| `irc_read` without a new private delivery | 855.960 / 1669.464 / 1669.464 | 1192.587 / 1287.061 / 1287.061 |
| `irc_who` | 391.443 / 802.430 / 802.430 | 482.591 / 876.609 / 876.609 |
| `irc_read` with a buffered DM | 391.546 / 770.948 / 770.948 | 460.371 / 713.647 / 713.647 |
| `irc_read` fetching a new DM from the hub | Unknown | Unknown |
| Connected empty hook | 5.420 / 8.159 / 8.159 | 7.484 / 11.648 / 11.648 |
| Disconnected empty hook | 9.913 / 15.140 / 15.140 | 7.326 / 13.750 / 13.750 |

There were no reported tool timeouts or errors on the Tor leg. All ten
attempts to observe a hub fetch instead found a prefetched message.
Those attempts count as unclassified for the requested workload. The later trials below used concurrent send and read calls. Keep the measurements from each schedule separate.

| Single observation | First trial | Second trial |
| --- | ---: | ---: |
| Start spoke to initial connection | 108.755 s | 7.925 s |
| Restart Tor to first delivered message | 76.740 s | 42.508 s |

For further staging, flag reconnects longer than **120 seconds** for
investigation. This gives the slower observed reconnect just over 43 s
of headroom and stays inside the default 300 s DM lifetime. Measure initial
connection separately. Two observations cannot estimate a recovery p95
or establish an approved operating limit. These trials do not supply a
matched HTTPS baseline, local hook baseline on the same host, sustained
recovery data or a qualified runner cohort. Keep each old path available.

## Matched Linux pilot, 30 December 2026

At `1f96b6a194fc93a7bec6e98ca4f34788fefd35ff` the Linux amd64 VPS and
worker completed both paths with Tor 0.4.9.11 and the two-second HTTPS
health deadline. A fresh client without authorization received SOCKS
`0xf4` with zero application accepts. The authenticated spoke initially
connected in 9.410 s. After restarting Tor the first delivered message
took 10.549 s. The first send after setup took 1995.110 ms via Tor and
274.442 ms via HTTPS over the SSH forward.

This pilot used 2,600 ms of pacing for buffered delivery and concurrent
send and read **without** a preparatory roster call for the hub fetch.
Five attempts per cell had zero timeouts, errors and missing messages.
The table gives p50 / p95 / p99 in milliseconds. The two tails equal the
maximum. All five requested Tor fetches saw buffered messages instead.
Those attempts remain unclassified, so the row has no Tor percentiles.

| Operation | Tor | HTTPS via SSH |
| --- | ---: | ---: |
| Send | 816.553 / 1037.132 / 1037.132 | 276.977 / 278.621 / 278.621 |
| Read without a new private delivery | 1649.439 / 2207.215 / 2207.215 | 278.239 / 280.129 / 280.129 |
| Roster | 802.955 / 1634.091 / 1634.091 | 275.529 / 280.822 / 280.822 |
| Buffered read workload | 1029.790 / 1408.712 / 1408.712 | 278.228 / 311.303 / 311.303 |
| Hub fetch workload | Unknown, 0/5 classified | 279.223 / 287.859 / 287.859 |
| Empty hook | 7.584 / 9.026 / 9.026 | 831.337 / 848.285 / 848.285 |

Five local empty hooks on the spoke host measured 16.282 / 93.650 /
93.650 ms. The corresponding observations before service start were
8.316 / 21.134 / 21.134 ms and after disconnect were 7.241 / 7.756 /
7.756 ms. The controls ran in different phases. This small sample does
not establish a difference in hook startup cost. The observed warm tool
tails already warrant investigation, but the sample floor also prevents
a formal pass or miss. Retain the old route.

## Verified buffered and hub reads

The same Linux amd64 hosts and binaries repeated the comparison with
the roster preparation in `205e6a9`. Use `--samples 6 --buffer-pace-ms 2800
--max-seconds 1020 --reconnect-samples 1 --online` with the authorized
staging arguments above. The first six Tor deliveries were all classified
as prefetched. All six subsequent deliveries requested a hub refresh.
Each path had six successes per row with zero timeouts, errors, missing
messages or unclassified calls. Values are p50 / p95 / p99 in milliseconds.
The two tails are the maximum in each cell.

| Operation | Tor | HTTPS via SSH |
| --- | ---: | ---: |
| Send | 369.673 / 1128.979 / 1128.979 | 302.635 / 657.616 / 657.616 |
| Read without a new private delivery | 860.388 / 1567.268 / 1567.268 | 289.903 / 336.356 / 336.356 |
| Roster | 467.157 / 855.309 / 855.309 | 313.679 / 378.049 / 378.049 |
| Buffered read workload | 440.262 / 1464.197 / 1464.197 | 277.113 / 281.117 / 281.117 |
| Hub fetch workload | 863.522 / 1326.538 / 1326.538 | 279.554 / 286.747 / 286.747 |
| Empty hook | 20.560 / 44.000 / 44.000 | 829.644 / 848.893 / 848.893 |
| Preparation only, roster before hub fetch | 1233.555 / 1697.444 / 1697.444 | 277.018 / 298.851 / 298.851 |

On the spoke host, six local hooks took 9.089 / 12.039 / 12.039 ms.
Before the service started, six hooks took 8.725 / 98.884 / 98.884 ms.
The six disconnected hooks measured 25.992 / 351.906 / 351.906 ms.
Preserve that slow observation. The external timer includes process
scheduling, and a silent hook cannot distinguish an internal timeout.

The initial Tor connection took 6.131 s and the restart to a delivered
message took 11.782 s. First sends after setup took 1260.715 ms via Tor
and 282.065 ms via HTTPS. These single observations and six-call samples
are diagnostic. No operation has reached the qualification sample count.

## Thirty-call Linux pilot

On 30 December 2026 the same disposable Linux amd64 hosts ran Tor 0.4.9.11
and the three release binaries from `1f96b6a`. The controller was at
`205e6a9`. Use the staging arguments above with `--online --samples 30
--buffer-pace-ms 2800 --reconnect-samples 3 --max-seconds 2400`.
The [aggregate events](results/linux-network-1f96b6a.json) preserve the
original counters, separate controller timings and the earlier comparator's
insufficient-sample decisions. Both endpoints shut down and neither retained
a session or running staged executable.

Each row has 30 successes from 30 scheduled calls per path. Errors, timeouts,
missing messages and unclassified Tor reads were all zero. Values are
p50 / p95 / p99 in ms. The p95 is the second slowest call and the p99 is
the maximum. Deltas are Tor minus HTTPS for the three matching warm operations.

| Operation | Tor | HTTPS via SSH | p95 / p99 delta (ms) |
| --- | ---: | ---: | ---: |
| Send | 372.680 / 683.781 / 839.289 | 255.070 / 260.376 / 260.822 | +423.405 / +578.467 |
| Read without new mail | 772.752 / 1526.827 / 1559.028 | 255.825 / 279.936 / 291.861 | +1246.891 / +1267.167 |
| Roster | 375.944 / 943.551 / 1021.614 | 255.728 / 267.331 / 290.360 | +676.220 / +731.254 |
| Buffered workload | 680.620 / 1156.227 / 1488.500 | 256.961 / 390.033 / 481.212 | Unmatched |
| Hub fetch workload | 802.157 / 1585.516 / 1614.257 | 283.195 / 480.367 / 494.841 | Unmatched |
| Empty hook | 7.583 / 12.748 / 17.171 | 802.185 / 1116.136 / 1119.375 | Unmatched |

All 30 paced Tor reads delivered prefetched mail. All 30 concurrent Tor reads
fetched it from the hub. Each HTTPS workload had 30 reference reads without
a cache diagnostic. The separate roster calls that prepared concurrent reads
also succeeded 30/30 on each path. They took 1092.017 / 1475.022 / 1529.126 ms
on Tor and 279.514 / 481.212 / 608.907 ms on HTTPS.

On the same spoke, 30 local hooks took 13.562 / 73.391 / 172.299 ms.
Before service startup, 30 took 7.588 / 18.030 / 18.580 ms. With Tor
disconnected, 30 took 6.492 / 10.882 / 12.472 ms. All returned without output
or a reported error. The local tail was more variable than in the six-call run.

Tor bootstrap took 130.492 s. Once it was available the initial spoke
connection took 4.516 s. The first sends after setup took 492.544 ms on
Tor and 270.007 ms on HTTPS. The three reconnects all delivered a message.
Their median was 12.676 s and both tail observations were 45.282 s.
These reconnects stayed below the 120 s diagnostic threshold. A cold
bootstrap needs its own budget.

Every matching warm p95 delta exceeded the provisional 250 ms. The empty
read p99 delta also exceeded 750 ms. Zero observed errors cannot resolve
a 0.1 percentage point difference at this sample size. The qualification
decision remains **unknown** for each operation. Keep the previous path
and credentials. These observations provide no basis for relaxing the limits.

## Five-call repeat after spoke recovery changes

The [Linux amd64 build at `8e1f2de`](upgrade-rehearsal.md#repeat-after-spoke-recovery-changes)
ran on the same two hosts with Tor 0.4.9.11 on 30 December 2026. The
controller from `61f79df` used `--online --samples 5 --buffer-pace-ms 2800
--reconnect-samples 1 --max-seconds 1020`. The [recorded events](results/linux-network-8e1f2de.json)
include controller and workload preparation times. Both endpoints cleaned
up their disposable services and sessions.

All five calls in each row succeeded on each path. There were no timeouts,
errors, missing calls or unclassified Tor reads. Values are p50 / p95 / p99
in ms. With five observations both upper percentiles are the maximum.

| Operation | Tor | HTTPS via SSH | p95 and p99 delta (ms) |
| --- | ---: | ---: | ---: |
| Send | 590.943 / 903.966 / 903.966 | 281.923 / 286.761 / 286.761 | +617.205 |
| Read without new mail | 1212.930 / 1508.884 / 1508.884 | 278.953 / 281.858 / 281.858 | +1227.026 |
| Roster | 622.182 / 1014.040 / 1014.040 | 285.132 / 314.126 / 314.126 | +699.914 |
| Buffered workload | 602.772 / 892.844 / 892.844 | 283.134 / 295.327 / 295.327 | Unmatched |
| Hub fetch workload | 1524.781 / 1605.603 / 1605.603 | 282.150 / 289.356 / 289.356 | Unmatched |
| Empty hook | 4.885 / 9.398 / 9.398 | 835.447 / 839.603 / 839.603 | Unmatched |

The Tor classifier saw all five buffered and all five forced hub reads.
The HTTPS reference has no cache classifier. The local empty hook took
9.619 / 16.308 / 16.308 ms. The spoke hook took 5.507 / 10.921 / 10.921 ms
before service startup and 6.343 / 11.679 / 11.679 ms while disconnected.

Bootstrap took 20.255 s. The first connection then took 7.569 s. The first
sends after setup took 1262.134 ms on Tor and 282.505 ms on HTTPS.
The single reconnect delivered pending mail in 75.040 s, below the 120 s
diagnostic threshold. This trial cannot establish a recovery percentile.
All three observed p95 deltas exceeded 250 ms, and the empty read p99
delta exceeded 750 ms. Keep the previous route and credentials. Five calls
cannot qualify a group or resolve the provisional error budget.

## Hook visibility and a slow reconnect

On 30 December 2026 the same staged Linux amd64 binaries at `8e1f2de`
ran with the controller at `4508378`, using `--online --samples 3
--buffer-pace-ms 2800 --reconnect-samples 1 --visibility-samples 5
--max-seconds 1020`. The [recorded events](results/linux-network-8e1f2de.json)
keep this trial under `visibility_trial` separately from the previous
five-call sample. Both disposable endpoints were clean after the test.

All five private messages reached the expected local hook. Elapsed time
from initiating the send to validating the complete output was **1.461 s
at p50 and 3.267 s at p95 and p99**. The upper percentiles equal the
maximum. This includes controller exchanges and polling at 100 ms intervals.
No call failed, timed out or went missing.

The next reconnect delivered the first message in **141.166 s**, exceeding
the 120 s diagnostic threshold by 21.166 s. This measured Tor restart,
authenticated spoke readiness, the send and the first successful read
together. The controller did not time those phases individually. We cannot
attribute the delay to any one phase. The original bootstrap took 12.524 s
and initial spoke connection took 6.835 s. Neither time belongs in the
reconnect measurement.

All three calls per row completed on both paths, with zero errors,
timeouts, missing calls or unclassified Tor deliveries. Times are p50 /
p95 / p99 in ms. Each tail value is the maximum of three calls.

| Operation | Tor | HTTPS via SSH |
| --- | ---: | ---: |
| Send | 619.879 / 851.775 / 851.775 | 278.950 / 279.100 / 279.100 |
| Read without new mail | 1192.364 / 1430.994 / 1430.994 | 273.423 / 282.743 / 282.743 |
| Roster | 593.858 / 675.978 / 675.978 | 273.202 / 274.916 / 274.916 |
| Buffered workload | 833.139 / 1007.824 / 1007.824 | 273.753 / 273.912 / 273.912 |
| Hub fetch workload | 1204.723 / 1534.684 / 1534.684 | 274.461 / 279.366 / 279.366 |
| Empty hook | 6.034 / 8.386 / 8.386 | 886.627 / 1014.622 / 1014.622 |

The matched local hook measured 50.062 / 115.023 / 115.023 ms. The spoke
hook measured 22.474 / 169.251 / 169.251 ms before service startup and
5.437 / 5.992 / 5.992 ms when disconnected. The local and pre-start values
varied substantially from earlier trials. Keep all samples, investigate
the recovery miss and retain the working transport.

## Timing a reconnect by phase

On 30 December 2026 the [Linux build at `9dda937`](upgrade-rehearsal.md#rehearsal-with-path-checks)
ran on the same two networks with `--samples 2 --buffer-pace-ms 2800
--reconnect-samples 1 --visibility-samples 2 --max-seconds 1020`. The
[recorded events](results/linux-network-9dda937.json) include one reconnect.

| What the controller timed | Elapsed (s) |
| --- | ---: |
| Restart Tor and wait for bootstrap | 2.275 |
| Wait for authenticated spoke readiness | 6.330 |
| Send and read the first message | 1.496 |
| Total from restart to delivery | 10.100 |

The total uses its own timer. Displayed values are rounded. Starting
both endpoints from cold took 135.530 s before enrollment. That interval
and the subsequent initial connection of 6.211 s are outside the reconnect
timer. This observation fell below the 120 s diagnostic limit. It cannot
explain the earlier 141.166 s recovery or establish a p95.

All 31 timed operations succeeded, including two confirmed buffered reads,
two confirmed hub fetches and the one reconnect. Both separate hook
visibility checks succeeded in 1.182 s and 2.865 s. The disconnected
empty hooks took 6.238 ms and 7.697 ms. The corresponding local samples
were 8.036 ms and 10.838 ms. Both endpoints reported cleanup.

| Warm operation | Tor maximum (ms) | HTTPS via SSH maximum (ms) | Difference (ms) |
| --- | ---: | ---: | ---: |
| Send | 468.514 | 277.937 | +190.577 |
| Read without new mail | 1730.786 | 277.026 | +1453.760 |
| Roster | 464.925 | 275.441 | +189.484 |

With two observations the p95 and p99 both equal the maximum. The empty
read exceeded both provisional limits. Every matched comparison returned
`insufficient_samples`. Keep the existing connection.

### Why measure an empty read separately

At `9dda937`, a connected spoke normally makes two sequential hub requests
for an empty `irc_read`. The [first request](../../crates/mairc-net/src/spoke_service/link.rs)
runs the MCP read. The [machine handler](../../src/federation/machine.rs)
limits that read to room state, so the [chat handler](../../src/chat.rs)
leaves private deliveries for the spoke. If the authorized
[private buffer](../../crates/mairc-net/src/buffer.rs) has no items,
the spoke then awaits a prefetch from the hub before replying. Skipping
that check could hide newly arrived private mail.

The controller timed the complete tool call. It did not measure those
requests individually. A follow-up timing study should separate room
processing, private prefetch and any outstanding delivery acknowledgments.
