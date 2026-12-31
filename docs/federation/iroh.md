# Optional Iroh paths for paired hubs

Use this for isolated staging when both owners can verify an extra endpoint
key and want to try QUIC. With no Iroh section the supervisor starts no Iroh
endpoint. Keep the existing [approved pair and Tor setup](paired-hubs.md)
for authorization and fallback. No spoke, room, roster or discovery service
is added.

## Choose the disclosure boundary

The choice applies to every peer in the Iroh section.

| Mode | Local settings | Peer setting | Who can observe the connection |
| --- | --- | --- | --- |
| Direct only | `allow_direct: true`, numeric UDP `bind`, no relay | Numeric UDP `direct` | Both hosts and networks on their path can see their IP addresses. |
| Relay only | `allow_direct: false`, no bind, one HTTPS `relay` | Omit `direct` | The relay can link endpoint IDs, source addresses, timing and traffic volume. Its DNS name is visible to the configured resolver. |
| Both | `allow_direct: true`, numeric UDP `bind`, one HTTPS `relay` | Optional numeric UDP `direct` | Both disclosures apply. Iroh can use either path and can try direct connectivity even when the initial connection uses the relay. |

Direct mode permits Iroh to exchange IP candidates and try additional UDP
paths. The configured addresses constrain initial contact. They do not pin
the network path for the lifetime of a QUIC connection. Iroh may exchange
candidates **before** application code can reject the remote TLS identity.
The listener checks the initial source against an approved UDP socket or
the configured relay and peer ID first. It requests QUIC address validation
for direct arrivals. A replacement host at an approved address could still
learn address information. Use relay-only mode to disable both IPv4 and IPv6
peer sockets, or leave Iroh disabled to keep these connections on Tor.

With a relay, both operators choose the same canonical HTTPS origin, such as
`https://relay.example.org/`, with a trailing slash and no credentials, path
prefix, query or fragment. Its certificate must chain to the embedded
[WebPKI roots](https://github.com/n0-computer/iroh/blob/21eba9a79aacee3542db5ca2e820c8414e36f26f/iroh-relay/src/tls.rs).
Use a relay that supports [protocol V3](https://docs.rs/iroh/1.7.0/iroh/endpoint/struct.Builder.html#method.min_relay_protocol_version)
or newer, configured for its advertised URL. Restrict access on the relay.
This adds a separate service, certificate renewal and availability monitoring.
Expect HTTPS latency probes and a persistent connection to that relay, even
when no messages are pending. The adapter disables QUIC address discovery
at the relay, captive portal checks and Iroh's public fallback DNS servers.
Resolving the selected relay name uses system-configured nameservers.

The [endpoint builder](https://docs.rs/iroh/1.7.0/iroh/endpoint/struct.Builder.html)
uses the minimal TLS preset, clears address lookups and removes the default
wildcard sockets. No n0 relays, DNS endpoint publication, DHT, multicast,
address resolver for peer IDs or automatic port mapping are enabled. The
[upstream handshake notes](https://github.com/n0-computer/iroh/blob/21eba9a79aacee3542db5ca2e820c8414e36f26f/iroh/src/endpoint/hooks.rs)
explain the ordering of address exchange and application admission.

## Configure both ends

Start with an initialized private network profile on each staged host.
Use absolute paths. Keep keys and path files outside source control.

```sh
mairc-net iroh-init "$PROFILE"
```

This prints the public Endpoint ID and persists a separate Ed25519 identity
under `$PROFILE/iroh`. Repeating the command returns the same ID. Verify each
other's full hub ID, Noise Peer ID, public Endpoint ID and network choices
over an independent authenticated channel. Check the current local pairing
generation via operator `status`.

This loopback example shows the file for A. Substitute complete lowercase
64-hex Endpoint IDs, a 32-hex hub ID, the Noise Peer ID and the correct
generation. On B reverse the two addresses and endpoint IDs and use A's
pair record. Bind and direct addresses must be distinct, non-wildcard
numeric addresses in the same IP family with nonzero UDP ports.

```json
{
  "version": 1,
  "iroh": {
    "endpoint_id": "<A endpoint ID>",
    "allow_direct": true,
    "bind": "127.0.0.1:41001",
    "relay": null,
    "peers": [
      {
        "pair": {
          "hub_id": "<B full hub ID>",
          "peer_id": "<B Noise Peer ID>",
          "generation": 1
        },
        "endpoint_id": "<B endpoint ID>",
        "direct": "127.0.0.1:41002"
      }
    ]
  }
}
```

Write the complete private configuration and add `--net-paths "$PROFILE/paths.json"`
to the [staged daemon command](paired-hubs.md#authority-and-setup).

```sh
mairc-net paths "$PROFILE" < "$PRIVATE_CONFIG"
```

To replace an endpoint pin, stop the staged supervisor and verify the new
public facts with the other owner first. Update the exact endpoint ID and
any changed address in both private configurations. For a local key change,
move the old private Iroh directory to protected offline storage before
initializing a new one. Never copy the Noise key into the Iroh directory.
If the Noise key changes, complete the regular pair replacement procedure
and use the resulting generation. Reinstall the files and restart. No
observed address or failed handshake updates a pin. To disable Iroh,
omit the section or stop passing the paths file and restart.

Withdrawing an active pairing cancels its pending work. If a replacement
listener needs the same UDP port while the old QUIC driver is stopping,
the adapter retries that exact bind four times with 440 ms total backoff.
A persistent address conflict leaves the Iroh path unavailable. Check the
port owner and restart once the approved address is free.

## Delivery and evidence

Each attempt uses one bidirectional QUIC stream with ALPN
`mairc/federation/iroh/1`. A matching TLS endpoint selects a single expected
Noise peer. The existing Noise, Yamux and `/mairc/federation/dm/1` negotiation
must then succeed. Opening failure can use the existing Tor route. After
handoff the daemon retains the usual acknowledgment, retry and inbox
deduplication state. A failed or canceled exchange causes subsequent
authorized attempts for that generation to prefer Tor for two minutes.
A failed transfer never grants a new pairing.

Run the process check against a staged binary only.

```sh
python3 -I scripts/federation/test_iroh.py --binary "$STAGE/mairc-net"
```

The check uses disposable profiles, two loopback UDP sockets and a loopback
SOCKS stand-in. It times one 8,192-byte request and reply in each direction,
including opening the path. It withdraws and immediately restores the
same listener and checks another transfer. It checks zero SOCKS requests
on successful QUIC exchanges and one fallback apiece for a changed generation
and a substituted endpoint pin.

The Rust suite checks the first TLS handshake and runs the official
Iroh relay server on loopback. Two test endpoints trust its ephemeral
certificate, disable peer UDP, pin each other's identities, negotiate
Noise and DM v1, and exchange 8,192 bytes in each direction. This test
leaves the deployed trust roots unchanged. Check a deployed relay's
certificate and reachability separately.

The [earlier Tor proof](transport-proof.md#two-network-result-on-29-december-2026)
observed 508–10,604 ms SOCKS setup across two staging networks. The loopback
test has a different workload and network. Treat its timings as a functional
baseline only. The [two-host trial](optional-paths.md#two-host-trial-on-31-december-2026)
measured DM acceptance through Tor and direct QUIC on the same pair.
Before changing a deployment, compare cold opens, failure and
fallback rates and end-to-end DM acknowledgment times on the same approved
hosts. Include the cost of maintaining the extra keys and any relay.
