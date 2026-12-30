# Windows spoke Tor authorization

This procedure installs an enrolled spoke's client authorization for one dedicated Tor instance. It does not provision a hub, approve a machine, start or stop Tor, or make a control connection. In particular it never sends a control cookie over TCP. A trusted operator must configure and operate the instance.

Use a local fixed NTFS volume and an absolute, private instance directory `ROOT`, separate from other Tor installations. The current account must own and control its directory tree. The Windows private store rejects unsafe paths, reparse points, and directories with unacceptable ownership or access control. Run mairc-net and this dedicated Tor instance as the same Windows user; do not grant access to other accounts to make a failing check pass. Windows file ACLs can be inherited from parent directories, so confirm that the directories actually have the required protected access. [Microsoft's file security documentation](https://learn.microsoft.com/en-us/windows/win32/fileio/file-security-and-access-rights) describes inheritance and access rights; [reparse points](https://learn.microsoft.com/en-us/windows/win32/fileio/reparse-points-and-file-operations) can change path resolution.

Configure the dedicated instance's `ClientOnionAuthDir` to the absolute path `ROOT\auth`, and its `DataDirectory` to a separate private `ROOT\data`. Set up a loopback-only SOCKS listener with `OnionTrafficOnly` and `ExtendedErrors`, as in [the Linux procedure](tor-auth.md). Verify the actual Tor configuration and ownership before starting. Do not use a system-wide Tor instance or grant this adapter control over one.

1. Obtain a valid enrolled profile and verify the hub approval through the trusted enrollment channel.
2. Stop the dedicated Tor instance and ensure its process has exited. Keep it stopped until installation finishes. Do not run competing provisioning operations or change the instance directories concurrently.
3. Run `mairc-net tor-auth ROOT`, supplying one LF-terminated JSON line on private standard input, with an absolute profile path escaped as JSON:

   ```json
   {"op":"provision","profile":"C:\\private\\enrollment"}
   ```

4. On `authorization installed; restart required`, start the dedicated instance under the same account. Verify its effective configuration and that the enrolled client can connect. Verify that a fresh unauthorized client is denied. A successful file installation does not establish that Tor loaded the file or that the hub granted access.

The installed `auth\mairc-<onion stem>.auth_private` contains the secret key and must remain private. Its format follows [Tor's client authorization documentation](https://community.torproject.org/onion-services/advanced/client-auth/). The Windows private store publishes through a protected same-directory replacement. A failed operation may leave the desired file installed; keep Tor stopped, inspect the private instance, and retry. Back up and delete secret material only under the operator's established policy.

This backend accepts only `provision`; hub guard, approval and revocation remain unsupported on Windows. It cannot verify that Tor is stopped, its configuration points to this directory, or a service has denied unauthorized clients. Results from synthetic tests do not establish behavior of any Windows Tor package. A release needs separate tests on supported Windows and Tor versions, including permissions, reparse points, replacement, restart, authorized access and fresh unauthorized denial.
