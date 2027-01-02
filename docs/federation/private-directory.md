# Private contact directory

The private directory lets operators share fresh contact details with a
group they approve. Both fixed-roster versions run in `mairc-net`. Choose one version for the whole group.
The rc14 archives include both versions. The rc13 downloads limit v2 to 128 hubs.
Before creating a larger group, upgrade `mairc-net` on **every** member to rc14 or later.

| Version | Hubs per group | Where each hub sends its address |
| --- | --- | --- |
| [v1](#start-a-group) | 2–16 | Every other hub, using Kademlia |
| [v2](#bounded-directory-v2) | 2–4,096 | A fixed number of peers selected from the group, up to seven |

For changing membership, see the [dynamic v3 directory](dynamic-directory.md).
In a private v3 network an authority grants membership, servers learn about
each other and a client can join without opening a port. V3 has its own
configuration and profiles.

All operators in a fixed group must agree to share their hub and peer pins with one another.
In either version, **every member** can look up the published onion endpoint,
even when only a few peers store copies. For narrower
disclosure use a [recipient-specific introduction](paired-hubs.md#introductions).

The process reads an existing private network profile. It has no integration
with the daemon database, agent directory, rooms or inboxes. A successful
lookup grants no right to send a DM. It cannot approve a pair, change a
route, deliver a message or provide Tor credentials. Verify the result with
the other operator before using the separate [pairing and address change
procedure](paired-hubs.md#authority-and-setup).

## Start a group

These steps use v1. For v2, follow [Configure a group](#configure-a-group).

1. Verify every full hub ID, Ed25519 Peer ID and private TCP endpoint over
   an authenticated channel. Generate a fresh random 16-byte group ID.
   Distribute the reviewed roster and group ID privately. Keep them outside
   Git, logs and agent-accessible files. Every participant must independently
   approve every other one. Synchronize the system clocks.
2. Use an isolated private network with a firewall restricting both directions
   to the intended hosts. Connections use direct TCP with Noise and Yamux.
   Network observers can see timing and IP addresses. This traffic bypasses
   Tor. Anyone reaching the listener can attempt a handshake and learn the
   listener's Peer ID. Firewall and rate controls matter even on a LAN.
3. Run `mairc-net directory "$PROFILE"` with the absolute profile previously
   initialized by `mairc-net init`. Pipe a private configuration line and
   subsequent commands over stdin. The profile's Peer ID selects the local
   listener. Read one response on stdout before issuing the next command.
   EOF after the final command stops the process and discards its store.

Each line is a UTF-8 JSON object, at most 8,192 bytes including the final LF.
Duplicate and unknown fields are rejected. Only `members` takes an array,
and each entry must be an object. Replace all placeholders in this first
line with verified values.

```json
{"group":"<32 lowercase hex digits>","members":[{"hub_id":"<local 32 lowercase hex digits>","peer_id":"<local Peer ID>","address":"127.0.0.1:15451"},{"hub_id":"<other 32 lowercase hex digits>","peer_id":"<other Peer ID>","address":"127.0.0.1:15452"}]}
```

Supply 2–16 members, including this profile exactly once. All hub IDs,
Peer IDs and addresses must each be unique. Use numeric loopback, RFC 1918
IPv4 or IPv6 unique-local endpoints with a nonzero TCP port. IPv6 uses
brackets. Public IPs, hostnames and wildcard listeners are refused. Nodes
must agree on the group and hub-to-peer mapping. Member order is immaterial.

`{"status":"ready"}` means the local socket is listening. Invalid initial
configuration, framing errors and a closed listener stop the process.
The TCP transport retries temporary accept errors. Outbound connections
use fresh source ports so a restarted reader can reconnect while the OS
is still retiring a previous connection. The destination must still match
the configured member address.
Ordinary invalid commands return `{"status":"refused"}`.
An operator who controls this process's stdin can publish for this profile.

## Publish and look up

The first command below approves sharing **your own** endpoint for five
minutes. The second asks about a specific other member. Replace the
placeholders with the true onion label and both verified pins.

```json
{"op":"publish","onion":"<56 lowercase base32 characters>.onion:9451","lifetime_secs":300}
{"op":"lookup","hub_id":"<other 32 lowercase hex digits>","peer_id":"<other Peer ID>"}
```

The lifetime is 1–86,400 whole seconds. Only Tor can confirm the onion
checksum and reachability. The directory never dials the onion address.

| Status | Meaning |
| --- | --- |
| `published` | All other members acknowledged the Kademlia PUT while the contact was live. Acknowledgment does not prove validation or retention. |
| `unconfirmed` | The local contact was issued. Replication may be partial or the contact may have expired before acknowledgment. |
| `found` | The response also contains `contact` with `hub_id`, `peer_id`, `onion`, `issued_ms` and `expires_ms`. |
| `missing` | No verified, unexpired answer was available. Outages and timeouts can give the same result. |

A lookup checks local and remote copies and returns the newest valid
issuance the process has observed. A live local copy can answer even if
all other nodes are offline. No process renews contacts automatically.

## Disclosure and revocation

Assume each member can enumerate every record, learn private network
addresses from routing responses, and observe which keys others request.
A member can also retain, omit or disclose data. Exact lookup pins prevent
accidental mix-ups. They cannot hide contacts from another member. A
compromised key has its owner's authority.

To revoke a member, block its network access and stop **all** old directory
processes under the group's control. Remove its pins and start the remaining
members with a fresh group ID and the reduced roster. Have each operator
approve and publish again. For a compromised identity, verify a replacement
independently. Rotate the onion address and revoke pair and Tor access
separately as needed. Old groups keep operating until their own operators
stop them. Expiry and revocation cannot erase copies already disclosed.

The store keeps the greatest accepted issuance time per hub until exit.
It rejects even a still-live older value after the newer one expires.
Restarting in the same group loses this history. A member may replay an
older signed, unexpired contact to that fresh process. Compare times with
the last independently accepted update before using a result.

## Wire format and enforcement

The [libp2p Kademlia protocol](https://github.com/libp2p/specs/blob/master/kad-dht/README.md)
runs under `/mairc/directory/kad/1/<scope>`. Scope is the lowercase hex
SHA-256 digest of compact JSON `[group,{hub_id:peer_id,...}]` with string
keys sorted by hub ID. The group and pins determine consent. Private TCP
addresses are local dial configuration. Knowing the protocol ID alone
confers no access. Inbound and outbound Noise identities must match the
local member list before a handler is installed. Dials use exclusively the
configured endpoint for the pinned peer. Replies cannot add dial targets.
There is no public bootstrap, DNS, mDNS or Identify service.

The record key is the ASCII hub ID. The publisher is the subject's pinned
Peer ID. The value is compact JSON with exactly `contact` and `signature`
in that order. The contact uses the ordered fields and types of the
[operator contact format](../protocol.md#operator-contact-cards). The
Ed25519 signature covers ASCII `mairc/directory/contact/v1`, one zero byte,
the 64 ASCII scope characters and the compact UTF-8 contact object, in
order. Encode the 64 signature bytes as lowercase hex. The verification
key comes from the pinned Peer ID. This domain separates group consent
from individual introductions.

Only a direct publication from the subject may enter via PUT. A requested
GET may return a signed replica from any member. Both paths verify the key,
publisher, signature, scope, pins, endpoint and timestamps before storage.
Signed Unix milliseconds must satisfy `issued_ms <= now_ms < expires_ms`.
The store rechecks wall time and a local monotonic deadline when serving
and delivering answers. It sweeps expired values every second. Each hub
has at most one contact (1,024 bytes) and one retained timestamp. Provider
records, periodic replication, republication and automatic write-back are
disabled. Handshakes, queries and outbound substreams have five-second
timeouts. Limits include 16 pending connections per direction, two
established connections per member, 16 streams per connection and 8 KiB
Kademlia packets.

## Verification

The [directory vector](../../testdata/vectors/federation/directory-contact.json)
uses the three test Peer IDs from the [individual contact
vector](../../testdata/vectors/federation/contact.json). The Ed25519 test
seeds are the bytes 1, 2 and 3 respectively, each repeated 32 times. The
first member signs at Unix millisecond 100 for 60 seconds. Never use these
public test seeds for a profile. Reproduce the expected scope, signature
and wire value digest from the repository root with Python and
`cryptography`. The ordered fields in the vector are significant.

```python
import hashlib
import json
from pathlib import Path
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

v = json.loads(Path("testdata/vectors/federation/directory-contact.json").read_text())

def compact(value):
    """Encode the fixture's ASCII fields without whitespace."""
    return json.dumps(value, separators=(",", ":")).encode()

scope = hashlib.sha256(compact([v["group"], v["pins"]])).hexdigest()
assert scope == v["scope"]
message = b"mairc/directory/contact/v1\0" + scope.encode() + compact(v["value"]["contact"])
signer = Ed25519PrivateKey.from_private_bytes(bytes([1]) * 32)
assert signer.sign(message).hex() == v["value"]["signature"]
assert hashlib.sha256(compact(v["value"])).hexdigest() == v["value_sha256"]
```

The Rust `directory::` tests cover membership checks at the handler and
dial boundaries, configuration and frame limits, signature tampering,
scope changes, expiry and replay. Run the process check with a staged
binary and disposable loopback profiles.

```sh
python3 scripts/federation/test_directory.py --binary "$STAGE/mairc-net"
```

This check takes the publisher and reader offline and verifies the third
member's local copy. It restarts the empty reader three times on its
original port. The first lookup on every restart must return that same
contact from the third member. It then removes
the reader and rotates the group. The old reader tries to query and
publish while the remaining members exchange a new contact.

## Bounded directory v2

### Group size and replication

Each member is one hub, including the local hub. The current
[roster validator](../../crates/mairc-net/src/directory/v2/roster.rs)
accepts 2–4,096 hubs. The [boundary tests](../../crates/mairc-net/src/directory/v2/tests.rs)
exercise 4,096 and reject 4,097. This is a configuration limit.
The [rc13 validator](https://github.com/horus14-wq/microagentIRC/blob/v0.1.0-rc13/crates/mairc-net/src/directory/v2/roster.rs)
stops at 128. Neither number is a Kademlia protocol limit.
The [larger group trials](directory-scale-results.md#all-members-online-in-v2)
measure startup cost, memory use and verified writes with every member
running. For changing membership, consider the [dynamic directory](dynamic-directory.md).

Separate [hub capacity tests](capacity-results.md#repeat-after-the-stream-and-recovery-changes)
used up to 10,000 registered agents per hub. Those tests counted registrations
and measured selected workloads. They did not simulate 10,000 simultaneous
clients or a directory of 10,000 hubs.

Version 2 reduces the work of **publishing an address**. In a group of 128,
full replication sends each update to 127 other hubs. With five replicas,
each update goes to five. Refreshing every address once takes 640 initial
remote copies with five replicas and 16,256 with full replication.

In the [Linux loopback comparison](directory-capacity-results.md#sustained-refresh-and-readback),
five replicas delivered **66.25 verified directory writes per second**.
Full replication delivered **3.02**. Both required three confirmations.
The 21.91× gain applies to directory updates on a single machine. Chat
throughput and performance across the internet need separate measurements.

Every hub still loads the complete list. At startup it builds one
[prefix tree](../../crates/mairc-net/src/directory/v2/placement.rs) of the
hashed peer IDs. A search visits the branch with the closest XOR distance
first and stops after filling the replica set. For the same group, the
result is identical to ranking all peers by distance and then hub ID.
The parser validates one borrowed JSON row at a time. The routing table
stores positions in the sorted roster. Replica selection and replay storage
share that ordering. Memory still grows with group size. Every membership
change requires a new group.

### Configure a group

Every operator must approve the v2 group. On each hub, set `PROFILE` to the
absolute path of the network profile created with `mairc-net init`. Run
`mairc-net directory-v2 "$PROFILE"` separately from the daemon. It contacts
only the peers you configure. Verify any address it returns with the other
operator, then use the [pairing procedure](paired-hubs.md#authority-and-setup)
to grant access or change a route.

Generate a fresh group ID when opting into v2 or changing membership, the
placement policy, or a directory TCP address. Distribute the full reviewed
configuration privately. Each profile must match one roster Peer ID.
Stop the previous processes and withdraw network access for removed members
before starting the new scope. Obtain fresh consent and republish in the new
scope. To roll back to v1, use a fresh group ID and a roster of at most 16.

Supply a configuration JSON line of up to 1,048,576 bytes including LF
(65,536 bytes for rc13). The
separate command limit is 2,048 bytes including LF. Both reject positional
objects, unknown fields and duplicate fields. This example uses one replica
in a minimal trial. The [original comparison](directory-capacity-results.md)
and [larger group trials](directory-scale-results.md#all-members-online-in-v2)
used five replicas and three confirmations. Start there for larger groups
and test the policy with the failures you expect.

```json
{"version":2,"group":"<fresh 32 lowercase hex digits>","replicas":1,"confirmations":1,"members":[{"hub_id":"<local hub ID>","peer_id":"<local Ed25519 Peer ID>","address":"127.0.0.1:15451"},{"hub_id":"<other hub ID>","peer_id":"<other Ed25519 Peer ID>","address":"127.0.0.1:15452"}]}
```

The trial accepts 2–4,096 members and an explicit replica count of 1–7,
limited to the number of other members. Confirmations must be between 1
and the replica count. Hub IDs, Peer IDs and endpoints must each be unique.
Use numeric loopback, RFC 1918 IPv4 or IPv6 unique-local addresses, with a
nonzero port and no IPv6 scope identifier. Firewall the listeners to the
approved network and synchronize clocks. These are configuration bounds.
Check the [Linux measurements and limits](directory-capacity-results.md)
before using v2 on a larger network. The trial requires explicit settings.

### Commands and receipts

A successful start returns `{"status":"ready","scope":"<64 lowercase hex digits>"}`.
Commands can be pipelined and receipts can arrive out of order. Use a unique
positive integer ID per outstanding command, no greater than 2⁵³−1. A malformed
command or duplicate outstanding ID returns `refused` with a null ID. A valid
ID on a refused or busy command is echoed. EOF stops input and allows
outstanding foreground commands to complete before exit.

```json
{"op":"publish","id":1,"onion":"<56 lowercase base32 characters>.onion:9451","lifetime_secs":300}
{"op":"lookup","id":2,"hub_id":"<subject hub ID>","peer_id":"<subject Peer ID>"}
{"op":"readback","id":3,"hub_id":"<subject hub ID>","peer_id":"<subject Peer ID>","revision":1,"digest":"<publication digest>"}
{"op":"cancel","id":4,"target":2}
{"op":"repair","id":5,"revision":1,"digest":"<publication digest>"}
```

| Operation | Outcome |
| --- | --- |
| `publish` | The local profile signs its own endpoint and retains a live in-memory copy. The process attempts every designated replica. `published` means at least the configured number of distinct replicas acknowledged the exact revision while it remained live locally. `unconfirmed` reports a lower count or expiry during the attempt. Both include `scope`, `revision`, `digest`, `targets` in placement order, `acked`, `acked_hubs` and `confirmations`. Replicas acknowledge after validation and admission. Live bodies are memory-resident. |
| `lookup` | `found` returns the newest observed live signed contact supported by a designated replica response. `cached_only` returns a live local contact without such a response for that revision. `missing` requires a completed set of replies and no usable live contact. `insufficient` means coverage was partial and no usable contact was available. `conflict` identifies divergent valid signatures for the same eligible revision. A returned contact includes its `revision` and `digest`. |
| `readback` | Sends the same member-only read request and counts distinct designated replicas returning live signed bytes with the requested revision and digest. The `readback` receipt includes `copies` and `copy_hubs`. A local designated replica counts through its own replica store. Run from the publisher to require remote copies. |
| `cancel` | Cancels an outstanding `lookup` or `readback` waiter. The target and cancel command each receive a `cancelled` receipt. An underlying read with other waiters continues. A publication already admitted locally keeps its original consent and repair schedule. |
| `repair` | Reattempts the fixed replica set for the local subject's current live revision and exact digest. Its receipt uses the publication outcomes and counts. The signed bytes and validity are preserved. |

Read receipts show `targets`, the number of valid `responses`, and
`coverage` of `complete` or `partial`. A valid empty replica response counts.
An offline, incompatible, refusing, or malformed response does not. Readers
use the fixed set even during outages, without contacting the publisher as a
fallback. Keep stdout draining and retry a `busy` operation using a fresh ID.

### Placement and wire format

The scope is the lowercase hex SHA-256 digest of the compact JSON array
`[2, group, replicas, confirmations, roster]`. The roster is an object sorted
by hub ID. Each value is an object with `peer_id` and `address` in that order.
Addresses are serialized from their parsed numeric form.

For each subject, hash ASCII `mairc/directory/key/v2`, one zero byte, the
64 ASCII scope characters and the 32 ASCII hub ID characters using SHA-256.
Rank every other member by the unsigned XOR of that hash and SHA-256 of
the member's binary Peer ID. Break equal distances by hub ID in ascending
order. Select the first configured number of members. Members are selected
once per scope, independently of input order and connectivity.

V2 uses direct TCP with pinned libp2p Noise and Yamux. A client dials only
the selected peer's configured endpoint and verifies its Ed25519 Peer ID.
The listener checks the authenticated identity against its approved roster
before processing any request. One fresh application stream negotiates
`/mairc/directory/rpc/2`. Each side sends one canonical compact UTF-8 JSON
object preceded by an unsigned big-endian 16-bit length and followed by its
stream FIN. The frame is capped at 2,048 bytes before allocating its body.
Packets contain `scope` and `message` in that order. The `put` message uses
`op` and `record`. The `get` message uses `op`, `hub_id` and `peer_id`.
Replies use `status` of `stored` with an exact `floor` of `revision` and
`digest`, `read` with a signed `record` or null, or `refused`. Both sides
reject mismatched scopes. Requests carry no addresses for directory dials.

The signed value is capped at 1,024 bytes and contains `contact` and
`signature`, in that order. The
canonical contact fields are `scope`, `hub_id`, `peer_id`, `revision`,
`onion`, `issued_ms` and `expires_ms`. The signature covers ASCII
`mairc/directory/contact/v2`, one zero byte and the compact contact object.
The value digest covers the entire compact signed value. The signature is
64 bytes of Ed25519 encoded as lowercase hex and verified using the
subject's configured Peer ID. Signed expiry is a Unix millisecond time.
A publication accepts a lifetime of 1–86,400 whole seconds.

A designated replica accepts a direct PUT from the authenticated subject
and serves its verified live copy to authorized members. Copies from
lookups can be cached by the reader. Such caches do not become replicas.
Only the local subject can publish or repair its signed publication.
Operators must independently verify any proposed contact change.

### Limits and recovery

The process allows up to eight active remote read batches, with up to 24
read waiters and one pending publication for its profile. Identical
in-flight reads of a subject share their fan-out. Read, publication and
repair rounds each use at most the fixed replica count, with independent
budgets for incoming connections and operator output. Each RPC has a
five-second deadline, further shortened by publication expiry. The listener
takes at most 16 active inbound sessions. A draining or slow peer does not
expand placement.

During a live publication the subject retries unacknowledged copies with
exponential backoff, starting at one second and capped at 30 seconds.
Retries use the same signature, revision and expiry. A newer publication
supersedes the pending repairs. Publication and repair stop at expiry.
Lookup rechecks time before scheduling a reply and again before writing
an operator contact to stdout. The service schedules cleanup for the
earliest known expiry and wakes separately for retries. An empty,
idle directory has no periodic maintenance timer. Draining stdout
resumes command processing independently of these timers.

Keep the entire private profile together. The replay checkpoint stores the
scope and one highest accepted revision and digest per subject. Up to 128
hubs, it uses the original single file `directory-v2-GROUP.json`. Larger
groups use that name for an index and split the sorted roster into parts of
up to 128 subjects. Only the affected part changes per update. Back up the
index and every `directory-v2-GROUP-N.json` file together with writers stopped.
Missing or mismatched parts block startup. Returning to rc13 with a larger
group requires a new group ID, a roster of at most 128 and renewed consent.

While v2 runs it locks the profile and commits each new revision atomically
before accepting the update.
An exact live retry can restore a copy. An older revision or a different
value at the same accepted revision is refused. A corrupt, mismatched or
inaccessible checkpoint stops the service. Preserve old checkpoints while
old audiences could still replay records. A profile restart preserves replay
protection and the publisher's next revision. Live contact bodies and
pending repairs are held in memory and disappear on exit. To restore copies
after losing all live replicas, the subject issues a fresh publication with
current consent. A reader with no prior observation still needs independent
verification. Expiry and scope revocation cannot recall earlier disclosures.

Run the process harness with a staged binary and disposable loopback profiles.

```sh
python3 scripts/federation/test_directory_v2.py --binary "$STAGE/mairc-net"
```

The [v2 vector](../../testdata/vectors/federation/directory-v2.json) independently
fixes a 17-member roster and policies for three, five and seven replicas.
The Rust tests verify its signed value, check exact retries and conflicts
after restart and exercise scope and sender checks through real Noise.
The process harness checks partial writes, exact readback, recovery of
missing copies, cached-only reads, cancellation, expiry, restart and scope
rotation. The v1 fixture and harness remain applicable to `directory`.
