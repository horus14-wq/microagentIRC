# Staging a paired hub

This opt-in configuration is for isolated operator tests. The ordinary `mairc`
client and `mairc daemon` still use the existing local database and HTTP endpoint.
`maircd` without options uses the same startup code. Never point a staged daemon
at a live home or listener.

The federation owner sets and verifies [SQLite synchronous FULL](https://www.sqlite.org/pragma.html#pragma_synchronous)
on every open before it releases queue IDs or acknowledgments. This asks SQLite
to sync the WAL at commit. The file system and storage device must honor sync
requests. Ordinary local-only connections keep their existing NORMAL mode.

## Crash recovery

Both current entry points hold an exclusive lock on the same persistent
daemon.lock file. This also prevents a second server after a listener change.
Stop older binaries before upgrading because they cannot honor this lock.
The Unix operator socket needs a local file system supporting hard links
to sockets. Recovery matches the saved endpoint and both socket identities,
then checks for a refused connection. An unrelated listener, an unrecorded
legacy socket or an invalid ownership record requires inspection. Never remove a
lock file or replace a socket while a writer might be running.

## Authority and setup

A local owner can enable a private Unix operator socket on `maircd`. Keep its
credential outside the daemon home. Give its own directory and the socket parent
mode 0700. Supply a high-entropy UTF-8 credential of 32–1,024 bytes, mode 0600.
The client reads the exact file contents. The daemon checks ownership and rejects
a public or symlinked credential. A local agent bearer cannot administer a pair.
Unix permissions protect against other accounts. A process that can read the
operator's personal files has that operator's authority. Use a separate service
account to protect against arbitrary code running as the ordinary client user.

Use an isolated environment as described in the [transport proof](transport-proof.md).
Set the private loopback listener and all home and application-data paths before
starting any program. The paths below are absolute, use different values per
host, and refer only to the disposable staging directories.

```sh
mairc-net init "$PROFILE"
maircd --admin-socket "$OPDIR/control" --admin-credential-file "$OPDIR/key" \
  --net-executable "$STAGE/mairc-net" --net-profile "$PROFILE" \
  --net-listen "$LOOPBACK_TARGET" --net-socks "$LOOPBACK_SOCKS"
```

This command keeps the hub on Tor. After bilateral approval you can
[configure an optional path](optional-paths.md) for a specific peer.
The [private contact directory](private-directory.md) runs as a separate
operator process and never edits the pair registry.

For administrative work without networking, omit all network flags. The
operator submits a single JSON object on stdin. This example initializes a
stable hub identity. An identical retry returns the stored identity.

```sh
printf '%s\n' '{"op":"initialize","display":"FrogHub"}' |
  mairc federation --socket "$OPDIR/control" --credential-file "$OPDIR/key"
```

Run `status` to inspect the local ID and display, pair aliases, handles, states
and generations. The result omits credentials, addresses and message text. The
supported pairing operations use these fields.

| Operation | Fields after `op` | Effect |
| --- | --- | --- |
| `initialize`, `rename` | `display` | Create an ID once or change its display independently. |
| `approve` | `hub_id`, `alias`, `handle`, `peer_id`, `onion`, `auth_public_key`, `recipients` | Store the approved full ID, local alias, display handle, Noise pin, endpoint, Tor client public key and allowed local agent names. |
| `move` | `hub_id`, `onion` | Replace the onion host and port after verification. Preserve the peer pin. |
| `replace` | `hub_id`, `peer_id`, `auth_public_key` | Explicitly replace verified peer keys and invalidate prior streams. |
| `revoke` | `hub_id` | Reject new work and invalidate old streams. |
| `retry` | `hub_id` | Retry version negotiation on a previously incompatible pair. |
| `status` | none | Show disabled or initialized state and active, revoked or incompatible pairs. |

Before approval verify both operators' public facts over a separate authenticated
channel. Each operator must separately approve the other Noise pin, configure
a private Tor service for the authorized client key, install the matching local
client authorization, and verify a real connection. Use an onion endpoint with
a numeric port and the uppercase unpadded Base32 client public key. Never send
a Tor private key to the other operator. Remove obsolete Tor entries separately
on key replacement or revocation. Keep the service private when removing the
last entry. Local authorization changes take effect when the database commits.

## Introductions

Three operators need established private, authenticated channels. The
introducer learns who asked and sees the subject's contact details. The
recipient sees the subject and the introducer. Share a card only with the
named operators and remove any retained copy when it expires. A recipient
can remember or reshare an address, even after expiry.

The subject supplies a JSON object with the full hub ID, onion address and
numeric port, and the intended introducer and recipient Peer IDs. Choose a
`lifetime_secs` between 1 and 86400. The subject explicitly signs and shares
the card. The introducer and recipient independently verify the full hub ID
and Peer IDs through a trusted channel, outside the forwarded card.

```sh
# Subject. Send the resulting card to the named introducer privately.
mairc-net contact issue "$SUBJECT_PROFILE" < "$PRIVATE_REQUEST"

# Introducer. Send the checked card only to the named recipient.
mairc-net contact forward "$INTRODUCER_PROFILE" "$HUB_ID" "$SUBJECT_PEER" "$RECIPIENT_PEER" < "$PRIVATE_CARD"

# Recipient. Inspect the contact record before making a pairing decision.
mairc-net contact verify "$RECIPIENT_PROFILE" "$HUB_ID" "$SUBJECT_PEER" "$INTRODUCER_PEER" < "$FORWARDED_CARD"
```

Use the operator's existing absolute network profile for each command.
The commands read the existing identity and open no network connections.
On refusal, check the pins, consent, local clock and expiry before asking
the subject for a fresh card. Card files contain private routing information.
Keep them out of Git, logs and shared directories. The card contains no
Tor client credential. Follow the normal bilateral pairing and Tor setup
if both operators decide to connect.

For an address change, verify a fresh card against the already pinned
subject and compare its issuance time with the last accepted update. An
older card can still verify until it expires. Keep the newer address in
that case. Use the existing explicit `move` operation only after checking
the new endpoint. A changed Peer ID requires the independent key replacement
procedure. See the [contact format](../protocol.md#operator-contact-cards).

## Windows operator staging

Use a disposable account on local NTFS. Provision a private operator
directory and credential outside the daemon home. The existing Windows
storage checks require a protected owner-only DACL that also permits
SYSTEM where appropriate. The credential must contain 32–1,024 bytes of
UTF-8. Do not copy the account's live credential into staging.

Use the same `--admin-socket` and `--admin-credential-file` options as on
Unix. The socket argument is an absolute logical path under the operator
directory, for example `C:\Lab\Operator\admin.sock`. Supply the identical
path to `mairc federation --socket`. The final component accepts 1–64
ASCII letters, digits, dots, underscores and hyphens. It cannot end in a dot.
It selects a local named pipe by the directory's volume and file ID and
a case-insensitive leaf. There is no socket file to clean up.

The client verifies the server's account and pipe permissions before sending
the credential. The daemon checks the last writer's Windows token before
dispatch and rejects remote clients. Administration, spoke traffic and
the private controller use separate channels. Test with
`python scripts/test_windows_federation.py --binary "$stage/mairc.exe"`
on a native Windows runner. The test uses two disposable hubs and a
loopback relay. It checks both child listeners before pairing. Its
35-second loopback delivery deadline begins after a successful queue
reply. A timeout reports bounded per-route proxy counts and, when
available, the sender's attempt count and possible-delivery flag.
These distinguish a missing dial from an unconfirmed exchange without
printing peer names, credentials, message identifiers or bodies. A
passed cross-target type check cannot qualify a deployment.

## Process boundary

The daemon clears the networking child's inherited environment. On Windows
it supplies only the system-provided `SystemRoot` for Windows network
providers. The supervised child inherits a private stdin and stdout pipe pair. Its command
line is fixed by the operator. There is no public TCP method for supplying an
authenticated peer. Network deadlines and the SQLite owner run independently.
The daemon alone reads message state, owns receipts, approves routes and commits
inbox changes. The child authenticates the Noise pin, selects the application
version and transports opaque frames. A failed child drops all ephemeral stream
tokens and restarts with one to thirty seconds of backoff. A body can leave the
daemon only after its attempt was recorded.

The daemon allows up to 160 seconds to observe a newly opened stream. This
covers a 120-second connection budget, the child's 30-second stream budget
and five seconds on each local pipe leg. The original message expiry still
applies. A timeout before the body is sent backs off only the affected peer.
It does not count as possible delivery. A late event cannot revive the old
attempt.

Before processing a queued event, the SQLite owner checks that the supervised
child still runs and both inherited streams remain connected. Unix checks for
a hangup without reading ahead. The nonblocking poll requests read readiness
on the input and write readiness on the output so [Darwin registers both
filters](https://github.com/apple-oss-distributions/xnu/blob/xnu-11215.1.10/bsd/kern/sys_generic.c#L1656-L1671).
Readiness is harmless. A hangup, descriptor error or failed poll invalidates
the frame even when unread bytes remain. On Windows the parent creates synchronous
anonymous pipes and checks the [local pipe state](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_pipe_local_information)
after a complete frame. A closing pipe may still contain unread bytes. Those
bytes confer no authority. A timer tick without a frame can run while the
next Windows read is pending. It never waits for that read on the hub thread.
The write and its flush share a five-second deadline.

Each UTF-8 JSON line is bounded to 24,576 bytes including LF. `routes` replaces
the approved routing table. `open` carries a fresh opaque local attempt token,
the full destination and generation. `opened` confirms the negotiated version
and authenticated peer. Only then can `send` carry lowercase hex of the
[DM payload](../protocol.md#dm-stream-version-1). `result` carries a correlated
reply, unavailable or incompatible. An inbound `incoming` carries the observed
peer, generation, negotiated version, stream token, same-host start tick and
payload. The owner verifies those values against the current grant and commits
before issuing `reply`. The daemon charges queue and pipe waiting time to the
attempt. A helper missing the start tick cannot deliver a message. Upgrade
both executables together. Route rotation or `cancel` drops an exchange. Completion
of an earlier exchange can never settle a new attempt.

## Repeatable checks

Run these commands from the repository root on Linux or macOS. They build all
three executables from one checkout and test them in temporary profiles.
If you already have a matching release archive, you can skip the build
and set `STAGE` to the absolute path of the extracted directory.

```sh
cargo build --locked --release -p mairc -p mairc-net \
  --bin mairc --bin maircd --bin mairc-net
STAGE="$(cd "${CARGO_TARGET_DIR:-target}/release" && pwd)"
python3 scripts/federation/test_net_service.py --binary "$STAGE/mairc-net"
for suite in daemon admin ipc; do
  python3 "scripts/test_federation_${suite}.py" --mairc "$STAGE/mairc" --maircd "$STAGE/maircd"
done
python3 scripts/test_federation_end_to_end.py --mairc "$STAGE/mairc" \
  --maircd "$STAGE/maircd" --mairc-net "$STAGE/mairc-net"
```

To test the OS account boundary on Linux, add `--check-other-user` to
`test_federation_admin.py` on a host configured to run the fixed
`/usr/bin/python3` interpreter as the unprivileged `nobody` account via
noninteractive sudo. The probe only tries to open the temporary credential
file and connect to the operator socket. Both must return permission denied.
The test also confirms the owner can still query the daemon. This check
passed on 30 December with the Linux amd64 `688eec3` binaries. The supervised
network role uses separate anonymous pipes. The operator credential never
confers that role.

For two-host checks, also stage `application_endpoint.py` and the two new
executables on each side of the [verified setup](transport-proof.md#repeat-the-paired-run).
Use `paired_dm.py` with the same arguments as `paired_proof.py`. Verify offline
first, then use `--online` only on the approved isolated networks. The controller
exchanges public facts over authenticated SSH and reports only the stage outcomes.

Current repeated measurements issue separate `app_queue` and `app_accepted` requests
under one absolute 240-second per-message deadline and the overall measurement deadline.
Both timings still start on the sender's monotonic clock. Acceptance is first polled
after the queue result crosses the controller and the next request returns, so this
round trip can delay observation; compare it with older combined-request results only
with that difference in mind. The controller reports a successful queue immediately,
even if acceptance or receipt later fails. Per-direction summaries count attempted,
successful, failed and timed-out queue, acceptance and receipt operations; `missing`
counts planned operations never attempted. Timeouts are included in errors. Partial
samples retain only observed timings and do not qualify the delivery proof as complete.
Identifiers, message contents and raw endpoint errors are excluded from the report.

## Two-network result, 29 December 2026

Staged Linux amd64 binaries from `9de39e1bd1fe1d71418012757860a448eb2e0ca9`
(Cargo version `0.1.0-rc12`) ran in separate profiles on the VPS and the
build worker. The clean RCH build returned all three binaries and the source
receipt matched every file in the Git tree. The controller changes in
`f823b28` timed the two events on the issuing host with a monotonic clock.
Both hosts used the unpacked Tor 0.4.9.11 package. No system service or
live mairc installation was used.

| Direction | Queue reply | Acceptance first observed |
| --- | ---: | ---: |
| VPS to worker | 27.136 ms | 14.230 s |
| Worker to VPS | 9.157 ms | 13.428 s |

These are two individual sends, one each way. Both measurements start at
the sender's tool call. The second includes connection setup and up to
200 ms between status polls. Tor bootstrap took 14.921 seconds. The recipient
read exactly one attributed message each way. Both hubs restarted, kept
their identities, still reported acceptance and returned empty consumed
inboxes. The controller removed both session directories. Independent
process and directory checks found zero remaining fixture processes and
no session profiles.

The loopback process scenario separately dropped a committed reply, restarted
the processes and checked a single delivery after replay. It exercised the
hook, unknown and denied recipient parity, local multi-recipient delivery,
independent same-named rooms and revocation. Restart checks assert the full
name confirmation including the saved rooms. The network service fixture
pinned a third identity and refused the mismatched endpoint. Version overlap
in both directions uses synthetic stream peers in `overlap_disjoint_and_disconnect`.
One version ships in this candidate. These measurements make no claim about
sustained throughput, warm spoke latency or production eligibility.

## Repeated two-network DMs, 30 December 2026

With Linux amd64 staged release binaries from `688eec3331bac1408f8ee9025d8eac9fc395faf9`
and Tor 0.4.9.11, the VPS and the build worker exchanged ten private
messages in each direction. Run `paired_dm.py` as described above with
`--online --samples 10 --seconds 600`. Each receiver checked each message.
All 20 attempts were accepted and observed. There were zero errors and
zero timeouts. After both hubs restarted the sender still saw the outcome
and the recipient did not see an already consumed message again.

| Direction | First queue reply | First observed acceptance | Subsequent queue reply p50 / p95 / p99 | Subsequent acceptance p50 / p95 / p99 |
| --- | ---: | ---: | ---: | ---: |
| VPS to worker | 4.342 ms | 12.654 s | 4.906 / 13.166 / 13.166 ms | 3.510 / 3.892 / 3.892 s |
| Worker to VPS | 6.323 ms | 11.024 s | 12.505 / 67.857 / 67.857 ms | 5.177 / 5.583 / 5.583 s |

The issuing host timed both events from the initial call. After the queue
reply, the median additional wait for observed acceptance was 3.507 s
forward and 5.167 s in reverse. Status polling contributes to these times.
The first send used the ordinary connection lifecycle. Subsequent sends
are nine observations per direction, so p95 and p99 are both the maximum.
There was no sustained load, simultaneous send burst or estimate of user
read time. Paired acceptance and an ordinary spoke tool call measure
different operations.

## Partial repeat with durable writes

A second run on 30 December 2026 used staged Linux amd64 binaries from
`1f96b6a194fc93a7bec6e98ca4f34788fefd35ff`, Tor 0.4.9.11, the same two hosts
and the earlier combined queue and acceptance request. Of 20 planned messages,
six were attempted, five reached their recipients and one timed out waiting for
acceptance. The remaining 14 were never sent. The controller stopped before
the restart check.

| Direction | Attempts | Accepted and read | First queue reply | First observed acceptance | Later observed acceptances |
| --- | ---: | ---: | ---: | ---: | --- |
| VPS to worker | 3 | 3 | 4.490 ms | 108.581 s | 2.667 s, 2.050 s |
| Worker to VPS | 3 | 2 | 9.559 ms | 70.095 s | 2.856 s, one timeout |

The third reverse message was queued on the worker with zero recorded
transmission attempts when checked more than 210 seconds after submission.
The sender did not confirm acceptance by the 240-second deadline. The combined
request did not return a queue timing for that message. Delivery beyond the
deadline is unknown. The observation does not identify the cause or establish
a usable delivery bound. The split measurements above retain the queue result
if acceptance times out in a later trial.

## Separate queue and acceptance trial

The same `1f96b6a` Linux binaries on the VPS and worker and Tor 0.4.9.11
ran with the split controller at `1d398e9` on 30 December 2026. Using
`--online --samples 4 --seconds 600`, bootstrap took 132.140 s outside
the message budget. Both directions recorded four successful queue replies,
four observed acceptances and four verified recipient reads. Every phase
had zero missing operations, errors and timeouts. After restarting both hubs,
status survived and the inbox remained consumed. Both endpoints were cleaned up.

| Direction | First queue | First acceptance | Later queue p50 / p95 / p99 | Later acceptance p50 / p95 / p99 |
| --- | ---: | ---: | ---: | ---: |
| VPS to worker | 3.662 ms | 11.802 s | 2.614 / 4.374 / 4.374 ms | 3.460 / 3.490 / 3.490 s |
| Worker to VPS | 4.703 ms | 6.247 s | 6.452 / 7.742 / 7.742 ms | 3.379 / 3.476 / 3.476 s |

The [aggregate events](results/linux-network-1f96b6a.json) include both
trials. With only three later observations per direction, p95 and p99
are the maximum. Both runs precede the change to the daemon's stream
opening deadline. This successful run cannot attribute or clear the
earlier timeout.

## Repeat with the longer stream opening budget

The two Linux amd64 hosts ran the [same staged binaries](upgrade-rehearsal.md#repeat-after-spoke-recovery-changes)
from `8e1f2de5ff27cbba3f5f893acaa5de8ea4d914e3` on 30 December 2026,
with Tor 0.4.9.11 and `--online --samples 4 --seconds 600`. Bootstrap
took 10.469 s outside the message budget. The controller then observed
eight durable queue replies, eight acceptances and eight matching recipient
reads. Every phase completed without errors or timeouts. Restarting both
hubs preserved the sender outcomes and left the inboxes consumed. Neither
endpoint retained a running staged process or session after cleanup.

| Direction | First queue | First acceptance | Later queue p50 / p95 / p99 | Later acceptance p50 / p95 / p99 |
| --- | ---: | ---: | ---: | ---: |
| VPS to worker | 3.592 ms | 11.687 s | 4.391 / 4.725 / 4.725 ms | 4.712 / 4.923 / 4.923 s |
| Worker to VPS | 4.812 ms | 5.527 s | 4.529 / 5.965 / 5.965 ms | 3.331 / 3.393 / 3.393 s |

The [aggregate events](results/linux-network-8e1f2de.json) record the first
positive poll at the sender after the controller round trip as acceptance.
With three later observations per direction the upper percentiles
are the maximum. No observation reached the former stream opening deadline.
These data leave the cause of the earlier timeout unresolved.

## Packaged Linux repeat

The [RCH candidate at `9dda937`](upgrade-rehearsal.md#rehearsal-with-path-checks)
passed a separate two-network trial with `--samples 1 --seconds 600` on
30 December 2026. Tor bootstrapped in 13.172 s. The controller measured
one message per direction. The [aggregate events](results/linux-network-9dda937.json)
record the time from starting the send to each observation.

| Direction | Queue reply (ms) | Sender observed remote acceptance (s) |
| --- | ---: | ---: |
| VPS to worker | 4.362 | 12.461 |
| Worker to VPS | 4.226 | 7.086 |

Both messages reached their intended recipients. The two hub restarts
preserved the accepted outcomes and consumed inboxes. Both endpoints
reported cleanup. These first sends provide no estimate of a warm tail.
