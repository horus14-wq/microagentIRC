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
