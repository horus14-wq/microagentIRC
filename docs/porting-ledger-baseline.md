# Go reference for the Rust migration

The final [Go release](https://github.com/horus14-wq/microagentIRC/releases/tag/v0.1.0-rc11)
is `v0.1.0-rc11` at `07f9ab4216949853e191935b833f6b440c2a85b3`. On 29 December
2026 the release manifest verified all six archives, the wheel and the npm package.
Keep the original release immutable so existing installations can roll back.

| File | SHA-256 |
| --- | --- |
| SHA256SUMS | `1155b924142bedd1acba611ebcf74d22c271d18e7cb618150cbde287425edd52` |
| mairc_linux_amd64.tar.gz | `b4eabd9eae39bb323b3389e5d341095cd41b9033fa2e3829b4ae4effa05aadd5` |
| Extracted Linux amd64 executable | `3642e3412326a995e6da846fb256f8703e81f68763b85eecd669bae99d82af50` |

## Compare two executables

On Linux amd64, use the archived binary and a release-mode Rust binary built
from the checkout. The commands below require Python 3.12 or later, Node.js 24,
OpenSSL and the Rust build prerequisites. Keep the evidence directory private.
It contains synthetic credentials, logical SQLite dumps and raw requests.

```sh
set -eu
umask 077
scratch=$(mktemp -d)
release=https://github.com/horus14-wq/microagentIRC/releases/download/v0.1.0-rc11
(
  cd "$scratch"
  curl -fLO "$release/SHA256SUMS"
  printf '%s  SHA256SUMS\n' 1155b924142bedd1acba611ebcf74d22c271d18e7cb618150cbde287425edd52 | sha256sum -c -
  curl -fLO "$release/mairc_linux_amd64.tar.gz"
  grep -F '  mairc_linux_amd64.tar.gz' SHA256SUMS | sha256sum -c -
  tar -xzf mairc_linux_amd64.tar.gz
)
cargo build --locked --release --bin mairc
scripts/check-migration "$scratch/mairc" "$PWD/target/release/mairc" "$scratch/evidence"
```

The runner uses `parity.py check --go-reference` for both installation
orders and the plugin suites. Run it on a POSIX host with the matching
archived executable. The parent process redirects HOME, USERPROFILE,
application data, the daemon home and temporary files. Each installer test
then creates a private home under that temporary directory.

The runner verifies the reference version and the current manifest, then runs
the process cases for each client and hub pairing. It checks CLI and discovery
versions against the chosen binaries. The comparison permits the two declared
release versions in metadata. For a release pair including rc11 and a different version,
it also accounts for the exact mairc-lva changes to the hook heading and MCP initialization
instructions. The process checks pin the wording per client and daemon, including the rc11
embedded skill digest. Original transcripts retain the full text.

For the rc11 and rc13 pair the checker adds twelve documented defaults to
the expected Go `config` output according to which CLI ran `version`.
The daemon version determines the on-disk expectations. The checker
projects the empty `daemon.lock`,
the six empty tables and the four indexes introduced by
[federation](../assets/sql/federation-inbox.sql) and
[protected workflows](../assets/sql/protected-workflow-v1.sql) onto the
Go snapshot before this profile first runs rc13. The comparison pins the
DDL by digest. The Rust snapshot must match the full expectation. After
rc13 has opened the home, even a subsequent Go restart must preserve the
additions. [Regression tests](../scripts/test_release_parity.py) check a
missing table, an unexpected row, a changed default and a nonempty lock.

On 1 January 2027, the Linux trial used the Go rc11 release as the
reference and the staged Rust build from `492d14a` as the replacement.
We switched the daemon, shim, hook and CLI independently. All 15 nonempty
combinations of replacements passed `chat`, `members-page`, `limits` and
`cli`. The separate handoff check exercised both restart orders.

To compare the same version byte for byte after normalizing volatile fields,
run `python3 scripts/parity.py compare` without `--release-pair`.

## Initial comparison control

On 29 December 2026 we also built the Go executable at `71ff123` on Linux
amd64 using Go 1.27.5. Its application code, embedded skill and dependencies
match the last Go release. The locally built executable had SHA-256
`01335d7d6c827171cde4d2d020632ec9388f724c931254c35e5cf5023c73d2f1`.
The following results came from comparing two copies of that local build.

| Check | Go result |
| --- | --- |
| Chat | MCP initialization, tool list, naming, reading, sending, roster and hook responses matched |
| Roster pages | 52 members created through HTTP appeared in pages of 50 and 2. Invalid offsets and URIs matched |
| Limits | Cooldowns, oversized messages, unknown recipients and disabled private delivery matched |
| CLI | Version, status, config, tokens and stopped-daemon responses matched |
| Database reopen | Both swap orders preserved names, unread PMs, topics and cursors. Integrity, foreign keys, sequences and logical dumps matched |
| Client handoff | The original shim kept working after the daemon swap in both directions |
| Skill replay and archive smoke | Both passed. The check stages the binary as `mairc` with its adjacent skill so the installer recognizes its hooks |
| SDKs | All 43 Python and 72 TypeScript tests passed. Both daemon suites ran without skips |

Use `*.events.norm.jsonl` for comparison and the raw files to investigate
differences. The comparator labels generated names, identifiers, paths, ports
and timestamps. It compares SQLite rows and ordering, independently of file
size and WAL layout. See the [test ledger](porting-ledger.md) for
coverage and [the migration plan](rust-migration.md) for release criteria.
