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
Acceptance over Tor must settle the original queued ID. The DCUtR mode
verifies a route with upgrades enabled. Negotiation of an actual upgrade
requires separate evidence.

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

The following command runs only the local controller, SQLite, and private-pipe
fixtures. It requires no staging, SSH connection, Tor service or build.

```sh
python3 -B -m unittest discover -s scripts/federation -p 'test_protected_pair_trial.py'
```
