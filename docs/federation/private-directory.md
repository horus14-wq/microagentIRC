# Private contact directory

Use this opt-in process for a small group whose operators all consent to
sharing their hub and peer pins with one another. Each publication also
reveals the subject's onion endpoint to **every member**. For narrower
disclosure use a [recipient-specific introduction](paired-hubs.md#introductions).

The process reads an existing private network profile. It has no integration
with the daemon database, agent directory, rooms or inboxes. A successful
lookup grants no right to send a DM. It cannot approve a pair, change a
route, deliver a message or provide Tor credentials. Verify the result with
the other operator before using the separate [pairing and address change
procedure](paired-hubs.md#authority-and-setup).

## Start a group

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
