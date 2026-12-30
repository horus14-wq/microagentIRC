# Cohort eligibility and synthetic canary

The [per-group retirement gate](retirement.md) requires separate observed
results and explicit approval for the exact candidate and resources. Keep the
existing connection and credentials after any synthetic run.

These tools assess supplied staged evidence and exercise an in-memory model. They do not modify a service, tunnel, token, profile or machine, and they do not grant operator approval. A group with missing, stale, unsupported, failed or mismatched evidence retains its existing working path. Do not use the synthetic result as evidence that an actual canary, runner integration, tunnel transition or receipt recovery has passed.

`cohort.py` reads one JSON document and requires the expected candidate SHA separately:

```sh
python3 scripts/federation/cohort.py /absolute/cohort-evidence.json \
  --candidate-sha CANDIDATE_COMMIT_SHA --now-ms ASSESSMENT_UNIX_MILLISECONDS
```

The document contains `candidate_sha`, a nonempty `supported_platforms` list, a `policy` object and a `groups` array. Each group specifies `group`, `source`, `candidate_sha`, `platform`, `runner`, `hub`, `spoke`, `network`, `supported`, `captured_ms`, and `valid_until_ms`. Group and source identifiers are short public labels, not addresses, secrets or profile paths. Include a `rehearsal` object with its own `source`, `candidate_sha`, `captured_ms`, and boolean `migration`, `rollback`, and `receipt_recovery` results. These must refer to actual staged evidence, including the upgrade and rollback rehearsal, not this synthetic canary.

Each group has `old` and `tor` objects containing their own `source`, `captured_ms` and `metrics`, plus identical `conditions`. The group must record `candidate_binary_sha256` for `mairc`, `maircd` and `mairc-net`; the Tor evidence must independently record the same map as `binary_sha256`. The matched condition fields are `platform`, `runner`, `hub`, `spoke`, `network`, `payload`, and `load`. Use the same host conditions and workload, and document the actual old-path and Tor connection lifecycles in the evidence source. Each path requires `send`, `read`, `read_buffered`, `read_hub`, `who`, `queue_commit` and `remote_acceptance` measurements. The separate `read` series measures an ordinary read with no new mail. An older report that omits it cannot qualify. Do not substitute either delivery series for an empty read. The old path additionally needs `hook_local`; the Tor path needs `hook_warm`, `hook_cold`, `hook_disconnected`, `reconnect_first_delivery`, and `recovery`. A metric uses `measure.py`'s numeric summary fields `attempts`, `ok`, `timeout`, `refusal`, `missing`, `failed`, `p50_ms`, `p95_ms`, and `p99_ms`. Counts must add up, quantiles must be finite and ordered, and the configured minimum successful sample count must be at least 1,000. All unsuccessful attempts remain in the error-rate denominator.

Record `tor.config_sha256` at measurement time. Use the 64 lowercase hexadecimal digits of
SHA-256 over the exact bytes of the reviewed configuration file, including any final newline.
Keep credentials separate and omit file contents and paths from evidence. Independently check
the digest again during staging and transition. The [retirement gate](retirement.md) requires
all three values to match. A changed configuration requires fresh measurements. Evidence
without a measured configuration digest cannot qualify a group.

The `policy` names its evidence `source`, `minimum_samples`, `max_age_ms`, `warm_p95_delta_ms`, `warm_p99_delta_ms`, `extra_error_fraction`, `hook_p95_delta_ms`, `hook_p99_delta_ms`, `reconnect_p95_ms`, and `recovery_p95_ms`. The original warm deltas are 250 ms for p95, 750 ms for p99, and 0.001 extra error fraction. Different warm limits require a `revision` with public `source` and `reason`; do not silently relax a failed budget. Hook, reconnect and recovery limits have no invented defaults: supply recorded evidence-based limits. Each group and rehearsal must be no older than `max_age_ms`, and group evidence must also be within its explicit validity interval. Recovery measurements with any failed attempts are conservatively ineligible.

Pass the original `sample` row and both completion events from one run to
`cohort.comparison_metric(sample, collection=collection, cleanup=cleanup)`.
The adapter checks the planned count against `measurement_collection`, verifies
that the workload and collection both finished, and requires the final
`both endpoints cleaned up` event. It rejects overhead rows, unknown fields,
unclassified reads and the HTTPS cache-workload references. Preserve the
complete report for independent review. The adapter cannot authenticate the
source of these events. Earlier reports without completion fields remain
useful for diagnosis only.

The `paired_spoke.py` staging diagnostic can identify an exclusive Tor buffered-delivery read or delivery refresh when the expected DM arrived and the sequence advanced exactly once. Mixed or unclassified reads do not become successes. The HTTPS reference has no equivalent cache classification, and the paired-spoke topology does not measure federated queue commit or acceptance. The loopback workload in `measure.py` also does not by itself supply a matched real-network HTTPS cohort. Do not relabel unclassified reads, combine unrelated conditions, or fill unknown values with zero. The default staged runs have far fewer than 1,000 successes and therefore remain ineligible.

The assessment document and its policy, group, rehearsal, path, condition and metric objects use exactly the fields described above. Unknown fields are rejected instead of ignored, so a contradictory status such as `complete: false` cannot be silently discarded. Record such failures in the evidence source and do not submit the group as complete. Duplicate JSON keys and nonfinite constants are invalid. Timestamps must be positive Unix milliseconds. A revision reason must contain non-whitespace text. The paired-sample adapter requires both `missing` and `unclassified` counters; it does not treat absent counters as zero. A malformed group remains ineligible without affecting a distinct well-formed group.

The assessment prints the source, fixed-label reasons and retention decision for each group. The input and source labels are claims supplied by the operator; the program does not authenticate provenance or verify an archive from this JSON. Check the underlying measurements, binary hashes, provenance, proposed limits and rehearsal records separately. Eligibility means only that the supplied data passes these checks. Actual canary entry still requires explicit operator approval and a verified backup and recovery plan.

The separate synthetic check accepts the same evidence document and one eligible group:

```sh
python3 scripts/federation/canary.py /absolute/cohort-evidence.json \
  --candidate-sha CANDIDATE_COMMIT_SHA --group PUBLIC_GROUP_LABEL \
  --now-ms ASSESSMENT_UNIX_MILLISECONDS
```

It creates no subprocesses or sockets. Its in-memory fixture models two selected seats, an unrelated spoke and tunnel, a verified synthetic backup, pending delivery, durable consumption, a wrong-peer refusal, restart, a new accepted write and failback. A successful result says `synthetic_pass`, `live_transition: false` and `operator_approval: false`. It uses existing measurements only; it produces no new performance evidence and proves nothing about real tunnel isolation or real binaries. The approved staged canary must still use the exact selected binaries and configuration, prove runner and identity continuity, observe old-path stop and restoration, and attach actual migration and receipt-recovery observations before a later retirement decision.

## Linux process rehearsal

Run the following with a staged, matched set of `mairc`, `maircd` and
`mairc-net` in one directory. The fixture owns temporary homes, tokens,
sockets, local forwards and an isolated SOCKS relay. It accepts no real
profile, service definition or cohort.

```sh
python3 scripts/federation/process_canary.py --mairc "$stage/mairc" --restore-seats
python3 -B -c 'import sys; from scripts.federation.test_process_canary import check_interruption; check_interruption(sys.argv[1])' "$stage/mairc"
```

The test backs up a populated profile, verifies the copy, replays migration,
recovers two names and checks membership, pending private mail and hooks.
It stops only the selected loopback forward, verifies a buffered read and
checks an unrelated forward and spoke through disconnection and restart.
It retains an accepted write, rejects a stale snapshot, and uses the recorded
operator receipts to restore both prior bindings. It then checks the old
path and the delivery ledger. A bad audit ID or substitute seat must fail.
Without `--restore-seats` only a witness on the old path verifies the forward.
That weaker mode does not prove return of the two migrated names.

The second command interrupts the run after three writes are accepted. It
checks that the old forward reopens, both bindings and room cursors return,
and all three writes remain pending once each. Fresh clients then use the
old forward to consume those writes. They check for replay and compare the
seven receipt IDs and the four earlier consumption times. The test also
checks the unrelated forward and spoke, and preserves the original failure.
Each successful move keeps its recovery receipt before any subsequent check.
A failed spoke stop prevents transfer of seats, and a live offer can still
block the return. Never bypass a refused return or restore over accepted writes.

The output identifies the staged binary hashes, bounded timing observations
and which recovery steps ran. Keep these measurements separate from network
qualification. The fixture uses a synthetic stdio runner and cannot authorize
a live transition or retirement.

### Return to the prior seats

The Linux amd64 rehearsal with `--restore-seats` passed on 30 December 2026
at `1f96b6a194fc93a7bec6e98ca4f34788fefd35ff`. It restored both names,
verified the old forward and witness, preserved seven receipts and rejected
the stale restore. The other spoke and unrelated forward remained available.
The interruption check also passed with the same binaries.
The [archive record](upgrade-rehearsal.md#repeat-with-receipt-verified-binaries)
identifies the executables used.

| Loopback process check | One observation (ms) |
| --- | ---: |
| Start two shims and request the roster | 44.048 |
| Request a warm roster | 3.775 |
| Empty hook | 4.755 |
| Reconnect and ping | 1049.399 |
| Delivery after restart | 99.362 |

A reconnect ping does not time recovery of a pending message. Each row
contains one observation. None can establish a p95 or satisfy a real
group's latency and recovery targets. The fixture retained the disposable
credentials and reported no approved transition.

### Interrupted return and receipt verification

The [Linux amd64 package at `8e1f2de`](upgrade-rehearsal.md#repeat-after-spoke-recovery-changes)
passed the normal return and two runs of the extended interruption check on
30 December 2026. The fixture used a synthetic stdio runner over loopback.
On each interrupted run the three outstanding writes were still present
after transfer back. Two hooks and one explicit read delivered those three
writes. All seven receipt IDs survived. The four earlier delivery timestamps
stayed unchanged, and subsequent reads did not replay any of the seven.

| Normal return on loopback | One observation (ms) | Qualification |
| --- | ---: | --- |
| Start two shims and request the roster | 40.815 | Cold diagnostic only |
| Request a warm roster | 3.393 | No matched HTTPS tail comparison |
| Empty hook | 5.269 | See the [30-call comparison](hook-latency.md#repeat-after-spoke-recovery-changes) |
| Reconnect and ping | 1060.511 | First pending delivery requires a separate measurement |
| Delivery after restart | 157.187 | One recovery, insufficient for a percentile |

The [per-group record](rollout-status.md#per-group-decisions) retains each
existing transport. No group had the matched, approved observations required
to use this rehearsal as a real cutover.

### Two Linux builds of the same revision

On 30 December 2026 the [RCH candidate](upgrade-rehearsal.md#rehearsal-with-path-checks)
and the [Linux amd64 CI archive](https://github.com/horus14-wq/microagentIRC/actions/runs/52684972914/job/163050257292)
both passed the normal and interrupted return at `9dda937`. The CI
archive uses musl. Its SHA-256 was
`a43ff3f5dd41103182a0d4c176c280d85ba8a890556da334f876b26d65225512`.
The checksum and the three executable headers were verified before the
process checks. Each build also passed the paired hub and spoke scenarios.

| Linux amd64 loopback check | RCH (ms) | CI musl (ms) |
| --- | ---: | ---: |
| Start two shims and request the roster | 70.532 | 82.071 |
| Request a warm roster | 11.631 | 7.956 |
| Empty hook | 7.840 | 9.018 |
| Reconnect and ping | 1050.699 | 1063.017 |
| Delivery after restart | 151.793 | 144.627 |

Both runs restored the two original seats and the selected forward. Each
interrupted return preserved the seven receipts, delivered all three newer
writes once and left the unrelated forward and other spoke available.
Each cell is a single observation. The checks establish continuity only.
No matched HTTPS distribution, recovery percentile or operator approval
applies to either build.
