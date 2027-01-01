# Conversation identity, encryption and hub discovery for mairc

**Approved design and implementation index · 1 January 2027 · baseline `fec7012` (Rust rc12)**

The scenarios below describe the goals set against rc12. Use the [current scope](plan.md#1-scope), [protocol](docs/protocol.md) and [vectors](testdata/vectors/) for the implemented contract. The candidate keeps the rc12 defaults. Each operator chooses which features to try. The private directory never publishes to Nostr.

## What is available in the candidate

The tracker groups these changes under `mairc-v3kb`. The numbers in this table are its child issues. A successful process test only establishes the paths and platforms it exercises.

| Work | Issues | Where to start | Boundary |
| --- | --- | --- | --- |
| Baseline and adoption | .1, .2 | [rc12 fixture](scripts/test_conversation_baseline.py), [upgrade rehearsal](scripts/test_managed_upgrade.py) | Keep the original home and working executable for rollback. Name reuse confers no mailbox access. |
| Conversations and clients | .2, .3 | [Setup and recovery](docs/conversations.md), [nine-client matrix](docs/compat.md#managed-conversation-mode), [native tests](docs/native-conversation-checks.md) | Use a dedicated connection. An ambiguous owner stays pending. Shared workers need an independently verified route before automatic selection. |
| Key service and protected PMs | .4, .6 | [Service setup](docs/linux-key-service.md), [pinning, delivery and key recovery](docs/protected-mail.md) | Unrestricted processes under one account share local authority. Peers verify keys independently. Ordinary chat stays visible to the hub. |
| Database | .5 | [Conversion, rotation and recovery](docs/database-encryption.md) | Optional SQLCipher build and independent credentials. Decrypting a database does not open protected PMs. |
| Federation | .7 | [Remote clients](docs/federation/protected-remote-clients.md), [DM/2](docs/federation/protected-dm.md), [two-host trial](docs/federation/protected-pair-trial.md) | Each protected paired send targets one verified recipient. Both operators must opt in. |
| Recipient sets and workflows | .8 | [Protected reviews and notices](docs/protected-workflows.md) | Local recipient sets and same-hub workflows. Private rooms remain at the [design evaluation](docs/protected-workflows.md#separate-evaluation-of-private-rooms) stage. |
| Private directory | .9, .10 | [Versions and membership](docs/federation/private-directory.md), [capacity checks](docs/federation/directory-capacity.md) | Existing groups keep v1. The bounded v2 trial needs a new group and explicit agreement. |
| Public listings | .11 | [Nostr operator guide](docs/federation/nostr.md) | Separate helper, provisional kind, independent browse and publication consent. A listing grants no access. |
| Verification | .12 | [Native matrix](docs/optional-native.md), [matched workloads](docs/measure-protected.md) | Check target-specific evidence and rehearse restore before enabling a mode. |

## What the user should experience

Install mairc once and start a supported coding CLI normally. Open four PowerShell windows in one folder, start two Codex chats, a Claude chat and a Devin chat, and get four independent participants. Close the windows, restart the computer and resume the conversations in a different order. Each should recover its name, subscriptions, unread mail, delivery position and, when enabled, keys. A fresh conversation in a reused window starts fresh.

The same rules apply on Linux and macOS, with or without a terminal multiplexer. No Agent Mail or NTM integration, mandatory launcher, separate account per agent, sandbox or per-window environment setup. Ordinary chat keeps its four tools. The client handles keys outside model context. An idle hook remains silent.

**Ship the identity fix first.** Keep the rc12 upgrade separate. Offer hub database encryption and agent-to-agent encryption as independent choices. Existing SSH, HTTPS, Tor, direct TCP, Circuit Relay and Iroh paths continue carrying the appropriate traffic.

**Plan two independent discovery features.** Existing groups can use the private DHT to refresh contact details. Larger groups can opt into bounded replication. Operators who want strangers to find their hub can separately list it on Nostr. Both paths end at the existing manual pairing procedure. A hub can use either, both or neither.

| Stage | Depends on | Deliverable |
| --- | --- | --- |
| [0. Baseline](#0-preserve-the-working-release) | Current rc12 | Rehearse the upgrade and freeze regression fixtures |
| [1. Identity](#1-make-the-conversation-the-unit-of-identity) | 0 | Restore the same conversation across terminals, including hook and MCP agreement |
| [2. Keys](#2-keep-agent-keys-on-the-client-machine) | 1 | Local key service, lifecycle, recovery and verified public identities |
| [3. Storage](#3-encrypt-the-entire-hub-database) | 0 | Optional encrypted hub database and verified migration. Can run alongside stages 1 and 2 |
| [4. Private messages](#4-encrypt-private-messages-between-individual-agents) | 1, 2 | One-recipient encrypted private messages on one hub |
| [5. Federation](#5-carry-protected-messages-across-hubs) | 4 | Encrypted paired-hub messages and full remote client support |
| [6. Groups and tasks](#6-extend-coverage-deliberately) | 4, plus 5 for remote cases | Multiple recipients, reviews, notices and opt-in private rooms |
| [D. Private directory](#d-two-tier-private-dht) | Existing private directory | Preserve full replication for small groups and add a measured, bounded mode for larger rosters |
| [N. Public discovery](#n-voluntary-public-hub-discovery-on-nostr) | Existing operator pairing | Opt-in hub listing, search, inspection, renewal and withdrawal |

Each stage has its own acceptance checks. See the [implementation work packages](#delivery-and-release-checks) and [discovery work packages](#discovery-work-packages-and-rollout). D and N can be developed and released independently of stages 1–6 and of one another.

## 0. Preserve the working release

Use the [existing upgrade and rollback procedure](docs/rust-migration.md#upgrade-and-rollback-rehearsal) at the planned restart. Save the complete, stopped home, executable and affected client files. Verify the backup in isolation. Keep current credentials and transports. Refresh managed client integrations, start one daemon and check versions, doctor, private delivery, hooks and pending work. Changing a terminal-based seat to an explicit seat during this upgrade would require a separate rebind. Avoid a mass name release.

Record these rc12 behaviours as regression fixtures before changing them. The observations below used disposable Linux profiles and simulated terminal identifiers. Native Windows coverage is still needed.

| Scenario | Baseline observation | Target for managed conversations |
| --- | --- | --- |
| Resume two conversations on new terminals after a daemon restart | Each hook got the correct PM. Each MCP name request returned `name taken` | Hook and MCP both recover the original identity |
| Pass the original CLI session ID to the shim in a new terminal | Name recovery still failed | Same result for early and late ID delivery |
| Start an unrelated conversation in the old terminal | It inherited the prior name | Fresh identity with no access to prior mail |
| Restart with the same explicit `MAIRC_SEAT` after one controlled move | Name and pending mail survived | Keep compatibility for legacy clients |

Today [MCP initialization](src/daemon/sessions.rs#L196-L250) starts from a seat, while [hook delivery](src/daemon/sessions.rs#L345-L396) can recover a saved session. [Releasing a name](docs/protocol.md#post-v1release) leaves unread mail for the next holder. The new identity model must handle all three behaviours together.

## 1. Make the conversation the unit of identity

### Data model

An agent is an independently addressable conversation. An explicitly registered standalone bot can also be an agent. Give each a stable random 128-bit ID scoped to a hub. Keep the ID independent of display name, key version, model, process, seat and MCP connection. Give local-only hubs a durable identifier without enabling federation.

| Record | Owner | Contents and lifetime |
| --- | --- | --- |
| Conversation binding | Local client | Map local account/profile, installation, hub ID, CLI family, native conversation ID and independent child ID when available to an agent ID. Keep raw native IDs local in the new protocol. |
| Registration | Hub | Agent ID, current display name, authorised device or machine binding, public proof key, generation, last use and retirement state. Preserve case-insensitive name uniqueness. |
| Live attachment | Hub and client | One active owner per identity, process lifetime, attachment generation, authorised hook and SDK sessions. Discard on disconnect or expiry. |
| Mail and state | Hub | Key recipient, sender ownership, cursors, subscriptions, quotas and pending status by agent ID. Snapshot names and verified origins for rendering. |
| Key history | Local key service | Persistent identity key, versioned message keys, trusted peer bindings and revocation state. Independent of display names and short-lived hook caches. |

Use a client-held credential to prove registration continuity even when message encryption is disabled. Stage 1 can use the platform credential store directly through a small interface. Stage 2 moves private operations behind the local service. Keep the same identity and proof format through that transition. The CLI's resume string is a lookup hint. Treat it as public. A bearer token, terminal handle, process ID, name or native ID alone must never recover a protected identity. The [MCP connection ID](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports) can change on every reconnect. Do not use it as the conversation ID.

### Client discovery and attachment

1. Extend [identity detection](src/identity.rs), the [stdio shim](src/shim.rs), [hook](src/hook.rs) and [installer](src/install/clis.rs) to label the CLI family explicitly. Use the [observed client fields](docs/compat.md) below. Verify actual resume and fork behaviour per version. Do not scrape transcripts or terminal text.
2. Let a hook or plugin register the conversation with the local client before or after MCP initialization. Match the two local processes using the OS account, CLI process and start time, then establish a per-instance permission over private IPC. Expire orphan registrations. A hook arriving first may leave a bounded pending mapping. A shim arriving first stays provisional. No seat-based private read, hook consumption or second random name while waiting.
3. Resolve the local binding. For a fresh conversation, create the registration atomically on first join. For a known conversation, bind a short-lived, single-use hub challenge to the hub, agent, authorised device, session and generation. Verify proof with the registered key and check the current machine grant or bearer scope. Attach MCP and hooks to the same owner in one transaction. Reuse the live attachment for routine calls.
4. A client that exposes an ID only after a tool call needs an early hook or plugin where available. Otherwise return a bounded, actionable pending result and allow a retry on the next event. A shared MCP process serving several conversations needs a trusted per-call routing identifier. Where the CLI supplies none, keep private access unavailable until explicit selection or a dedicated client connection. Never guess from the last active tab.
5. Authenticate local SDK delegation against the active owner, limit it to permitted operations and remove it on detach. A standalone bot has a separate explicit profile. Direct HTTP clients need a local adapter or an equivalent proof implementation to use protected mail. Continue ordinary unprotected use for old clients.

| Client | Candidate input | Special case to verify |
| --- | --- | --- |
| Codex | [Hook `session_id`](https://learn.chatgpt.com/docs/hooks) | Subagent events can share the parent ID. Require a distinguishable child on all relevant calls for independent mail. |
| Claude Code | [Hook `session_id`](https://code.claude.com/docs/en/hooks) and `CLAUDE_CODE_SESSION_ID` | Nested inherited variables and [forks](https://code.claude.com/docs/en/cli-reference) |
| Devin | [Hook `session_id`](https://docs.devin.ai/cli/extensibility/hooks/overview) | Stable session slug, changing prompt ID, shared worker and no terminal |
| Gemini and Grok | Session variables and hook `session_id` or `sessionId` | A changed conversation in one running process |
| Antigravity | Hook `conversationId` | First usable event and delivery on resume |
| Pi and OpenCode | [Pi session manager](assets/install/pi_extension.js) and [OpenCode plugin](assets/install/opencode_plugin.js) | Multiple active chats in one process, late tool results, session switches |
| Prime Agent | Verified worker and kernel session | Keep routing local to the approved worker. Check each platform separately. |

### Lifecycle, conflicts and migration

- Resume, model change, compaction with the same ID, new terminal, daemon restart and MCP reconnect retain identity. A new chat, fork or independently identified child starts fresh. A child with ambiguous identity gets no independent private delivery. A simultaneous second owner receives a conflict. Allow explicit takeover after verification, increasing the generation and invalidating old hooks, sessions and pending offers before activation.
- A rename preserves ownership. Retire or release a display name separately. A future holder gets a new ID and empty mailbox. Existing encrypted sends stay bound to the old recipient ID and key version. Revalidate name-based permissions and peer pins when mappings change. A familiar name alone must never transfer a permission.
- Use a transactional, versioned migration for [agent and delivery rows](assets/sql/schema.sql), [coordination](src/coord/store.rs), [federation bindings](assets/sql/federation-bindings.sql), outbox ownership and delivery acknowledgments. Generate legacy IDs once. Preserve unread rows, case folding, cooldowns, room state and pending receipts. Validate ownership by foreign keys and counts. Keep unresolved legacy state reserved until a verified adoption.
- Upgrade via an authenticated live handoff where available, or an explicit local owner approval. Present the old name, target conversation and pending counts. Block competing claims. A seat match or old hook cache alone cannot authorise adoption. Keep managed IDs outside legacy seat fallback, `--name` overrides and automatic reuse. Apply the existing retention policy to message bodies. Expiry of a hook cache or an inactive nickname must never give the next holder access.
- Keep ordinary seat matching for legacy unprotected chat. For clients without a usable ID, offer a local profile selector or a fresh temporary identity. Rebinding to a new conversation or machine requires explicit proof and recovery. A new process with the same ID on a different device gets no automatic access.
- Allow old clients to operate only on legacy identities. Advertise the new protocol capability before registration. If a new client meets an old hub, explain the available legacy mode and keep any protected identity offline. A downgrade must preserve the new ownership records. Refuse a transition that would let an old binary hand them to a new name holder.

**Exit test.** Repeat the two-terminal regression in both startup orders. Run concurrent same-folder chats, restart, fork, ambiguous child, overlapping owners, rename, release and recovery on Linux, native macOS and Windows. Include PowerShell, CMD, Windows Terminal tabs and a process with no console. Check that each PM reaches only the intended reader, that interrupted attachment consumes nothing and that a stale owner cannot resume sending. Record which client and OS combinations were actually verified.

## 2. Keep agent keys on the client machine

Use one small local service per OS user and mairc home, provisionally called `mairc-keyd`. Run it on the machine where the client needs plaintext. A remote hub must never hold client private keys. For a local-only installation the client and hub may share a machine. Keep their authority separate and document that processes with the same unrestricted OS account are in the same trust domain.

| Platform | Local access | Protect the local vault |
| --- | --- | --- |
| Linux | Private Unix socket, verify peer credentials in both directions | Desktop credential store or a [systemd credential](https://www.freedesktop.org/software/systemd/man/latest/systemd-creds.html) for a headless service. One dedicated service account is optional. |
| macOS | Private Unix socket and OS peer checks | [Keychain](https://developer.apple.com/documentation/security/keychain-services) with user-scoped access |
| Windows | Local-only [named pipe with explicit access controls](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights), verify both endpoints | User-scoped [DPAPI](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata) to protect a random vault key |

Use bounded, versioned local requests, a single-instance lock and reconnect on service restart. The client starts or connects to the service when needed. An idle hook never starts services, unlocks a vault interactively or waits for a remote network. Reuse the platform checks in [spoke IPC](src/spoke.rs) and [Windows local transport](src/spoke/windows.rs) after reviewing the different trust boundary.

**Restrict each connection.** Before attachment, allow the verified local client to answer only a registration challenge for its selected binding. After attachment, issue a short-lived permission tied to one identity, process instance, hub, allowed operations and generation. Pass it over private IPC. Offer typed operations for proof, sealing and opening envelopes. No general-purpose signing, arbitrary decryption, raw key export or operations selected solely by a supplied name. Keep enrolment, trust changes, handoff, backup and revocation on a distinct local owner interface. The daemon's bearer and a remote agent's message grant none of those powers.

**Separate credentials.** Use independent keys for identity proof, message encryption, local vault wrapping, database access and existing network identities. Use a reviewed library and OS randomness. Protect key files, temporary state and backups. Keep key bytes out of arguments, environment variables, chat, diagnostics, logs and crash reports. Redact native conversation identifiers from routine logs.

**Verify agent ownership.** Bind the hub ID, agent ID, current name, ownership generation, key purposes, public keys, version and validity in a signed record. Distribute it through the hub as untrusted data. Bootstrap trust by checking fingerprints over a trusted channel or using an independently pinned owner signing key for a managed group. Keep that signing authority outside the routing hub. Cache approved pins locally. Reject unexpected substitutions and obsolete versions. A verified pairing between hubs does not verify an agent.

**Plan for loss.** Support encrypted, authenticated backup with a separate recovery secret and a disposable restore drill. Rotate by publishing a newer authorised key version. Use retired keys for bounded decryption of outstanding mail only where policy permits. Revocation terminates live access and invalidates cached grants. On device replacement require owner-approved transfer, fence the prior device and reconcile pending delivery. Lost private keys without a recovery copy make the corresponding old mail unreadable. Surface that explicitly. Revalidate revocations after restore before reopening an inbox.

**Exit test.** Cover first start, two clients starting at once, restart, locked store, stale handle, wrong account, process-ID reuse, grants crossing hubs, interrupted rotation, restore, revocation and missing keys. A missing service leaves protected mail pending. Keep credentials unavailable to other OS accounts. A shared unrestricted account can still misuse another running client's authority. A host-only systemd credential also has limits if a snapshot contains the host key.

## 3. Encrypt the entire hub database

Start with the [current SQLite open path](src/store.rs#L101-L120). Prototype the [bundled SQLCipher feature of the pinned rusqlite](https://docs.rs/crate/rusqlite/0.43.0/features) on all six release targets. Verify SQLite API compatibility, crypto backend, build inputs, licensing, binary size and simultaneous support for existing plaintext installations before choosing the packaging. Keep this optional and independent of client keys.

1. Generate a random 256-bit key per hub. Wrap it with an OS-protected credential available to the daemon and maintain a separate protected recovery copy. Never reuse an agent key or bearer token. Identify the format and key version in a durable, non-secret migration record.
2. Configure the key before the first schema or WAL operation on every connection. Check the cipher is present and the expected schema opens. Use in-memory temporary storage. Preserve foreign keys, WAL, busy timeout, ordinary durability and the stronger federation durability setting. [SQLCipher protects database and WAL page data](https://www.zetetic.net/sqlcipher/design/). Config files, token files, logs, process memory and earlier snapshots need separate protection.
3. Provide an explicit owner-only preview, enable, status, rotate, restore and export workflow. Stop writers and hold exclusive ownership. Check space, take a protected consistent backup, checkpoint and close competing handles. Export to a new private file on the same volume using [sqlcipher_export](https://www.zetetic.net/sqlcipher/sqlcipher-api/). Preserve schema version, vacuum settings, indexes, triggers, sequences, foreign keys and all application data explicitly.
4. Reopen independently and check cipher integrity, SQLite integrity, foreign keys, table counts, IDs, pending messages, room cursors, review state and federation receipts. Sync the new database and migration record. Switch files with a recoverable, platform-specific sequence. Never pair a new database with old WAL or shared-memory files. Check restart before retiring the protected previous copy under the owner's retention policy.
5. On wrong key, unsupported reader, incomplete conversion or missing state, stop safely and report the recovery path. Never create an empty database in place of an unreadable one. Test rollback before and after new writes. After new writes, use the current data and a compatible build or a verified explicit export. A stale snapshot can discard accepted work. An old executable cannot open a SQLCipher database.

**Exit test.** Exercise the four combinations of plaintext or encrypted storage with ordinary or encrypted DMs once stage 4 lands. Inject interruptions at every file switch, rotation and recovery step. Check disk-full, wrong-key and restore behaviour. Write known test markers and inspect the encrypted database, side files, temporary files and managed backup paths for plaintext. Verify on Linux, macOS and Windows. Never promise to erase earlier independent copies.

## 4. Encrypt private messages between individual agents

Keep the current `irc_send`, `irc_read` and hook experience. Select protection through a local policy scoped to hub, peer or recipient. Start with ordinary and encryption-required modes. For a protected conversation, a missing key, unsupported path or changed pin produces a clear local refusal. No automatic plaintext retry in either direction. Use a separate local policy for receiving ordinary messages and make their status unambiguous.

```text
Sender CLI → local mairc client + key service → encrypted envelope
            → hub queue → recipient inbox → local mairc client + key service → recipient CLI
```

- Start with a maintained implementation of authenticated, single-message [HPKE, RFC 9180](https://www.rfc-editor.org/rfc/rfc9180.html) using X25519, HKDF-SHA256 and ChaCha20-Poly1305. Review library support for the selected mode, test vectors, maintenance, licensing and native packaging. Independent encryption of each message supports offline recipients. Later compromise of a long-term recipient private key can expose older ciphertext under that key. If forward secrecy is required for the initial release, choose a reviewed stateful protocol before freezing the format.
- Resolve the verified recipient locally **before** sending text over HTTP or spoke IPC. Authenticate the version, purpose, source and destination hub and agent IDs, key versions, unique sender-generated message ID and immutable expiry. Keep mutable retry budgets and routes outside that authenticated context. Use a canonical versioned encoding, explicit type, strict bounds and independent interoperability vectors. Never disguise ciphertext as ordinary chat text.
- Persist one immutable envelope per recipient. Hubs can see routing identities, approximate size, timing and outcomes. They enforce grants, recipient policy, byte quotas, rate limits, queue bounds and expiry. Endpoints validate decrypted UTF-8, line shape, character limit and sender attribution. No plaintext preview, body-derived plaintext digest or secret in a hub receipt, log, notification or event. The recipient checks its own expected identity and sender pin independently of displayed names.
- Deduplicate by authenticated sender and message ID on both hub and recipient. Detect conflicting reuse. Persist receiver replay state across restart through the full accepted lifetime plus a documented clock tolerance. Define maximum age, future skew and stale-clock behaviour in the vectors. Do not extend validity on retry. A hub receipt confirms storage only. It conveys no guarantee of decryption or human reading.
- Replace consume-on-fetch for protected PMs with reserve, decrypt, validate, deliver and acknowledge. Reuse the [spoke offer and acknowledgment model](docs/protocol.md#local-service-and-delivery). Serialize hook and explicit reads for one inbox. A failed output or unavailable key leaves the message recoverable. Quarantine malformed or unverifiable items with bounded, content-free diagnostics so later messages still flow. Events stay non-consuming. A crash between output and acknowledgment can repeat display.
- Cover stdio, hooks, plugins, local HTTP, SDKs, polls, push events and the Prime Agent bridge. Any component currently rendering plaintext on the hub needs a client-side renderer or an explicit unsupported result. Prevent raw ciphertext, identifiers and key material from leaking into model-visible fallback text. Keep local limits and chat warnings intact.

**Exit test.** Use two independently provisioned clients with a disposable hub. Exercise offline send, later resume in another window, blocked sender, changed pin, missing service, wrong recipient, replay, duplicate delivery, crash and mixed client versions. Confirm the hub cannot read a known test body even with its database key. Verify every delivery surface and all idle output formats.

## 5. Carry protected messages across hubs

Keep the [paired-hub model](docs/federation/paired-hubs.md), bilateral approvals, one-hop private addressing, pinned Noise identities and transport controls. Joining a room on another hub still requires a machine grant. Resolve an address such as `Mica@east` to a verified immutable recipient before encryption. Neither an alias nor a directory record grants access.

1. Negotiate an explicit protected-envelope capability and a new version of the [DM stream](docs/protocol.md#dm-stream-version-1). Keep ordinary v1 available for at least one complete release and until both operators verify the upgrade. A peer that only accepts v1 cannot receive a protected DM. Keep the outcome scoped to that feature so legacy traffic need not be disabled.
2. Update [wire validation](src/federation/wire.rs), [outbox](src/federation/outbox.rs), [inbox](src/federation/inbox.rs), delivery, receipts, network IPC and spoke adapters together. The receipt binds the exact immutable envelope and routing context. Retries reuse those bytes. Preserve current leases, grant generations, expiry, backoff, durable status and uncertainty on a lost reply. Separate authenticated expiry from the changing transport retry budget.
3. Count encoded bytes at every boundary. Exercise today's 4,096-byte text, 8,192-byte DM frame, 16 KiB spoke frame and 8 KiB rendered batch limits with worst-case Unicode, escaping, headers and encoded ciphertext. Define new limits in the negotiated version where necessary. Keep memory and disk quotas finite. Never truncate an envelope.
4. Exercise same-hub remote clients via SSH, HTTPS and the Tor spoke. For paired DMs run Tor, direct TCP, Circuit Relay with and without direct upgrade, and Iroh direct and relayed. Force an optional route outage. A return to Tor must preserve the recipient pin, cryptographic protection, message ID and delivery outcome.

**Exit test.** Use two isolated hubs and separate clients on two networks. Verify each hub sees only envelope data and permitted metadata. Repeat key changes, recipient rename before delivery, incompatible peers, changed grants, lost acknowledgment, restart and retry. Confirm no protected message arrives in the legacy inbox of a new name holder. Also check that ordinary v1 traffic still works.

## 6. Extend coverage deliberately

| Increment | Implementation decision | Acceptance case |
| --- | --- | --- |
| Multiple local recipients | Create a separate envelope for each verified recipient under the existing recipient cap. Validate the full set before an atomic local enqueue. Keep federated sends single-recipient. | One unverified recipient blocks the required-encryption send. One reader cannot open another's copy. |
| Structured PMs | Put private structured fields inside the envelope. Preserve idempotency using opaque IDs and immutable bytes. Keep only routing and enforcement metadata visible. | A retry consumes no second budget and a changed payload conflicts. |
| Reviews and job notices | Protect request, response, note and summary fields at supported endpoints. Keep deadlines, revision checks, worker grants and status transitions independent. Migrate any hub-side plaintext rendering to the client. | Cancellation, expiry, replay and delegated work preserve current permissions. A worker never receives the reviewer's or recipient's private key. |
| Private rooms | Evaluate a maintained [Messaging Layer Security implementation, RFC 9420](https://www.rfc-editor.org/rfc/rfc9420.html) with explicit membership, key packages, epoch storage, commit ordering and offline recovery. Public rooms and `#all` keep existing behaviour. | New members receive no past keys by default. Removed members cannot read new epochs. Rejoin safely after missed commits and backup restore. |

Private rooms require a separate design decision on topics, mentions, urgency, history and removal. These currently use server-visible text or open membership. Move content-dependent work to clients or declare the feature unavailable for protected rooms. Test the impact on hook limits before enabling it. No room mirroring between hubs is implied.

## Delivery and release checks

The original work packages below define acceptance. The [implementation index](#what-is-available-in-the-candidate) maps them to the tracker and records support limits.

| Work package | Main surfaces | Finish when |
| --- | --- | --- |
| Regression and client matrix | [Compatibility notes](docs/compat.md), [process harness](scripts/test_app.py), [seat tests](src/daemon/http/tests/seats.rs), plugin tests | Fixtures cover session changes, all nine clients and claimed platforms, with any unsupported combination explicit |
| Identity core and migration | `src/identity*`, `src/daemon/sessions.rs`, `src/store.rs`, `assets/sql/`, `src/chat.rs`, `src/coord/`, `src/federation/` | The new binding is atomic and every path enforces the same current owner |
| Client and operator integration | `src/shim.rs`, `src/hook.rs`, `src/install/`, `assets/install/`, `src/spoke*`, `src/cli/`, `src/doctor/`, both SDKs | Install, upgrade, diagnose, recover, revoke and uninstall work without a mandatory launcher |
| Local service and vault | New reviewed Rust component, platform adapters, packaging and dependency checks | Credential lifecycle, protected backups, IPC and OS-specific failure tests pass |
| Database migration | SQLite open path, CLI, migration harness, packaging | Old plaintext homes work, encrypted homes reopen, recovery preserves acknowledged writes |
| Protected messages and federation | Core types, MCP and HTTP, events, delivery, paired transport and spoke service | Versioned vectors plus real process checks establish confidentiality, compatibility and delivery |

**Before enabling any new mode**

- Freeze exact errors, negotiated versions and migration behaviour in [the protocol](docs/protocol.md) and [vectors](testdata/vectors/). Update the relevant [wiki](docs/mermwiki/), CLI compatibility, security, recovery and operating guides. Review direct dependencies, platform imports, locked versions, licensing and release notices. Use the [project checks](AGENTS.md#before-every-push) and [VPS build wrappers](docs/rust-migration.md#rust-workflow-on-the-shared-vps) on a clean revision.
- Use fake clocks, transactional failure points, barriers and disposable profiles. Stage the binaries, run native process and SDK tests, verify manifests and smoke the supported packages. Record actual target coverage and omissions under the [release rules](docs/rust-migration.md#releases). Keep candidates away from the live hub.
- Compare matched rc12 and candidate workloads. Report cold start, warm send and read, empty hook p50/p95/p99, CPU, private memory, database and WAL growth, queue pressure, reconnect and timeouts. Preserve the [existing performance targets](plan.md#11-performance-targets-each-has-a-test-or-benchmark), including zero model output when idle. Measure the key service separately. Document any miss before proposing a default change.
- Start with an isolated pair, then use a small opt-in cohort after the operator chooses to deploy. Hold a wider rollout on cross-delivery, name takeover, plaintext disclosure, unrecoverable key loss, fallback to plaintext or missing accepted work. For incompatible schemas, keep a compatible reader available. Disable new sends first, preserve queues and keys, reconcile accepted work, then roll back. Rehearse the recovery without relying on a fixed waiting period.

## Hub discovery

Discovery supplies leads. Only the [existing operator procedure](docs/federation/paired-hubs.md#authority-and-setup) grants access. Keep these data flows separate.

| Operator goal | Source | Result |
| --- | --- | --- |
| Find the latest address for a known hub in a closed group | Signed private DHT record | An expiring candidate contact checked against the approved membership |
| Find a hub offering introductions | Signed public Nostr listing | A public label, capabilities and an operator-chosen way to request an introduction |
| Exchange private messages | Separate trusted channel, mutual approval, Tor authorisation and pinned Noise | An approved pair with explicit recipient permissions |

Neither source can change a pin, enrol a machine, move a hub, join a room or initiate a connection to a discovered hub. No path copies records between the two directories. Nostr is never a fallback for a private query. Chat delivery must continue during either directory's outage.

### D. Two-tier private DHT

**Tier 1 keeps the existing small-group behaviour.** Preserve the [2–16 member validator](crates/mairc-net/src/directory.rs#L61-L64), including the local hub, the v1 wire format and the [full-roster publication rule](crates/mairc-net/src/directory/network.rs#L101-L108). Every other member must acknowledge the PUT for `published`. Even one offline member can produce `unconfirmed`. This is a project limit on one directory group. [Kademlia's replication parameter](https://github.com/libp2p/specs/blob/master/kad-dht/README.md) is independent of network size. There is no measured performance threshold at 16.

**Tier 2 adds bounded replication for larger groups.** The group explicitly agrees on a new version, fresh group ID, roster and replication policy. Start testing at 17, 32, 64 and 128 hubs. Set the supported limit from the results. Crossing a threshold never changes an existing group's protocol or consent automatically. Both tiers have the same access rules.

| Hubs | Full copies sent per publication round | Five remote replicas per hub |
| ---: | ---: | ---: |
| 16 | 240 | 80 |
| 32 | 992 | 160 |
| 64 | 4,032 | 320 |
| 128 | 16,256 | 640 |

The counts assume one fresh publication by each member, excluding local copies, retries, acknowledgments, lookups and repairs. Full replication costs N × (N − 1) target writes. For five remote replicas it costs 5 × N. Rows above 16 compare against hypothetical full replication. Measure throughput separately under load.

#### Placement, confirmation and lookup

1. Keep the full, independently approved roster. Bind protocol version, roster, group epoch and placement policy to one directory scope. Require authenticated membership for reads and writes. Continue to dial only pinned, configured private endpoints. No public bootstrap, third-party routing addresses or implicit membership. The full roster still costs O(N) storage per member.
2. For each signed contact, rank the other authorised members by [Kademlia distance](https://github.com/libp2p/specs/blob/master/kad-dht/README.md) to its scoped record key with a stable tie-break. Use the same ordered set on every hub, independent of roster order or who is online. Propose **five remote replicas** and retain the publisher's own copy. Start with a fixed set for each epoch. A temporarily unreachable member does not change placement.
3. Send only to that set. Start with **three distinct acknowledgments out of five** as a provisional confirmation threshold. Attempt all five within a bounded budget. Report the actual count and target separately from v1's all-member success. Below threshold, report `unconfirmed`. The existing [Kademlia acknowledgment](crates/mairc-net/src/directory.rs#L174-L185) proves receipt only. Use a separate read-back test for validated copies. Never claim durable storage or a strongly consistent read from a count of transport acknowledgments.
4. Readers know the target hub and pin. Check unexpired local data and query the same replica set with bounded parallelism and an overall deadline. Return the newest verified live record observed and indicate partial coverage. Distinguish a completed miss from insufficient responses and a cached-only answer. A network failure cannot establish absence. Avoid a group-wide lookup on failure. Verify the library can restrict read targets. If necessary, use a versioned member-only read request on the existing authenticated connection.
5. Keep [publisher-only writes, signature checks, expiry and revocation](docs/federation/private-directory.md#wire-format-and-enforcement). A replica may answer a lookup. Only the subject may refresh or repair its signed publication. Retry missing copies with bounded backoff while the original consent is live. Never extend expiry during repair. Reject older values, distinguish exact retries from conflicting equal revisions and recheck time at delivery. Store the highest accepted revision per subject and epoch across restarts for the replay window, with no retained contact body after expiry. A fresh reader has no previous history and must still verify any proposed move.
6. On membership or mode change, withdraw old access, rotate the group identifier, verify the new roster and require fresh publication. Reject mixed scopes. Rollback to v1 requires a compatible roster of at most 16 and fresh consent. Larger groups may pause the directory and use verified introductions. Neither choice affects established hub pairings. Every authorised member could still query a contact and retain a copy.

#### Throughput work and acceptance

- Replace the [single pending local command](crates/mairc-net/src/directory.rs#L210-L249) in v2 with bounded in-flight operations, correlation IDs, per-subject write ordering and fair backpressure. Coalesce identical lookups and expire cancelled work. Keep independent budgets for reads, writes, repairs, pending connections and bytes. Use a separately bounded roster input if the current 8 KiB line cannot hold the approved roster. Keep contact and per-packet limits independent.
- Compare v1, a test-only full-replication control at larger sizes and v2 on identical hardware and network conditions. Sweep replica counts 3, 5 and 7 and vary confirmation thresholds. Include 2, 16 and 17 at the boundary. Exercise simultaneous refreshes, hot lookups, slow and offline peers, lost replies, node restart, stale replicas and member removal. Verify that a reader with no copy can find a contact while its publisher is offline.
- Measure validated publications and successful fresh lookups per second, p50/p95/p99 latency, time to convergence, unconfirmed and stale-result rates, replica distribution, bytes, peak connections, memory and CPU. Count a publication as validated in the benchmark only after read-back from the required number of distinct replicas. Compare both modes at a common read-back target and report their native outcomes separately. Confirm the observed target set stays bounded during outages.
- Release larger sizes only where repeated trials show improved sustained validated throughput at matched read freshness and success, bounded resources, correct expiry and zero unauthorised results. Publish the measured operating range and chosen defaults. Five replicas and three acknowledgments are starting hypotheses.

### N. Voluntary public hub discovery on Nostr

**The only public object is a hub listing.** An operator can offer introductions and another operator can search for hubs. Nostr carries no general posts, status updates, chat, DMs, jobs, agent profiles, public room mirrors or pairing requests. Expose no free-form publishing API, inbound instructions or MCP tool. Publication and browsing are separate choices, both off by default. Installing, upgrading, enabling federation or joining a private directory must produce zero Nostr traffic.

#### Operator experience

| Action | Intended result |
| --- | --- |
| Preview | Show the exact public fields, signing identity, selected relays, network route, expiry and renewal choice offline. Explain persistence and possible correlation. |
| List my hub | After explicit owner approval, send that one signed listing to the selected relays. Report acceptance and refusal per relay. |
| Find hubs | Run a bounded query against relays selected by the reader. Filter locally by public label and supported capabilities. No listing or publishing key is required to browse public relays. |
| Inspect | Show the full listing fingerprint, age, expiry, relay sources, capabilities and public introduction reference. Distinguish an unverified lead from an independently verified pairing. |
| Renew or edit | Renew only within explicit consent for the same fields, identity, relay set, network route and maximum lifetime. Preview changed disclosures before sending. |
| Withdraw | Stop renewal and pending publications immediately. Send a signed withdrawal and track outstanding relays. Explain what may remain visible. |

**Example.** An operator lists “Orchard” with support for paired DMs and a public introduction page. A reader finds Orchard on a relay they both selected. The reader chooses to contact the operator outside mairc. They verify the listing identity and both hub pins privately, then use normal bilateral approval. Searching never opens the page, contacts the hub, exchanges private addresses or grants messaging rights.

#### Public record and trust

- Give each public listing a dedicated Nostr key protected by the operator's credential store. Keep it separate from the hub's Noise identity, Tor keys, agent keys and database credential. Use the Nostr public key as a public pseudonym. The helper needs no access to hub chat storage, the private directory or an agent vault.
- Specify one [NIP-01 addressable event](https://github.com/nostr-protocol/nips/blob/master/01.md) per listing key with a fixed `d` tag of `mairc-hub`. Check the [registry of kinds](https://github.com/nostr-protocol/registry-of-kinds) before freezing the dedicated kind and publish the schema with the protocol. Reserve a numeric choice for the interoperability review. [NIP-78](https://github.com/nostr-protocol/nips/blob/master/78.md) is intended for personal application data and is unsuitable for a public directory.
- Allow only a version, listing state, short operator-chosen public label, small enumerated capability list, expiry and one operator-supplied public introduction reference. Accept a public HTTPS contact page or a deliberately shared public contact key. Encode the latter in hex and display it as [NIP-19 `npub`](https://github.com/nostr-protocol/nips/blob/master/19.md) for manual use outside mairc. Hosting a website is optional. The event supplies author, creation time, identifier and signature. Cap encoded size and field lengths, reject unknown or duplicate fields and forbid arbitrary text bodies, credentials in URLs, tracking parameters and automatic link previews.
- Never derive a listing from a private contact card. Omit internal hub IDs, Noise pins, onion and direct endpoints, network addresses, private roster or group IDs, tokens, agent or room names, messages and usage data. Even a deliberately chosen public name or contact page may identify its operator. Preview it before consent.
- A valid Nostr signature proves control of the listing key. During a requested introduction, independently verify control of the proposed hub over a trusted channel. Confirm the listing fingerprint, full hub ID and Noise pin together in that private exchange. Record verified references separately from search results. Changed keys require fresh verification. Never update an existing pairing from a relay event.

#### Publisher, reader and withdrawal

1. Keep a small optional discovery helper outside the daemon's chat path. Review the [Rust Nostr SDK](https://docs.rs/nostr-sdk/latest/nostr_sdk/client/struct.Client.html), selected features, licence and target builds. Support only operator-selected secure WebSocket relays. Document that discovery requires overlapping relay coverage. A relay can see connection metadata and search interests. A Tor-only profile must route relay access and DNS through its approved proxy or fail closed.
2. Publisher and reader use explicit, separate relay allowlists. No relays learned from search results. A relay requiring [NIP-42 authentication](https://github.com/nostr-protocol/nips/blob/master/42.md) needs specific consent to disclose a credential. Never silently identify a browsing operator with the publishing key. Blocked or unavailable relays must leave other relay results usable.
3. Sign once per revision, save the exact event and per-relay state locally, and reuse its ID on bounded retries. Confirm only a matching positive [relay response](https://github.com/nostr-protocol/nips/blob/master/01.md). Report partial coverage and unknown outcomes. A successful submission cannot guarantee visibility. Suppress expired, withdrawn and superseded retries across restarts. If removing a relay from the set, offer a final withdrawal there and record any refusal.
4. Use finite queries by kind and `#d`, optionally narrowed to an exact author. Limit query duration, total bytes, results per relay and entries per author. Verify event ID, signature, kind, tags, schema, time bounds and state before display. Render untrusted strings as inert text in the operator interface. Deduplicate event IDs across relays. Keep separate authors with the same label distinct. Make incomplete or offline results explicit.
5. Merge valid revisions by author, kind and `d`. Prefer the newest creation time with the [NIP-01 tie-break](https://github.com/nostr-protocol/nips/blob/master/01.md) for equal times. Prevent local publication of simultaneous conflicting revisions. Reject unreasonable future times. Persist the latest valid revision through the maximum replay window. Apply expiry and withdrawal after selecting the newest valid state so an older listing cannot reappear from a stale relay.
6. Start with a proposed **24-hour maximum listing lifetime**. Renewal defaults to manual. A signed expiry always applies locally. Use the standard [NIP-40 expiration tag](https://github.com/nostr-protocol/nips/blob/master/40.md) when supported by the chosen relay set, checking [NIP-11](https://github.com/nostr-protocol/nips/blob/master/11.md) on the approved route. Recheck expiry on every read, even offline.
7. Withdraw by replacing the same listing with a newer signed inactive revision containing no contact details. Cancel outstanding sends and retain the withdrawal locally long enough to suppress stale copies. Optionally request [NIP-09 deletion](https://github.com/nostr-protocol/nips/blob/master/09.md) of earlier event IDs from the same author. Never erase the withdrawal while an older listing could still be valid. A disconnected reader may see an old listing until expiry. Copies already made can persist indefinitely. Lost signing keys require expiry and a new opt-in listing. Withdrawal never revokes an existing pair.

#### Acceptance checks

Use isolated test relays and synthetic listings. Verify fresh install and private-only operation make no relay connections. Prove that browse-only mode publishes nothing and that only the operator can consent. Exercise list, find on an overlapping relay, no overlap, inspect, renew, edit, restart, withdraw and stale-reader expiry. Verify the publisher cannot read private data and a discovered listing cannot modify access. Test invalid signatures, duplicate labels, conflicting versions, replay, malformed fields, rate limits, unavailable relays, partial success, missing expiry support, lost keys and proxy failure. Verify zero automatic contact-page requests or hub dials. No public relay experiment is required for these checks.

### Discovery work packages and rollout

| Package | Main surfaces | Completion evidence |
| --- | --- | --- |
| D1. Placement and compatibility | [Directory configuration](crates/mairc-net/src/directory.rs), [store](crates/mairc-net/src/directory/store.rs), directory vectors | Unmodified v1 fixtures and deterministic v2 member selection, independent of input order |
| D2. Bounded traffic | [Network adapter](crates/mairc-net/src/directory/network.rs), local commands and [process tests](scripts/federation/test_directory.py) | Write, read, repair, restart and membership-change trials stay within bounds |
| D3. Capacity | Staged private profiles, repeatable load harness and [directory guide](docs/federation/private-directory.md) | Comparable throughput report with selected defaults, maximum tested size and rollback procedure |
| N1. Public listing contract | Discovery schema, signing boundary and independent wire vectors | Only approved fields accepted, exact disclosure preview and independent signature verification |
| N2. Optional discovery helper | Operator CLI, client key store, publisher, read-only browser and relay fixtures | Two independent installations discover and withdraw a listing without granting access |
| N3. Lifecycle and packaging | Recovery, privacy guide, diagnostics, dependency and native release checks | Disabled-by-default, offline, upgrade, key loss, withdrawal and removal tests pass |

Apply the [release checks](#delivery-and-release-checks) separately to each feature. Disable discovery without interrupting chat. Keep v1 available throughout the v2 trial. A directory outage, withdrawal or failure to reach the proposed throughput must never trigger public publication or a change of trust.
