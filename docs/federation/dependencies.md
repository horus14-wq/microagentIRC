# Transport proof dependency review

The default workspace member still builds `mairc`. Its runtime tree is unchanged.
The separate `mairc-net` package is an operator experiment. A local install
does not require or start Tor.

The optional `discovery` feature uses the same locked `libp2p-identity`
0.3.1 as `mairc-net` for Ed25519 Peer ID validation and serialization.
Only the `ed25519`, `peerid` and `serde` features are requested by the
helper. This reuses a reviewed, MIT-licensed package without adding a
registry package or a network transport to discovery. The
[dependency check](../../scripts/check-dependencies.py) enforces the feature
allowlist. Generate current notices for optional archives.

The network package enables `raw_value` in the already locked `serde_json`.
The v2 roster parser borrows each original row, requires object syntax and
checks its typed fields without allocating a second full JSON tree. This is
the same feature used by the main package.

## Candidates

| Adapter | Decision and next check |
| --- | --- |
| Loopback TCP | Use a numeric loopback listener for Tor forwarding and offline tests. Additional listeners require explicit operator configuration. |
| [async-socks5 0.6.0](https://docs.rs/async-socks5/0.6.0/async_socks5/) | Selected after the [two-network result](transport-proof.md#two-network-result-on-29-december-2026). Its domain request preserved the onion name and its response retained Tor’s missing-authorization byte. |
| [tokio-socks 0.5.3](https://docs.rs/tokio-socks/0.5.3/tokio_socks/) | Its existing-socket API can pass the domain. It maps unknown response codes to a generic error, losing the distinction needed for the authorization test. |
| Embedded Tor | Outside the approved scope. Operators supply a separate system Tor process on each host. |

Require the [SOCKS](https://spec.torproject.org/socks-extensions.html)
and [client authorization](https://community.torproject.org/onion-services/advanced/client-auth/)
checks on two networks before selecting an adapter. A timeout, unavailable service
or failed bootstrap is inconclusive.

## Boundary and lockfile

Use standard [libp2p Noise](https://github.com/libp2p/specs/blob/master/noise/README.md).
Verify the authenticated Peer ID before negotiating Yamux or opening application
streams. The lockfile includes libp2p-core 0.44.0, libp2p-identity 0.3.1
(Ed25519, random generation and Peer ID), libp2p-noise 0.47.0, libp2p-yamux
0.48.0 and multistream-select 0.14.0. The proof also uses Yamux 0.14.1 directly
to distinguish a peer closing a completed exchange from an invalid frame or I/O error.
Tokio owns local sockets and deadlines.
The compatibility layer adapts Tokio sockets to futures I/O. The default Tor
path uses no swarm, automatic discovery, DNS transport or direct internet dialing.
Unix profile operations use rustix directory handles. The network helper and daemon
share the locked libc clock_gettime binding on Unix for the receiver-local lease.
The Windows build uses GetTickCount64 from the existing windows-sys package. For Windows the networking
crate also imports the existing pinned windows-sys 0.61.2 directly. The two
executables share handle-relative NTFS operations, security descriptor checks,
process tokens and local pipe support. The networking controller rejects files,
console handles and sockets. It requires a Windows pipe type and a successful
[pipe process query](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getnamedpipeserverprocessid)
because [GetFileType](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfiletype)
also classifies sockets as pipes. Windows operator setup uses `CompareStringOrdinal` from the existing
`windows-sys` globalization feature to compare canonical path components.
The supervisor creates the private handles
and validates the child separately. The client uses GetSystemDirectoryW to
resolve the staging supervisor. These target-specific imports add no new registry
package. Review the Windows import listing for all three executables. The spoke
supervisor also requires Windows PowerShell and Task Scheduler at runtime.

Compared with `5a914d9`, the initial lockfile adds 80 registry packages and one
local package. All previous registry versions remain pinned. No new crate declares
a native link target. Of the new registry packages, 64 declare a minimum Rust
version, at most 1.89. The other 16 require compiler checks. Use Rust 1.100 or
newer. Keep the C compiler for the main executable's bundled SQLite.

The existing license policy covers the new dependencies. Check notices across
Linux musl, macOS and Windows MSVC on amd64 and arm64. Keep the distributed
notices for all three executables. License checks and cross-target linting do
not establish OS compatibility. Windows NTFS and named-pipe checks require a
native host. User service adoption remains subject to separate platform testing.

## Optional transport review

Compared with `5ce76f3`, the expanded lockfile has 555 packages, including
284 new name and version combinations. The highest declared minimum Rust
version among those additions is 1.95. Eighty-one additions omit it.
The root executable keeps its own direct dependency list. The two new
runtime dependencies belong to `mairc-net`. The dependency guard checks
the exact features and requires disabling both crates' defaults.

- [libp2p 0.57.1](https://docs.rs/libp2p/0.57.1/libp2p/) provides the
  authenticated TCP swarm, relay, DCUtR and private Kademlia service. Use
  explicit Noise identities, Yamux, Tokio and derived behaviours. The
  existing identity crate also serializes canonical Peer IDs. No public
  discovery or automatic port mapping is configured.
- [Iroh 1.7.0](https://docs.rs/iroh/1.7.0/iroh/) uses `tls-ring`. The
  operator selects the relay and direct transport policy. The existing
  C compiler also builds ring. The AWS-LC and WebAssembly link declarations
  in the lockfile do not select AWS-LC or a WebAssembly runtime for the
  packaged native binaries. Review native dependency listings per target.
- The Iroh relay fixture enables `iroh-relay` 1.7.0 server and test features
  only as a development dependency. It adds 36 locked packages. Runtime
  dependency trees on all six native targets and generated release notices
  were identical with and without that test dependency.

The 31 December 2026 audit reported two maintenance warnings. Iroh's
`netwatch` uses `chrono` on Windows, and the Linux netlink stack uses
`paste` at compile time. Track updates to those upstream dependencies.
Generated workspace notices include Iroh, libp2p and ring. Repeat the
license scan on lockfile changes.

## Repeatable checks

```sh
python3 scripts/check-dependencies.py
python3 -m unittest scripts.test_dependencies
cargo tree --locked -p mairc --edges normal
cargo tree --locked -p mairc-net --edges normal
cargo audit
cargo fetch --locked
cargo about generate --workspace --locked --offline --fail scripts/licenses.hbs --output-file target/workspace-notices.txt
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --locked --release -p mairc-net --bin mairc-net
```

For runtime comparisons, omit the first line of each `cargo tree` listing
because it includes the absolute checkout path. Recheck the isolated tree
when adding new packages. Retest malformed SOCKS responses, stream bounds,
both peer pins, reconnects and address changes before a rollout.
