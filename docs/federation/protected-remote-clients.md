# Protected remote clients on one hub

The Stage 5 fixture exercises two independently provisioned managed
conversations on one staged Linux hub. One client reaches the hub directly on
loopback. The other uses either SSH localhost forwarding or HTTPS with a
verified service certificate. Run each transport separately with a fresh
fixture. The staged mairc binary must include managed conversation hub
pinning through `MAIRC_MANAGED_HUB`.

Use an approved disposable Linux environment with Python 3.11 or later.
Verify the staged binary against the build evidence before running it. The
fixture creates a private directory under `/tmp` and gives each process an
isolated home. It starts its own candidate daemon and key services, provisions
synthetic identities and deletes its temporary state on normal exit. Each
listener and client connection uses IPv4 loopback.

## HTTPS

Install the local OpenSSL command in the disposable environment. From the
checkout, run the fixture with the absolute path to the staged executable.

```sh
python3 -I scripts/federation/protected_remote_clients.py \
  --mairc /absolute/stage/mairc --transport https
```

The fixture creates a temporary CA and a service certificate with an IP SAN
for `127.0.0.1`. It verifies the chain, certificate purpose and IP before
starting a TLS adapter on an ephemeral loopback port. The adapter relays
traffic to the daemon's loopback HTTP listener. The remote shim and its
diagnostic commands receive the CA through their private `SSL_CERT_FILE`.
The fixture also launches a shim without that CA and requires it to report
the service unavailable.

## SSH localhost forwarding

Run this case only with an explicitly approved private sshd instance in the
disposable Linux environment. Start it separately with a dedicated trial
account, host key, client key and authorized-keys file. Use its own config,
pid file and an unused high port on `127.0.0.1`. Restrict the trial account
to public-key authentication and local TCP forwarding to the chosen
`127.0.0.1:HUB_PORT`. A matching listener and forwarding policy include the
following settings, with ports and the trial account chosen by the operator.

```text
ListenAddress 127.0.0.1
Port 22222
AllowUsers trialuser
AuthenticationMethods publickey
PasswordAuthentication no
KbdInteractiveAuthentication no
AllowTcpForwarding local
PermitOpen 127.0.0.1:24747
AllowStreamLocalForwarding no
AllowAgentForwarding no
X11Forwarding no
PermitTTY no
ForceCommand /bin/false
```

Independently obtain the disposable sshd's public host key from its local
provisioning. Put it in a dedicated known-hosts file for
`[127.0.0.1]:SSH_PORT`. The known-hosts file and the trial client identity
must be regular files owned by the fixture runner with mode `0600`.
Keep them outside the checkout and use absolute paths. The fixture starts
only the foreground SSH client and requests one explicitly loopback-bound
`-L` forward with strict host-key checking.

```sh
python3 -I scripts/federation/protected_remote_clients.py \
  --mairc /absolute/stage/mairc --transport ssh --hub-port 24747 \
  --ssh-port 22222 --ssh-user trialuser \
  --ssh-identity "$TRIAL_IDENTITY" --ssh-known-hosts "$TRIAL_KNOWN_HOSTS"
```

Use the same hub port in `PermitOpen` and `--hub-port`. The provisioned
sshd remains under operator control. Stop it and remove its dedicated files
after the run.

## Acceptance evidence

The fixture takes the hub ID from the locally enrolled conversation and pins
it on the remote shim. The pin also disables local daemon autostart for the
SSH client. The remote client uses a scoped machine bearer with access to
one room and one private recipient. The harness verifies the public cards
against the current hub and registered agent IDs before approving their
fingerprints in the isolated vaults.

- Before the peer pin is approved, a protected send is refused. A bearer
  without an attached conversation cannot use the protected HTTP operation.
  An unsupported tool produces the protected-mode diagnostic.
- A deliberately wrong hub pin is rejected before creating a key-service
  directory. When the transport stops, the shim reports
  `mairc daemon unavailable`, `mairc status` reports `not running`, and the
  client home contains no daemon files. The local client can still reach the
  hub.
- Each client sends a protected DM to the other's detached conversation.
  The fixture checks one opaque pending envelope with the current sender
  and recipient IDs, reattaches the recipient, checks exact attribution,
  verifies a single delivery, and checks that the hub cleared the stored
  ciphertext after acknowledgment.
- The machine role denies a write to the excluded room and filters its
  history. The client can read and post in the allowed room. After a token mode change
  to read-only, a send to the previously permitted and pinned recipient
  is refused.
- The fixture checks for the synthetic private marker in the hub database,
  SQLite sidecars and logs while envelopes are pending and after the run.
  It also verifies that the ordinary message table has no private rows.

Save the path-specific JSON result with the staged build ID. The result
contains the transport, verdict and number of verified protected deliveries.
The scope is Linux, two isolated managed profiles on one hub, and explicit
stdio delivery. See the separate fixtures for
[paired-hub paths](protected-pair-trial.md) and
[enrolled Tor spokes](protected-dm.md#isolated-checks).

## Local fixture tests

This command uses synthetic ephemeral HTTPS and HTTP endpoints and inspects
the SSH command arguments. It requires Python and OpenSSL on Linux.

```sh
python3 -B -m unittest discover -s scripts/federation -p 'test_protected_remote_clients.py'
```
