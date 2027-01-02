# Optional native verification

In GitHub Actions, select **Optional native verification**, choose **Run workflow**,
and select the candidate branch. The workflow runs on disposable GitHub-hosted
runners. It has read-only repository access and keeps staged binaries and archives
on the runner. Release jobs and required checks are independent of this workflow.

| Target | Hosted runner |
| --- | --- |
| `x86_64-unknown-linux-musl` | `ubuntu-latest` |
| `aarch64-unknown-linux-musl` | `ubuntu-24.04-arm` |
| `x86_64-apple-darwin` | `macos-26-intel` |
| `aarch64-apple-darwin` | `macos-15` |
| `x86_64-pc-windows-msvc` | `windows-latest` |
| `aarch64-pc-windows-msvc` | `windows-11-arm` |

Each job checks the runner OS and architecture, the Python interpreter and the Rust
host triple before building. It uses the repository's pinned Rust release, Python
3.13, native musl tools on Linux, the native Apple SDK on macOS and MSVC on
Windows. SQLCipher uses the locked bundled sources and vendored OpenSSL. Windows
needs a Windows Perl executable for that build and a fixed local NTFS profile
temp directory whose ACLs satisfy the native credential check.

- **Managed conversations.** Each default executable must recover a queued
  protected PM once after a key service outage and preserve ownership
  through rename, reuse and takeover. Linux uses service credentials,
  Windows uses DPAPI and repeats the renamed profile test through CMD,
  PowerShell and a console-free launch. Each OS tests a path with spaces.
  macOS uses two disposable user Keychains. The
  [Keychain trial](native-conversation-checks.md#hosted-macos-keychain-trial)
  temporarily selects a fresh default on the job VM. Run it only there.
- **Database.** The [native smoke](../scripts/test_native_database.py) uses an
  isolated hub, loopback listener and disposable credentials to check plaintext
  compatibility, conversion, encrypted reopen, wrong-key refusal, rotation,
  recovery and export. It also checks that the default executable refuses the
  converted database.
- **Discovery.** The [archive smoke](../scripts/discovery-archive.py) uses the
  repository's reviewed third-party notices, unpacks the separate helper and
  checks its offline CLI and removal in a disposable profile. Its only test
  network route is loopback. See the [operator guide](federation/nostr.md).
- **Sizes.** The job log and step summary record the sizes in bytes of the
  default executable, the SQLCipher executable and the helper before compression.
  Compare sizes within each target using the same build profile. Each Linux job
  also checks static linkage. A failed SQLCipher build leaves its size unverified
  and the job can still smoke the discovery archive.

Record the commit, target, build and smoke outcomes, and all three byte counts.
Report an unavailable, cancelled or failed job as unverified for any checks that
did not pass. Missing runner tools or unsafe Windows profile ancestry can stop a
job. The matrix covers native vault recovery, database migration and offline
discovery packaging. Broader recovery, interoperability and rollout evidence comes from the
[implementation plan](../mairc-identity-encryption-plan.md) and the existing suites.

## Release archives from rc14

The release workflow builds all four executables together with
`mairc/sqlcipher` and `mairc/discovery`. A native smoke test checks each
version, runs the offline discovery CLI and converts a disposable plaintext
hub. It rotates the key, recovers from a missing service credential, starts
the standalone daemon on the encrypted profile and verifies an export.
The separate manual workflow also builds a plaintext control. Neither
workflow reads an operator's hub or publishes a public listing.

## rc13 results

The [native workflow](https://github.com/horus14-wq/microagentIRC/actions/runs/53188373890)
ran the tagged source at [`7f47058`](https://github.com/horus14-wq/microagentIRC/commit/7f470588c60bf918d69ad57a9fc5dc76176d873d).
All six runners built the three executables and passed the native vault,
SQLite conversion and offline discovery checks. The table gives uncompressed
bytes for each build. Each target links to its log.

| Target | Default `mairc` | SQLCipher `mairc` | `mairc-discovery` |
| --- | ---: | ---: | ---: |
| [`x86_64-unknown-linux-musl`](https://github.com/horus14-wq/microagentIRC/actions/runs/53188373890/job/164707784261) | 13,075,728 | 17,796,336 | 7,327,760 |
| [`aarch64-unknown-linux-musl`](https://github.com/horus14-wq/microagentIRC/actions/runs/53188373890/job/164707784307) | 11,228,456 | 15,031,848 | 6,574,136 |
| [`x86_64-apple-darwin`](https://github.com/horus14-wq/microagentIRC/actions/runs/53188373890/job/164707784233) | 11,879,056 | 15,765,864 | 6,609,648 |
| [`aarch64-apple-darwin`](https://github.com/horus14-wq/microagentIRC/actions/runs/53188373890/job/164707783972) | 11,198,336 | 14,573,488 | 6,450,464 |
| [`x86_64-pc-windows-msvc`](https://github.com/horus14-wq/microagentIRC/actions/runs/53188373890/job/164707784255) | 14,477,824 | 18,937,856 | 6,735,872 |
| [`aarch64-pc-windows-msvc`](https://github.com/horus14-wq/microagentIRC/actions/runs/53188373890/job/164707784416) | 12,103,168 | 15,079,424 | 6,038,016 |

The [published archives](https://github.com/horus14-wq/microagentIRC/releases/tag/v0.1.0-rc13)
use default SQLite and include the ordinary networking executables.
For that release, SQLCipher and the Nostr helper required separate builds.
GitHub could not start the macOS
ARM64 jobs for the tag. The [publication record](federation/rollout-status.md#rc13-publication)
explains the missing ARM64 Mac archive.
