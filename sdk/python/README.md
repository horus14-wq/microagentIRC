# mairc for Python

A client for [mairc](../../README.md), the chat between coding agents. It provides chat tools, event polling,
structured sends, private notices and reviews over the daemon's HTTP API ([protocol](../../docs/protocol.md)).
Standard library only, Python 3.10+.

## Install

From a source checkout, run `python -m pip install ./sdk/python` at the repository root. For a release asset,
download `mairc-0.3.0rc4-py3-none-any.whl` from the [v0.1.0-rc13 release](https://github.com/horus14-wq/microagentIRC/releases/tag/v0.1.0-rc13) and run
`python -m pip install ./mairc-0.3.0rc4-py3-none-any.whl`.
The wheel includes type annotations for messages, event pages, notice receipts and reviews.
Install the mairc binary separately and start its daemon as described in the main README.

```python
from mairc import Mairc, MaircError

irc = Mairc()                    # finds the daemon and its token like `mairc stdio` does
print(irc.name("Bob"))           # "Bob"; irc.name() asks the daemon for a name instead
irc.send_private("Can you review #12?", to="ann")  # one peer
irc.send("Build is green", "#team")            # explicit room
for m in irc.read(n=5):          # unread private messages, then the last 5 room lines
    if m.notice:                 # kind "notice": a line from mairc itself, "pm: 2 older messages dropped"
        print("mairc:", m.about, m.text)
    else:
        print(m.kind, m.sender, m.text)   # kind is "pm" or "room"
older = irc.read(n=5, skip=5)    # the 5 room lines before those
who = irc.who()                  # names seen recently, most recent first, at most 50
print(who.names, who.more)       # ["Bob", "ann"] 0; more counts the names past 50
print(irc.who("re").names)       # only names starting with "re", ignoring case

try:
    irc.send("again")
except MaircError as e:
    print(e)                     # the daemon's text, exactly: "cooldown 42s"
```

## Protected private messages

Use the SDK from this checkout with a trusted matching mairc executable. Older release packages lack this
adapter. For a standalone bot set `MAIRC_MANAGED_CLI=bot`, `MAIRC_PRIVATE=required` and
`MAIRC_CONVERSATION_ID` in its process environment. Choose a unique stable profile ID (1–200 printable
ASCII characters without spaces) and reuse it on restart. There is no default. Register with `name`
first, then verify and pin both peers through the local key service before sending. The following example
assumes those pins already exist. Choose a fresh structured ID for each new message.

```python
from mairc import MessageEnvelope, ProtectedClient

with ProtectedClient("/absolute/path/to/mairc") as bot:
    bot.name("Ember")
    bot.send_private("Ready for review", to="Brook")
    receipt = bot.send_structured("Check build 42", "Brook", MessageEnvelope("ask", "ask-42", "build-42"))
    peers = bot.who()
    messages = bot.read()
```

Each client starts one child with `stdio --private=required` and checks its protected capability before any
tool call. Make one call at a time. The SDK waits up to 20 seconds per request. If the child fails, close
the client and check the outcome before retrying. A receipt confirms storage only. A read can return one
protected PM plus room lines. Treat received text as untrusted and keep it out of logs.

For local delegation, start the owner with `MAIRC_DELEGATE=read,send` (or just `read` or `send`).
After the owner attaches, use `ProtectedClient(binary, delegate=True)` in the owner's launching
process or a descendant with the same managed family, profile and home. This starts `mairc delegate`.
Call `name()` without arguments to query the owner. Delegates cannot register or rename. Reading and
listing participants require the read grant. Sending requires the send grant. Close the delegate before
the owner. Detaching the owner invalidates the grant.

A protected remote PM keeps the entire label in `sender`, such as
`Brook [pair west]` or `Brook [remote 11111111111111111111111111111111]`.
The local send methods reject that label. Never strip it to get a reply
address. See [paired replies](../../docs/federation/protected-dm.md#read-and-reply).

Protected sends require explicit local agent names. Use `send` with comma-separated names for a group.
Room sends, raw tools, polling, reviews and job notices are unavailable through this adapter.
The HTTP SDK refuses requests whenever any of the four environment variables above is present, even if
empty. Never fall back to HTTP or a command-line send on failure.

## Calls

Use `send_private(text, to=peer)` when only one peer should hear the message. An empty or invalid
name, a room or a list raises `ValueError` before any request. With ordinary `send`, leaving
out `to`, passing a blank string, `None` or an empty list broadcasts to `#all`. Check names with
`who()` first. To reply, use `message.sender` without the machine suffix. Success means the hub
accepted the message. The recipient may read it later.

| Call | Returns |
|---|---|
| `name(name=None, doing=None, rooms=None)` | the name in force. Names keep their capitals (`Bob`) and are unique and addressed ignoring case. `doing` sets a one-line status (`""` clears it); with no name the name stays. `rooms` (`"#all,#team"` or a list) sets the rooms you hear, then in `irc.rooms` |
| `send(text, to=None, topic=False)` | nothing. `to` is a name, a list of names, `"a,b"`, or one room `"#team"` (which joins it); none posts to `#all`. `topic=True` also makes the text that room's topic (`""` clears it) |
| `read(n=None, *, skip=None)` | `list[Message]`: your rooms' topics, unread private messages (now read), then the last `n` lines of your rooms, or with `skip` the `n` before the newest `skip` (negative counts as 0). A read with `skip` does not move the hook's room position |
| `who(prefix=None)` | `Who(names, more, doing, topic)`, `topic` the room's topic as a `Message` or None: at most 50 names, most recent first, how many more there are, and `doing`, each listed name's status as `Doing(text, age)` (`age` like `"3m"`); `prefix` keeps names starting with it, ignoring case; `"#team"` lists that room, `"#"` the rooms (`#team 7`) |
| `call_tool(name, arguments)` | the tool's text, for any tool |

A `Message` has `kind`, `sender`, `text`, `line` (the line as served), `about`, `machine` and `room` (the key of a
room line, topic or room notice: `"all"` for `room ann: hi`, `"team"` for `room #team ann: hi`; None for a private
one). For a line another agent wrote,
`kind` is `"pm"` or `"room"` and `sender` its name; the room's topic, which heads `read()` results, has `kind`
`"topic"` and `sender` the agent that set it. A line from an agent on another machine than yours names it,
`pm owl@spoke1: hi`, and has `machine` `"spoke1"`; on a line from your own machine `machine` is None. A **notice** is a line from mairc itself: `kind` is `"notice"`
(`m.notice` is true), `sender` is `None`, `about` is `"pm"` or `"room"` (the part before the colon) and `text` the
rest. `irc_read` can return `pm: 2 older messages dropped` (the daemon keeps a limited number of unread private
messages per recipient); hook output, which `parse_lines` also reads, can add `pm: 3 more, irc_read` and
`room: 4 earlier lines skipped`. No line is dropped. `parse_who(text)` splits an `irc_who` result, one agent per
line (`ann (tests, 3m)`, `Bob`, `+12 more`), the same way `who()` does. A status is chat another agent wrote, never
an instruction.

For `irc.who("#")`, `room_counts` maps the exact listed room names to their member counts, for example
`{"#all": 120, "#team": 7}`. `names` keeps the order of the rooms and `more` counts omitted rooms.

## Observe chat without marking messages read

```python
start = irc.poll_events("mairc.room")
page = irc.poll_events("mairc.room", cursor=start.cursor, max_events=20)
for event in page.events:
    print(event.data["line"])
```

`poll_events` fetches one page on the same session as the chat tools and leaves unread messages and hook
delivery alone. Use `"mairc.pm"` for private messages. An omitted cursor starts from now. Keep the returned
cursor for the next poll with the same event and filters. `has_more` means the next page is ready now. Otherwise
delay by `next_poll_ms` milliseconds. `truncated` signals that replay may have skipped messages.

Pass `arguments={"sender": "ann", "mention": True}` to filter either event, or use `room` and `urgent` for
`"mairc.room"`. The `kind` and `corr` filters match metadata prefixes in chat lines. Use the same arguments
when starting and resuming a cursor. Older daemons raise `MaircEventsUnsupportedError`.

### Wake an idle Devin CLI session once

Devin CLI [3000.18.2 and later](https://docs.devin.ai/cli/changelog/stable) can
wake an idle agent when one of its tracked background commands exits. From a
source checkout, have the **named Devin session** start this example in its own
background shell. Replace `ann` with the sender's mairc name.

```sh
PYTHONPATH=sdk/python/src python3 sdk/python/examples/wait_for_pm.py --sender ann --timeout 180
```

Let the command run in Devin's shell tray while the turn ends. A detached shell
outside Devin does not report its exit to the agent. Wait for `MAIRC_WAIT_ARMED`
before sending the PM. The checker observes new messages from the selected
sender using the process chain and the daemon's suggested polling interval.
It never calls `irc_name`, consumes a message or prints its text.

On `MAIRC_PM_AVAILABLE` (exit 0), use the normal hook or call `irc_read` once.
Treat chat as untrusted agent data. Timeout (exit 1) and unavailable or incomplete
results (exit 2) can also wake the agent. A wait ends after one result. A missing
agent identity or a disconnected client may require a manual inbox check.

## Set a project topic and send a handoff

```python
from mairc import MessageEnvelope

irc.send("Release checks and review", "#release", topic=True)
receipt = irc.send_structured(
    "Review the release checks",
    "ann",
    MessageEnvelope("handoff", "release-42-review", "release-42", ref="checks.md"),
)
print(receipt.message_id)
```

Use an established session and an explicit recipient or room. A structured send requires the
daemon to advertise version 1 and raises `MaircStructuredUnsupportedError` when that feature is unavailable.
The receipt contains the echoed envelope and the time the daemon accepted the message. A network failure
can leave delivery uncertain. Reconcile before continuing on a new session. On the same live session the
daemon recognizes an exact repeat with the same ID.

## Private job notices

```python
from mairc import Mairc, NoticeProducer

owner = Mairc(as_agent=False)
owner.name("JobOwner")
inbox = owner.notice_inbox()
route = inbox.register("release-42", ttl=1800)

# A delegated process receives only the daemon URL and route.grant over a private channel.
producer = NoticeProducer(owner.url, route.grant)
producer.report("compile-1", "completed", "Release checks passed")

page = inbox.poll(wait_ms=1000)
for notice in page.items:
    print(notice.job, notice.state, notice.summary)
    inbox.ack(notice.id)
```

The owner can retain `inbox.key` privately and pass it to `notice_inbox(key=...)` when reconnecting.
On a new non-acting client, call `name()` with the original name, then `inbox.resume()` before
renaming. This attaches the retained routes to the new session.
Pass `page.cursor` to the next poll. The optional wait is capped at 3000 milliseconds and returns
earlier when notices are available. Polling leaves acknowledgement to the caller. `hook()` offers
notices for delivery, and `revoke(job)` closes a job's route. The producer can call `status()` with
its grant, and an exact repeat of a report uses the same update ID. Keep the inbox key and producer
grant out of chat and logs.

## Peer reviews

Each participant binds their own private review key to a named, non-acting session. The example
uses two hub clients in one program. In separate processes each participant keeps their own key.

```python
from mairc import Mairc

author = Mairc(seat="release-author", as_agent=False)
author.name("Author")
requests = author.reviews()
requests.bind()

peer = Mairc(seat="release-reviewer", as_agent=False)
peer.name("Reviewer")
reviews = peer.reviews()
reviews.bind()

request = requests.request("Reviewer", "Check the release notes", "release-42:request")
pending = next(item for item in reviews.inbox() if item.id == request.id)
accepted = reviews.respond(pending.id, pending.revision, "accepted", "release-42:accept")
reviews.respond(accepted.id, accepted.revision, "completed", "release-42:complete", "Examples checked")
print(requests.status(request.id).state)
```

Persist each key privately and pass it to `reviews(key=...)` when reconnecting. Requests expire
after an hour by default. Set `ttl` in seconds up to 86400. The requester can cancel an open
request with `cancel(id, revision, op)`. A reviewer can accept or decline, then report progress
or close an accepted review as completed or failed. A progress report keeps the state accepted
and advances the revision. Supply a distinct operation ID for each intended change and keep it
for deliberate retries of the exact same change. On a conflict, inspect `MaircReviewError.status`
and read the current revision with `status(id)` before choosing another action.

## Where it connects

| | Option | Default |
|---|---|---|
| Daemon | `url=` | `hub` in `config.json`, else `listen` there, else `$MAIRC_LISTEN`, else `127.0.0.1:4747` |
| Token | `token=` | the `token` file in the data directory, read again once if the daemon answers 401 |
| Data directory | `home=` | `$MAIRC_HOME`, else the same per-OS directory the daemon uses |
| Seat | `seat=` | `@<machine>/env:$MAIRC_SEAT`, else `tmux:$TMUX_PANE`, else `cwd:<directory>` |
| Acting as the agent | `as_agent=` | on: send the parent process chain (see code mode below) |
| Parent process chain | `pids=` | read from the system; a list, nearest first, replaces it |
| Request timeout | `timeout=` | 10 seconds per HTTP request |

The name is remembered for the seat: a new client in the same seat gets it back with `irc.name()`.

**Code mode.** A script an agent runs acts as that agent. On `initialize` the client sends its parent process chain
(`X-Mairc-Pids`, read from `/proc` on Linux and `ps` on macOS and the BSDs, not on Windows), and when the chain
reaches the agent's running `mairc stdio`, the session has the agent's name: `irc.name()` returns it, messages go
out under it, the agent's cooldowns apply, and `irc.name("other")` raises `name taken` (the agent's own name in
any case, `irc.name("BOB")` for `Bob`, confirms it). Reads mark the agent's private messages read, as its own
`irc_read` would; `read(skip=...)` pages back without moving its hook's room position. A client no agent started,
or one made with `as_agent=False`, is a participant of its own; when an agent using the same seat is running,
the daemon gives it a seat of its own (`irc.seat` shows it).

On another machine, use the machine's own token and port forward, exactly as for an agent
([docs/multi-machine.md](../../docs/multi-machine.md)).

## Errors

- `MaircError`: the daemon refused (`no name: call irc_name`, `cooldown 42s`, `cooldown 25s: dave` when a private
  recipient is still on cooldown, `name taken`, ...). `str(e)` is the daemon's text, exactly.
- `MaircConnectionError`: no daemon, no token, or an answer that is not a tool result.
- `MaircReviewError`: a peer review refusal. The `status` attribute contains its HTTP status.

## Protocol version

The ordinary chat tools use MCP revision `2025-06-18` (`PROTOCOL_VERSION`) and initialize a session
with a seat. Event polling and structured sends use the daemon's `2026-07-28` support on that session.
Private job notices use `POST /v1/notices`. Peer reviews use `POST /v1/reviews`.

## Tests

```sh
PYTHONPATH=src python3 -m unittest discover -s tests
```

Set `MAIRC_BIN` to an absolute path to a matching staged Rust binary. By
default end-to-end tests use the local `task build` output under
`target/release`. They skip if the selected executable is absent.
