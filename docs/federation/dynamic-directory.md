# Dynamic directory (v3)

Use v3 when operators need to join or leave without agreeing on a new
list of every hub. A **client** publishes or looks up a contact using
outbound connections. A **server** also accepts queries, returns reachable
neighbors and stores other people's signed contacts. It can publish too.

The rc14 archives include this opt-in experiment in `mairc-net`. The rc13 downloads
support [fixed groups](private-directory.md) only. Start v3 separately.
It never starts with a hub, configures a chat route or authorizes a DM.
An operator must already know the contact owner's full directory Peer ID.
There is no listing of all hubs or search by agent name.

| Network | Who can participate | Contact | Server endpoints |
| --- | --- | --- | --- |
| `private` | Holders of a current grant from one pinned authority | Onion host and port | Private IPv4, unique-local IPv6 or loopback |
| `public` | Anyone who knows the network and a reachable seed | Public introduction key | Public numeric IP and port 1024–65535 |
| `loopback` | Local experiments only | Either type | Loopback |

**Choose private unless you intend public disclosure.** Use a new profile
and a random 16-byte network ID for each experiment. Network ID, mode and
private authority determine which participants can exchange records. The
network ID is a namespace and offers no access control. Keep clocks synchronized.

The [scale trials](directory-scale-results.md#one-seed-per-join-in-v3)
use 512, 1,024 and 2,048 live server processes. They measure how many servers a
fresh reader actually asks and whether it finds a contact after the
publisher leaves. The larger routing study runs in memory.

## A private example

Build from a checkout with the [project toolchain](../../AGENTS.md#toolchain).
The following Unix example uses `jq`, Python 3 and a new temporary directory.
On macOS use a physical path under `/private/tmp`. Only the two demonstration
processes share a host. In a deployment each operator generates and keeps
their own profile. Keep the authority offline between grants.

```sh
cargo build --locked --release -p mairc-net --bin mairc-net
NET="$PWD/target/release/mairc-net"
umask 077
D=$(mktemp -d)
D=$(cd "$D" && pwd -P)
GROUP=$(python3 -c 'import secrets; print(secrets.token_hex(16))')
ROOT=$("$NET" init "$D/authority")
SERVER=$("$NET" init "$D/server")
CLIENT=$("$NET" init "$D/client")
```

Verify the authority, full Peer IDs and address using a trusted channel.
The authority issues a one-hour grant to each. Including the server address
authorizes that exact listening endpoint. Omit the address for a client.
Transfer the signed JSON to the operator. Never copy the signing profile.

```sh
jq -cn --arg n "$GROUP" --arg p "$SERVER" \
  '{network:$n,peer_id:$p,address:"127.0.0.1:19451",lifetime_secs:3600}' |
  "$NET" directory-v3-grant "$D/authority" > "$D/server.json"
jq -cn --arg n "$GROUP" --arg p "$CLIENT" \
  '{network:$n,peer_id:$p,lifetime_secs:3600}' |
  "$NET" directory-v3-grant "$D/authority" > "$D/client.json"
jq -cn --arg n "$GROUP" --arg a "$ROOT" --slurpfile s "$D/server.json" \
  '{version:3,network:$n,access:{mode:"private",authority:$a},role:"server",member:$s[0],seeds:[]}' > "$D/router"
jq -cn --arg n "$GROUP" --arg a "$ROOT" --slurpfile s "$D/server.json" --slurpfile c "$D/client.json" \
  '{version:3,network:$n,access:{mode:"private",authority:$a},role:"client",member:$c[0],seeds:$s}' > "$D/leaf"
```

Start the first server. Keep its input open. Copy the printed assignments
to another terminal on the same machine for the next step.

```sh
printf 'NET="%s" D="%s" CLIENT="%s"\n' "$NET" "$D" "$CLIENT"
cat "$D/router" - | "$NET" directory-v3 "$D/server"
```

After the server reports `ready`, publish a dummy address from the second
terminal and read it back. The contact below is only for testing. The
directory checks its syntax and signature and never tries to reach it.

```sh
{
  cat "$D/leaf"
  jq -cn '{op:"publish",id:1,lifetime_secs:300,contact:{type:"onion",value:(("a"*56)+".onion:9451")}}'
  jq -cn --arg p "$CLIENT" '{op:"lookup",id:2,peer_id:$p}'
} | "$NET" directory-v3 "$D/client"
```

Expect `ready`, then `unconfirmed` with one acknowledgment, then `found`
with one copy. One server cannot meet the three-acknowledgment publication
threshold. Send EOF to stop the server. The example leaves profiles in
the private temporary directory. Treat them as credentials.

To exercise multiple replicas, run the isolated
[process test](../../scripts/federation/test_directory_v3.py) from the checkout.

```sh
python3 scripts/federation/test_directory_v3.py --binary "$NET"
```

## Start or join a network

Run `mairc-net directory-v3 PROFILE`. Write one UTF-8 JSON object per
line, ending in LF. The first line sets the configuration (32 KiB including
LF). Require a `ready` response with the expected local `peer_id` and
`scope` before sending commands. That confirms local startup only.
A new server can start with an empty `seeds` array. For an existing
network, supply one to eight independently verified server members. Use
several independent seeds to survive outages. Public operators can also [select an expiring Nostr seed](nostr.md#select-a-server).
The optional `nostr_seeds` array and ordinary `seeds` share the eight-entry
limit. Private and loopback configurations refuse Nostr seeds. A client
requires a seed, omits `listen` and has no address in `member`.

- **Private.** Pass the authority Peer ID in `access` and signed member
  objects for both the local identity and the seeds. Keep both directions
  of TCP traffic inside the intended private network. A grant lasts
  1–604,800 seconds. To renew, issue a new grant for the same identity,
  replace it in the configuration and restart before expiry. Update any
  seed copies too. A grant cannot be revoked instantly. For emergency
  removal create a new network ID, profiles and approvals.
- **Public.** Set `access` to `{"mode":"public"}`. Omit every `grant`.
  For a server, `member` contains only `peer_id` and `address`. For a
  client it contains only `peer_id`. Publish a dedicated introduction
  key as 64 lowercase hex digits using `{"type":"public_key","value":"…"}`.
  An optional `listen` lets a server behind a port forward bind a different
  local unicast socket. Make the advertised address reachable. There is no
  automatic port forwarding. Anyone in the network can read these keys.
- **Loopback.** Set `access` to `{"mode":"loopback"}` with unsigned
  member objects. This scope is separate from both other modes, even
  with an identical network ID. Local users may participate.

The process dials numeric TCP endpoints directly. Noise authenticates the
pinned Peer ID and encrypts each hop. Signed contacts remain readable by
participants. IPs, timing, identity and lookup interests can be visible to
peers. Private membership prevents outsiders from querying records, while
the handshake alone can reveal the listening identity. An onion contact
does not route directory traffic over Tor.

A public server can withhold results or supply misleading referrals.
The process filters [special-use addresses](../../crates/mairc-net/src/directory/public_seed.rs)
and verifies each referral before calling it. Third parties can still
induce outbound connections to public addresses. Restrict egress and
isolate the process from sensitive networks. Public routing has no proof
of unique ownership of nodes, no availability guarantee and no way to
establish that a negative response is globally complete.

## Use the command stream

Commands allow 2,048 bytes each including LF. Use a positive integer
`id` up to 9,007,199,254,740,991, one outstanding command at a time.
Malformed input and expired local membership stop the process.

| Command | Additional fields | What to check |
| --- | --- | --- |
| `status` | None | `listening`, `routes` and `records` are local counts or state |
| `refresh` | None | `refreshed` reports routes, search queries, records checked and repair acknowledgments |
| `publish` | `contact`, `lifetime_secs` (1–3,600) | `published` requires at least three exact digest acknowledgments among up to five remote targets. `unconfirmed` may still leave copies. |
| `lookup` | `peer_id` | `found` returns a signed record and matching remote copy count. `local_only` has no remote confirmation. |

For a private publication use `{"type":"onion","value":"<56 characters>.onion:PORT"}`.
Choose a lifetime within the grant. Renew explicitly before expiry.
A matching digest acknowledgment means the server accepted the value.
Use a different client to check independent readback.

Treat `not_found` and `unreachable` as inconclusive. A walk has a time and
query budget. A `conflict` indicates inconsistent records for the same
issue time. A `stale` result failed a freshness or replay check. `full`
means the local replay partition could not admit another identity. Verify
the owner independently and resolve contact changes outside the directory.

## Routing and recovery

A server learns a route only after an outbound authenticated exchange
succeeds. It answers with up to eight nearby verified servers. A lookup
follows referrals in batches of three, stops after 32 requests or eight
seconds and checks the newest signed value. There is no global member
list. The eight-entry limit applies to each of 256 possible distance
buckets. In public mode a bucket allows at most two routes per IPv4 /24
or IPv6 /48. A failed peer leaves after two failed calls. Advertisements
expire after 30 minutes at most on the signer's clock.

A server probes one route every 15 seconds. It searches immediately on
startup, after a failed probe or with an empty table. When healthy it
schedules a full search every six to nine ticks (90–135 seconds, subject
to scheduling), alternating between its neighborhood and another bucket.
A client makes no periodic routing searches while idle. The `refresh`
command forces a search on either role.

The 15-second maintenance pass checks up to eight stored contacts for
repair, resending unchanged signed values to missing replicas after route
changes or a periodic recheck. A server can keep an
extra copy until expiry. Repair needs at least one surviving copy and
a path to new servers. There is no promise of exactly five live copies.
A client can maintain its own publication and never hosts other contacts.

Routes and contacts are in memory. Replay guards on disk track the latest
issue time and digest, including after a short-lived replacement expires.
Keep `directory-v3.json` and all 17 numbered files with the original
profile. Sixteen partitions hold up to 128 owners each and a separate
partition reserves the local owner. A missing partition after initialization
or mismatched scope prevents startup. Restore consistent backups with the
process stopped. After a restart, refresh seeds and republish needed
contacts. Avoid restoring older replay state while signatures remain valid.

To stop using v3, close its input and let published records expire. Existing
v1/v2 profiles remain independent. See the
[wire contract](../protocol.md#dynamic-directory-v3) and
[fixture](../../testdata/vectors/federation/directory-v3.json).
