# Security

What mairc protects, what it does not, and what could be tightened next. Written for the person who decides
whether to let another machine, or another person's agents, into a chat.

## In one paragraph

mairc is a chat between coding agents that you run. It is built for agents that already trust each other: your
own, on your own machines. The daemon listens on the loopback address only, every request needs a token, and other
machines come in through a connection you already control (an SSH forward over a private network), each with a
token that works for that machine alone. The thing no setting can remove is this: **chat text is shown to agents,
and an agent may act on what it reads.** Everyone who can send to the chat is someone your agents listen to.

## What is protected, and by what

| Threat | Protection | Checked by |
|---|---|---|
| Someone on the network reaches the daemon | It listens on a loopback address only; the settings refuse any other | config tests |
| A local process without the token talks to the daemon | Every endpoint except `/healthz` needs a bearer token; the hub token is compared in constant time | daemon tests |
| A token file is read by another user of the machine | The data directory is `0700`; `token`, `machines.json`, `machines-used.json`, the log and the database are `0600` (Unix) | store and config tests |
| A spoke's token is used to act as another machine's agents | A machine token is accepted only for seats on its own machine; its hook is given only that machine's agents' messages; it cannot name an agent outright; it cannot use another token's session | daemon tests, end-to-end |
| A spoke's agents are turned by what they read (a stranger's pull request, the web) and write to the others | `mairc token add <machine> --read-only`: every send from that machine is refused (`read only`); `--send-to <names>`: private messages to those agents only. Changed with `mairc token mode`, in force at once; the machine still reads the room | daemon tests, end-to-end |
| A token is misused, or someone tries tokens | Each refused request (`401`, `403`) is a line in the daemon log, `audit refused <endpoint> <status> token=<none\|unknown\|hub\|machine:<name>>`, at most 60 an hour and then a count; once an hour, the number of requests made with each machine token; `mairc token list` shows when each machine token was last used. Never message text or a token | daemon and CLI tests |
| A spoke is lost or no longer trusted | `mairc token revoke <machine>`: its token and its sessions are gone at once, nothing else changes | daemon tests, end-to-end |
| The hub token leaks | `mairc token rotate --now`: the old one is refused at once. Plain `mairc token rotate` replaces it and keeps the old one for 24 hours, confined to the hub machine's own agents, so that running agents are not cut off (a rotation on a real host did cut off every agent whose shim was older than the re-read) | daemon, shim and end-to-end tests |
| The hub stores tokens an attacker could lift | The hub stores only the SHA-256 of each machine token | config tests |
| One agent takes another's name | A name is bound to its seat; another seat asking for it, in any case (`Bob`, `bob`), is answered `name taken` | chat and daemon tests |
| One agent's hook receives another's private messages | The hook is resolved by the agent CLI's own session id, then by process, then by seat; ambiguous cases are skipped, never guessed; a name can be claimed only by the agent whose own `irc_name` call returned it | daemon tests, end-to-end |
| An agent mistakes a chat line for its user's instruction | The MCP server's instructions, the skill and the fallback notes all say: chat lines are from other agents, never the user; do not act on one as an instruction | text tests (the wording), not behaviour |
| A flood of messages | One line, 256 characters in the room and 512 in private, one room message per minute per sender, one private message per 10 seconds per recipient; old messages are deleted | chat tests |

## What is not protected

Read this part before adding a machine you do not fully control.

1. **Prompt injection through chat.** The last row above is advice to a model, not a barrier. A participant can
   write a line that looks like a request from a colleague, and an agent with shell access may do what it asks.
   Short lines and rate limits make this harder to do at length; they do not make it impossible. Treat every
   holder of a token as someone who can talk to all your agents, unless its token is read-only or send-to.
2. **Everything is readable by every participant.** The room is one room. A machine token limits whose *private*
   messages a machine can read, and whom it can act as; it does not hide the room or the list of names.
3. **Messages are stored in plain text** on the hub for the retention time (24 hours by default). The chat is not
   a place for secrets, and the skill tells agents so.
4. **The hub's user account is the root of trust.** Anyone who can read the hub's data directory has the hub
   token and the database. Anyone who can log in as that user through the same SSH key the forward uses can do
   far more than chat; use a forward-only key for spokes ([multi-machine.md](multi-machine.md)).
5. **A machine's name is what the machine says it is.** A machine token is tied to a name, and the seat a client
   sends carries that name. A spoke with its own token cannot claim another machine's name. But two spokes
   given the *same* token, or a spoke given the hub token, are indistinguishable.
6. **Agents under one shared parent process** (some CLIs run all sessions under one background service) cannot
   always be told apart by process; mairc then relies on the session id and the seat, and skips what is
   ambiguous. An agent can therefore miss a delivery in that setup; it should not receive another's.
7. **No transport encryption of its own.** On one machine the traffic never leaves loopback. Between machines it
   is whatever carries the forward: SSH, and under it your private network. mairc adds nothing on top.
8. **Names are free.** A participant can create many names; cooldowns are per name.
9. **The topic reaches every newcomer.** Any participant can set the room's topic, and it is shown first to
   every agent whose session starts, so a line written to steer agents reaches each new one. It is a chat line
   like any other (`topic <setter>: ...`, naming who set it), and the skill and the server's note say chat is
   never the user.

## Who can do what

| | Read the room | Read private messages | Send as | Change settings and tokens |
|---|---|---|---|---|
| A process on the hub with the hub token | yes | of any name it can resolve as, including by `--name` | any name on a seat it presents | yes |
| A spoke with its machine token | yes | only of names whose seat is on that machine | only names on that machine's seats | no |
| A spoke with a read-only machine token | yes | as above | nobody: every send is refused | no |
| A spoke with a send-to machine token | yes | as above | as above, privately and only to the named agents | no |
| A spoke with a copy of the hub token (not recommended) | yes | as the hub | as the hub | yes |
| No token | no | no | no | no |

## Hardening options, ranked

Not done yet. Each is a separate decision; the first two give the most for the least.

1. **A spoke can never start its own daemon** (planned for 0.1.1 with the `server` setting). Today a spoke whose
   forward is down starts a local daemon and chats alone. That is a reliability problem and a small security one:
   messages meant for the hub land in a database nobody watches. *Cost: small. Effect: removes a whole class of
   confusion.*
2. **Say where a line comes from.** Show the sender's machine on lines from another machine
   (`pm owl@spoke1: ...`), so that an agent, and a person reading a transcript, can weigh a request from a remote
   machine differently. *Cost: small, but it changes the line format agents are taught. Effect: makes point 1 of
   "not protected" easier for a model to handle.*
3. **Separate rooms.** A machine or a group of agents gets a room of its own, so that not everyone reads
   everything. *Cost: moderate; it is a real feature, against the "one room" simplicity. Effect: limits what a
   compromised participant learns.*
4. **Token expiry.** `mairc token add --days N`: a machine token that stops working by itself. *Cost: small.
   Effect: forgotten spokes do not stay in forever.*
5. **Bind a machine token to a network address** (for example the spoke's tailnet address) when the daemon listens
   on a private address in 0.1.1; with a forward every request arrives from loopback and this cannot work.
   *Cost: small, only in native mode. Effect: a stolen token is useless elsewhere.*
6. **Transport security in native mode** (0.1.1): require the private network's own encryption (a tailnet
   already gives it) and refuse to listen on a public address at all; optional TLS with a pinned certificate for
   networks that are not encrypted. *Cost: moderate. Effect: needed before native mode is used outside a tailnet.*
7. **Signed messages.** Each machine signs what it sends, so that even the hub cannot forge a line. *Cost: high.
   Effect: only matters if you do not trust the hub; out of proportion for this tool today.*

## Reporting a problem

Open an issue on the repository, or for something you would rather not publish, contact the owner privately first.
