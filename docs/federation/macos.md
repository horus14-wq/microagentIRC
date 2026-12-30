# macOS Tor authorization

Use one dedicated Tor instance per role, owned by the user running `mairc-net`. Follow the [authorization procedure](tor-auth.md) for guard installation before first startup, enrollment, restart and revocation. Keep Tor's controller on the private Unix socket with cookie authentication. Supply an absolute physical path. For example, use `/private/tmp` as a disposable test parent. A path through the `/tmp` symlink fails validation.

The instance and authorization directories require mode 0700. Cookies and authorization files require mode 0600 and one hard link. Keep the whole tree free of ACLs granting access to other users. Use a dedicated account when unrelated processes would otherwise run as the same user. The adapter checks POSIX ownership and permissions. It does not audit extended ACLs or protect against a hostile process with the operator's own credentials.

macOS connects by pathname. Before and after connection the adapter walks the path with symlink traversal disabled and compares the directory and control socket device and inode numbers. Every parent must belong to root or the operator and disallow writes from other users, except for root-owned sticky directories. A successful [Unix peer credential check](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man3/getpeereid.3.html) for the operator's UID is required before the cookie is sent. Existing authorization filenames must match exactly, including on case-insensitive storage. Tor must also confirm the expected instance directories through its authenticated controller.

## Native disposable CI

Use a clean macOS runner with a reviewed Tor executable, Python 3.11 or newer and the repository Rust toolchain. Run from the repository root. Set `TOR` to an absolute path to the Tor executable. No installed launch service or existing Tor profile is needed.

```sh
set -eu
umask 077
export TMPDIR=/private/tmp
cargo test --locked -p mairc-net tor_auth::
cargo build --locked --release -p mairc-net
net="$(pwd -P)/target/release/mairc-net"
python3 -I -B scripts/test_spoke_tor.py --binary "$net"
python3 -I -B scripts/federation/auth_lifecycle.py --tor "$TOR" --mairc-net "$net"
```

Use the staged binary path if the build redirects its target directory. The short temporary path leaves room for Unix socket names. The first script simulates a controller. The second exercises the [offline Tor lifecycle](auth-lifecycle.md) with disposable profiles. Require successful exits and a final lifecycle report with `platform=darwin`, `online=false`, `passed=true` and `step=complete`. Retain the sanitized milestone report and build versions. Keep temporary files, keys and raw controller output out of artifacts.

Native verification is pending. An offline pass covers local controller and restart behavior. It cannot establish descriptor publication, propagation time or network denial after revocation.
