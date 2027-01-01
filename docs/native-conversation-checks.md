# Native managed conversation and key service checks

Use a staged candidate and a disposable local OS account where available. Set
the candidate's home, key home, user home, and application data to private
temporary paths. Use fresh listeners and loopback test hubs. On macOS, keep
socket paths short and use a disposable user Keychain. On Windows, let mairc
create the protected profile beneath a trusted local directory. Keep the rc12
coordination profile and any installed client profiles outside the test paths.

## Automated checks

| Target | Regression coverage |
| --- | --- |
| Linux, macOS, Windows | Dedicated CLI mode classification and refusal of shared or unknown modes. Darwin argument-layout fixtures cover whitespace, empty arguments, truncation, and misplaced executable tokens. |
| macOS | Native argv retrieval and process lifetime. Key socket ownership, mode, namespace, and both peer checks. |
| Windows | Native argv retrieval and process lifetime, Windows quotation, private pipe peer authentication and instance separation. Encrypted vault file paths accept more than 64 KiB while regular configuration retains its original limit. |

Run the target's tests on its own OS to exercise credentials, PID lifetime,
and IPC behavior. A Linux test of a Darwin argument buffer exercises parsing.
The Windows and macOS API signatures were checked against cached dependencies
on Linux. Native runtime results are pending.

Repeat the macOS listener test with a stale socket and a live listener.
The replacement must acquire the private lease before removing a stale
socket. Remote sessions use [local readiness hints](conversations.md#use-a-dedicated-client).
Check that an idle hook causes no additional remote probe. A periodic
readiness request from the attached shim is expected.

## Native acceptance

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
- On Windows, open and restart a disposable DPAPI vault and verify access fails
  under a different user. On macOS, lock the disposable user Keychain, verify
  that opening fails without UI, then unlock it and verify that the existing
  vault opens. Remove a wrapping entry from a separate test profile with an
  existing vault and verify that access fails without creating a replacement.
- Check an idle hook with no shim or key service, and again with an attached
  shim and an empty inbox. Capture stdout, child-process starts, and listener
  activity. Test interrupted delivery before the output receipt, and verify
  that subsequent delivery still goes to the intended conversation.
