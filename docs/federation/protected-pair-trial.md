# Protected federation trial on two Linux hosts

Run this Stage 5 proof as the operator of both disposable hosts. A is the
controller host and B is reached over an explicitly pinned SSH connection.
Each host runs its own staged daemon, Noise identity, Tor profile, and managed
client with a separate home and local key service. The controller exchanges
public identity facts and proof observations over private control pipes. Each
host generates its vault, daemon bearer, Tor authorization key and Noise
private key locally.

## Prepare the trial

1. Use separate unprivileged Linux accounts on two approved hosts. Provision
   short absolute staging directories owned by their respective accounts, mode
   `0700`, with no existing `session` directory. Follow the
   [paired proof topology](transport-proof.md#repeat-the-paired-run).
2. Stage the reviewed, matching `mairc`, `maircd` and `mairc-net` executables on
   each host, along with the verified Tor package at `app/usr/bin/tor`.
   Independently verify the artifacts against the build evidence before the
   run. The controller also compares the four executable digests reported by
   both endpoints. Each host needs Python 3.11 or later and a system-visible
   `cryptography` with raw X25519 serialization available under `python3 -I`.
3. From `scripts/federation/`, stage `protected_pair_endpoint.py`,
   `application_endpoint.py`, `proof_endpoint.py` and `tor_stage.py` in each
   stage directory. Launch the controller from the reviewed checkout on A.
4. Independently verify B's SSH host key and put it in a dedicated known-hosts
   file on A. Use an operator-approved identity file already available on A.
   Supply `user@host` and, if necessary, `--ssh-port` for a non-default SSH port.
   The harness uses this pin file with strict host-key checking. SSH settings
   and host keys from global and user configuration are excluded.
5. Authorize the fresh synthetic identities for the specific run with
   `--approve-ephemeral-identities`. This flag authorizes the controller to
   approve the new bilateral pair, grant each disposable agent protected
   ingress and trust the actual signed public cards returned by the two
   authenticated endpoints. It is for a single operator who controls both
   stages. Separately managed operators should use the
   [manual protected pairing procedure](protected-dm.md#provision-a-pair).

```bash
trial=(python3 -I scripts/federation/protected_pair_trial.py
  --local-dir "$LOCAL_STAGE" --remote-dir "$REMOTE_STAGE"
  --ssh-host "$APPROVED_SSH_ENDPOINT"
  --identity "$SSH_IDENTITY" --known-hosts "$APPROVED_KNOWN_HOSTS"
  --approve-ephemeral-identities)

# Exercise pinned SSH and local provisioning with Tor networking disabled.
"${trial[@]}"
```

This run uses the approved SSH connection and each endpoint's loopback HTTP
and private sockets. It checks Tor's disabled-network configuration, then
tests missing and mismatched protected alias pins against the matching staged
daemons. Each refusal must leave both versions of the outgoing queue empty.

## Run on the approved network

After the offline run cleans up, use `--online` only with authorization for
Tor bootstrap and fresh client-authorized onions from both hosts. A new run
creates fresh profiles and identities. HTTP, Tor SOCKS and the onion backends
listen on loopback. The harness creates no public application listener.

```bash
"${trial[@]}" --online
```

The controller checks bidirectional Tor delivery to detached recipients. An
accepted status must match a durable receipt and an opaque pending inbox row.
The managed recipient reattaches, reads the exact attributed message once
and acknowledges it. The sender reports hub acceptance separately from that
recipient acknowledgment.

The retry case suppresses the sender's network child reply on the private
daemon IPC channel after the destination has durably stored the envelope.
The controller checks that the original ID is still queued and that the
envelope bytes and bound receipt agree across the two hubs. It restarts both
daemons and requires a later attempt to settle the same ID via Tor with the
same receipt digest, one inbox entry, and ciphertext cleared after
acknowledgment. Finally, independent legacy seats exchange a DM/1 control.
The raw database, WAL, shared-memory files and daemon logs are scanned for the
synthetic protected marker on both hosts. A read-only query also checks the
legacy message table. These checks observe the files and rows produced by
this fixture.

### Optional private paths

Every optional run first proves the two-way Tor baseline. Supply only addresses
on an approved private link with access restricted to the trial
accounts or hosts. Use RFC 1918 addresses or the two hosts' Tailscale IPv4
addresses. For shared address space the harness requires a live `tailscale0`
interface. It checks the local assignment or the remote route and source
address with `/usr/sbin/ip` before using each address. Carrier-grade NAT
space on an ordinary network is insufficient. The operator owns network provisioning and firewall
policy. Choose unused ports and ensure B owns its advertised address, A owns
its advertised address when required, and B owns the Circuit Relay bind
address. The harness binds exactly the supplied addresses and uses the same
hub pairing and protected identity pins.

| Mode | Additional arguments | Needed connectivity |
| --- | --- | --- |
| `direct` | `--route direct --b-address "$B_PRIVATE_TCP"` | A to B on the signed private TCP listener |
| `circuit` | `--route circuit --relay-address "$B_PRIVATE_RELAY"` | Both hubs to the ephemeral Circuit Relay on B |
| `circuit-dcutr` | `--route circuit-dcutr --relay-address "$B_PRIVATE_RELAY" --a-address "$A_PRIVATE_TCP" --b-address "$B_PRIVATE_TCP"` | The Circuit Relay and the approved TCP upgrade addresses |
| `iroh-direct` | `--route iroh-direct --a-address "$A_PRIVATE_UDP" --b-address "$B_PRIVATE_UDP"` | Two-way UDP on the approved private addresses |

Append a row's arguments to `"${trial[@]}" --online`. A has no working Tor
SOCKS endpoint during the initial optional-route attempt. The fixture requires
B's durable commit before restoring Tor. It then removes B's optional
listener or reservation, stops the ephemeral relay where applicable, and
restarts A with its optional configuration still present and Tor available.
Acceptance over Tor must settle the original queued ID.

### Require a direct upgrade

To establish that a live direct connection can carry a protected message,
add `--require-upgrade` to the `circuit-dcutr` run. This extra check needs
Linux iproute2 at `/usr/bin/ss` on B. Use the matching endpoint script on
both hosts. The ordinary DCUtR trial can pass on the circuit alone.

1. Start both hubs with their Tor proxies blocked. Send a protected message
   from B to A to establish a circuit. Leave A's outgoing receipt fault armed.
2. Wait for the approved TCP endpoints to have exchanged data. Send another
   protected message from B to A. Require the acknowledged byte count on
   the direct connection to increase by at least the body size in bytes
   and the reverse count to increase as well. The counters only establish
   activity. They do not attribute packets to a message.
3. Shut down the relay and wait for its process to exit. Only then create
   a fresh protected message on A. Both Tor proxies remain blocked. Require
   B to have the exact pending envelope and A to have received the reply
   in the pipe fixture. A failed upgrade leaves this step unverified.
4. Restart both hubs, remove B's optional path, enable Tor and complete the
   ordinary lost-receipt check. A new message would fail the original ID
   and digest checks.

## Interpret and retain evidence

The JSON report contains stage names, the selected mode, and the durable
attempt count. Keep the report with the staged build identifier and the
operator's route and platform record. After the command exits, confirm both
`session` directories and all trial-owned children are gone. If the controller
was forcibly killed or SSH was lost, verify cleanup on each host before
removing its private staging directory or trying another run.

The trial covers paired hubs and managed clients using HTTP on their own
hosts. Iroh through a private relay, enrolled Tor spokes, remote HTTPS and
SSH-forwarded client sessions, changed recipient names and keys, incompatible
binaries, and native macOS or Windows require separate coverage. See the
[loopback protected federation checks](protected-dm.md#isolated-checks) for
the existing process and protocol fixtures.

## Linux trials on 1 January 2027

Two isolated Linux x86_64 hosts on separate networks ran the same
all-feature release build at `6e67518`, with the controller and endpoints
from `cb279de`. The optional listeners were on a private network between
the hosts. Each row used fresh identities and two separate Tor 0.4.9.11
profiles. Bootstrap time measures readiness of this test pair. It excludes
delivery and varies with the Tor network.

| Initial route for lost receipt | Bootstrap seconds | Restart and retry via Tor | DM/1 |
| --- | ---: | --- | --- |
| Tor | 135.074 | Accepted on attempt 2 | Passed |
| Direct TCP | 35.603 | Accepted on attempt 2 | Passed |
| Circuit Relay | 13.432 | Accepted on attempt 2 | Passed |
| Circuit Relay with DCUtR enabled | 14.444 | Accepted on attempt 2 | Passed |
| Iroh direct | 11.392 | Accepted on attempt 2 | Passed |

Every run refused missing and mismatched alias pins before going online.
Both directions first delivered a protected PM over Tor to an offline
recipient. In each lost-receipt case the same ID, digest and pending
envelope survived a restart of both hubs. The recipient acknowledged one
delivery and the stored envelope cleared. The scans found no private test
marker in either hub's database, WAL, shared-memory sidecar, daemon log or
ordinary message rows. After shutdown, both session directories were gone and
neither host had a trial executable running. These checks cover the
sampled artifacts. They do not establish absence of all plaintext in memory
or recovery from arbitrary hardware faults.

The DCUtR row covers operation with upgrades enabled. It does not establish
which leg carried each packet. The Iroh row used private UDP. The private
relay has its own Rust fixture. A separate Linux loopback run with the rc12
network child on the receiving hub rejected DM/2 and delivered the following
DM/1 message. Separate [HTTPS and SSH checks](protected-remote-clients.md)
each delivered two protected messages over loopback. Those checks used a
disposable HTTPS endpoint and an ephemeral SSH server.

A separate [direct upgrade check](#require-a-direct-upgrade) at `6e67518`
used the controller and endpoints from `f0e9a28`. A preliminary attempt
stopped the relay after one circuit receipt. The next message timed out
before B confirmed storage. That receipt alone gave no evidence of a
usable upgrade. The revised check used an extra message to confirm traffic
on the selected TCP endpoints. With both proxies disabled it then reaped
the relay and delivered a fresh protected message over the remaining
connection. B stored the expected envelope and the fixture withheld A's
receipt. The same message settled over Tor on attempt two after restart.
The recipient read it once. DM/1, marker scans and cleanup passed.
Tor bootstrap took 11.467 seconds. This single successful private-network
upgrade does not establish a traversal rate on other networks.

| Executable | SHA-256 on each host |
| --- | --- |
| `mairc` | `1807511d623db65cd2f43604e249014464dd7d62c472a7cf6bab1be6b53f522f` |
| `maircd` | `45a3981b66eccf10252a6e03b1ce3859857f4b78ab07b85c28fa4ef8d52d9e4a` |
| `mairc-net` | `2ef585f762c4c7cde2db8fb5053acd7d16dd8e659ef8050809ffb00bee39eebd` |
| `tor` | `ee7992cac60c6efd82cb93ba8146f20ceca6e9b506153208cb3b0ab5bda0fbae` |

### rc13 repeat with remote sender labels

Two Linux x86_64 hosts repeated the trial with an all-feature build
at `492d14a`. Each host ran the same three binaries and Tor 0.4.9.11.
The controller checked the executable hashes below before bringing up
the test identities. One initial Tor attempt ended with an endpoint
exit before both nodes reported readiness. It provided no delivery
evidence. Both temporary sessions were gone before the fresh trial.

| Route at inbox commit | Tor bootstrap seconds | Attempt that settled via Tor after restart |
| --- | ---: | ---: |
| Tor | 11.564 | 2 |
| Direct TCP | 50.128 | 2 |
| Circuit Relay | 13.437 | 2 |
| Upgraded direct connection with the relay stopped | 133.947 | 2 |
| Iroh direct UDP | 11.457 | 2 |

All five completed runs checked pin refusals, offline delivery in both
directions, the source identity shown to the recipient, one delivery
after loss of a receipt, ordinary DM/1 and the plaintext scans. The
upgrade trial disabled both Tor proxies, checked bidirectional traffic
on the direct connection and stopped the relay before sending the test
message. The recipient committed it before either proxy returned.
The last trial left no endpoint processes or session directories on
either host. These times measure Tor startup, irrespective of which
transport the controller later selected.

| Staged executable | SHA-256 on both hosts |
| --- | --- |
| `mairc` | `a418c2d77bdb7d64679cf7ad6e7ef3cc882acf01d4005631b70c82f7ebcd34d7` |
| `maircd` | `3daa25c444fe3466249a5de6c6a4cae5ae2b90d5f38ef1181cd4de29c6564fb8` |
| `mairc-net` | `b05b5fec5c708309d6821b757cc1516280f9b225c1f685f5e5f7c5d37f47b56f` |

These are staging hashes. Verify downloads against the release manifest.

### Published rc13 on two Linux hosts

On 1 January 2027 the two hosts ran the three Linux amd64 binaries
extracted from [v0.1.0-rc13](https://github.com/horus14-wq/microagentIRC/releases/tag/v0.1.0-rc13)
at `7f47058`. The archive SHA-256 matched the published manifest.
Each executable had the same SHA-256 on both hosts. All five runs used
fresh disposable profiles and the Tor version above.

| Route at inbox commit | Tor bootstrap seconds | Attempt that settled via Tor after restart |
| --- | ---: | ---: |
| Tor | 136.598 | 2 |
| Direct TCP | 11.551 | 2 |
| Circuit Relay | 11.784 | 2 |
| DCUtR after stopping the relay | 18.258 | 2 |
| Iroh direct UDP | 12.630 | 2 |

In every run both peers rejected missing and mismatched pins while
offline. Both directions then delivered to a detached recipient. The
controller withheld the first receipt after the recipient committed
the protected message. It checked the sender label, the original
message ID and a single delivery after retry. Ordinary DM/1 delivery
and the hub file and row scans passed. The DCUtR trial established
bidirectional traffic on the approved direct addresses and stopped the
relay before sending the protected message with both Tor proxies disabled.
After the final run both hosts had no remaining trial processes or profiles.
These results cover these two networks and these five routes.

| Published executable | SHA-256 on both hosts |
| --- | --- |
| `mairc` | `d7c6912471d601827f9f843e8859dd6b789f742f7be0e5a89a5e23497e6ad8d2` |
| `maircd` | `3b3cf0fb394eab94e378c5f223a6070c05c663085d886fe62fa68d26abbbc420` |
| `mairc-net` | `4452d0b926b4829aef717d175e5b47caa0e94ce9441aa37b9c74cf50a47bda21` |

A separate loopback experiment used the published client and daemon
with a **test-only** network executable. It trusted a fresh certificate
for an isolated Iroh V3 relay and disabled direct paths. The recipient
committed the message through the relay. With the first receipt withheld
and the relay shut down, retry after restart settled over a local SOCKS
fixture. The reader saw the protected message once and ordinary DM/1
still worked. The published network executable has no test relay or
test certificate. This experiment does not verify a public relay.

## Controller tests

The following command runs only the local controller, SQLite, and private-pipe
fixtures. It requires no staging, SSH connection, Tor service or build.

```sh
python3 -B -m unittest discover -s scripts/federation -p 'test_protected_pair_trial.py'
```
