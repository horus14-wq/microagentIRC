# A live relay for one approved pair

Use this opt-in path only after both hub operators and the relay operator
have agreed to the exposure below. Keep the [Tor pairing](paired-hubs.md)
in place. With no relay configuration the hub makes no connection to a
relay, opens no extra TCP port and attempts no hole punching.

## When to use it

| Path | Reachability and costs | What becomes visible |
| --- | --- | --- |
| Tor onion service | Both operators run Tor. Multiple hops can add latency and limit throughput. No dedicated forwarding host is required. | The peers can use onion addresses without exchanging their network addresses. |
| [Circuit Relay v2](https://github.com/libp2p/specs/blob/master/relay/circuit-v2.md) | Both hubs need outbound TCP access to one reachable host. Both must be online. The operator pays for traffic on both legs and the relay is a common failure point. | The relay sees both source addresses, peer IDs, timing and traffic volumes. It cannot decrypt the paired stream. |
| [Direct upgrade through relay](https://github.com/libp2p/specs/blob/master/relay/DCUtR.md) | Uses a live circuit to coordinate TCP dials. A successful direct path can reduce latency and relay bandwidth. Port remapping, firewalls and lack of TCP simultaneous open can defeat it. | The paired hubs learn each other's advertised addresses and can observe network addresses directly. The relay still sees reservations and initial setup. |

No throughput gains have been measured. Test on the actual networks
before relying on the path. Keep Tor alone when network location privacy matters.

## Configure a relay

Use a separate account and a fresh absolute identity profile. Run
`mairc-net init "$RELAY_PROFILE"` once. Exchange the resulting relay pin,
its numeric TCP endpoint and the two hub peer IDs over independently
authenticated channels. Use a specific local address and a reachable port.
Restrict access at the firewall where possible.

Start `mairc-net relay "$RELAY_PROFILE"` under a supervisor. Send one private
JSON line on stdin, at most 2,048 bytes including the newline. Replace the
placeholders with the two actual peer IDs.

```json
{"listen":"127.0.0.1:4500","peers":["PEER_A","PEER_B"]}
```

Keep stdin open. The only normal output is `ready 127.0.0.1:4500` with the
actual bound address. Port zero selects an ephemeral port for tests. Closing
stdin stops forwarding and drops all reservations. Extra input is an error.
Stop and restart with new pins to change the allowlist.

The process reads only its identity from the profile. It does not persist
reservations, keep delivery receipts, log traffic, queue payloads or provide a
mailbox. A disconnected recipient cannot collect a message later from the
relay. Only the sending hub owns delivery retries.

## Authorize the path at both hubs

On hub A, prepare the following private JSON with B's actual hub ID, Noise
pin and current local approval generation. Use the verified relay peer ID and
the address reachable from A. On B, use the corresponding approval for A.
Use an address literal, with brackets around an IPv6 address. The examples
use loopback for isolated testing.

```json
{
  "version": 1,
  "relay": {
    "relay_id": "RELAY_PEER_ID",
    "address": "127.0.0.1:4500",
    "peers": [
      {
        "pair": {
          "hub_id": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
          "peer_id": "PEER_B",
          "generation": 1
        }
      }
    ]
  }
}
```

Install the paths file using `mairc-net paths "$PROFILE" < "$PRIVATE_JSON"`.
Supply `--net-paths "$PROFILE/paths.json"` alongside the existing network
flags on `maircd`. For the standalone hub controller use
`mairc-net hub PROFILE LOOPBACK SOCKS --paths /absolute/path/to/paths.json`.
Protect the source file as well. Keep it outside Git.

The private configuration authorizes one pair on this relay. Each side
must still have the matching active route. Changing the generation or
revoking the pair invalidates the path. To remove this option, stop supplying
the paths file or remove its relay section and restart the supervisor.
Revocation of hub authority and termination of the relay service are separate
operations. Stop both endpoint adapters to tear down any existing direct link.

### Optional hole punching

Omit `dcutr` for relay-only operation. To opt in at both ends, add this
member next to `pair` on A and swap the ports on B.

```json
{
  "dcutr": {
    "listen": "127.0.0.1:4501",
    "advertise": "127.0.0.1:4501",
    "remote": "127.0.0.1:4502"
  }
}
```

Use a specific local interface and nonzero port for `listen`. Relay and
direct addresses must be unicast. IPv4-mapped, scoped and link-local IPv6
addresses are refused. Supply the externally observed mapping in `advertise`
and the other operator's approved mapping in `remote`. All three must use
the same IP family. No interface
enumeration, Identify service, public address lookup or port mapping is
enabled by the adapter. The endpoint shares only its configured candidate
during DCUtR negotiation. A second candidate, a changed port or a mismatched
peer ID blocks the proposed dial. Refresh mapped addresses through the
operators if they change. This trades automatic NAT discovery for explicit
control of every allowed destination.

## Bounds and failure handling

- The relay permits eight pending inbound handshakes and two established
  Noise connections, one per approved peer. Each can hold one renewable
  ten-minute reservation. The service limits all circuits to two total,
  including at most two involving a given peer.
- Each circuit has a 120-second timer and a 1 MiB forwarding threshold
  across both directions. The pinned library checks bytes between buffered
  copies. Allow for the final buffered writes and protocol overhead when
  sizing host traffic. These limits apply to the circuit, shared by its
  streams. Direct links bypass the relay's traffic budget.
- The library applies separate token buckets to reservations and circuit
  creation. Each starts with 30 tokens per peer and 60 per source IP,
  replenishing one every 120 and 60 seconds respectively. A restart clears
  in-memory state.
- An endpoint permits four established connections, up to three per peer,
  four concurrent stream openings, 16 Yamux streams per connection and
  eight concurrent inbound stream negotiations per connection. Transport
  setup has an eight-second timeout and stream opening has ten seconds.
  A closed reservation listener retries after ten seconds. The 30-second
  idle timeout applies once no stream or protocol handler, including a
  reservation or DCUtR, is keeping the connection open.
- The pinned DCUtR library retains state for each attempted upgrade. Each
  activation of an approved route processes at most 1,024 DCUtR negotiation
  results, including failures. At the limit, new circuits omit DCUtR.
  Existing connections continue and the relay remains available. Restarting
  the supervised endpoint or reactivating the route resets this limit.
- Noise checks the pinned relay and authenticates the hub-to-hub connection.
  The inner application handshake checks the paired hub again before
  accepting a DM. A successful direct upgrade carries subsequent streams.
  Existing streams finish on their original connection. A failed direct
  listener bind or upgrade leaves the circuit usable. An unavailable path
  falls back to Tor during opening. After a send, the ordinary DM lease,
  retry and deduplication rules apply.

For an isolated check run
`python3 -I scripts/federation/test_relay.py --binary /absolute/path/to/mairc-net`.
It uses temporary identities, a loopback-only service and a rejecting SOCKS
proxy. It checks that a pending receipt survives activation of a direct
listener for a different pair. The Rust relay tests also observe a
negotiated DCUtR dial on loopback.
In the [two-host trial](optional-paths.md#two-host-trial-on-31-december-2026)
the upgraded connection carried new DMs after the relay stopped. These
checks use private addresses. Public NAT traversal can still fail.
