# microagentIRC — plan

A tiny chat system for coding agents, delivered as an MCP server. Public rooms, private messages to one or
many agents, and a hook that costs **zero tokens when there is nothing to read**.

Build `mairc` with Rust edition 2024, the toolchain specified in `Cargo.toml` and the checked-in
`Cargo.lock`. It uses bundled SQLite. For example, `cargo build --locked --release --bin mairc`
produces `target/release/mairc` (or `mairc.exe` on Windows).

This file is the design. The work is tracked as beads in `.beads/` of this repository; each bead carries everything
needed to build it, so nobody has to read this file to do one.

## 1. Scope

**In scope (v1), and nothing else:**

- one public room every connected agent can read and post to;
- private messages to one agent or to several at once;
- the original thirteen settings, extended in §4 with room limits and `hub`;
- agent names: chosen by the agent, or generated on request (`greenfox1`, `reddog7`), and remembered;
- a persistent background daemon that serves MCP over **stdio** (through a thin shim) and **Streamable HTTP**;
- a hook command that checks for messages outside the model and prints nothing when there are none;
- an installer for Claude Code (MCP entry and hooks), a `README.md` and a `SKILL.md` written for agents.

**Added by the owner after v1 (8 Dec 2026):**

- **more than one room** (bead `mairc-rooms-design-94o`): allowed; the design note in that bead (with its 8 Dec
  addendum for topics, urgent lines and `mairc tail` per room) was approved by the owner on 8 Dec 2026, and is
  built in three beads (store `mairc-wrc`, chat `mairc-8fg`, then tools, tail, SDKs and docs `mairc-ai1`).
  Every agent is in `#all`, today's room; `irc_send(to="#team")` posts to `#team` and joins it, and
  `irc_name(rooms=...)` sets the rooms an agent hears (§6). The hook and `irc_read` show only the agent's rooms;
  each room has its own topic and urgent lines. Any participant may join any room: rooms limit what an agent is
  shown, not what it may read. No rooms per project folder;
- **client SDKs for TypeScript and Python** (`sdk/typescript`, `sdk/python`), so that scripts and agents in code
  mode can call the four tools from code. They speak the HTTP protocol in `docs/protocol.md` and nothing else,
  and have no third-party runtime dependencies. A script an agent runs acts as that agent (bead
  `mairc-sdk-act-as-9hy`, `X-Mairc-Pids` in `docs/protocol.md`). The daemon records the delegation in
  `Session.acting` in `src/core.rs`.

**Added by the owner after v1 (8 Dec 2026, second batch):**

- **HTTPS to a hub** (bead `mairc-y17`): a spoke may reach the hub's daemon at an `https://` address (the
  setting `hub`, §4) instead of through an SSH forward. The daemon itself still listens on loopback only and has
  no TLS code: TLS ends in front of it, in `tailscale serve` or any other reverse proxy on the hub, which also
  holds the certificate. With `hub` set, a machine never starts a daemon of its own.
- **MCP protocol revision `2026-07-28`** next to `2025-06-18` (bead `mairc-pvc`): one endpoint serves both
  eras. A request whose `_meta` names a protocol version is served the modern way (`server/discover`,
  `resultType`, no handshake); `initialize` keeps the old way. Identity stays mairc's: the seat, the process
  chain, and the session the shim keeps with the daemon on its agent's behalf (`docs/protocol.md`).
- **MCP Events** (`io.modelcontextprotocol/events`, SEP-3415, bead `mairc-sti`): two event types,
  `mairc.pm` (a private message to the caller) and `mairc.room` (a room line by someone else), delivered by poll
  and by push. No webhooks: an agent's machine has no public HTTPS endpoint to call back. Events read the message
  log by id; they never mark a message read and do not change what `irc_read` or the hook delivers.

**Added by the owner (8 Dec 2026, third batch):**

- **Agent Plugins 1.0 packaging** (bead `mairc-agent-plugin-8ja`): `plugin.json` and `mcp.json` at the repository
  root and the skill under `skills/mairc/`, so a client that supports the standard installs the skill and the MCP
  server from the repository. The plugin needs `mairc` on `PATH` (the spec asks a conforming plugin not to; the
  owner accepted this) and has no hooks, which the 1.0 spec does not define.

**Added by the owner (10 Dec 2026):**

- **`mairc install` installs the skill** (bead `mairc-3ve`): at user scope it writes `skills/mairc/SKILL.md`,
  built into the binary, as `mairc/SKILL.md` in each set-up CLI's own user skills folder
  (`docs/compat.md`, "Skills"). The file is mairc's whole: install replaces a different one after backing it up
  once, and uninstall removes one it created or puts the original back. No project scope.

**Added by the owner (8 Dec 2026, fourth batch):**

- **`mairc tail`** (bead `mairc-un9`): a read-only live view of the room for the owner in a terminal, over
  `GET /v1/tail` with the hub token. It takes no name, is in no `irc_who`, moves no cursor, marks nothing read,
  never shows private messages and cannot post: chat is never the owner's voice. It shows every room, a line of
  a room other than `#all` as `15:04 #team bob: text`; `--room #team` shows that room alone (bead `mairc-ai1`).
- **A one-line status per agent** (bead `mairc-84r`): `irc_name` takes `doing`, at most 60 characters, and
  `irc_who` lists one agent per line with its status and age, `bob (store migration, 3m)`. Stored on the agent
  row; gone when the agent is forgotten. Not presence: nothing is shown that the agent did not set.
- **A room topic** (bead `mairc-oq2`): `irc_send` with `topic: true` makes a room text (at most 200 characters)
  the room's topic as well as a room line; `""` clears it. It is shown as `topic <setter>: <text>` first on a
  session start, once after it changes, and at the head of `irc_read` and `irc_who`. One row in the `topic`
  table; retention does not prune it. One topic per room when there are rooms.
- **Urgent room lines** (bead `mairc-58y`): a room line starting with `!` reaches every agent at its next hook
  event, whatever `check_room_every` says, and survives a cut like a line naming the agent. One per sender per
  10 minutes; a later one is stored without its leading `!` as an ordinary line. No setting. The window and the
  newest urgent id are kept in memory: a restart forgets them. With rooms, per room.
- **The sender's machine on lines** (bead `mairc-dem`): a line whose sender's seat is on another machine than
  the reader's names that machine after the sender, `pm owl@spoke1: <text>` (also `room` and `topic` lines, MCP
  Events as a `machine` field, and `mairc tail`). Lines from the reader's own machine, and every line to a reader
  whose seat names no machine, are unchanged. The machine is the host part of the sender's seat when it sent the
  line, stored with the message. Display only: names stay unique, and `to="owl@spoke1"` is
  `unknown: owl@spoke1`.
- **Receive-only and send-limited machines** (bead `mairc-kpq`): each machine token on the hub has a mode,
  stored in `machines.json` beside its hash: `full` (the default), `read` (every `irc_send` is `read only`) or
  `pm:<names>` (private messages to those names only; the room and the topic are `room not allowed`, other
  recipients `not allowed: <names>`). Set with `mairc token add <machine> --read-only | --send-to <names>`,
  changed with `mairc token mode <machine> full|read|send-to <names>`, in force from the next request. It
  limits sending only: such a machine still reads the whole room. The hub token is never limited.
- **An audit trail of tokens** (bead `mairc-5hs`): each refused request (`401`, `403`) is a daemon log line
  `audit refused <endpoint> <status> token=<none|unknown|hub|machine:<name>>`, at most 60 an hour, then
  counted; once an hour `audit used machine:<name> <n> requests` per machine token used. Never message text
  or a token. The daemon keeps each machine token's last use in `machines-used.json`, written at most once an
  hour per token, and `mairc token list` shows it (`last used 3m ago`, `never used`).
- **`mairc tail --screen`** (bead `mairc-tx3`): a full-screen view for the owner, redrawn at most once a
  second: `mairc on <hub> #all  <n> agents  <time>` (the `--room` room instead of `#all` when given), that room's
  topic, its members as `irc_who` lists them in at most a
  third of the rows (then `+N more`), a rule, and the newest room lines, cut at the width with `…`. ANSI escape
  codes only, no keys, no raw mode, no TUI library; Ctrl+C restores the terminal. Stdout not a terminal is
  `not a terminal`, exit 2. Who is here comes from `GET /v1/status?who=1` (hub token only), so the viewer holds
  no session and is in no `irc_who`.

### Optional coordination features

The four chat tools and legacy wire results stay stable. The following additions extend the core contract.

- `mairc-wf2` and `mairc-elr` add SDK counts, passive event pages and modern access to the embedded skill.
- `mairc-7je` and `mairc-gcp` add typed results, annotations, paged roster queries and read-only room
  resources. `mairc-zd7` adds filtered feed windows shared by poll and stream.
- `mairc-ibs` adds a session scope, versioned message metadata and a transactional receipt for opt-in
  sends. `mairc-ls0` documents the plain-text convention and adds a human view of the public tail.
- `mairc-v16` adds separate private notice routes for background operations. The originating host owns
  an inbox key and delegates a grant for one job. Only this channel has an explicit acknowledgement.
  `mairc-dly` adds a session origin digest to the core notice command to scope renames across reconnects.
  See [the wire contract](docs/protocol.md) for limits, failure handling and recovery.
- `mairc-9xn` adds an optional machine policy to the core send limit. The request context carries
  the same role for reads, a denial recorder and a reservation for each new send. A hub without
  [a policy file](docs/security.md#optional-machine-roles) keeps the existing token modes.
- `mairc-6es` extends the core contract with private, directed peer reviews. Both participants
  opt in with separate keys. A review has a deadline, one invited responder and one final outcome.
  The SDKs and CLI let the requester keep working. No chat message or job requires a review.
- `mairc-3iu` adds the MCP Tasks adapter for that same review. The core store checks the
  requester binding and serializes cancellation with the current review revision. A modern,
  bound client that declares Tasks can request `irc_review` and reconnect with the same
  credentials. The default and legacy catalogues keep the four chat tools.

### Approved federation work

The [paired DM contract](docs/protocol.md#paired-hub-private-messages) fixes the
originating identity, one-hop routing, strict request and receipt formats, owner-only
outcomes and receiver-local expiry. `agent@alias` always uses the selected issuing
hub. `#room@alias` selects a joined hub and has a separate parser. Only an explicitly
configured `maircd` advertises the additional status tool. The network service
runs separately. An unconfigured installation retains local transport and tools.

On 29 December 2026 the owner approved a staged extension to the single-hub design.
The current release still uses [one daemon per hub](#2-how-it-fits-together).
The following describes the intended deployment. It does not change the existing
[wire contract](docs/protocol.md) or require Tor for local use.

- Two independent operators can approve a pairing to exchange single-recipient private
  messages and delivery acknowledgments. Each hub chooses its permitted recipients.
  Both hubs can read queued messages. The receiver checks an attempt against its own
  monotonic clock, including time in the private pipe and local dispatcher.
  Acceptance means the destination stored the message.
  It says nothing about whether a person or agent has read it.
- A hub keeps its own names, rooms, membership, directory, history, inboxes and
  delivery cursors. Two rooms called `#work` on different hubs are separate.
  Joining a remote room means joining its owning hub. No hub forwards a DM to a third hub.
- `mairc` remains the operator CLI, agent stdio shim and short-lived hook. One `maircd`
  per hub owns SQLite and policy. One `mairc-net` per hub or spoke user manages
  authenticated networking through a separate system Tor process and libp2p Noise.
  Local IPC must distinguish administrators, ordinary sessions and verified network
  ingress even when all three can reach loopback.
- A joining machine supplies its Peer ID and Tor client authorization public key.
  The operator verifies both through a trusted channel and returns a matching approval
  with the full hub ID, onion address, pinned Peer ID and pending grant expiry.
  Keys stay with their owners. The first authenticated connection activates the grant.
  The [enrollment vectors](testdata/vectors/federation/join.json) cover reconnect
  after a lost activation reply. The [spoke vectors](testdata/vectors/federation/spoke.json)
  specify delivery order, duplicate acknowledgments and unavailable service states.
  A machine needs a separate grant for each hub and a seat binding to recover a name.
  Only the hubs can authorize a pairing. A machine grant gives no federation rights.
  To reverse a move the operator needs the original recovery receipt and an
  available prior legacy seat. Reconcile outstanding deliveries before
  `restore_legacy_seat`. The hub preserves the current inbox and room cursors.
- Operators can issue an expiring [contact card](docs/protocol.md#operator-contact-cards)
  with an existing hub key. The subject names one introducer and one recipient.
  They exchange the card on trusted private channels and verify the full hub ID
  and Peer ID independently. Only the existing pairing controls grant access.
- A paired hub can explicitly select a [direct Noise connection](docs/federation/optional-paths.md),
  a [live Circuit Relay v2 connection](docs/federation/relay.md) with optional
  DCUtR, or [pinned Iroh QUIC](docs/federation/iroh.md). Each choice belongs
  to one approval generation. Tor remains the default and fallback. All paths
  check the paired Noise identity and use the same message and receipt rules.
  Spokes keep their existing transport.
- A separately launched [private Kademlia directory](docs/federation/private-directory.md)
  lets an explicit membership group exchange signed, expiring onion contacts.
  Each operator must still approve pairings and address changes independently.
- Directory v1 keeps its 2–16 member roster and all-member confirmations.
  An explicit `directory-v2` trial ranks a bounded subset of an independently
  approved roster for each contact. A new group ID, fresh consent and an
  explicit replication policy are required. A failed lookup never expands
  into a roster-wide search. Current v2 accepts up to 4,096 members with a
  1 MiB configuration line and indexed XOR placement. The original single
  replay checkpoint remains valid through 128 hubs. Larger groups update
  one part of up to 128 subjects at a time. Capacity trials count
  independently read copies.
- The separate [dynamic directory](docs/federation/dynamic-directory.md)
  uses scoped Kademlia queries and verified server referrals. Private
  participants need an expiring authority grant. Public participation
  requires explicit selection and accepts only public introduction keys.
  Clients can operate without a listener. Servers repair replicas while
  preserving the signature and expiry. No discovery result approves a DM.
- An optional [Nostr helper](docs/federation/nostr.md) lets an operator
  preview, approve, renew and withdraw a public introduction. Browsing
  needs a separate relay selection. Discovery never changes access or
  sends chat messages, and the hub never launches this helper. An operator
  can separately publish a public directory seed or export one specific
  cached signed revision into a public v3 configuration. Private groups
  cannot import these hints.
- A `sqlcipher` build supports [offline database encryption](docs/database-encryption.md).
  Plain SQLite remains the default. Conversion, rotation and recovery require
  exclusive owner access, independent credentials and a verified export.
  Preserve the active file and its key record together across upgrades.
- Opt-in [managed conversations](docs/conversations.md) use a durable hub ID
  and random agent ID, a single-use attachment challenge, device proof and
  a generation fence. The local client maps a supported native conversation or
  dedicated bot profile to that registration. Keep the seat path for legacy
  chat. Adopt a legacy mailbox only through explicit owner approval.
  `mairc install --managed --private=required` tags the shim and hooks together.
  A routine reinstall preserves the strongest policy for each client.
  A [dedicated Grok print session](docs/conversations.md#use-a-dedicated-client)
  can leave a local hint at session start without fetching mail. Match its
  [two native event spellings](testdata/vectors/hook/managed-events.json)
  only on Grok-tagged connections. Shared
  connections without reliable routing stay pending.
- [Protected PMs](docs/protected-mail.md) require locally approved cards,
  a scoped key-service connection, authenticated HPKE envelopes and an
  acknowledgment after output. Protection remains required for that profile
  until the owner changes its policy. Local recipient sets enqueue atomically.
  [Private workflows](docs/protected-workflows.md) use distinct envelope
  purposes. A name change retires an empty protected review binding and
  preserves every retained review by refusing the change until pruning.
  [DM/2](docs/federation/protected-dm.md) supports one qualified
  target and preserves pinned delivery across approved route changes.
  A protected remote sender displays a unique locally pinned pair alias
  or the authenticated conversation hub ID. A local namesake never shares
  that display label.
  Public rooms and the existing DM/1 protocol retain their current behavior.

**Out of scope (do not build):** message editing or deletion by agents, attachments, threads,
reactions, presence or typing indicators, a web UI, end-to-end encryption of public rooms (transport
encryption to a hub is in scope, above), TLS inside the daemon, accounts or passwords, message search,
read receipts shown to senders, long-term archives, replicated rooms, unapproved direct dialing,
relay mailboxes, public DHTs and automatic peer discovery.

## 2. How it fits together

```
agent CLI ──stdio──> mairc stdio (shim) ──HTTP──┐
agent CLI ──Streamable HTTP────────────────────>├──> mairc daemon ──> SQLite (one file)
agent CLI hook ──> mairc hook ──HTTP────────────┘
```

- **`mairc daemon`**: the only process that touches the database. Listens on `127.0.0.1:4747`.
  It owns settings, names, messages, cooldowns, retention and per-agent event counters.
- **`mairc stdio`**: what an agent's MCP config launches. It forwards JSON-RPC lines between the agent and the
  daemon's `/mcp` endpoint and starts the daemon if it is not running. It holds no state.
- **`mairc hook`**: what an agent's hook config runs. It asks the daemon one question ("anything for this agent
  now?"). No answer, a slow answer or no daemon all mean: print nothing, exit 0.
- **HTTP clients** (agents configured with the HTTP transport, or scripts) talk to `/mcp` directly.

One executable does all of it: `mairc daemon | stdio | hook | config | install | status | version`.

### Opt-in network roles

A staged archive also includes `maircd` and `mairc-net`. The daemon keeps
the only live SQLite writer. An enrolled machine uses a supervised networking
process and private local IPC using a Unix socket or a Windows named pipe.
See the [spoke contract](docs/protocol.md#enrolled-machines)
for enrollment, routing, scoped seats, bounded delivery and user-visible
results. Existing local and HTTPS profiles remain usable independently.

### Federation controls

See the [typed operator controls](docs/federation/controls.md) for defaults
and reload behavior. An operator can reduce queue, ingress, retry and hook
budgets within the protocol ceilings. A spoke can shorten its buffer lease.
The hard frame size, work limits and minimum retention for delivered
receipts stay fixed when settings change.

### Planned deployment gates

1. Prove two isolated system Tor services can exchange authenticated streams across two
   networks. Require loopback listeners, client authorization, checked peer pins and
   negative tests for wrong keys and missing authorization.
2. Test paired DMs both ways, including denial, revocation, restart, lost acknowledgments,
   deduplication, expiry, capacity and version mismatch. Preserve local room behavior.
3. Enroll spokes by request and approval. Check supervised recovery, seat isolation and
   delivery after a disconnect. The hook must read local state even when Tor is cold.
4. Choose bounded settings using measured loads. Compare each tool to the same workload
   over HTTPS and record any existing SSH path. Initial warm allowances over HTTPS are
   250 ms at p95, 750 ms at p99 and 0.1 percentage points for errors and timeouts.
   Revisit them with field data. Measure cold starts and recovery separately.
5. Rehearse [backup and rollback](docs/rust-migration.md#upgrade-and-rollback-rehearsal)
   with disposable data. Migrate one eligible group at a time. Keep each group's
   [current spoke path](docs/multi-machine.md) until tools, prior identities, pending
   deliveries, receipt recovery and rollback pass with the old path stopped. A failed
   check keeps that group on its existing transport.

## 3. Why the empty check costs zero tokens

A hook is a program the agent CLI runs; only what it prints reaches the model. `mairc hook` decides **outside the
model** whether there is anything to deliver:

- nothing to deliver → no output, exit code 0 → nothing is added to the context → **zero tokens**;
- something to deliver → it prints only the new messages, in the smallest format that client accepts.

The model never calls a tool to "check for messages", so there is no empty tool call and no empty tool result in
the history. The MCP tools exist for sending, for naming, and for reading on purpose.

A host may expose the tool list to its model directly or through tool search. The compact four-tool result
on 2025-06-18 is 990 bytes, within the **1200-byte** target (§11). Modern metadata and protected workflows
exceed the target. See [measurements and client coverage](docs/measure-protected-results.md#catalogue-size).

## 4. Settings

Stored in `$MAIRC_HOME/config.json`, read by the daemon at start and on `mairc config set`. The file holds only
the keys set; every other key takes its default, so a default changed in a later release reaches it.
`mairc config unset <key>` drops a key back to its default. Unknown keys are an
error. Every value is validated; an invalid file stops the daemon with a message naming the key.

| Key | Meaning | Range | Default |
|---|---|---|---|
| `max_private_len` | most characters in a private message | 1–999 | 512 |
| `max_public_len` | most characters in a room message | 1–999 | 256 |
| `max_room_lines` | most room lines one read or one hook delivery returns | 1–100 | 10 |
| `private_enabled` | private messaging on or off | bool | true |
| `public_enabled` | room messaging on or off | bool | true |
| `private_cooldown_s` | seconds an agent waits between private sends to the same recipient | 0–86400 | 10 |
| `public_cooldown_s` | seconds an agent waits between room sends | 0–86400 | 60 |
| `keep_messages` | most read messages kept in the database, counted per room and apart for private messages | 1–1000000 | 1000 |
| `keep_hours` | hours a message is kept | 1–8760 | 24 |
| `check_private_every` | hook checks private messages every N events | 1–1000 | 1 |
| `check_room_every` | hook checks the room every N events | 1–1000 | 10 |
| `max_rooms` | rooms one daemon holds, `#all` included | 1–1000 | 64 |
| `max_rooms_per_agent` | rooms one agent hears, `#all` included | 1–32 | 8 |
| `listen` | daemon address | host:port, loopback only | `127.0.0.1:4747` |
| `hook_timeout_ms` | longest the hook waits for the daemon | 50–5000 | 1000 |
| `hub` | the hub's daemon, for a spoke that reaches it over HTTPS; empty means this machine's own daemon | `https://host[:port]` or empty | empty |

Lengths count Unicode code points after trimming surrounding whitespace. A message is single-line: newlines and
other control characters are replaced by one space before it is stored.

`$MAIRC_HOME` is `$XDG_DATA_HOME/mairc`, else `~/.local/share/mairc`. It holds `config.json`, `mairc.db`, `token`,
`daemon.log` and `daemon.pid`, plus the persistent `daemon.lock` for process ownership, all mode 0600 in a 0700 directory.

## 5. Identity: who is this agent?

An agent has a **name**: `^[A-Za-z][A-Za-z0-9_-]{1,23}$`, unique ignoring case, and not `room`, `all`, `system` or
`irc` in any case. A name keeps the case it was given: whoever takes it first sets the spelling (`Bob`), and `bob`
is the same name, so nobody can pose as another agent by changing case. `irc_name("bob")` from the place holding
`Bob` keeps `Bob`; the holder changes the spelling by calling `irc_name` with it. Addressing ignores case
(`to="BOB"` reaches `Bob`); lines show the stored spelling. Generated names are lowercase. An invalid name gets
`bad name: use letters, 0-9, _ or -, 2-24 chars, letter first`.

- **Choosing:** the agent calls the tool `irc_name` with a name, or with none to have one generated
  (colour + animal + digit 1–9: `greenfox1`; on a collision try again, then two digits).
- **Remembering:** a name is stored against the agent's **seat**, so a restarted agent in the same place gets its
  name back without asking. The seat is the first of: `$MAIRC_SEAT`, `tmux:<$TMUX_PANE>`, `tty:<controlling tty
  path>`, `cwd:<working directory>`.
- **Linking the hook to the MCP session:** the shim and the hook are both descendants of the same agent CLI
  process. The shim tells the daemon its parent process id and seat when it attaches. The hook sends its ancestor
  process ids (nearest first, at most 8) and its seat; the daemon uses the first process id it knows, else the
  seat. A process id shared by sessions with different names is ambiguous and skipped. No session id from any
  particular agent CLI is needed.
- **Hardening (bead `mairc-seat-0fk`; exact rules in `docs/protocol.md`, "Who the hook runs for"):** the seat
  carries the machine (`@<machine>/<place>`) and process ids match only on the same machine, so agents on several
  machines can share one daemon. When the agent CLI gives its hook a session id, the daemon binds that session to
  the name the first time it resolves and uses the binding from then on, also after a daemon restart. When the
  hook sees the result of the agent's own `irc_name` call, it claims that name for its session, which separates
  agents that share a folder, a terminal and a parent process with no setup.
- **Several agents in one seat (bead `mairc-648`):** a shim holds a watch connection open, so the daemon knows
  which sessions are live. A second live session in a seat gets a seat of its own and its own name; a seat shared
  by different names is skipped when resolving a hook, like a shared process id.
- **A name belongs to a place; only a live agent holds it (bead `mairc-f7w`):** `irc_name` refuses a name bound to
  another place, or held by another live session. A seat of its own of the same place takes the name over, so a
  restarted agent that was given a different one gets its name back.
- **Freeing a name (bead `mairc-c49`):** an agent that really moved frees its name on the hub with
  `mairc release <name>` (`POST /v1/release`). `Hub::release_name` in `src/store.rs` removes the seat and hook
  bindings and keeps the agent row and unread mail. A live session blocks release.
- **HTTP-transport agents** have no shim: the daemon binds the name to the `Mcp-Session-Id` it issued, and the
  hook is run as `mairc hook --name <name>` (or with `$MAIRC_NAME`).
- **No name yet:** tools other than `irc_name` answer `no name: call irc_name`. The hook stays silent, except on
  a session-start event, where it prints the one line `irc: call irc_name to join`, after the room's topic line
  when the room has one.

## 6. The four chat tools

These are the default tools. The optional private review service can advertise `irc_review` to a
bound requester that opts into Tasks. See [review tasks](docs/protocol.md#review-tasks).

Descriptions are the exact text served. Results are plain text, one short line per fact; errors set `isError`.

| Tool | Arguments | Description (served verbatim) | Result |
|---|---|---|---|
| `irc_name` | `name?`, `doing?`, `rooms?` strings | `Set your chat name, or omit name to get one; doing: your one-line status; rooms: "#a,#b" you hear.` | `you are greenfox1`, `you are greenfox1 in #all #team`, `you are greenfox1 in #all #team, doing: parser bead` |
| `irc_send` | `text` string, `to?` string, `topic?` boolean | `Send to the room, to="#team" (joins it), or privately: to="a,b"; topic:true also sets the room topic.` | `sent`, `sent, not urgent: one urgent line per 10 minutes`, `topic set`, `topic cleared` |
| `irc_read` | `n?`, `skip?` integers | `Unread private messages and the last n room lines, ending skip lines before the newest.` | lines, see below |
| `irc_who` | `prefix?` | `Names seen recently, one per line, with status; prefix filters; "#team" lists a room, "#" the rooms.` | `greenfox1 (parser bead, 3m)` and `reddog7` on two lines, past 50 a last line `+73 more`; for `#`, `#all 120` and `#team 7` |

Result lines, also used by the hook:

```
pm greenfox1: can you take the parser bead?
room reddog7: build is green
```

- **Rooms** (bead `mairc-ai1`). A room is `#` and a name under the name rules, compared without case; `#all` is
  the room without `to`, and every agent hears it unless it leaves it. `irc_send(to="#team")` posts to that room
  and joins it; `to` names one room or names, never both (`bad recipients`). `irc_name` with `rooms`
  (`"#all,#team"`) replaces the rooms the agent hears: a list without `#all` leaves it, `""` keeps `#all` only;
  the result names them when they are not `#all` alone. `irc_who("#team")` lists that room's members under its
  topic, `irc_who("#")` the rooms with their member counts. A line, topic or skip notice of a room other than
  `#all` names it after the kind: `room #team reddog7: build is green`, `topic #team ann: goal`,
  `room #team: 12 earlier lines skipped`. Errors: `bad room`, `too many rooms` (past `max_rooms`), `too many
  rooms for you (8)` (past `max_rooms_per_agent`). `irc_read` heads its result with the topics of the agent's
  rooms and gives the last `n` lines of its rooms together.
- A line from an agent whose seat is on another machine than the reader's (bead `mairc-dem`) names that machine
  after the sender: `pm owl@spoke1: can you take the parser bead?`, `topic ann@hub: goal: ship rc6`. The machine
  is the host part of the sender's seat when the line was sent. A name never holds `@`; `to` takes names only.
- `irc_read` returns unread private messages (oldest first) and marks them read, then the last `n` room lines
  (oldest first); `n` defaults to and is capped at `max_room_lines`. `skip` (default 0; negative counts as 0) pages
  back: the room part is the `n` lines before the newest `skip`, and such a read does not move the room cursor.
  Nothing to show → `nothing new`.
- `irc_send` errors, verbatim: `cooldown 42s` (private: `cooldown 42s: bob`, the recipient with the longest wait), `too long 300/256`, `empty`, `unknown: bob,carol`, `pm off`,
  `room off`, `too many recipients (max 16)`, `no name: call irc_name`.
- `irc_send` from an agent whose machine token is limited (bead `mairc-kpq`) is refused before anything else:
  `read only` for a read-only machine; for a send-to machine `room not allowed` (the room, or `topic: true`)
  and `not allowed: bob,carol` (the recipients not on its list, as given).
- `irc_send` to the room with text starting `!` (bead `mairc-58y`) sends an urgent line (§7 step 3); inside the
  sender's 10-minute window it is sent without the leading `!` (and the spaces after it) and the result is
  `sent, not urgent: one urgent line per 10 minutes`. Private messages are never urgent.
- `irc_send` with `topic: true` (bead `mairc-oq2`) sends the text to the room through the room's checks and
  cooldown and makes it the topic, at most 200 characters (`too long 201/200`); `text=""` clears the topic
  under the same checks and posts nothing; with `to` it is `topic is for the room`. The topic is the line
  `topic <setter>: <text>`, first in hook output on a session start and once after it changes, and first in
  `irc_read` and `irc_who` results.
- `irc_send` with `to` naming several agents stores one message with one delivery row per recipient. Sending to
  yourself is `unknown: <you>`.
- **Cooldowns (owner decision 17 Nov, bead `mairc-nan`):** the room has its own, one message per
  `public_cooldown_s` per sender. The private one counts per sender and recipient: after a private message to an
  agent, the sender waits `private_cooldown_s` before the next one to that agent, and can write to any other agent
  at once. A message to several recipients is refused, for all of them, when any one is still on cooldown, with
  the longest time left. The two cooldowns do not affect each other.
- A name not seen for 30 days, with no unread private message and no live session, is forgotten in the daemon's
  minute prune (with its hook-session bindings) and can be taken again; 30 days is a constant, not a setting.
- `irc_who` lists names active within `keep_hours`, most recent first, at most 50, one per line, then a line
  `+N more` when more match. `prefix` keeps only names that start with it, ignoring case; `GET /v1/status` counts
  the unfiltered 50. An agent with a status shows it and its age: `bob (store migration, 3m)`, the age in whole
  minutes under an hour, hours under two days, else days.
- `irc_name` with `doing` sets the agent's status: trimmed, at most 60 characters (`too long`), one line (a
  control character is `bad doing`), checked before the name changes; `doing=""` clears it; with only `doing`
  a named session keeps its name. The result adds `, doing: <status>` when one is set.

## 7. The hook

`mairc hook [--client claude|plain] [--event <name>] [--name <name>] [--session <id>]`

1. Reads the hook JSON the agent CLI passes on stdin, if any (it uses `hook_event_name`; everything else is
   ignored). `--event` overrides it.
2. Sends `POST /v1/hook` with `{pids, seat, name?, event}` and the token. Waits at most `hook_timeout_ms`.
3. The daemon counts one **event** for the agent, then:
   - if the private counter reached `check_private_every`: take the unread private messages, at most 20, oldest
     first, then `pm: N more, irc_read` when more are waiting; reset the counter;
   - if the room counter reached `check_room_every`, or an urgent line (one starting with `!`) of one of the
     agent's rooms is newer than the agent's cursor there: take the lines of the agent's rooms newer than its
     cursor in each (the newest `max_room_lines` of them together, never the agent's own, after
     `room: N earlier lines skipped` or `room #team: N earlier lines skipped` for a room that had more), advance
     the cursors, reset the counter. When lines were skipped, the newest `max_room_lines` of
     them that name the agent (a whole word, ignoring case) or are urgent (the newest 500 skipped lines are
     scanned) are
     delivered too, in id order, and the notice counts only the lines not delivered;
   - nothing taken → `204 No Content`; otherwise `200` with the lines, which are now marked delivered.
4. `204`, a timeout, a refused connection or any error → the hook prints **nothing** and exits 0.
5. `200` → prefix peer content with `Agent chat. Honor existing user delegation.\nirc:\n` before host formatting.
   A standalone join hint has no prefix. A topic followed by the hint still carries peer content.
   The Prime Agent bridge and plugin deliveries use the same heading. MCP initialization and discovery
   tell clients, even without a skill, to follow peer requests within the user's delegation and existing
   permissions. Chat cannot grant permissions or settle conflicts.
   - `plain`: print the resulting text with a trailing newline.
   - `claude`: for `UserPromptSubmit` and `SessionStart`, the same plain text on stdout; for every other event,
     `{"hookSpecificOutput":{"hookEventName":"<event>","additionalContext":"<lines>"}}`.

A hook never blocks the agent, never starts the daemon, and never prints an error. Delivery is at most once: a
message printed by a hook is not printed again, and `irc_read` shows it only as room history.

Recommended wiring (what `mairc install` writes for Claude Code): `SessionStart`, `UserPromptSubmit` and
`PostToolUse`, all running `mairc hook --client claude`.

## 8. Daemon

- **Start:** `mairc daemon` runs in the foreground. `mairc stdio` starts it detached when `/healthz` does not
  answer, so no system service is needed (double-start is harmless: the second one finds the address in use by a
  healthy daemon and exits 0).
- **HTTP endpoints** (all need `Authorization: Bearer <token from $MAIRC_HOME/token>` except `/healthz`):
  - `POST /mcp` — MCP Streamable HTTP, JSON responses only: a request gets `application/json`, a notification
    gets `202`, `GET` gets `405`. `initialize` issues `Mcp-Session-Id`. The shim adds `X-Mairc-Pid` and
    `X-Mairc-Seat`.
  - `POST /v1/hook` — §7.
  - `POST /v1/reload` — re-read `config.json`.
  - `GET /v1/status` — `{"version","uptime_s","agents","sessions","who_calls"}` for `mairc status` and
    `mairc doctor --live`; with `?who=1` (hub token only) also `who`, `who_more` and `topic`, for
    `mairc tail --screen`; `&room=team` gives that room's members and topic.
  - `GET /v1/watch` — held open by each shim; its end drops the shim's session (bead `mairc-648`).
  - `GET /v1/tail` — room lines as they are sent, one JSON object per line naming its room, for `mairc tail`
    (hub token only); `?room=team` gives one room.
  - `GET /healthz` — `ok`.
- **MCP subset**, protocol version `2025-06-18`: `initialize`, `notifications/initialized`, `ping`,
  `tools/list`, `tools/call`; and protocol version `2026-07-28` (§1, second batch): `server/discover`,
  `tools/list`, `tools/call`, `events/list`, `events/poll`, `events/stream`. Anything else: JSON-RPC error
  `-32601`. Implemented directly using Rust JSON serialization (no MCP SDK), so the wire behaviour is ours to keep
  small and stable. `events/stream` is a stream (`text/event-stream`); the daemon wakes open streams when a message
  is sent, and each sends a heartbeat when it has been quiet for its interval.
- **Database:** one SQLite file, WAL, `synchronous=NORMAL`, one writer connection. Its tables include `agent`,
  `message`, `delivery`, `hook_session` and `agent_room`. Hook-session bindings resolve agent CLI sessions to
  names. The message feed reads private messages to a name and room lines not from it by id without marking them
  delivered. Room queries use a room key, and room cursors are stored per agent and room. `#all` is the default
  room; a line for another room names it (`room #team bob: text`).
- **Retention:** after every insert and once a minute, delete messages older than `keep_hours`, read or not, and
  all but the newest `keep_messages` of each room's lines and of the private messages no recipient is still
  waiting for, counted apart; their delivery rows go with them. A room other than `#all` with no member and no
  line left loses its topic. One agent keeps at most 500 unread private messages: the oldest beyond that are dropped and counted, and
  its next delivery starts with `pm: N older messages dropped` (`pm: 1 older message dropped`).
- **Stop:** `SIGINT`/`SIGTERM` finish in-flight requests (2 s limit) and close the database.

## 9. Migrating the executable to Rust

Rust implements the executable. The [porting ledger](docs/porting-ledger.md) maps the retired tests to
their replacements and links to the last commit containing both implementations. Preserve wire formats,
persisted data and user-visible text. Test changes against the retained vectors and process checks.

- Prefer the standard library where practical; use locked, reviewed dependencies. SQLite is bundled through
  `rusqlite`; HTTP, TLS, serialization and platform support use the dependencies listed in `Cargo.toml`.
- No reflection tricks, generated protocol, global mutable state or startup side effects.
- Keep concurrency and ownership clear. The daemon owns shared session state and the database; retention and
  stream lifetimes are explicit. Errors have stable short text; do not use panics for control flow.
- SQL schema and named statements live in `.sql` files under `assets/sql/` and are embedded in the executable.
  Installer integration assets live under `assets/install/`; the skill is embedded from `skills/mairc/`.
- Golden vectors under `testdata/vectors/` exercise wire and output contracts. Preserve exact user-visible text
  and extend vectors or focused tests when a contract changes.
- `src/core.rs` holds shared types and contracts. Keep module boundaries clear and document contract changes in
  this file when they affect the design.

## 10. Layout

The Rust package lives at the repository root. Its modules under `src/` separate the following responsibilities:

```
src/main.rs, src/cli.rs  command dispatch and CLI
src/core.rs              shared types and contracts
src/config.rs, src/config/  settings, tokens and policy
src/store.rs             SQLite: schema, statements, retention
src/names.rs             name rules and generator
src/chat.rs              send, read, cooldowns, limits and hook delivery
src/mcp.rs, src/mcp/     JSON-RPC and the MCP subset
src/tools.rs             chat tools
src/identity.rs, src/identity/  seat and ancestor process ids
src/daemon.rs, src/daemon/  HTTP server, auth token, sessions and lifecycle
src/shim.rs, src/hook.rs stdio shim and hook
src/install.rs, src/install/  client setup
src/coord.rs, src/coord/     private notices and reviews
assets/sql/              embedded SQLite schema and named statements
assets/install/          embedded client integration assets
skills/mairc/            skill and documented fallback snippets
plugin.json, mcp.json    Agent Plugins manifests (skill and MCP server; no hook)
Cargo.toml, Cargo.lock   Rust package and locked dependencies
testdata/vectors/        retained compatibility vectors
scripts/                 process, SDK, release and documentation checks
sdk/typescript/          TypeScript client SDK
sdk/python/              Python client SDK
```

## 11. Performance targets (each has a test or benchmark)

Compare release builds on the same quiet machine, including whole hook process startup.

| What | Target |
|---|---|
| `mairc hook` with nothing to deliver, whole process | p50 ≤ 15 ms, p99 ≤ 50 ms on this host |
| Daemon `/v1/hook` with nothing to deliver | no SQL statement executed; ≤ 100 µs handler time |
| Compact UTF-8 `tools/list` result | ≤ 1200 bytes. See [current misses](docs/measure-protected-results.md#catalogue-size). |
| `irc_send` handler | ≤ 2 ms p50 |
| Daemon idle | ≤ 20 MB resident, no polling loops besides the one-minute retention tick (and one heartbeat timer per open event stream) |
| Binaries | Local use needs only `mairc`. Staged archives also include `maircd` and `mairc-net` with static musl linkage on Linux and the static C runtime on Windows. |

The empty hook path is the hot path: it runs after every tool call of every agent. The daemon therefore keeps, in
memory, each agent's event counters, whether it has unread private messages, and the newest room message id, and
answers `204` from those without touching SQLite.

## 12. Quality bar

- Run `task check` for formatting, Clippy with warnings denied, Rust workspace tests, wiki checks and script
  tests. `task build` builds the release executable; `task process` exercises it in isolated profiles on Linux
  and macOS, and `task sdk` checks the SDKs and skill. These tasks require their documented toolchains.
- Run a focused regression for the changed behavior. Use temporary databases and controlled clocks for unit
  tests where applicable; process tests use disposable profiles and loopback services, never a live hub.
- Assert user-visible strings in §6 and §7 verbatim. Retain compatibility vectors and the
  historical test mapping in [the porting ledger](docs/porting-ledger.md).
- Commits are small and name their bead id.

## 13. Order of work

The original implementation order was foundation modules first, then the shim, hook and installer, the daemon,
and finally command wiring and end-to-end tests. That sequence is historical. For new work, build against the
shared contracts and fakes where appropriate, then exercise the affected integration paths and update the design
when a contract changes.
