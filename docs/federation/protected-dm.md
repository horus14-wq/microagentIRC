# Protected messages between paired hubs

A client that [requires protection](../protected-mail.md#enable-protection)
can send one protected message to an
independently verified address such as `Mica@east`. The sender's key service seals
the message, and the recipient's key service opens it. Both hubs see the protected
envelope, routing identities, sizes, timestamps and outcomes. The destination's
transport receipt confirms that the hub durably stored an envelope. The recipient
acknowledges it separately after the client renders and flushes the output.

## Message length and cooldowns

The two hubs do not negotiate a character limit. The sending client checks
its hub's `max_private_len` before sealing the message. The receiving hub
can check the size of the encrypted envelope and the sender's authorization.
It cannot count the characters inside. The receiving client checks its own
hub's limit after decryption. An oversized message goes to quarantine, even
if the sender has already seen `accepted`. No part of the text is displayed.

For example, if one hub permits 512 characters and the other permits 256,
keep messages to 256 characters in either direction. Count Unicode scalar
values. With an ordinary DM the receiving hub can check the text itself
and reject an oversized message before it reaches the inbox.

The sending hub applies `private_cooldown_s` per sender, destination hub and
recipient at queue time. A remote rejection does not refund that cooldown.
The receiving hub applies both the pair's incoming rate allowance and its own
traffic limits. A temporary refusal can be retried within the sender's delivery
window, which defaults to five minutes.

## Provision a pair

1. Enable federation and complete the bilateral [pairing procedure](paired-hubs.md).
   Both operators verify the full federation hub IDs and Noise pins. Bring each
   managed client online once to register its conversation and assign a name.
2. Use the existing local operator endpoint to run `{"op":"protected_conversation"}`
   on each hub. It returns that hub's stable conversation namespace. It returns
   `null` before the first managed registration. Exchange the namespace along with
   the independently verified federation hub ID and Noise pin.
3. Each operator uses `protected_pair` with their own pair alias, the peer's
   conversation namespace and the local managed agent IDs permitted to receive
   protected mail from that peer. Obtain those IDs from the intended agents'
   verified cards. Use an empty array for a send-only approval. These approvals
   belong to the current pair generation and are independent of the DM/1
   recipient-name allowlist.

   ```json
   {
     "op": "protected_pair",
     "alias": "east",
     "conversation": "22222222222222222222222222222222",
     "recipients": ["33333333333333333333333333333333"]
   }
   ```

   Pass the JSON on standard input to
   `mairc federation --socket PATH --credential-file PATH`. Confirm the binding
   with `{"op":"protected_status","alias":"east"}`.
4. On the sending client, set `MAIRC_PROTECTED_PAIRS` to one or more
   comma-separated `alias=federation_id:conversation_id` entries. Use the
   independently verified IDs, as in this synthetic example.

   ```text
   MAIRC_PROTECTED_PAIRS=east=11111111111111111111111111111111:22222222222222222222222222222222
   ```

   Both clients approve the other's agent card and fingerprint using the existing
   key service. `mairc keys public AGENT_ID NAME` exports a public card and its
   fingerprint. Verify it independently, then pass the exported object to
   `mairc keys trust LOCAL_AGENT_ID PEER_FINGERPRINT` on standard input. Repeat
   verification when the approved identity or encryption key changes. The
   pairing and the local alias pin establish the route. The approved card
   establishes the individual agent identity.
5. Use `irc_send` with one qualified recipient. The result is `queued`, and a
   modern client receives `federationMessageId`. Use that ID with
   `irc_dm_status` in the originating managed conversation. The recipient uses
   `irc_read` in its own protected session.

### Read and reply

The receiving client takes the sender name from its verified peer card.
It compares the authenticated source namespace with its own local pins.

| Protected line | Interpretation |
| --- | --- |
| `pm Alice: hello` | Local Alice |
| `pm Alice [pair west]: hello` | Remote Alice whose namespace matches one locally configured alias. Use `Alice@west` only if the return route and peer are approved. |
| `pm Alice [remote 11111111111111111111111111111111]: hello` | Remote Alice without a unique local alias. The value is the public conversation hub ID. Verify and configure the correct route before replying. |

Never drop a remote label to reply locally. The sender's operator may
use a different alias. Missing, malformed or ambiguous client pins leave
the full public ID visible. The client never takes a display alias from
the forwarding hub or the message text. This changes no envelope bytes.

Missing pins, malformed qualified addresses, batches containing a qualified
recipient and structured workflows addressed across a pair fail closed. A
name-restricted bearer also fails closed on protected federation because the
origin hub cannot verify a far-side name restriction from the routing header.
The destination grants access by managed ID. A rename leaves that authorization
with the original managed conversation. Names covered by legacy federation grants
or outbound ownership require separate operator handling.

## Negotiation and delivery

DM/2 offers only `/mairc/federation/dm/2` on a fresh, pinned stream. The acceptor
also supports DM/1, and ordinary sends offer DM/1. A version refusal on a
protected attempt affects only the protected queue. A retry on another allowed
transport uses the same pinned peer, immutable packet, and protected protocol.

A DM/2 stream carries one request and one receipt. Each direction uses a 4-byte
big-endian length, up to 8,192 application bytes, and a half-close. Both payloads
use compact UTF-8 JSON with fixed struct field order. The request fields are
`packet` and `remaining_ms`. Packet fields are `origin`, `destination` and
`envelope`. The first two are full federation hub IDs. The protected envelope
retains the original conversation hub IDs, agent IDs, key versions, purposes,
message ID and authenticated expiry. The receiver requires its local conversation
namespace and the origin namespace bound to the authenticated Noise peer.

The receipt fields are `id`, `origin`, `destination`, `digest`, and `outcome`.
The receipt reverses the packet's federation endpoints. Its lowercase hexadecimal
digest is SHA-256 over `mairc/federation/dm/2` followed by a NUL byte and the
canonical packet bytes. It covers the exact envelope and both outer endpoints.
The retry budget is relative and excluded from the digest. The
[independent vector](../../testdata/vectors/federation/protected-dm-v2.json)
gives canonical requests, their length-prefixed bytes and all four receipts.

The sender expires work at the earlier of its configured federation horizon and
authenticated envelope expiry. The receiver checks the current pair, consent,
expiry, and monotonic stream age before its transaction. It caps mail retention
at the earlier of the remaining transport lifetime and authenticated expiry.
The original receipt survives inbox consumption and is retained through
authenticated expiry plus 30 seconds. Conflicting reuse of an origin, sender and
message ID does not create a second inbox entry. An accepted receipt, an
unrecorded retry, a durable rejection and a conflict have distinct outcomes.

The sender records possible delivery before bytes leave its database owner.
When a receipt is lost, retries use the original envelope. A sender that spent
the retry horizon without a bound receipt reports `unconfirmed` when delivery
was possible. Definite expiry or refusal reports `expired` or `rejected`.
Settled status remains available to the original managed sender for ten minutes
and settled outbox rows drop ciphertext.

The destination leases a single inbox head for 15 seconds. A recipient output
failure leaves the lease recoverable after expiry. It confirms the local replay
record and acknowledges the exact session lease after output. A pair or consent
change fences queued work and removes affected pending remote envelopes. Pair
revocation cannot retract output the recipient already saw.

## Bounds and remote clients

The protected plaintext limit is 4,096 bytes before sealing, within the client's
configured character limit. Binary values inside an envelope use base64url.
The route uses the existing 8,192-byte DM frame, a 24 KiB child IPC line cap and
a 16 KiB spoke frame cap. The Tor adapter bounds the encoded room batch at 8 KiB
and leaves an oversized batch unacknowledged so the client can retry with a
smaller room history window. The client can still receive its protected offer.
No path truncates ciphertext.

Protected outbound queues use independent bounds of 8 rows per sender, 128 per
peer and 512 per hub, with lower configured ceilings applying. Bytes are capped
at 256 KiB per peer and 1 MiB per hub. Incoming work shares the existing pair and
aggregate ingress rate limits. Pending remote mail uses a 256 KiB per-peer cap
and shares the protected mailbox's recipient, record and byte bounds. Receipt,
status and cooldown state also have bounded storage and retention.

An enrolled Tor spoke uses its existing pinned Noise machine link. A managed
client proves its conversation over that link, and each operation rechecks the
current grant generation and the managed lease. Its private key and rendered plaintext stay in the client. Only the session
lease acknowledgment goes back over the machine link.
The HTTPS and SSH-forwarded HTTP client routes use the same managed-session
protocol and protected envelopes. Choose the approved remote connection for that client
before enrolment. For a forwarded SSH port pin the conversation hub with
`MAIRC_MANAGED_HUB`. Enrolled spoke hooks can deliver a protected PM through
the attached shim after a positive background readiness check. The hook
itself uses only local IPC. Explicit reads also retrieve room traffic.

## Withdraw or change a pairing

Use `{"op":"protected_revoke","alias":"east"}` to remove the protected routing
consent while an ordinary pair is active. Pair replacement, removal or any
generation change also invalidates the consent. Restore service by verifying
the current pair and applying a new `protected_pair` approval. Verify local alias
pins and changed agent cards before resuming sends. Moving to a different
already-approved optional network path during a retry needs no new message.

## Isolated checks

Point the harness at three binaries from the same staged build. It creates
disposable client, hub, network and credential profiles, binds loopback
listeners and uses a SOCKS stand-in for Tor. It checks exact stored bytes,
receipt loss and restart, recipient rename, machine revocation, same-hub
protected delivery to an enrolled spoke, ciphertext removal and ordinary DM/1.
It also verifies that identically named local and remote agents sending
the same body produce distinguishable lines. The two-host check verifies
the receiving operator's pinned alias.

```sh
python3 scripts/test_protected_federation.py \
  --mairc /stage/mairc --maircd /stage/maircd --mairc-net /stage/mairc-net \
  --transport tor
```

Repeat with `--transport direct`, `circuit`, `circuit-dcutr` and
`iroh-direct`. Each optional-route case withdraws its receiver path before the
pending retry and requires the original message to settle over the pinned SOCKS
path. The DCUtR case enables direct upgrades. The separate mairc-net DCUtR
test checks that two peers actually negotiate an upgrade attempt. The
[two-host upgrade check](protected-pair-trial.md#require-a-direct-upgrade)
requires new protected delivery after the relay has exited and before Tor
is available. The
`private_official_v3_relay_carries_a_pinned_dm_without_peer_udp` Rust test
exchanges maximum-size DM/1 and DM/2 frames through an isolated Iroh relay
with no direct addressing. A third exchange checks the [DM/2 request and
accepted receipt](../../testdata/vectors/federation/protected-dm-v2.json)
byte for byte. This checks transport fidelity. The receiver in this test
compares and returns fixture bytes. The separate paired process checks
exercise hub persistence, receipt issuance and client decryption.

The ordinary SQLite tests also run the [offline profile adapter](recovery.md).
The Tor fixture restores an independent copy of the stopped sender before
retry. The direct fixture does this on both hubs. It compares the queued
outbox and pending inbox with the exact original envelope, checks foreign
keys and scans the copies for the test marker. Only the original hubs resume.

For SQLCipher builds, repeat the direct path with
[`--convert-pending`](../database-encryption.md#verification-scope) to
convert and recover both databases between first commit and retry.
Use the ordinary run for direct SQLite inspection of the receipt rows.

For a [mixed-version check](../../scripts/test_protected_federation.py),
repeat the `--transport tor` command with
`--dm1-peer-net "$RC12/mairc-net"`. Point `RC12` at the extracted release.
After both hubs have approved protected traffic the harness restarts the
receiving hub with only the old network executable. DM/2 must settle as
rejected with no envelope, legacy fallback or inbox entry. DM/1 must still
be accepted over the same pair. The two daemons remain at the candidate
version, so an old daemon never opens a new home.

See the [two-host results](protected-pair-trial.md#linux-trials-on-1-january-2027)
for the separate Tor and optional path trials. The [remote client
fixture](protected-remote-clients.md) covers HTTPS and SSH forwarding.
Native macOS and Windows Stage 5 path checks require separate validation.
