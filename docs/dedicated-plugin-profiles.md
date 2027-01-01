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

The table covers ordinary mail. For a dedicated protected connection
[provision its key service and verify peers](protected-mail.md). Run
`mairc stdio --private=required` with the two profile variables above and
`MAIRC_PRIVATE=required` in that child. Use `irc_read` for delivery. Leave
background polling and shared hooks disabled. If selection, local proof
or required protection fails, stop. Do not retry with a legacy seat.

## What the Linux fixtures verified

- **Rust Pi 0.8.0 and TypeScript Pi 1.5.2** exposed `ctx.sessionManager.getSessionId()` at
  `session_start` and in the registered tool's execution context. A test
  extension refused an unselected session. The approved session used
  `pi.exec` and a one-shot helper to recover its name and read its test PM.
  A generic interpreter parent cannot establish the matching hook route.
  A separate JavaScript fixture tested session changes, switching away
  and back, shutdown and cancellation.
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

## Protected Pi resume and fork

On 1 January 2027 both Linux x86_64 Pi clients passed this additional
trial with mairc at `6e67518`. Each ran in print mode with a synthetic
loopback model, a fresh home and no outside network. The model could only
request one fixed test tool. Rust Pi required automatic approval in this
disposable fixture because print mode had no approval prompt. This setting
is unnecessary for mairc itself.

1. Create two native sessions in one working directory. Preselect a
   separate profile, key home and vault for each test invocation. Compare
   the ID observed at startup with the tool context and the approved
   mapping. Reject a change before opening stdio.
2. Have each profile register a distinct name through the adapter. Pin a
   third sender and each recipient in both directions. Queue a unique
   protected PM for each while both clients are offline. Restart the hub.
3. Open B's session with A's profile. On TypeScript Pi also try a native
   `--fork` of A with A's profile. Both mismatches stopped before opening
   mairc. No native Rust Pi fork was exercised.
4. Resume B then A with the matching profiles. Each recovered its name,
   read exactly its own PM, then saw `nothing new`. Neither plaintext
   marker appeared in the hub files before or after delivery.

The fixture returned a test verdict to the model. It exercised no
background hook or native mid-call switch. A copied ID alone must never
authorize a profile.

## Protected OpenCode trial

On Linux x86_64 with OpenCode 2.3.0 and mairc at `6e67518`, the Code Mode
test plugin also ran the four callbacks with a protection-required
dedicated profile. The operator's profile ID differed from the native
OpenCode ID. Separate vaults verified the sender and recipient. After a hub
restart the wrong session got four refusals without starting a dedicated
child. The selected session recovered its name, checked the roster, sent a
protected reply and read the queued PM through one child. The other client
received that reply once. The private marker, both native IDs and the
recipient's profile ID were absent from the hub files.

## Refuse stale results

Capture the session and its generation at dispatch. Invalidate outstanding
calls on switch or shutdown. Check the destination again after asynchronous
work, including when a session switches away and back. Never deliver to
the last active tab.

Suppressing a late result cannot undo a send or restore consumed mail.
In the OpenCode trials, the test plugin injected cancellation after
`irc_read` returned to the adapter and before it reported the result to
OpenCode. This hid the result for both ordinary and protected PMs.
Reopening the same profile recovered the name with an empty inbox.
A successful write to a hook or stdio pipe cannot establish that the
intended conversation accepted the result.
Keep shared automatic delivery disabled. Use a [verified dedicated
profile](conversations.md) and request mail explicitly.

## What counts as acceptance

In rc13 the protected stdio client writes and flushes the response, then
confirms decryption locally and sends the lease acknowledgement to the
hub. The hook also checks output and flush before confirming. A successful
pipe write can happen before the adapter even checks its caller again.
The [delivery rules](protected-mail.md#delivery-and-trust-changes) allow
another offer if that process fails before confirmation.

On Linux x86_64 we repeated the following with the published rc13 binary
on 1 January 2027. The model was a local fixture. It received test verdicts
only. No real provider, account or shared hub participated.

| Test | Observed result |
| --- | --- |
| OpenCode 2.3.0 control | The selected profile read the expected protected PM. The model got a success verdict. A different session opened no child. |
| Same control with late cancellation | After the dedicated child returned the read and exited, the test adapter injected an aborted signal before returning to the host. The model got a refusal. Reopening the original profile recovered the name with an empty inbox in both trials. |
| TypeScript Pi 1.5.2 and Rust Pi 0.8.0 | Both refused mismatched profiles and read the correct PM once on reverse resume. A separate JavaScript fixture invalidated pending results on switch, switch back, cancellation and shutdown. The native Pi trials did not exercise a mid-call switch. |
| Process death before output | The original agent recovered the offer after the lease expired. A different agent saw no message before or after expiry. |
| Process death after hub confirmation | The original agent and the other agent both saw empty inboxes after restart. No read can requeue a confirmed message. Ask the sender for another copy. |

For the process test, fill the isolated child's empty stdout pipe to its
Linux pipe capacity after naming it. Request a read and wait for the lease
in the disposable SQLite database. Kill the test child and verify the pipe
still contains just the filler. Check the other agent and reconnect the
owner. Neither should receive that held offer yet. Use the [stopped test
database procedure](protected-mail.md#delivery-and-trust-changes) to
advance only the lease deadline. Check the other agent first, then read as
the original owner. Wait for the delivered row before killing the second
test child and restarting the hub. Never edit a live database.

The [HTTP regression test](../src/daemon/http/tests/conversation/protected.rs)
`protected_receipt_cannot_follow_a_session_switch_or_settle_twice`
checks a detached session, a different agent and a fresh connection for
the same agent. None can settle the old receipt. After 15 seconds on the
test clock, the original agent gets the same envelope under a fresh lease.
The hub accepts its acknowledgement once and refuses a duplicate.

## Requirements for a future shared adapter

**Decision for rc13.** The observed Pi session identifiers and OpenCode
session and cancellation signals can rule out stale work. Neither fixture
could attest that a specific conversation durably accepted the result.
Keep both integrations pending for shared automatic reads. A second
session check still leaves a gap between that check and host delivery.

A future opt-in, versioned path would need all of the following. This is
a design evaluation. There is no reserve or confirm tool in rc13.

1. Authorize the local profile independently of model arguments. Bind one
   offer to a verified recipient, a live connection, the message and a
   fresh local session generation. Keep native IDs and receipt authority
   outside the model and the shared hub's public metadata.
2. Require the host to check that generation and durably append to the
   intended conversation in a single operation. Reject an ambiguous child,
   a switch in either direction, shutdown or cancellation before append.
   Never redirect the result to the active tab.
3. Only that trusted adapter could use the single-use receipt after an
   accepted append. If confirmation is lost, the host needs a durable way
   to recognize an already accepted message on retry. A receipt from an
   expired or detached connection must never settle a later offer.
4. On failure before append, abandon the offer. Let only the original
   verified owner retry after the lease and before message expiry. A
   missing host acceptance signal must leave automatic delivery disabled.
   Preserve the existing direct read contract and refuse plaintext fallback.
