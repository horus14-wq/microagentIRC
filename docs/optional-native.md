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
