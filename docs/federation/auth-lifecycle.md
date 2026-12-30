# Disposable Linux Tor lifecycle check

Use this fixture to verify the [authorization adapter](tor-auth.md) against an explicitly selected Tor executable and a staged Linux `mairc-net`. It accepts no existing service or configuration directories. Run under an ordinary user account with a short, private temporary path. The operating system must support Unix sockets and procfs.

Run the synthetic tests without Tor or application binaries first.

```sh
python3 -B -m unittest scripts.federation.test_auth_lifecycle
```

For the disconnected package check, set `tor` and `net` to the absolute paths of reviewed executables and run from the repository root.

```sh
python3 -I -B scripts/federation/auth_lifecycle.py --tor "$tor" --mairc-net "$net"
```

The default 90-second deadline can be changed with `--seconds` from 5 through 600. Cleanup has separate time to terminate and reap owned children. Every child runs in a disposable profile. Tor receives a private empty defaults file, a dedicated torrc, a cookie file and a Unix control socket. TCP control and daemonization are disabled. Publication and networking start disabled even for the optional online check. The disconnected run never enables either and uses no SOCKS listener. The reserved loopback backend port does not accept connections in this mode.

## What the checks establish

1. Install the guard twice and require its validated bytes to remain unchanged. Refuse to launch any service instance without the same guard. Revoke before startup must fail without a controller.
2. Verify configuration with the supplied executable. Check the real cookie-authenticated control connection and the data, service and client authorization directories returned by GETCONF. Read the generated onion hostname only inside the fixture.
3. Bind a synthetic enrollment to the generated service and machine keys. Approve and provision twice and check the exact private files, modes and acknowledgment of RELOAD. Acknowledgment alone cannot prove that Tor has applied a change.
4. Restart both instances. Confirm that the client reports exactly one scoped key through ONION_CLIENT_AUTH_VIEW. Discard this command's private reply.
5. Revoke the final test machine, require acknowledged SHUTDOWN and wait for actual service process exit. Restart the same guarded service and check that its hostname is unchanged and that only the original guard remains. Service shutdown interrupts active sessions.
6. Unwind owned processes in reverse order, close listeners and remove temporary files. A process failure or timeout stops the check. The fixture never calls the OS service manager or alters system Tor configuration.

Only a successful exit with `passed` true represents a complete run. Preserve the Linux distribution, exact package build and staged application revision separately with the numeric Tor version and fixed result fields. The `step` field identifies the failed phase. Avoid publishing raw logs, control replies, paths, onion addresses, machine identifiers and credentials.

## Optional live proof

**Requires explicit authorization for live Tor staging.** The following option connects to public Tor and publishes a new disposable, guarded onion service. Use it only in a dedicated test environment with permission to do so.

```sh
python3 -I -B scripts/federation/auth_lifecycle.py --tor "$tor" --mairc-net "$net" --online --seconds 600
```

The enrolled client must reach the disposable loopback backend. An independent clean client must receive the Tor extended missing-authorization reply `0xF4`. After revocation and restart the clean probe must again receive `0xF4`, and a fresh instance using the revoked key must receive `0xF5`. Unexpected access fails immediately. Generic connection failures and propagation delays cannot establish denial. A timeout or any other failure leaves that check unproven. This fixture carries no application traffic and does not assess throughput or deployment capacity.

A disconnected run cannot establish public-network denial, successful publication, descriptor propagation or post-revocation access. Linux package observations apply only to the combinations actually exercised. Windows and macOS remain untested by this fixture.

## Linux observation on 30 December 2026

The online fixture passed on Linux amd64 with the isolated Tor 0.4.9.11
package and `mairc-net` from the RCH release build at
`688eec3331bac1408f8ee9025d8eac9fc395faf9`. The approval and provisioning
control requests both received a reload acknowledgment. The fixture
restarted the dedicated processes and verified the client entry was
loaded. The enrolled client reached the test backend and the unapproved
client received `0xF4`. Revocation shut down the dedicated service and the
guard survived restart. The fresh probe still received `0xF4` and the
previously approved key received `0xF5`. No shared Tor process was restarted.

The observed denials apply after the verified restart. A reload acknowledgment
alone does not establish revocation.

A second online run with the same isolated Linux Tor package and
`mairc-net` from `1f96b6a194fc93a7bec6e98ca4f34788fefd35ff`
also passed. It checked both reload acknowledgments, the loaded client
entry, authorized access and unauthorized denial, then final-client
shutdown and denial of both probes after guard restart. The smoke test
did not contact an operator's Tor service.

The online check passed again on 30 December with the [staged Linux
package at `8e1f2de`](upgrade-rehearsal.md#repeat-after-spoke-recovery-changes)
and Tor 0.4.9.11. Both reloads were acknowledged and the private client
entry loaded. Only the enrolled client reached the backend. Revocation
stopped the service, and both the unauthorized and revoked probes were
denied after the guarded restart. These runs provide no evidence for
macOS or Windows Tor packages.
