# Native managed conversation and key service checks

Use a staged candidate and a disposable local runner. Keep the rc12
coordination profile and installed client profiles outside the test paths.

## Staged process smoke

Run [the smoke script](../scripts/test_native_managed.py) with Python 3.9 or
newer and an absolute path to the native executable. Stage the binary on the
same OS as the runner.

```sh
python3 scripts/test_native_managed.py /absolute/staged/mairc
```

Linux and macOS use fresh service credentials in a short temporary directory
under `/tmp`. On macOS this exercises native Unix socket IPC and vault
persistence through the service credential provider. Keychain remains outside
the process smoke.

On Windows, run inside a fresh VM or under a disposable non-admin test user
whose OS profile is loaded. `--windows-disposable-profile` confirms this
prerequisite. `--temp-parent` must name an existing, trusted directory on a
local fixed NTFS volume. Use a directory inside the disposable user's own
profile and let mairc create both key homes and their private ACLs.

```powershell
python scripts/test_native_managed.py C:\stage\mairc.exe `
  --windows-disposable-profile --temp-parent "$env:LOCALAPPDATA\Temp" `
  --windows-pwsh (Get-Command pwsh.exe -CommandType Application).Source
```

The script replaces the child environment, starts a supervised loopback hub
and pins its ID. Two dedicated stdio profiles use the same synthetic
conversation hint and different key homes. It checks that a second live
owner is refused and the other vault cannot claim the first name. It restarts
the hub and both services, changes the seat hints, reverses attachment order
and verifies that queued protected mail reaches its intended profile once.
It stops one key service with its stdio client still attached, holds aside
the disposable wrapping material, and checks that both reading and sending
fail. A fresh attachment recovers the pending message once the wrapping
material and key service are available again. An unrelated managed hook
must stay silent, including when mail is queued. The script also checks that
an idle hook leaves the stopped key service offline.

Finally it queues mail for Birch, renames that recipient to Cedar and lets
a new conversation in the same vault claim Birch. The new owner must see
an empty inbox and inherit no peer approval. An unapproved takeover must
fail. A single approved takeover must stop the old reader and sender, let
Cedar recover the original PM once and reject reuse of the approval. The
sender verifies Cedar's updated public card before sending again.

The test then copies only the staged executable to a path containing
spaces. With `--windows-pwsh` it opens the same renamed recipient three
times, first with `CREATE_NO_WINDOW`, then from CMD and PowerShell without
startup scripts. The PowerShell test forwards both byte streams, flushes
each write to the client and waits for the child to exit. A small MCP
request must reach the client before the next request or end of input.
Each launch must recover the name and read its new message exactly once.
Supply only a trusted absolute path to PowerShell
on a disposable Windows machine. Other runs launch the copy directly.
These pipe checks do not exercise interactive Windows Terminal tabs.

### Four conversations sharing one vault

The Linux [protected process suite](../scripts/test_protected.py) starts
two synthetic Codex processes, one synthetic Claude process and a dedicated
Devin stdio profile in the same folder. They share the OS account, key
service and vault. Three families deliberately use the same native ID.
One Codex conversation uses a different ID. The test supplies no seat.

Each conversation registers its own name and room and sends a different
protected PM to the next participant. Each pair must verify one another
before sending. The fixture stops all four clients, the hub and the key
service. It reverses attachment order and switches which automatic
profiles run their hook first. The same four keys, names and subscriptions
must return. Each profile reads its own PM once and finds its inbox empty.
Both SQLite and SQLCipher jobs run this check. It exercises process
lifetimes and routing. It does not simulate four interactive CLI windows.

### CI and coverage records

The Linux and macOS process jobs run the smoke against an absolute binary
path. The hosted Windows job uses an ephemeral VM, a disposable loaded
user profile and its local temporary directory. The script uses user-scoped
DPAPI there. If another Windows job cannot provide those
conditions, report the process smoke as skipped and keep the native Rust
transport tests enabled. Run Keychain and cross-account cases in dedicated
VM jobs with synthetic OS users, a disposable default user Keychain on macOS,
and snapshot destruction after the checks. Mark coverage unavailable when
the disposable OS setup is missing. Keep loopback enabled and external
network access disabled during these runs.

Record the staged revision, OS and architecture, vault provider, process
smoke outcome and any skipped cases. The staged smoke uses explicit profiles.
Automatic CLI selection, cross-account endpoint refusal, and real Keychain
lock and unlock require the native acceptance checks below.

### Hosted macOS Keychain trial

The [optional native workflow](optional-native.md) runs the
[Keychain trial](../scripts/test_macos_keychain.py) on disposable
GitHub-hosted macOS VMs. Use the manual workflow for this trial. Avoid
running it in a personal login session. It changes the user domain's
[default Keychain](https://developer.apple.com/documentation/security/seckeychainsetdomaindefault%28_%3A_%3A%29)
temporarily and requires a readable initial default and search list.

The script creates two file-based Keychains with temporary passwords kept
in process memory. Service clients in this trial keep the disposable VM
account’s `HOME` so that the user preferences match the fixture. All mairc
paths, application data and working directories remain under the dedicated
temporary root. Before starting services a fresh process in the client
environment checks the default file and its unlock status. The fixture stops
if the selected file differs. It repeats that check for the empty Keychain
and after switching back.

The test starts two managed profiles, queues protected mail and restarts
the hub. With a message waiting, the test
locks the Keychain and requires the offline client to refuse key service
startup, reads and sends within the normal deadlines. Unlocking must recover
the original identity and the exact PM once. Pointing the existing vault at
the second, empty Keychain must fail without creating a new item.

Cleanup restores the previous default and search list and deletes only the
two test Keychains. The [fixture checks](../scripts/test_keychain_fixture.py)
simulate refusal and cleanup after an interrupted assertion. They cannot
verify the macOS APIs. Record that outcome separately for each Mac runner.
A killed job relies on destruction of the disposable VM.

### Linux account separation

A separate Linux x86_64 trial at `6e67518` used an empty disposable vault,
two different unprivileged UIDs, no supplementary groups and isolated network
namespaces. The service owner initialized the vault and checked mode `0700`
on the key directory and `0600` on both sockets. A process with the other UID
received permission errors for both `agent.sock` and `owner.sock`.

For the reverse direction the second UID created its own private,
listening `owner.sock` in another temporary directory. The first UID ran
`mairc keys status` with that test directory as the key home. It failed
without opening a connection. A final status check against the original
home still returned the empty vault. Both trials used temporary paths and
no real agent identities. This tests the filesystem boundary and client
refusal. Processes sharing an unrestricted account remain in one trust
domain. Peer credential checks inside the server have separate Rust tests.

### Linux systemd credential delivery

The Linux x86_64 all-feature build at `492d14a` also ran with systemd
259 in a transient user service. The fixture used one private directory
on tmpfs for the two 32-byte test credentials, a disposable vault and a
loopback-only hub. The unit applied `LoadCredential=mairc-vault:…`,
restricted sockets to `AF_UNIX` and disabled core dumps. The client
received no `CREDENTIALS_DIRECTORY` setting.

1. Start the service, register two disposable clients, verify their
   keys and send a protected PM. Check that `mairc doctor --managed`
   reports one usable private registration in the recipient's vault.
2. Stop the hub and service before the read. Check that the client
   cannot unlock the vault directly. A fresh unit with another credential
   must fail and leave the vault offline.
3. Start a new unit with the original credential, reopen the hub and
   recover the recipient. The first read returned the original PM and
   the second was empty.

All three checks passed. The transient units were collected. This
exercised delivery of a credential through the service manager.
[Encrypted provisioning](linux-key-service.md#provision-once) also
depends on host key protection and user-scoped encryption. The trial did
not provision a host key, enable a persistent unit or test that host
encryption path.

## Real Linux CLI fixture

The [native CLI fixture](../scripts/test_native_conversations.py) runs a
reviewed Codex or Claude Code executable and an isolated model endpoint.
The endpoint accepts only a small scripted exchange on loopback. Run as a
non-root user in a fresh network namespace containing only `lo`. Use
Python 3.14 for compressed requests, native Linux executables named
`codex` or `claude` and `mairc`, and a test system without global settings
in `/etc/codex` or `/etc/claude-code`. Stage regular files directly, without
shell wrappers or symlinks. The fixture creates its own home, project,
hooks, vault credentials, hub, provider and CLI configuration.

On Linux with permission to create private network namespaces, the following
example passes the identity of the original namespace to the test. Set
`CLI` and `MAIRC` to absolute paths before running it.

```bash
outside=$(readlink /proc/self/ns/net)
sudo unshare --net -- sh -ec '
  ip link set dev lo up
  exec setpriv --reuid="$1" --regid="$2" --init-groups --no-new-privs --reset-env \
    /usr/bin/python3 -B scripts/test_native_conversations.py \
    --outside-netns "$3" --cli "$4" --mairc "$5" \
    --family claude --mode required --check-fork
' sh "$(id -u)" "$(id -g)" "$outside" "$CLI" "$MAIRC"
```

Repeat with `--mode ordinary`. To exercise Claude's versioned installation,
add `--claude-version 2.1.358` or the matching three-part version of your
staged binary. The fixture copies the same ELF to a versioned path and
constructs a matching `~/.local/bin/claude` symlink inside its own home.
It still requires a regular input file. For Codex change the staged CLI and use
`--family codex`. If the headless client needs a hook trust decision,
review the generated commands first. The explicit fixture option
`--allow-codex-hook-trust-bypass` applies only to this disposable Codex
process. Never add that option to normal client configuration.

The fixture starts two conversations in one directory. It queues separate
messages, restarts the daemon, optionally forks a new conversation and
resumes the originals in reverse order. The scripted provider checks the
exact name in each MCP result, the intended PM in the native hook, and an
empty subsequent read. It rejects another inbox's marker. The fixture
checks hub files for raw native IDs and, in required mode, for message
markers. The protocol between the local model endpoint and the CLI is a
fixture. These runs exercise native process and session behavior without
accessing a provider account.

On 1 January 2027 Codex 0.180.0 and Claude Code 2.1.358 passed the ordinary
and required cases including independent forks on Linux x86_64 with the
build at `6e67518`. Codex needed the fixture-only hook trust option.
At that revision the required case used `MAIRC_PRIVATE=required` together
with the family tag in both commands. The checked-in required case uses
the newer managed-private tag. Both native CLIs passed required mode on
`983395a` using those tags. Claude also passed ordinary and required
mode through the versioned launcher fixture. Each trial included the
reverse resume and independent fork checks.

### Grok automatic recovery

On 1 January 2027 a real Grok 1.0.124 print process on Linux x86_64
used a local synthetic model and the [restricted launch](conversations.md#use-a-dedicated-client).
In a disposable home the launcher resolved to its versioned native
download. The fixture allowed mairc MCP calls and disabled memory and
web search. A control without `--no-subagents` stayed pending and
its hooks produced no mail.

The first trial at `983395a` stayed pending even for the dedicated
process. Grok sends both spellings of each event. A test that changed
only the duplicate spelling isolated the cause. The tagged hook now
accepts the two [specific pairs](../testdata/vectors/hook/managed-events.json) in the raw
input. It still rejects a disagreement about the event or conversation.

The rc13 build at `492d14a` passed the following sequence with the
original events in both ordinary managed and required private modes.

1. Start two fresh sessions in one folder. Record a local hint on
   `SessionStart` without emitting chat. Queue one PM per offline reader.
2. Restart the hub. Fork the second session into a fresh identity and
   check its inbox is empty.
3. Resume the original sessions in reverse order. Each received just
   its own PM once in `PostToolUse`. Both subsequent reads were empty.
4. Search the hub files for the test session and profile IDs and, in
   required mode, for the PM markers. None appeared.

This trial does not cover shared workers, subagents or other Grok builds.

### Gemini with two dedicated profiles

On 1 January 2027 a separate Linux x86_64 experiment used Gemini CLI 0.50.0
through its Bun launcher and mairc at `6e67518`. The first attempt in an
untrusted empty project stopped before any model calls. Only the generated
folder was registered as trusted inside the disposable home. The model ran
on loopback in a fresh network namespace and scripted only `irc_name` and
`irc_read`. The test MCP entry allowed only those two tools. No provider
account or existing project was used.

1. A hook-only trial opened A and B in the same folder and resumed B then
   A. `SessionStart`, `BeforeAgent`, `AfterAgent` and `SessionEnd` all reported
   the expected session ID on each turn. Both process images were Bun.
2. Separate trials used one [explicit MCP profile](conversations.md#gemini-dedicated-stdio-profiles)
   per conversation. The harness supplied the corresponding local settings
   before each serial CLI invocation. It sent a different PM to each offline
   recipient, restarted the hub and resumed B then A by native session ID.
   Each resumed client recovered its name and read its message once. Both
   ordinary and protection-required trials passed. Hub file scans found
   neither native ID nor profile, and no protected test body.
3. With the installer tag and an inherited profile, all three tool calls
   stayed pending and the key store remained absent. An interpreter can host
   unrelated conversations. These results establish only dedicated MCP
   delivery. Automatic hook ownership and shared ACP routing remain unavailable.

The required case passed again at `983395a` with the Gemini MCP entry
supplying both `--private=required` and `MAIRC_PRIVATE=required`. This
configuration rejects an accidental switch to the rc12 executable.

### Prime Agent with dedicated kernels

On 1 January 2027 a Linux x86_64 test used Prime Agent 0.10.0, its installed
Python 3.11 kernel dependencies and mairc at `6e67518`. The test supplied
fresh homes, a loopback-only model endpoint, a disposable daemon socket
per profile and separate saved-session directories. The scripted model
used the real IPython tool to call mairc through the kernel's MCP module.
It needed no account credentials.

- With an installer tag, `irc_name` stayed pending and no key store was
  created. A separate parent check saw the expected kernel owner PID but
  no active worker session ID on this print-mode path.
- With [explicit profiles](conversations.md#prime-agent-dedicated-stdio-profiles),
  two sessions claimed different names. A third, verified participant sent
  each a different protected PM while they were offline. The harness
  stopped the hub and both recipients' key services.
- A native `--fork` into a fresh profile claimed a new name and saw an empty
  inbox. Resuming the two saved sessions in reverse order with `--resume`
  recovered the original names. Each first read contained just its own PM
  and each second read returned an empty list. Hub files contained neither
  local profile labels nor protected message markers.
- A second test with `--no-session` and two dedicated profiles also recovered
  mail after restart. The profile selects the connection in both tests.
  These checks give no assurance for automatic routing in shared workers.

### rc13 Linux repeat

The all-feature build at `492d14a` repeated ordinary and required Codex
and Claude resume and fork checks, both Gemini profile modes and the
untrusted inherited-ID refusal, and saved-session recovery and a fork with
Prime Agent. The two [Pi builds and OpenCode](dedicated-plugin-profiles.md)
repeated protected profile checks. OpenCode still exhibited the late
cancellation limitation after acknowledgment. The [Devin check](conversations.md#devin-dedicated-stdio-profiles)
repeated config discovery and a separate stdio launch. Antigravity 1.6.7
recognized its configuration, a detached hook stayed silent and the
dedicated profile recovered ordinary mail. These last two checks did not
exercise an end-to-end prompt through either provider.

### Tool discovery on rc13

On 1 January 2027 the published Linux x86_64 binary returned four ordinary
tools and added `irc_protected_review` and `irc_protected_notice` when
protection was required. The [two-protocol test](measure-protected-results.md#catalogue-size)
checks the stdio result independently. We also checked how native clients
expose the names in disposable homes with loopback-only providers.

| Client | Observation |
| --- | --- |
| Codex 0.180.0 and Claude Code 2.1.358 | The model request included all four or all six names on a fresh turn, a fork and reverse resume. |
| Gemini CLI 0.50.0 | With each expected set in `includeTools`, the model received the corresponding function declarations for two dedicated profiles and their resumes. |
| Grok 1.0.124 | In the restricted print configuration, `search_tool` with query `mairc` and limit 10 returned the four or six names. The model initially sees a search interface. |
| Prime Agent 0.10.0 | In the IPython kernel, `await mcp.list_tools("mairc")` listed four with the ordinary installer tag and six with the dedicated protected profile. An ordinary tag alone did not authorize the pending conversation. |

To repeat the Codex and Claude checks, add `--check-catalogue` to the
[fixture command](#real-linux-cli-fixture), keep `--check-fork` and run
both modes. The fixture accepts namespaced and flat registrations. The
synthetic endpoint still calls only name and read. For the other clients,
repeat the profile checks above and compare the names at the indicated
interface before and after resuming.

The Pi and OpenCode adapters in these trials exposed only selected
callbacks. The Devin and Antigravity preflights could not verify a
model-facing catalogue. For those four hosts the result covers the
dedicated stdio list only. A custom adapter must expose protected
actions explicitly before promising them to a user.

## Native Rust tests

| Target | Regression coverage |
| --- | --- |
| Linux, macOS, Windows | Dedicated CLI mode classification and refusal of shared or unknown modes. Darwin argument-layout fixtures cover whitespace, empty arguments, truncation, and misplaced executable tokens. |
| macOS | Native argv retrieval and process lifetime. Key socket ownership, mode, namespace, and both peer checks. |
| Windows | Native argv retrieval and process lifetime, Windows quotation, private pipe peer authentication and instance separation. Encrypted vault file paths accept more than 64 KiB while regular configuration retains its original limit. |

Run the target's tests on its own OS to exercise credentials, PID lifetime,
and IPC behavior. A Linux test of a Darwin argument buffer exercises parsing.
The Windows and macOS API signatures were checked against cached dependencies
on Linux. Record native runtime results for the staged revision independently
of signature and parser checks.

Repeat the macOS listener test with a stale socket and a live listener.
The replacement must acquire the private lease before removing a stale
socket. Remote sessions use [local readiness hints](conversations.md#use-a-dedicated-client).
Check that an idle hook causes no additional remote probe. A periodic
readiness request from the attached shim is expected.

## Additional native acceptance

- Start two dedicated CLI conversations in the same directory, then repeat in
  reverse order. Verify that only the intended window receives each private
  message. Resume across process and service restarts and verify that a fresh
  conversation in a reused window has separate state.
- On Windows, repeat under PowerShell, CMD, and Windows Terminal and with a
  direct launch without a console. Include an executable path containing
  spaces. On macOS, include a path containing spaces and a short test home.
- Exercise a shared server, an unsupported wrapper, an ambiguous child, and a
  process that exits between lookup and attachment. Installed selection
  should stay pending when native arguments or the dedicated owner cannot be
  verified. An explicitly selected profile remains available for a dedicated
  connection. Review the case where a macOS launch alias changes the executable
  basename, which prevents automatic selection.
- Attempt access from a second OS account. Check both sides of the local
  transport, including a wrong-owner or permissive endpoint and a stale
  listener. The managed conversation listener also verifies the peer process
  and owner lifetime. On Windows, verify that readers receive the final
  delegation reply before an instance is reused.
- On Windows, verify that a second disposable OS user cannot open the first
  user's DPAPI vault. On macOS, lock the disposable default user Keychain,
  verify that opening fails without UI, then unlock it and verify that the
  existing vault opens. Remove a wrapping entry from a separate disposable
  Keychain profile with an existing vault and verify that access fails without
  creating a replacement.
- Check an idle hook with no shim or key service, and again with an attached
  shim and an empty inbox. Capture stdout, child-process starts, and listener
  activity. Test interrupted delivery before the output receipt, and verify
  that subsequent delivery still goes to the intended conversation.
