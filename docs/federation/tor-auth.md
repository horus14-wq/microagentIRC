# Tor client authorization for enrolled machines

This procedure covers a dedicated Linux or macOS Tor process under the operator's account. It assumes a private instance, an enrolled machine and a separate trusted operator channel. Ordinary local chat requires none of these resources.

## Prepare a disposable instance

Use a new absolute directory owned by the account running Tor and mairc-net. Set the directory and its subdirectories to mode 0700. Keep all parent directories under trusted control, with no symlinks. Use a local filesystem supporting directory sync and advisory locks. The Linux backend uses procfs to reach the socket relative to the locked directory.

Use the following layout for an instance rooted at `ROOT`. Substitute real absolute paths in Tor configuration.

| Setting | Required value |
|---|---|
| DataDirectory | `ROOT/data` |
| ControlSocket | `ROOT/control`, owner access only |
| ControlPort | `0` |
| CookieAuthentication | `1` |
| CookieAuthFile | `ROOT/cookie`, mode 0600 |
| HiddenServiceDir | `ROOT/service` for the hub, one service per instance |
| ClientOnionAuthDir | `ROOT/auth` for the spoke |
| SafeLogging | `1` |

Create the data and client directories before starting Tor. Configure the hub's HiddenServicePort to forward only to the mairc-net loopback listener. Configure the spoke's SOCKS listener on loopback with OnionTrafficOnly and ExtendedErrors. The [Tor SOCKS extensions](https://spec.torproject.org/socks-extensions.html) describe authorization failures. Keep the instance separate from unrelated applications and unrelated onion services.

**Before starting a new hub onion service**, run `mairc-net tor-auth ROOT` with a single line of JSON on standard input.

```json
{"op":"guard"}
```

This offline operation creates `service/authorized_clients/mairc-guard.auth` with a fresh X25519 public key. Its private key is never saved. Keep this file installed. Tor [requires a successfully loaded authorization entry](https://community.torproject.org/onion-services/advanced/client-auth/) to enforce client authorization. A missing or malformed set can expose the service to anyone who knows its address. Check the service's startup diagnostics and prove a clean unauthorized client is denied before using the instance.

## Apply an approved change

Invoke `mairc-net tor-auth ROOT` once per change. Send a single LF-terminated JSON object up to 4096 bytes on private stdin. Never place key material in process arguments. The operator must verify the machine's pairing and public credentials before approval.

| Operation | Input fields in addition to `op` | Effect |
|---|---|---|
| `approve` | `machine` as 32 lowercase hexadecimal digits and `public` as the approved unpadded base32 X25519 key | Writes `mairc-<machine>.auth` on the hub. A different existing key requires explicit revocation. |
| `provision` | `profile` as the machine's absolute private enrollment profile | Reads the bound approval and writes `mairc-<onion stem>.auth_private` in the spoke instance. |
| `revoke` | `machine` as the same 32 hexadecimal digits | Ensures the guard is durable, removes that machine's file and requests shutdown of the dedicated instance. |

The operator reserves these names and `.mairc-auth-write` for mairc-net. Do not store another copy of a machine's public key in unrelated authorization files. Verify control socket ownership and permissions, the 32-byte cookie and the paths reported by [GETCONF](https://spec.torproject.org/control-spec/commands.html#getconf). Multiple service directories or foreign paths fail closed. Writes use a mode-0600 staging file and sync its contents before atomic rename and directory sync. A leftover private staging file is replaced on the next write.

**Restart required.** A successful [SIGNAL](https://spec.torproject.org/control-spec/commands.html#signal) reply only acknowledges the request. Approval and provisioning request RELOAD. Revocation requests SHUTDOWN because the Tor operator guide requires restart for revocation. Always revoke the corresponding machine grant and close active application sessions first. A restart interrupts other sessions using that Tor instance. Check that the old process exited, then have the operator or supervisor start the dedicated service. Verify authorized access and denial with fresh clients. A previously established connection cannot prove revocation.

A failed control command may leave the desired file state already durable. Keep access disabled at the application layer, inspect the dedicated instance and repeat the same request. Repeating revocation may stop that instance again. Never remove the guard as a recovery step.

## Evidence limits

Run `python3 scripts/test_spoke_tor.py --binary /absolute/path/to/mairc-net` against a staged Linux binary. The fixture creates temporary profiles and simulates a cookie-authenticated Unix control socket. It checks interrupted writes, file modes, application failures, retries and final removal. It does not start Tor.

The [online lifecycle check](auth-lifecycle.md#linux-observation-on-30-december-2026) verified enrollment, denial and post-restart revocation on Linux with Tor 0.4.9.11. For another deployment record the OS, package version, matching binary revision, denial and reconnect results and any session interruption. See the [macOS checks](macos.md) for the pathname-based adapter and additional prerequisites. Record native results separately for each platform.
