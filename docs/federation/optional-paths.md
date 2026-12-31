# Optional connections between two paired hubs

Start with two disposable [paired hubs](paired-hubs.md#authority-and-setup).
Keep their Tor services, client authorizations and SOCKS addresses in place.
Without a paths file on the command line each hub keeps using Tor. These
options apply only to a paired hub's one-hop private messages. Joining a
machine, joining a room and running local chat work as before.

| Situation | Operator choice | Additional disclosure |
| --- | --- | --- |
| One hub has a reachable TCP port | [Direct Noise](#direct-tcp) | The dialing hub learns the offered address. The listener sees its source address. |
| Both can reach a trusted third machine | [Live Circuit Relay v2](relay.md) | The relay sees network addresses, identities, timing and volume. Optional DCUtR discloses addresses to the pair. |
| Both want independent QUIC endpoint keys | [Iroh](iroh.md) | Direct mode exposes IP addresses. A selected HTTPS relay can associate its clients. |
| A private group needs updated onion contacts | [Member directory](private-directory.md) | Every group member can read every published contact. Run this separately from DM transport. |

Choose one optional transport per pair. Keep Tor alone if the address
disclosure is unacceptable. A connection attempt may reveal an IP address
even when authentication fails. An expired or withdrawn permission cannot
erase information an operator or a network has already observed.

## Direct TCP

Here hub A wants to dial B. B chooses one listener port. A need not open
an extra port. Configure the reverse direction separately if needed.

1. Verify the full hub and Noise Peer IDs over an authenticated channel.
   Use `mairc-net peer "$PROFILE"` to check each operator's own Noise ID.
   Read each local generation from operator `status`. The two generations
   can differ. Use the generation on the machine where the file will live.
2. On B, grant A's pin incoming access. Use a specific numeric local address.
   Keep the example on loopback for a same-host test. For a real deployment
   arrange reachability and restrict the firewall to the intended traffic.

   ```json
   {
     "version": 1,
     "direct": {
       "listen": "127.0.0.1:9452",
       "peers": [{
         "pair": {"hub_id": "A_HUB_ID", "peer_id": "A_NOISE_PIN", "generation": 1},
         "accept": true
       }]
     }
   }
   ```

3. On B, make a short-lived signed offer for A. Substitute B's own hub
   ID and the recipient's Noise pin. The advertised port and address may
   differ from B's listener behind a port forward. Keep the file private.

   ```sh
   umask 077
   mairc-net direct-offer "$PROFILE" > "$OPDIR/offer.json" <<'JSON'
   {"hub_id":"B_HUB_ID","recipient_peer":"A_NOISE_PIN","address":"127.0.0.1:9452","lifetime_secs":3600}
   JSON
   ```

4. Give the signed offer to A privately. Verify the intended address,
   expiry and identity before adding it. A signature identifies the issuer.
   The operator must still decide whether dialing this address is appropriate
   from A's network. In A's file replace the empty `offer` object below
   with the complete JSON object from B, including the signature.

   ```json
   {
     "version": 1,
     "direct": {
       "peers": [{
         "pair": {"hub_id": "B_HUB_ID", "peer_id": "B_NOISE_PIN", "generation": 1},
         "accept": false,
         "offer": {}
       }]
     }
   }
   ```

The [offer format](../protocol.md#direct-address-offers) permits 1–86,400
seconds. Check clocks on both hosts. B can keep accepting other approved
peers on the same listener. The expiry applies to new dials by A. B must
remove its own listener permission to stop accepting that pin.

## Install, activate and withdraw

On each hub, prepare the complete private JSON document outside the
repository, then run the following commands using the isolated environment
and absolute paths from the [pairing procedure](paired-hubs.md#authority-and-setup).
Stop the old staged supervisor before starting the new one.

```sh
mairc-net paths "$PROFILE" < "$PRIVATE_JSON"
maircd --admin-socket "$OPDIR/control" --admin-credential-file "$OPDIR/key" \
  --net-executable "$STAGE/mairc-net" --net-profile "$PROFILE" \
  --net-listen "$LOOPBACK_TARGET" --net-socks "$LOOPBACK_SOCKS" \
  --net-paths "$PROFILE/paths.json"
```

The first command reads through EOF, validates the whole file, and
atomically replaces `paths.json` under the private profile. Success is
silent. Unix requires a 0700 owner directory and a single-link 0600 file.
Windows uses the existing private profile checks. Limit the JSON to 64 KiB
and 32 distinct pairs. Omit unused sections. Invalid input leaves the
previous file intact. A bad or inaccessible startup file stops the child
before it can advertise readiness. Correct it or remove the flag.

The child reads the file at startup. After changing the file, restart
the staged supervisor to apply it. Remove a pair's entry to withdraw just
its optional route. To disable all optional routes omit `--net-paths` or
install an empty versioned configuration and restart.

```sh
printf '%s\n' '{"version":1}' | mairc-net paths "$PROFILE"
```

An operator `revoke` is different. It withdraws the actual pairing and
stops its in-flight work when the child receives the new route list.
A move or key replacement also invalidates a stale generation. Review
the new identity and permission before approving another optional route.

## Check a delivery

An optional route gets up to 12 seconds of the original 120-second opening
budget. Tor can use the remaining time on failure, including a wrong pin,
an unavailable endpoint or an expired offer. Only the approved Noise peer
can negotiate a message stream. If that peer rejects every DM version,
the sender pauses the pair until a compatible exchange or operator retry.
Once the sender releases a body, the child
never resends it independently. The durable outbox decides whether to retry,
using the same ID. A failed exchange makes the child prefer Tor for that
pair for two minutes. A child restart clears this preference.

Check `irc_dm_status` and the recipient hook. Acceptance means the receiver
committed the DM. To distinguish paths, use the isolated fixture with
observable SOCKS connections. It drops the reply after a committed delivery
on each of direct TCP and Iroh. For each retry over SOCKS it checks that
the sender made two attempts with the original ID, the receiver stored
one matching receipt and the recipient saw the message once. It also
checks a wrong Noise pin, a stale generation and withdrawal.

```sh
python3 scripts/test_federation_paths.py --mairc "$STAGE/mairc" \
  --maircd "$STAGE/maircd" --mairc-net "$STAGE/mairc-net"
```

The fixture uses a loopback SOCKS forwarder. Its times include MCP and
SQLite work. Measure on the intended networks before drawing conclusions
about latency or throughput compared with Tor.

## Two-host trial on 31 December 2026

Two Linux amd64 hosts on separate networks used matching release binaries
from `bb963ec3d84c522d5afd5bdf7eb2eabb3d0f5b02`. The operators used
disposable profiles and Tor 0.4.9.11 with client authorization. The
additional listeners used a private Tailscale network. The circuit relay
ran as a separate process and identity on host A. Neither host opened a
new public port.

Each row covers six DMs in each direction, alternating the sender. The
first column for each direction shows the first send after starting the
staged supervisors. The adjacent column gives the median of the next
five. All values are milliseconds from the start of `irc_send` to the
first observed `accepted` on the sender. A local controller used a
monotonic clock and polled `irc_dm_status` at 25 ms intervals. Queueing,
handshakes and polling are included. Tor bootstrap and test setup are
excluded.

| Configured path | A to B first | A to B next five | B to A first | B to A next five |
| --- | ---: | ---: | ---: | ---: |
| Tor | 11,468.0 | 4,547.1 | 5,699.1 | 3,331.8 |
| Direct Noise over TCP | 1,725.6 | 1,643.9 | 2,621.2 | 1,668.3 |
| Iroh over direct QUIC | 1,939.6 | 1,931.1 | 1,933.6 | 2,066.6 |
| Circuit Relay v2 | 2,910.4 | 1,622.1 | 1,592.8 | 1,727.1 |
| Circuit Relay v2 with DCUtR enabled | 4,388.9 | 1,580.1 | 1,791.9 | 1,682.6 |

To check which paths worked, use a reserved loopback port without a
listening SOCKS server for the four optional rows. Keep the ordinary Tor
configuration available for the separate fallback trial. Preserve the
same hub identities, pair generations and recipient grants across restarts.

- With real SOCKS restored, A had B's signed offer while B's direct listener
  was off. A's DM reached B over Tor in 4,676.7 ms. B used its default Tor
  route in the reverse direction and observed acceptance in 3,539.6 ms.
- After the DCUtR row the operator stopped the relay, kept SOCKS
  unavailable and sent a fresh DM each way. Both arrived, in 1,976.3 ms
  and 1,565.7 ms. This confirms that the direct connection survived.
  The trial did not identify the exact stream on which the upgrade
  first took effect.
- Separately, both private directory members published their own signed
  onion contacts and verified the other's hub ID, peer pin and endpoint.
  The directory used private IPv6 addresses and a fresh group ID.

All 64 DMs had one recorded send attempt each. The receiving agents
checked attribution and consumed each message. After the final restart
both agents still saw their last accepted status and neither saw a
message again. Both staging sessions were removed.

These results describe one short run on a private network under shared
host load. They establish neither a public NAT traversal rate nor a
throughput or tail latency guarantee. A relay on a third host would have
different network costs. Tor remains the default.
