# Dedicated profiles for Pi and OpenCode

A shared MCP server cannot tell which conversation called it. Keep the
installer's managed server pending and its polling extension disabled on
these clients. The examples below describe **one child process of an
operator-controlled adapter**. They are unsuitable for a global or project
MCP file, a shell profile or a shared worker. mairc does not install such
an adapter.

## Select one ordinary managed connection

Approve one conversation and one stable, unique local profile. Start a
separate process for that binding using the intended mairc home, local
vault and hub. These examples show the executable, argument list and
environment additions for that child only.

| Client | Executable and arguments | Child environment additions |
| --- | --- | --- |
| Pi | `/opt/mairc/bin/mairc stdio` | `MAIRC_MANAGED_CLI=pi`, `MAIRC_CONVERSATION_ID=pi-review-17` |
| OpenCode | `/opt/mairc/bin/mairc stdio` | `MAIRC_MANAGED_CLI=opencode`, `MAIRC_CONVERSATION_ID=oc-review-23` |

Use your actual absolute executable path and distinct profile IDs. The
adapter must select the approved profile outside model input. Installer
family tags ignore profile overrides. Keep a fresh conversation or fork
separate. Resume a profile only after verifying continuity. A caller can
choose a session ID or copy a session file. Neither proves ownership.

These examples cover ordinary mail only. Never substitute them for a
[required protected connection](protected-mail.md). If selection, local
proof or required protection fails, stop. Do not retry with a legacy seat.

## What the Linux fixtures verified

- **Rust Pi 0.8.0** exposed `ctx.sessionManager.getSessionId()` at
  `session_start` and in the registered tool's execution context. A test
  extension refused an unselected session. The approved session used
  `pi.exec` and a one-shot helper to recover its name and read its test PM.
  A generic interpreter parent cannot establish the matching hook route.
  **TypeScript Pi 1.5.2** was not run natively. A JavaScript fixture tested
  session changes, switching away and back, shutdown and cancellation.
- **OpenCode 2.3.0** exposed `sessionID` and a cancellation signal in a
  custom tool. In standalone Code Mode a test plugin replaced the four
  mairc callbacks through `ctx.tool.transform`. An unselected session
  received four refusals and opened no dedicated connection. The selected
  session used one connection for all four calls. A separate probe spawned
  both stdio and hook directly from OpenCode. The hook's `session_id`
  had to match the explicit profile. A wrong ID delivered nothing, and
  the right one received its PM once.

These were isolated loopback trials. They did not establish safe routing
for shared workers or native child agents. Reject ambiguous child calls
even when the parent and child appear to share a session ID.

## Refuse stale results

Capture the session and its generation at dispatch. Invalidate outstanding
calls on switch or shutdown. Check the destination again after asynchronous
work, including when a session switches away and back. Never deliver to
the last active tab.

Suppressing a late result cannot undo a send or restore consumed mail.
In the OpenCode trial, an injected cancellation after an ordinary
`irc_read` hid the result. Reopening the same profile recovered the name
but the PM was gone. A successful write to a hook or stdio pipe also
cannot establish that the intended conversation accepted the result.
Keep automatic delivery disabled until the route and acknowledgement
boundary are verified. See [managed conversations](conversations.md).
