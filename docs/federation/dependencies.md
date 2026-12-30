# Transport proof dependency review

The default workspace member still builds `mairc`. Its runtime tree is unchanged.
The separate `mairc-net` package is an operator experiment. A local install
does not require or start Tor.

## Candidates

| Adapter | Decision and next check |
| --- | --- |
| Loopback TCP | Use a numeric loopback listener for Tor forwarding and offline tests. Never dial internet addresses directly. |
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
The compatibility layer adapts Tokio sockets to futures I/O. There is no swarm,
automatic discovery, DNS transport, relay or direct internet connection.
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
scripts/clippy-mairc
scripts/rch-mairc --base HEAD --clean-overlay --no-overlay -- test --locked --workspace
scripts/rch-mairc --base HEAD --clean-overlay --no-overlay -- build --locked --release -p mairc-net --bin mairc-net
```

For runtime comparisons, omit the first line of each `cargo tree` listing
because it includes the absolute checkout path. Recheck the isolated tree
when adding new packages. Retest malformed SOCKS responses, stream bounds,
both peer pins, reconnects and address changes before a rollout.
