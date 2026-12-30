# Retire one group's legacy mairc connection

Use this offline check after a separately approved, observed group transition. Keep the previous
working connection recoverable and retain the spoke credential until the operator verifies the
new path with that group's old mairc transport stopped. A missing observation, an expired approval
or any doubt about resource ownership means **retain the old path and token**.

The check reads two local JSON files and reports a decision. It cannot contact a service, run a
command against a target, change a configuration, revoke a token or establish who approved a
file. Only the operator performs the approved live action. No synthetic fixture or test run
establishes that an actual group passed. The current [synthetic canary](cutover.md) produces no
qualifying record. Until a real approved staging run and transition are documented, stop here.

## Operator sequence

In both staging and transition, save each approved `recover_machine` request privately
before moving that name. Include `peer`, integer `generation`, `seat`, `name` and exact
`oldSeat`. Record its returned `auditId` before proceeding to another name. Keep these
records out of public evidence. Retain the active grant while a return to the old seats
may be needed.

1. Review [cohort eligibility](cutover.md) and the [clean rehearsal](upgrade-rehearsal.md).
   Verify the clean Git commit, source receipt, candidate archive provenance and the digests of
   all three candidate binaries. Match the prior archive and executable hashes to the reviewed
   release evidence. Keep the previous binaries, original working configuration and legacy
   client homes. Match the candidate configuration to the measured `tor.config_sha256`.
2. Obtain specific authorization for an actual staging canary. Use the selected binaries,
   configuration and matched conditions with disposable data. Observe join, tools, bindings,
   pending receipts, restart and recovery with the old transport stopped, then
   [return the seats](#recovery-after-a-failed-check) and restore the previous working path.
   Record the results and measurement sources by platform, runner and
   network. A simulation, a planned run or a cohort decision cannot replace these observations.
3. Before the group transition, stop writers for a consistent [backup](recovery.md). Include
   the complete profile, SQLite sidecars, credentials, hook and seat bindings, integration settings,
   and any separate Tor and supervisor files. Verify the manifest and rehearse recovery on an
   isolated copy. Keep backups and credentials private.
4. Under separate transition approval, temporarily stop only this group's dedicated mairc
   forward or disable its specific HTTPS hub setting. Keep it reversible. Verify the same seats,
   room bindings, tools, hooks, pending deliveries and consumed receipts over the candidate.
   Include an unread probe and a previously consumed probe. Check for loss or replay after
   restart and verify that an unrelated tunnel and the other spoke remain unchanged.
5. Have the operator review the observations and exact inactive resources, issue the final
   retirement approval and supply its SHA-256 through a trusted independent channel. Recheck
   ownership, idle state, candidate, configuration and backup freshness immediately before
   acting. Any change invalidates the review. Repeat the check with fresh evidence and approval.

Run from a trusted checkout with a correct clock and two absolute local regular-file paths.
The expected SHA and group must come from the deployment plan. The approval digest must come
from the operator. Deriving it from an untrusted file defeats the review.

~~~sh
python3 -B scripts/federation/retire_group.py "$evidence" \
  --approval "$approval" --approval-sha256 "$operator_digest" \
  --group "$group" --candidate-sha "$candidate_sha"
~~~

Exit zero and `permitted_for_operator` identify the exact public labels eligible for manual
retirement. Resolve them against the separately reviewed inventory. Retire only the named
dedicated forward or spoke URL setting, then the listed superseded machine token if appropriate.
Never stop SSH, a shared HTTPS endpoint, a hub service, an unrelated tunnel or another spoke.
Never revoke a hub token. A nonzero exit, missing output, `retain` or any disagreement preserves
the prior path and credentials. Every report has `actions_performed` set to false.

This decision applies to one group only. Maintain the [legacy deployment paths](../multi-machine.md)
for groups that still need them. Only after **every supported group** has passed its own transition
and retirement review can Tor with libp2p become the sole supported internet path. Local loopback
remains available. This command never declares fleet-wide completion.

## Reviewed evidence format

Both documents are UTF-8 JSON objects of at most 2 MiB each. Use unique keys, finite numbers,
lowercase hexadecimal digests, positive integer Unix milliseconds and JSON booleans. Use public
labels starting with an ASCII letter or digit and containing up to 80 letters, digits, dots,
underscores or hyphens. Keep the underlying inventory, approval sources and observations outside
the documents. Omit actual addresses, paths, service commands, private names, message bodies,
credentials and keys. Digests refer to exact file bytes, including any final newline.

The evidence document has precisely these six members.

| Member | Required contents |
| --- | --- |
| `cohort` | The complete [assessment input](cutover.md), including its measurement summaries and policy. The selected group must appear once and remain eligible at check time. Other groups confer no authority. |
| `rehearsal` | `source` and `captured_ms` matching the selected rehearsal, `report` containing the exact successful `rehearse.py` output with candidate SHA, three candidate binary hashes, and the `prior` archive and executable hashes, and `checks` containing `clean_tree`, `clean_overlay`, `no_overlay`, `provenance_verified`. |
| `canary` | The observed staging record below with `kind` equal to `observed_staging` and `live_transition` false. |
| `backup` | Common fields plus `manifest_sha256`, `verified_ms` and `verified` true. |
| `recovery` | Common fields plus the same `manifest_sha256` and `checks` containing `restore_verified`, `integrity`, `credentials`, `identities`, `receipt_recovery`, `accepted_writes_preserved`, `no_replay`, `prior_path_verified`. |
| `transition` | The observed group record with `kind` equal to `observed_transition`, `live_transition` true, the same `manifest_sha256`, and `stopped_ms`, `continuity` and `resources` as described below. |

Common fields for canary, backup, recovery and transition are `source`, `group`, `candidate_sha`
and `captured_ms`. Each source identifies the corresponding reviewed record. The required
chronological order is cohort evidence and rehearsal, canary, backup capture, backup verification,
recovery, old-path stop, transition observations, final retirement approval, check time.
The CLI uses the system clock. Replaying the check at an earlier time is unavailable.

Retain `prior.archive_sha256` and `prior.binary_sha256` in the reviewed report. An older report with only the three original fields remains historical evidence but is insufficient for this gate. To use it, independently verify both prior hashes and include them in an explicitly upgraded reviewed report, or repeat the rehearsal. The review digest covers the complete evidence file, including both prior hashes.

Both observed records require the common fields, `kind`, `live_transition`, `result` equal to
`passed`, `operator_approval` true, `approval_source`, `conditions` matching the selected Tor
conditions, `binary_sha256` matching the selected three binaries, `config_sha256` matching the
selected group's measured `tor.config_sha256` and a `checks` object. Operators must inspect
the actual run records.
The check verifies consistency and the review digest. It cannot authenticate observations,
inspect the backup or verify a running process independently.

Every named check must be present and true. Both observed records require `migration`,
`receipt_recovery`, `tools`, `hook_delivery`, `identities`, `pending_delivery`,
`credentials_retained`, `old_transport_stopped`, `accepted_writes_preserved`,
`unrelated_tunnel_untouched`, `other_spoke_untouched`, `bindings` and `restart`. Verify room
membership and read progress, then recheck them and delivery continuity after restart with
the old path stopped. The staging record also requires `verified_backup`, `request_approved`,
`colocated_agents`, `runner_integrations`, `buffered_delivery`, `old_transport_restored`,
`warm`, `cold`, `empty_hook` and `reconnect`. Verify the last four against the recorded
targets and retain measurements with the source, including failures.

The transition's `continuity` object contains identical nonempty `seats_before` and `seats_after`
maps of opaque seat labels to unique binding labels. Reconcile any explicitly approved recovery
binding to the original logical identity first. Use disjoint nonempty `pending` and `consumed`
arrays of unique opaque receipt labels, a `delivered` array containing every pending label
exactly once, and an empty `replayed` array.

The transition's `resources` array contains only `kind`, `id`, `group`, `hub`, `spoke`, `state`,
`mairc_only` true and `in_use` false for each entry. Match the selected group, hub and spoke
exactly. Substitute the group and a public inventory label in each ID. At least one transport
is required.

| Kind | ID format | State |
| --- | --- | --- |
| `ssh_forward` | `mairc-GROUP-ssh-LABEL` | `stopped` |
| `https_hub` | `mairc-GROUP-https-LABEL` | `disabled` |
| `spoke_token` | `mairc-GROUP-token-LABEL` | `superseded` |

The separate approval document contains `action` equal to `retire_mairc_group`, `approved` true,
`operator`, `source`, `group`, `candidate_sha`, `evidence_sha256`, `approved_ms`, `expires_ms`,
`max_backup_age_ms` and `targets`. In `targets`, use all three kind names as keys, each mapping
to the exact unique reviewed IDs for that kind. Use an empty array for any unused kind.
The operator sets the maximum backup age from capture to check in milliseconds. Approval expires
at `expires_ms`. Neither list differences nor extra resource types are accepted.

## Recovery after a failed check

Keep the previous binaries, credentials, verified backup and current profile. Quiesce this
group's writers, reconcile accepted writes, delivered IDs and outstanding acknowledgments,
then stop the migrated shims and spoke. Preserve the current hub and its receipts.
Restoring a connection alone leaves migrated names bound to the spoke.

Return migrated names one at a time using the [legacy seat procedure](spoke-service.md#return-to-a-prior-legacy-seat).
Before revoking the grant or changing hub binaries, submit `restore_legacy_seat` through the
authenticated local operator socket with the exact saved request fields and original
`auditId` for that name. Follow the [recovery contract](../protocol.md#enrollment-and-grants).
An exact retry is valid only while the grant and returned seat remain current. Keep a refused
name stopped and reconcile any outstanding offer, grant change, conflict or later move.

Restore only this group's original connection under operator control. Reopen each confirmed
seat from its legacy client home. Verify tool access, private mail, room progress, hooks and
pending deliveries without replay before resuming that seat. Leave other spokes and unrelated
connections untouched.

For a binary rollback, follow the
[rollback procedure](../rust-migration.md#upgrade-and-rollback-rehearsal) on a compatible current
home after verification on a disposable copy. If necessary, the operator can restore the verified
backup into a **separate** directory using the [recovery procedure](recovery.md). Reconcile any
newer accepted writes and consumed receipts before switching. Never overwrite the only current
profile with an older snapshot. Recheck identities, hooks and pending deliveries before resuming.

Run `python3 -B -m unittest scripts.federation.test_retire_group` for invented, offline examples.
They confer no deployment authority.
