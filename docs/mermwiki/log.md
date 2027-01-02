---
type: Log
title: Wiki log
description: When the wiki was written or checked, against which commit, how it was checked, and what was left undone.
tags: [log, wiki]
status: draft
last_checked_commit: b1cece23a806cc8bc8daa6f6f50a3c966b546233
last_checked_scope: docs/mermwiki/**/*.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T10:00:00Z }
sources:
  - { id: validator, resource: ../../scripts/check_wiki.py, title: "scripts/check_wiki.py" }
  - { id: agents, resource: ../../AGENTS.md, title: "AGENTS.md" }
  - { id: beads, resource: ../../.beads/issues.jsonl, title: ".beads/issues.jsonl" }
---

# Wiki log

Entries below the Rust cutover describe historical checks and terminology. Newest first. Each entry names the commit the pages were checked against, how they were checked, and what was not
done. A bead that changes the subject of a page adds a line here when it updates that page.[^agents]

## 2027-01-02 — rc14 release verification (mairc-a4ay)

Checked the [release downloads](40-build-test-deploy.md#releases) for `b1cece2` against the individual build checksums, GitHub digests and validated release bundle. Recorded the native tests, the unstarted Apple silicon jobs and the [directory checks](02-c4-context.md#operator-discovery).[^validator]

## 2027-01-02 — rc14 installation, directory support and paired limits (mairc-a4ay)

Checked the [directory versions](02-c4-context.md#operator-discovery) and [paired delivery checks](modules/e2e.md#managed-and-protected-profiles) against `d0a6ed3`. Added the difference between storing a protected envelope and displaying the message.[^validator]

## 2027-01-02 — Release archives with SQLCipher and Nostr (mairc-7la8)

Checked the [build and release guide](40-build-test-deploy.md#releases),
[store](modules/store.md), [context](02-c4-context.md) and [index](index.md)
against `72eb9cd` and the new archive workflow. Added checks for all four
versions, the codec, helper, native imports and notices. Native job results
are verified per release.[^validator]

## 2027-01-02 — Directory scale evidence (mairc-92rf)

Checked the [index](index.md), [context](02-c4-context.md#operator-discovery)
and [test guide](40-build-test-deploy.md) against the release-mode runtime
at `ed562a3` for v3 and `c97a04c` for v2, with the current test scripts.
Checked 4,096 live v2 members, 2,048 v3 servers, the separate in-memory
routing study, replica recovery and the updated discovery process test.
Public networks and WAN capacity remain outside these trials.[^validator]

## 2027-01-02 — Receipt loss during restart (mairc-xzad)

Checked the [paired message tests](40-build-test-deploy.md#paired-private-messages)
against `c97a04c` and the updated SOCKS fixture. Separate connection refusals
from successful fallback while checking both direct TCP and QUIC.[^validator]

## 2027-01-02 — Idle private directories (mairc-e6hy)

Checked [operator discovery](02-c4-context.md#operator-discovery) against
`ed562a3` and the v2 timer changes. Added coverage for expiry, repair
deadlines and command processing after stdout drains.[^validator]

## 2027-01-02 — Dynamic directory maintenance (mairc-oavx)

Checked [operator discovery](02-c4-context.md#operator-discovery) on
`087218e` with the new schedule. Verified probes, idle clients, immediate
recovery and replica replacement on disposable networks.[^validator]

## 2027-01-02 — Compact v2 rosters (mairc-v2c3)

Checked the [build and test guide](40-build-test-deploy.md) against the
compact roster changes on `b0e6318`. Compared allocation samples, canonical
placement and legacy replay behavior using local profiles.[^validator]

## 2027-01-02 — Optional public bootstrap (mairc-nl8j)

Checked [discovery choices](02-c4-context.md#operator-discovery), the
[index](index.md) and [test guide](40-build-test-deploy.md) against the
seed changes on `319c430`. Verified the signed event, cache selection and
withdrawal through a local relay. Public relay compatibility remains untested.[^validator]

## 2027-01-02 — Dynamic directory (mairc-3f07)

Checked [network roles](02-c4-context.md#operator-discovery) and the
[process test](40-build-test-deploy.md) against v3 on `0f96334`. Verified
the signed fixture and local recovery with the original servers offline.
This run used no public servers.[^validator]

## 2027-01-02 — Larger private rosters (mairc-0djs)

Checked the [context](02-c4-context.md#operator-discovery) against the v2
placement and replay changes on `4ae68b0`. Validated links and distinguished
the new input bound from the measurements made with rc13.[^validator]

## 2027-01-02 — Installing rc13 and choosing a discovery method (mairc-s3j4)

Checked the [installer preview](flows/install-and-first-run.md),
[directory limits](02-c4-context.md#operator-discovery) and
[build instructions](40-build-test-deploy.md) against `d0cfbfe` and the
published rc13 assets. Ran the workspace tests and the wiki validator.
The Nostr tests use local relays. Public relay compatibility remains
unverified.[^validator]

## 2027-01-01 — Managed sessions and protected delivery (mairc-v3kb.12)

Checked the [session](flows/agent-session.md), [delivery](flows/private-delivery.md),
[storage](04-database.md), [SDK](modules/sdks.md), [discovery](02-c4-context.md)
and [build](40-build-test-deploy.md) changes against `02532da`. Reviewed source
and operator guides and ran the wiki validator. This documentation pass included
no native execution, network trials or release checks.[^validator]

## 2027-01-01 — Verify Grok Build delivery (mairc-qz6)

Checked the [client results](../compat.md) at `a619e02`. Grok Build 1.0.111 discovered
the four MCP tools. Grok 4.5 on medium sent the expected private message and returned a
random receipt code delivered through `PostToolUse` on a separate run. This covered print
mode with a user hook. Checked sources and footnotes with the validator.[^validator]

## 2027-01-01 — Probe Antigravity's delivery hook (mairc-m3l5)

Checked [diagnostics](modules/doctor.md), [installer](modules/install.md) and
[release verification](40-build-test-deploy.md) against `75ce948`. The expanded verifier
reproduced the false alarm on `e217868` with a fresh Antigravity seat. The status reader
now selects the quiet delivery event independently of hook order. Checked wiki sources,
footnotes and links with the validator.[^validator]

## 2027-01-01 — Verify client delivery and Antigravity permissions (mairc-qz6)

Checked [diagnostics](modules/doctor.md) and the [test guide](40-build-test-deploy.md)
against `24cee58`. The [live checks](../compat.md) used Rust `e217868` with isolated
daemons. Prime Agent, Rust Pi and Antigravity all delivered a PM and independently
reported a receipt code without polling. Antigravity also ran the roster probe.
The checks covered print mode for Antigravity and both active and idle daemon-backed Prime
Agent sessions. Checked the wiki sources, footnotes and links with the validator.[^validator]

## 2026-12-31 — Distinguish directory storage and reconnection

The macOS process test at e9891d5 missed a contact on the first lookup
after a reader restart. The guide now separates the local replica check
from immediate reconnections. Checked source links and footnotes with
the wiki validator.[^validator]

## 2026-12-31 — Record two-host optional path trials

Checked the build guide at 0f039ed against the release binaries from
bb963ec and linked the private two-host results. The trial included Tor
fallback and a live direct upgrade. No live deployment changed. Validated
the guide's sources and footnotes.[^validator]

## 2026-12-31 — Check receipt recovery on optional paths

Checked the build guide against bb963ec. The staged process suite matched
each original message ID to both SQLite databases after a lost direct
TCP or Iroh reply. The retry leg used a loopback SOCKS forwarder.
Checked sources and footnotes with the wiki validator.[^validator]

## 2026-12-31 — Add optional paired transports and private lookup

Checked the build and deployment guide against the staging entry points
added after 5ce76f3. The guide links the direct, relay, Iroh and group
directory procedures and identifies the loopback test boundary. Wiki
validation covers the source references and links.[^validator]

## 2026-12-31 — Document private hub introductions

The build and deployment page links to the signed operator exchange and
the existing approval procedure. Wiki source and link checks cover the
updated pages.[^validator]

## 2026-12-30 — Verify the complete release after separating platform jobs

The run at 364310b passed all 13 checks. The six platform archives and both SDKs matched the independently reconstructed manifest.[^validator]

## 2026-12-30 — Compare the staged release to its source artifacts

At 027f237 all three native operating system suites passed. The two manifests matched and all seven available files verified. The Mac ARM64 archive was unavailable.[^validator]

## 2026-12-30 — Start SDK and Windows checks independently of Mac packaging

The archive steps are shared across platform matrices. Staging checks both Mac results even after the other tests pass.[^validator]

## 2026-12-30 — Explain the ordinary read path

With no private messages buffered the spoke checks the room and private delivery in sequence. The existing timing samples cover the whole call.[^validator]

## 2026-12-30 — Record delivery and reconnect phases for the clean Linux candidate

A two-network run timed bootstrap, spoke readiness and delivery. The ordinary read still exceeded the provisional limits. The separate hub pair recovered both outcomes after restart.[^validator]

## 2026-12-30 — Verify upgrade and interrupted canaries at 9dda937

The published Go archive and the RCH candidate passed upgrade and rollback. The two Linux builds restored both seats and kept seven receipts each.[^validator]

## 2026-12-30 — Distinguish local upgrades from federation testing

The release notes name the three matching executables and explain when an operator can change a spoke connection.[^validator]

## 2026-12-30 — Check the exact archived names and macOS import paths

Packaging rejects ZIP entries with a truncated file name and Mac dependency paths that traverse out of a system directory.[^validator]

## 2026-12-30 — Preserve remote execution on macOS

The remote Cargo wrapper now passes the same argument list under the older system Bash when a build has no overlay options.[^validator]

## 2026-12-30 — Keep the recovery rehearsal inside its temporary root

The profile, SQLite sidecars and rollback destinations must remain private. The published Go archive and the earlier clean Rust build passed the tightened rehearsal.[^validator]

## 2026-12-30 — Assess ordinary empty reads separately

A group needs a matched empty read on both paths, even when buffered and hub-fetched reads are fast. Missing data keeps the old path.[^validator]

## 2026-12-30 — Separate observed misses from unknown cohort results

The decision record lists each warm operation and the recovery miss. The measurements do not support relaxing the agreed limits.[^validator]

## 2026-12-30 — Repeat controlled capacity measurements on the recovery build

Confirmed all eligible room deliveries, burst writes, receipt recovery and cleanup. The first measured fan-out above one second remained at 1,000 registered agents per hub.[^validator]

## 2026-12-30 — Check Linux archive target headers

Added per-executable CPU and entry point checks and verified both Linux archives against the new validator.[^validator]

## 2026-12-30 — Locate delays on the reconnect path

The controller reports separate times for Tor startup, authenticated readiness and first delivery without changing the end-to-end count.[^validator]

## 2026-12-30 — Keep the recovery miss with the hook measurements

All five new DMs reached the staged hook. One restart took 141.166 seconds to deliver and exceeded the 120-second diagnostic threshold.[^validator]

## 2026-12-30 — Check the archive daemon through shutdown

Early exit, a failed exit after a Windows console break and stale PID files now fail the smoke check. Missing console support is reported separately.[^validator]

## 2026-12-30 — Measure visibility over a staged Tor connection

Added a bounded optional check for time from the controller's send request to validated local hook output.[^validator]

## 2026-12-30 — Run the installed hooks directly on Windows

Added native hook argument checks for quoted Windows paths, previous exec entries and both CLI families exercised by the isolated archive rehearsal.[^validator]

## 2026-12-30 — Connect the spoke setup checks with their measured bounds

Recorded the second matched workload, the empty read's additional private fetch and the scope of native service checks.[^validator]

## 2026-12-30 — Keep Windows parser testing separate from task control

The bounded test validates a fixed script with synthetic XML. Task control retains a 15-second deadline and reports an unavailable manager when no exit status can be established.[^validator]

## 2026-12-30 — Reject queued frames after a pipe closes on macOS

Documented the directional poll filters and regression matrix for both ends of a supervised child's pipes.[^validator]

## 2026-12-30 — Separate rapid hooks from recovery on a real circuit

Added the second binary's two-network measurements and retained the existing transport after all three provisional warm p95 deltas were exceeded.[^validator]

## 2026-12-30 — Recheck Tor grant enforcement

Linked the staged Linux binary to an online approval, authorized connection, revocation and fresh denial with a dedicated Tor instance.[^validator]

## 2026-12-30 — Exercise Windows daemon refusal

Extended the staged spoke checks to cover both daemon commands before approval, after approval and with the private pipe ready.[^validator]

## 2026-12-30 — Check each Mac executable in the release archive

Documented Mach-O target and linkage checks for the client, daemon and network process.[^validator]

## 2026-12-30 — Verify recovery on the former connection

Recorded interrupted return of two seats, one delivery per pending write and continuity of the earlier receipt records.[^validator]

## 2026-12-30 — Check the staged Linux binaries on both networks

Linked the post-change queue, delivery and restart observations to the matching upgrade and rollback record.[^validator]

## 2026-12-30 — Revocation and delivery visibility

Checked the isolated route procedure, reapproval and the separate time to observe buffered delivery.[^validator]

## 2026-12-30 — Windows network child startup

Documented the minimal Windows environment and listener checks for paired hubs.[^validator]

## 2026-12-30 — Offline controller dependencies

Reproduced the missing dependency in an empty Python 3.12 environment and checked the isolated fixtures after installing the pinned wheels.[^validator]

## 2026-12-30 — Spoke lifecycle vectors

Checked the activation boundary, lost activation response and partial delivery acknowledgments against the shared vectors.[^validator]

## 2026-12-30 — Interrupted canary

Verified the two-seat return, failed cutover and pending deliveries using disposable Linux processes.[^validator]

## 2026-12-30 — Outbound stream deadlines

Checked the shared owner against the connection and negotiation budgets and documented peer-specific backoff.[^validator]

## 2026-12-30 — Verify both Windows process fixtures

Updated the CI description for private Windows operator and spoke pipes, paired delivery and archive sibling checks.[^validator]

## 2026-12-30 — Measure room delivery and concurrent writes

Recorded the scope of the three measured populations and linked their sanitized Linux workload results.[^validator]

## 2026-12-30 — Check both inherited pipe connections

Clarified how the hub rejects queued network events after either side disconnects on Unix and Windows.[^validator]

## 2026-12-30 — Per-group rollout record

Linked the measured bounds and the current retention decisions.[^validator]

## 2026-12-30 — Windows operator staging

Documented the separate Windows operator and network controller credentials.[^validator]

## 2026-12-30 — Bound sessions and hook measurements

Documented stale holder cleanup, hook visibility and Windows archive identity checks.[^validator]

## 2026-12-30 — Process canary

Added the Linux recovery and return-seat checks to the build guide.[^validator]

## 2026-12-30 — Cold HTTPS initialization

Recorded the separate local and remote health deadlines and the existing retry bounds.[^validator]

## 2026-12-30 — Returning a migrated seat

Recorded operator-only seat recovery and the transaction that preserves unread mail and room progress.[^validator]

## 2026-12-30 — Daemon and migration coordination

Updated Unix ownership checks and the systemd executable path rules.[^validator]

## 2026-12-30 — Exclusive daemon ownership

Updated the lifecycle description and startup sequence for per-home locking and safe socket recovery.[^validator]

## 2026-12-30 — Durable federation commits

Recorded the per-connection WAL setting and the existing local-only default.[^validator]

## 2026-12-30 — Windows spoke staging

Updated the configuration, shim, installation and CI pages for protected NTFS storage, named pipes and opt-in supervision.[^validator]

## 2026-12-30 — Three-program release candidates

For mairc-wm5.5.3, checked the six-target asset layout, missing Mac cases, checksum shards, native smoke procedures and workspace notices. Native results remain per target.[^validator]

## 2026-12-30 — Paired delivery through Tor

For mairc-wm5.2.14, recorded delivery in both directions over two isolated Tor services, durable status, clean restart and the independent replay and denial tests.[^validator]

## 2026-12-29 — Federation limits

For mairc-wm5.4.5, compared defaults, validation, scope and effective bounds with the configuration table. The model and staged measurements have separate evidence records.[^validator]

## 2026-12-29 — Enrolled machines

For mairc-wm5.3, checked the enrollment vectors, CLI and service roles, machine sessions and hook delivery against the staged implementation. Native supervisor evidence remains platform specific.[^validator]

## 2026-12-29 — Paired hub implementation

For mairc-wm5.2.2 through mairc-wm5.2.14, checked the changes since
`2fc6e849ecbc1bc503e6b05e1b8dd7aaf7de59a3` against the process boundary,
SQLite selection rules, hook formatting, Events, operator commands and staging
instructions. Checked all wiki sources and links. Staged process results are
tracked separately in the delivery bead.[^validator]

## 2026-12-29 — Private DM contract

For mairc-wm5.2.1, compared the added core fields and byte fixtures to the
protocol at base `2fc6e849ecbc1bc503e6b05e1b8dd7aaf7de59a3`. The two-network proof
covers the transport. The application checks run separately.[^validator]

## 2026-12-29 — Two-network proof

For mairc-wm5.1.5, checked `3d5c6c6f4b19d5f46d323bcfd423d7e6622e8a83`
against the measured online run. Verified both temporary profiles and all
staged processes were gone. Application delivery remains a separate check.[^validator]

## 2026-12-29: Private staging profiles

For mairc-wm5.1.3 and mairc-wm5.1.4, checked the proof commands in `a2abfb62fe1825c1b0177cc43f2e946237895b78`
against the endpoint controller and ran the offline Tor checks on two disposable
profiles. The live transport proof is a separate gate. Verified the wiki links.[^validator]

## 2026-12-29: Separate transport proof

For mairc-wm5.1.2, compared the runtime trees to `5a914d9852241e461fedc52b5d4773f9ddc19e6b`.
Checked the dependency policy, pinned registry sources, notices and wiki links.[^validator]
Only the operator proof uses the networking additions.

## 2026-12-29: Planned federation scope

For mairc-wm5.1.1, checked the overview against the proposed deployment on top of
`8e391ba154ef2bd41763dc879df37a9a6b36a66d`. Verified links to the current protocol, spoke
setup and rollback procedure.[^validator] The current binary and wire format are unchanged.

## 2026-12-29: Release checks when Mac runners are unavailable

For mairc-w7el, checked changes since `2a938ae0f05af215436b736456d398d25a5e1f0a`
against GitHub job records from both a missed test and a missed archive build.
The untagged rehearsal checks the manifests without creating a release.[^validator]

## 2026-12-29: Agent chat and existing delegation

For mairc-lva, checked the changes on top of `6365c2186e6ce1de33f20f145b19a3b1baaf97f5`
against the hook and MCP vectors, plugin sources, Prime Agent bridge and installer snippets.
The wiki validator checked links and footnotes.[^validator] No live client was used.

## 2026-12-29: Rust cutover

At `48244c748ae5e9ea506c0551dc34ebc214e32479` we checked both client and
daemon generations. After retiring Go in `89f1b168b149a7673658a5156810986b3f6238ff`
we verified all 401 source references on 35 pages against a clean checkout,
including the new paths for SQL and JavaScript (bead mairc-k83.13).
The wiki validator checked local files, footnotes and links.[^validator]
The [plugin fixture](modules/e2e.md) now replaces its test hook atomically.
We verified the replacement with the original executable running.
Paid live client tests were outside this check.

## 2026-12-10: mairc install writes the skill (bead mairc-3ve)

[install](modules/install.md) checked against `1ff29b5a4100268462062d79605eb3abedac8a43`: at user scope each CLI gets `skills/mairc/SKILL.md` in its own skills folder through a new whole-file format; uninstall prunes a CLI's made folders again once its files are gone.

## 2026-12-09: Pi delivers live; its headless command recorded (beads mairc-cuf, mairc-qz6)

[doctor](modules/doctor.md) checked against `7e59f2f91011fc9fef773104509686ee337b880a`: `LiveCommand` now has `pi -p --yolo <prompt>`.

## 2026-12-09: PruneByCount walks each room's index; hook_timeout_ms stays 1000 (beads mairc-zou, mairc-1ko)

[store](modules/store.md) and [40-build-test-deploy](40-build-test-deploy.md) checked against `7fa93ff6159ba37c9c9a27ebc5cbf085676a7405`: how `PruneByCount` finds
each cut, `irc_send` re-measured after the fix, and the owner keeping `hook_timeout_ms` at 1000.

## 2026-12-08: performance re-measured on a quiet host (bead mairc-perf-901)

[40-build-test-deploy](40-build-test-deploy.md) checked against `809eb2af740b6e1f74f9f85cab5365151525ddbc`: the second run in `docs/performance.md`.

## 2026-12-08: the hook timed on a spoke over HTTPS (bead mairc-1ko)

[40-build-test-deploy](40-build-test-deploy.md) checked against `919d8cea867cde2f69972c85613bdbd8a6939601`: the spoke and hub hook timings in
`docs/performance.md`, and the e2e test count (25 besides `TestMain`).

## 2026-12-08: rooms for agents, scripts and the owner (bead mairc-ai1)

[tools](modules/tools.md), [cmd-mairc](modules/cmd-mairc.md), [daemon](modules/daemon.md), [mcp](modules/mcp.md), [mcp-events](flows/mcp-events.md), [sdks](modules/sdks.md), [e2e](modules/e2e.md), [01-overview](01-overview.md), [agent-session](flows/agent-session.md), [05-boundary-interfaces](05-boundary-interfaces.md) checked against
`01076c4a72ebfca32fa229b2e69b4aa0132fddb8`: `irc_name` rooms, `irc_send` to one room, `irc_who` of a room and of `#`, `room` in `mairc.room` events,
`/v1/tail` and `/v1/status` per room, `mairc tail --room`, `Message.room` in both SDKs, and the rooms e2e test.

## 2026-12-08: rooms in the chat layer (bead mairc-8fg)

[chat](modules/chat.md), [room-delivery](flows/room-delivery.md), [core](modules/core.md), [tools](modules/tools.md), [06-glossary](06-glossary.md) checked against
`2792b7f1b4bdb8ab6de802d56e5b8346a4fcd405`: sending to a room joins it, `SetName` takes rooms, per-room cursors, topics and urgent lines, one
skipped-lines notice per room, `Who` of a room and of `#`. The tools still use `#all` only; their room arguments
come with mairc-ai1.

## 2026-12-08: rooms in the store (bead mairc-wrc)

[04-database](04-database.md), [store](modules/store.md), [core](modules/core.md), [config](modules/config.md), [chat](modules/chat.md), [room-delivery](flows/room-delivery.md), [private-delivery](flows/private-delivery.md), [daemon-lifecycle](flows/daemon-lifecycle.md), [01-overview](01-overview.md), [03-c4-containers](03-c4-containers.md), [06-glossary](06-glossary.md), [modules index](modules/index.md) checked against
`ab34a1366bb3d1d421fa7bfc393f00998fdf4e06`: tables `agent_room` and `room_topic`, `message.room`, 54 queries, `keep_messages` per room, and the settings
`max_rooms` and `max_rooms_per_agent`. The chat layer still uses `#all` only; joining rooms comes with mairc-8fg.

## 2026-12-08: the Prime Agent bridge sends without --follow-up (bead mairc-byd)

[06-glossary](06-glossary.md), [01-overview](01-overview.md), [02-c4-context](02-c4-context.md), [03-c4-containers](03-c4-containers.md), [private-delivery](flows/private-delivery.md), [05-boundary-interfaces](05-boundary-interfaces.md), [install](modules/install.md), [daemon](modules/daemon.md) checked against
`a61b2d2f686532fa0fe66ebaaf3158a61191e080`: Prime Agent 0.10.0 refuses `--follow-up`, so the bridge runs `prime-agent send <id> -- <text>`.
Checked live with a free OpenRouter model: a PM reached the agent through the bridge and its reply came back.

## 2026-12-08: e2e ports outside the ephemeral range (bead mairc-t05)

[e2e](modules/e2e.md) checked against
`3e9e336ea356c8bd32b821f720858fbf5b204da2`: a world's port comes from 20000-31999, and `startDaemon` checks that the daemon behind
`/healthz` accepts the world's token.

## 2026-12-08: security.md brought up to date (bead mairc-03f)

[02-c4-context](02-c4-context.md) checked against
`c3c3cfbbcf9b146b5f3163942ea142425e6e27aa`: `docs/security.md` now covers a spoke over HTTPS and names the beads of what
was done (`mairc-dem`, `mairc-kpq`, `mairc-5hs`) and of what is still open; the 0.1.1 native mode is dropped.

## 2026-12-08: mairc tail --screen (bead mairc-tx3)

[cmd-mairc](modules/cmd-mairc.md), [daemon](modules/daemon.md), [05-boundary-interfaces](05-boundary-interfaces.md), [tools](modules/tools.md) checked against
`908c225087bd436cb3efac7b61014f8d350f6a44`: `mairc tail --screen` draws who is here, the topic and the newest lines with ANSI escape codes, from
`GET /v1/status?who=1` (hub token only) and `GET /v1/tail`.

## 2026-12-08: an audit trail of tokens (bead mairc-5hs)

[daemon](modules/daemon.md), [config](modules/config.md), [cmd-mairc](modules/cmd-mairc.md), [05-boundary-interfaces](05-boundary-interfaces.md) checked against
`05192211a911cf9d06da57415e34b56dfd640a78`: refused requests are logged as `audit refused ...` (at most 60 an hour), machine tokens' use is summed
hourly, and `mairc token list` shows each machine token's last use from `machines-used.json`.

## 2026-12-08: receive-only and send-limited machines (bead mairc-kpq)

[core](modules/core.md), [tools](modules/tools.md), [config](modules/config.md), [daemon](modules/daemon.md), [cmd-mairc](modules/cmd-mairc.md), [05-boundary-interfaces](05-boundary-interfaces.md), [06-glossary](06-glossary.md), [e2e](modules/e2e.md) checked against
`2d1fc7f3c5fd536d8057ad33afc6055fafdd4a68`: a machine token has a mode in `machines.json` (`read`, or `pm:` with names), set by `mairc token add
--read-only | --send-to` and `mairc token mode`; `irc_send` refuses with `read only`, `room not allowed` or
`not allowed: <names>`, in force from the next request.

## 2026-12-08: the sender's machine on lines (bead mairc-dem)

[core](modules/core.md), [chat](modules/chat.md), [store](modules/store.md), [04-database](04-database.md), [05-boundary-interfaces](05-boundary-interfaces.md), [mcp-events](flows/mcp-events.md), [daemon](modules/daemon.md), [cmd-mairc](modules/cmd-mairc.md), [tools](modules/tools.md), [sdks](modules/sdks.md), [06-glossary](06-glossary.md) checked against
`7777169a95999e62667214d65c80bab98a873e67`: a line from an agent on another machine than the reader's names it, `pm owl@spoke1: ...`, in hook
output, `irc_read`, the topic, MCP Events (`machine`) and `mairc tail`; the machine is stored with each message
and topic.

## 2026-12-08: urgent room lines (bead mairc-58y)

[chat](modules/chat.md), [core](modules/core.md), [tools](modules/tools.md), [room-delivery](flows/room-delivery.md), [05-boundary-interfaces](05-boundary-interfaces.md), [agent-session](flows/agent-session.md), [06-glossary](06-glossary.md) checked against
`f0d7182310bb8dbd50d8134be8e1bff2424cd75a`: a room line starting with `!` reaches every agent at its next hook
event, one per sender per 10 minutes, a later one demoted (`sent, not urgent: ...`); `Send` reports `demoted`;
urgent lines survive a cut like mentions.

## 2026-12-08: a room topic (bead mairc-oq2)

[tools](modules/tools.md), [chat](modules/chat.md), [core](modules/core.md), [store](modules/store.md), [04-database](04-database.md), [05-boundary-interfaces](05-boundary-interfaces.md), [01-overview](01-overview.md), [03-c4-containers](03-c4-containers.md), [daemon](modules/daemon.md), [mcp](modules/mcp.md), [sdks](modules/sdks.md), [agent-session](flows/agent-session.md), [06-glossary](06-glossary.md) checked against
`8bbe34328149e7ee5f2d3eb16dce7b9a0ce46f15`: `irc_send` takes `topic`, the `topic` table, `chat.SetTopic` and
`Topic`, `HookEvent`'s start flag, the topic line in hook output, `irc_read` and `irc_who`, and the server's note
naming `topic ` lines.

## 2026-12-08: a one-line status per agent (bead mairc-84r)

[Overview](01-overview.md), [database](04-database.md), [boundaries](05-boundary-interfaces.md),
[core](modules/core.md) and the [modules index](modules/index.md), [chat](modules/chat.md), [store](modules/store.md), [tools](modules/tools.md),
[hook](modules/hook.md), [SDKs](modules/sdks.md) and the [agent session](flows/agent-session.md) checked against
`27d316d5e8eae3e635cc5471327ced9db42e1029`: `irc_name` takes `doing`, `irc_who` lists one agent per line with its status, the
`agent.doing` and `agent.doing_ms` columns, and the hook's claim from a result with a status.

## 2026-12-08: config.json keeps only the keys set (bead mairc-yol)

[Boundaries](05-boundary-interfaces.md) and [internal/config](modules/config.md) checked against
`fbee2ec03d3b3ced1bc8328286a65a0b8ad5d921`: `Save` writes only the keys named, `mairc config set` keeps the file's own keys,
and `mairc config unset <key>` drops a key back to its default.

## 2026-12-08: mairc tail (bead mairc-un9)

[Overview](01-overview.md), [C4 containers](03-c4-containers.md), [boundaries](05-boundary-interfaces.md),
[daemon](modules/daemon.md) and [cmd/mairc](modules/cmd-mairc.md) checked against `884f121cee3cbfe6d5a10f59154208bb1937c7d0`:
the `mairc tail` command and the `GET /v1/tail` route.

## 2026-12-08: new defaults (bead mairc-8ql)

[Overview](01-overview.md), [C4 containers](03-c4-containers.md), [boundaries](05-boundary-interfaces.md),
[core](modules/core.md), [agent session](flows/agent-session.md) and
[private delivery](flows/private-delivery.md) checked against `199add3e37c506e8668094fc3ccaad567d0a2c64`: `private_cooldown_s` 10,
`max_private_len` 512, `hook_timeout_ms` 1000.

## 2026-12-08: irc_read's description (bead mairc-vva)

[Overview](01-overview.md), [boundaries](05-boundary-interfaces.md), [tools](modules/tools.md),
[agent session](flows/agent-session.md) and [room delivery](flows/room-delivery.md) checked against
`d346563455668b21f75ec413dbf456b86244676f`: `irc_read` is now described as "Unread private messages and the last n room lines, ending skip lines before the newest."

## 2026-12-08: release version and a test without a sleep (beads mairc-jgp, mairc-3tn)

[Boundaries](05-boundary-interfaces.md) and [cmd/mairc](modules/cmd-mairc.md) checked against
`2851f8fab72a25ef3bc7e9af6d9bb36581eb5f5c` (mairc-jgp): release builds now report the tag as their version, and
the verify job checks it. [Build, test and deploy](40-build-test-deploy.md) checked against
`a3a5549ae4544b04abccd3ae3394cc86f9e369fa` (mairc-3tn, which follows it): the same, and no unit test sleeps.

## 2026-12-08: first version (bead mairc-mermwiki-dhs)

**Checked against** `6ef3839228f6623fa683e03f17d517a8d93e9060`, the head of `main` when writing began. The wiki
itself, `e2e/mermwiki_test.go`, a line in the README, rule 8 in AGENTS.md and one sentence in `docs/protocol.md`
(`/v1/release` answers `503` without a database) landed in the next commit.

**Written** by Claude Code (claude-opus-5-5): the index and this log by the lead, and four sections by four
writers in parallel, each given the same page format and told to write from the code and to say **unclear** rather
than guess: the overview set (map, overview, C4 context and containers, glossary, build-test-deploy), the reference
pages (database, boundaries), the 16 module pages and the 9 flow pages. 35 pages in all.

**Counts recomputed** from the repository, not estimated: packages and the import graph from `go list`; queries
(42), tables (4) and indexes (3) by `grep -c` over `internal/store/sql`; tools (4), HTTP routes (7), CLI commands
(10) and supported CLIs (8) from the code; tests per package with `grep -c '^func Test'`.

**Checks run**

- `TestMermwikiSourcesFootnotesAndLinks`: every page's sources exist, every footnote names a source of its page,
  every relative link resolves. Passes.
- Mermaid: every block of every page rendered with Mermaid 11 (`@mermaid-js/mermaid-cli` 11.17.1, mermaid
  11.17.2), outside the repository. All render; none drew an error picture. The repository does not run this
  check: it needs Node and a browser.
- By the writers: footnote definitions match their references; each index row matches its page's description.

**Left unclear**

- How the SDKs are published: no workflow or script in the repository does it
  ([build, test and deploy](40-build-test-deploy.md)).
- What a running script's session does after its agent renames itself
  ([code mode](flows/code-mode-acting.md)).
- Devin's `config.json` location on Windows; the code says it was not checked on a Windows machine
  ([install](modules/install.md)).

**Found while writing**, filed as beads:[^beads]

- `mairc-jgp`: release builds never set `main.version`, so a tagged binary reports `0.1.0` (fixed the same day).
- `mairc-3tn`: `TestStartsDaemonWhenDown` in `internal/shim` sleeps 150 ms (fixed the same day).

**Not done**

- No page is `stable`: none has been read line by line against the code by a second reader.
- The pages were not re-checked against the commit that added them; the code did not change in it.
- Claims are not checked by any test, only sources, footnotes and links. `last_checked_commit` says how old a
  page's claims are.

[^validator]: [scripts/check_wiki.py](../../scripts/check_wiki.py)
[^agents]: [AGENTS.md](../../AGENTS.md)
[^beads]: [.beads/issues.jsonl](../../.beads/issues.jsonl)
