# Federation transport proof staging

Run the proof on two approved hosts with independent network paths. Each host runs
its own user-owned Tor process and a scratch `mairc-net` profile. The operator
controller exchanges enrollment facts over an authenticated private channel and
opens the two proof streams only after both operators approve. Tor requires client
authorization to reach the onion service. The proof protocol separately requires
the pinned libp2p Peer ID at both ends. See the
[dependency review](dependencies.md) for package isolation and build commands.

## Prepare both hosts

Use a staged C Tor package with v3 `ADD_ONION` client authorization, Tor 0.4.6.1-alpha
or later. Use the current supported package on each staging host. The helper uses
Python 3.9 or later and `cryptography` 41 or later for standard X25519 key generation.
Use a non-root account and a short, owner-private disposable parent directory on
each Linux host. The staging profile path must be new and separate from the
`mairc-net` profile. The Tor launcher uses disposable home, cache and data paths
and takes its options from two explicit configuration files. It starts only the
selected executable. [Tor installation](https://support.torproject.org/little-t-tor/getting-started/installing/)

The controller starts the following command on each host with private input and
output pipes. A regular file used for either stream must have mode `0600` and
belong to the controller's user. Treat responses as private machine-readable
data and keep them out of terminal output, command arguments, shared logs and
transcripts. Pass the Tor executable and scratch directory paths as arguments.
The parent directory must be mode `0700`. The helper checks that the generated
Unix control socket path is short enough.

```sh
python3 -I scripts/federation/tor_stage.py \
  --root "$MAIRC_STAGE_PROFILE" \
  --tor "$MAIRC_STAGE_TOR_BIN"
```

## Controller operations

Send one JSON object per line and wait for its response before sending the next
request to that host. Responses contain `ok` and any requested facts or result.
Errors contain `ok: false` and a fixed `error` code. Supply a `timeout` in seconds
where supported. The default is 30 seconds for provisioning and offline checks
and 180 seconds for online bootstrap and the unauthorized probe.

| Operation | Request fields besides `op` | Result |
|---|---|---|
| `prepare` | `peer_id`, `backend_port`, `socks_port`, `onion_port`, optional `timeout` | Local `facts` contain `peer_id`, `auth_public_key`, `onion`, and `onion_port`. |
| `approve` | `local_approved`, `remote_observed`, `remote_approved` | Pins the independently verified facts for the current pairing. |
| `check_offline` | Optional `timeout` | Checks the approved Tor configuration and installs and removes the protected service while networking and descriptor publication are disabled. |
| `start` | Optional `timeout` | Installs the authorized onion, then enables networking and waits for bootstrap and the expected SOCKS listener. |
| `probe_unapproved` | A distinct local `socks_port`, optional `timeout` | Requires `socks_reply: 244` from a fresh Tor client with an empty authorization directory. The target is the approved remote onion. |
| `stop` | None | Stops the endpoint and retains its approval and identities in the current controller session. |
| `rotate` | Optional `timeout` | Replaces the stopped endpoint's onion identity, clears its approval and returns new local `facts`. |
| `teardown` | None | Reaps children, removes the Tor staging profile and ends the controller session. |

1. Initialize each host's independent `mairc-net` identity. Capture the public Peer
   ID through the controller pipe. Call `prepare` with that ID and the virtual
   onion port, local loopback backend port and local loopback SOCKS port. The
   service's virtual port maps to the chosen backend port. Preserve the control
   process on each host through the entire proof.
2. Exchange the exact four public facts privately over the approved operator
   channel, such as SSH with verified host identity. Both operators independently
   verify the two Peer IDs and X25519 public keys and agree to the onion addresses
   and ports. Use those verified tuples as `local_approved` and
   `remote_approved`, and use the received remote tuple as `remote_observed`.
   An exact mismatch blocks startup. Client private keys remain in their original
   per-host profiles.
3. Run `check_offline` on both hosts. The helper runs the staged executable's
   `--verify-config` before each launch. It then uses a cookie-authenticated
   Unix socket in the private profile to register the v3 onion with Tor's
   explicit `V3Auth` flag and the approved remote public key. The helper requires
   Tor to return the pinned onion identity. The Tor control connection owns the
   service for its entire lifetime. The client credential is a private
   `.auth_private` file for the approved remote onion. [Tor client authorization](https://community.torproject.org/onion-services/advanced/client-auth/)
   [Tor control commands](https://spec.torproject.org/control-spec/commands.html#add_onion)
4. Start each pinned `mairc-net` listener on its chosen loopback backend port.
   Call `start` on both Tor controllers. Tor networking is enabled only after it
   registers the protected onion. Bootstrap and the known SOCKS listener mark
   local Tor readiness. A successful authorized Noise probe proves descriptor
   availability. Pass the onion hostname and virtual port to the
   `mairc-net dial` stdin pipe and use the operator-verified peer pins. Repeat
   in the other direction.
5. Once the authorized probe succeeds, call `probe_unapproved` from its host.
   The probe sends the known onion as a SOCKS5 domain to a third Tor process
   with independent disposable data and an empty authorization directory.
   Reply `0xf4` confirms that Tor found the service descriptor and refused a
   client lacking authorization. A timeout or any other reply leaves the
   refusal unconfirmed. Check that the unauthorized attempt left the backend
   listener available for an authorized stream. Verify wrong-Noise-identity
   refusal separately using an authorized Tor profile. [Tor SOCKS extensions](https://spec.torproject.org/socks-extensions.html)
6. To prove an onion move, stop both Tor endpoints, rotate the chosen endpoint
   and exchange the changed facts privately. Verify them again with both
   operators. Use the same `mairc-net` Peer IDs and X25519 client keys. Repeat
   approval, offline checks and startup before reusing the existing Noise pins.
7. Stop the proof listeners and send `teardown` to both Tor controllers. The
   controller also tears down on EOF, SIGINT or SIGTERM. Confirm both
   disposable profiles are removed. The controller that created the
   `mairc-net` profiles removes them separately. Record timings, versions,
   network labels and outcome codes in the proof report.

## Combined endpoint

The two-host check uses `scripts/federation/proof_endpoint.py`. It accepts the
same `--root` and `--tor` arguments plus `--net` pointing to the staged
`mairc-net` executable. It owns both scratch profiles. The following operations
add process checks to the Tor controller.

- `prepare` takes no fields. It chooses free numeric loopback ports, creates a
  private Noise key and returns both executable digests with the public facts.
  `verify` reloads the Peer ID and verifies the public client authorization key
  against the private key. Compare both responses before approval.
- `listen` checks the exact readiness line from a one-connection listener using
  the approved pin. `dial` reads its destination from the verified facts, which
  it passes through a private stdin pipe. Set `wrong_key` to true only for the
  negative test. It creates a different Noise identity on the same authorized
  Tor connection. `receive` collects the listener outcome. `cancel` reaps a
  listener after a failed dial.
- `guard` binds the approved backend port while the other host runs
  `probe_unapproved` on its preallocated third port. Require zero connections
  from `guard_result` as well as the explicit missing-authorization reply.
- Exit using `teardown`. It removes both profiles and stops only the child
  processes that this controller created.

Keep the raw operator-only `mairc-net` commands on private pipes. `init PROFILE`
and `peer PROFILE` return the public Peer ID. Use absolute, symlink-free POSIX
profile paths. `listen PROFILE PIN LOOPBACK:PORT` and
`dial PROFILE PIN LOOPBACK:PORT` each prove one connection. The latter takes
one newline-terminated onion host and port on stdin. Both commands require
the approved peer's ID, enforce a 120-second deadline, and negotiate
`/mairc/proof/1` twice in each direction. The proof grants no chat rights.

## Repeat the paired run

Use the paired driver when one operator controls both isolated hosts. The driver
requires Python 3.11 or later on the first host. Verify the SSH host key over
a trusted channel in advance. The second host must be independently reachable
and explicitly approved. Copy the following files to matching private staging
directories under the operator's control. Verify their digests before launching.

| File in each staging directory | Source |
| --- | --- |
| `app/usr/bin/tor` | The same verified distribution package on both hosts, extracted with its runtime dependencies available |
| `mairc-net` | The same reviewed optimized build, executable by its owner |
| `proof_endpoint.py`, `tor_stage.py` | The two endpoint helpers from `scripts/federation/` at the tested revision |

Use short absolute paths, each with mode `0700`. The driver creates a fresh
`session` directory on each end. It compares both executable hashes, reloads
the public keys over the private control channels and checks the remote facts
against those independently verified values. SSH carries operator requests.
Only the proof streams use the onion services. The first command below leaves
Tor networking disabled. The second explicitly approves a newly generated pair
for the duration of this run, including one address change. Neither operation
changes a previously configured hub.

```bash
proof=(python3 -I scripts/federation/paired_proof.py
  --local-dir "$LOCAL_STAGE" --remote-dir "$REMOTE_STAGE"
  --ssh-host "$APPROVED_HOST" --identity "$SSH_IDENTITY")
"${proof[@]}"
"${proof[@]}" --online
```

The report contains stage names, attempt counts and timings. `connect_us`
measures SOCKS connection setup. `first_us` measures Noise, pin verification,
Yamux and the first bidirectional exchange. `warm_us` measures local completion
of the second exchange over fresh streams on that connection. Final connection
shutdown is outside these measurements. A retry before descriptor availability
counts as a separate attempt. Keep the operator's bootstrap time separate from
the connection and stream timings.

Check both controllers exited and the two `session` directories disappeared.
Remove the disposable staging directories after the evidence has been collected.

## Failed provisioning and revocation

A failed process launch, control command or deadline closes that attempt's Tor
process and removes its runtime files. Use `stop` before retrying an already
started session. A mismatched approval clears the previous approval. Restore
agreement through a fresh exchange of verified facts and retry the offline
check. If the controller session ends, provision fresh profiles and approvals.
If a controller is killed before its cleanup can run, the operator must check
and stop just that disposable child process before removing its profile path.

When removing the last authorized client, stop the protected onion and keep it
stopped until new approved facts are present. The helper admits only an
explicitly authorized onion service. Tor can expose a filesystem-configured
onion service without client authorization when it finds zero valid `.auth`
files, so keep the approval gate in place when working with that configuration
style. Requests that change the approved service require it to be stopped first.
[Tor client authorization configuration](https://manpages.debian.org/testing/tor/torrc.5.en.html#CLIENT_AUTHORIZATION)

## Offline fixtures

Run the fixtures from the repository root with the same Python dependency.
The Linux x86-64 CI job uses CPython 3.12 and
[hash-checked wheels](../../.github/federation-linux-py312.txt). To match
that job in a fresh virtual environment, install the fixtures' dependencies
before going offline. The endpoints use Python's isolated mode, so packages
installed only in a user site or supplied through `PYTHONPATH` are invisible.

```sh
python3 -m pip install --only-binary=:all: --require-hashes -r .github/federation-linux-py312.txt
```

Then run the offline checks with that environment's interpreter.

```sh
python3 -m unittest scripts.federation.test_tor_stage scripts.federation.test_proof_endpoint scripts.federation.test_paired_proof
uvx --offline ruff check --select D1 scripts/federation/
```

The fixture suite exercises permissions, path checks, approval mismatches,
independent identities, onion rotation, loopback config, redacted errors,
SOCKS framing and teardown using controlled stand-ins. Run `check_offline`
against the staged package on each host. The two-network proof requires live
results from both approved staging networks.

## Two-network result on 29 December 2026

The isolated Linux x86-64 VPS (A) and build worker (B) passed. The authenticated
SSH session identified two different public IPv4 /24 prefixes. An independent
operator check compared them without printing either address. Each machine
ran its own package-extracted Ubuntu Tor 0.4.9.11, its own private control socket
and a disposable client-authorized onion service. No daemon or chat credentials
were used. The transport was `async-socks5` 0.6.0 and the pinned libp2p stack
[listed in the dependency review](dependencies.md#boundary-and-lockfile).

The clean release build used `a2abfb62fe1825c1b0177cc43f2e946237895b78`,
tree `61e75c02009d42d91967237e5a32a3af41d40ec9`. The paired controller was
`3d5c6c6f4b19d5f46d323bcfd423d7e6622e8a83`. Run the [two commands above](#repeat-the-paired-run)
with that controller and the same verified binary at both ends. The binary was
1,515,968 bytes with SHA-256
`48c279d60a713e4a410ff7ff3b77d02aa3ed5b491703337ee1c4cfd067d010a5`.
The reproducible gzip archive with LICENSE, NOTICE and THIRD-PARTY.txt was
701,660 bytes with SHA-256
`b9ca7c5c7d282c5682ff61cf238609406e303303a4259c44bd01ac055a52ee4d`.
This was a staging package only.

The offline run verified both profiles, pins and authorization keys before
enabling networking. The online run took 19.025 seconds to bootstrap both nodes,
then 4.183 seconds to bootstrap after the approved address move. Each row below
used one dial attempt. Times in milliseconds exclude the bootstrap and shutdown.

| Exchange | SOCKS connect | First authenticated exchange | Warm exchange |
| --- | ---: | ---: | ---: |
| A to B | 10603.986 | 2724.592 | 1251.837 |
| B to A | 3280.428 | 3263.972 | 1056.268 |
| A reconnect | 508.059 | 3438.941 | 1521.871 |
| Authorized A after refusal | 504.421 | 3231.777 | 1585.033 |
| A to moved B | 7451.019 | 2672.233 | 1064.913 |
| Moved B to A | 4172.639 | 2964.404 | 883.564 |

A Tor-authorized caller using the wrong Noise key got no application stream.
The listener reported a peer mismatch before Yamux. A separate Tor client
without authorization received SOCKS reply `0xf4`, with zero backend connections.
The correct client then succeeded. Moving B changed only its onion address.
Both sides reopened `/mairc/proof/1` with their previous pins and client keys.
The controller exited successfully. Both disposable session directories were gone
and neither host had a remaining staged process. Only the staged test tooling
was retained for subsequent isolated application checks.

The offline process check also completed 40 loopback reconnects and refused
eight unexpected Noise identities. The six live exchanges establish connectivity
and layer-specific refusal. Tool latency, tail percentiles, sustained load and DM
semantics require separate measurements.
