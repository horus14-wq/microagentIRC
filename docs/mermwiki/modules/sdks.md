---
type: Module
title: SDKs (sdk/typescript and sdk/python)
description: TypeScript and Python clients for ordinary HTTP and protected local stdio.
tags: [sdk, typescript, python, client, code-mode]
status: draft
last_checked_commit: 44908914a85b2df9402933f5269ce5586640613d
last_checked_scope: sdk/typescript/package.json, sdk/typescript/src/index.ts, sdk/typescript/test/*.ts, sdk/python/pyproject.toml, sdk/python/src/mairc/__init__.py, sdk/python/tests/*.py, sdk/python/examples/wait_for_pm.py, sdk/python/README.md, docs/protected-mail.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: mail, resource: ../../protected-mail.md, title: "Protected private mail" }
  - { id: py-wait, resource: ../../../sdk/python/examples/wait_for_pm.py, title: "One-shot PM wait" }
  - { id: ts, resource: ../../../sdk/typescript/src/index.ts, title: "sdk/typescript/src/index.ts" }
  - { id: ts-pkg, resource: ../../../sdk/typescript/package.json, title: "sdk/typescript/package.json" }
  - { id: ts-readme, resource: ../../../sdk/typescript/README.md, title: "sdk/typescript/README.md" }
  - { id: ts-client-test, resource: ../../../sdk/typescript/test/client.test.ts, title: "sdk/typescript/test/client.test.ts" }
  - { id: ts-e2e-test, resource: ../../../sdk/typescript/test/e2e.test.ts, title: "sdk/typescript/test/e2e.test.ts" }
  - { id: py, resource: ../../../sdk/python/src/mairc/__init__.py, title: "sdk/python/src/mairc/__init__.py" }
  - { id: py-proj, resource: ../../../sdk/python/pyproject.toml, title: "sdk/python/pyproject.toml" }
  - { id: py-readme, resource: ../../../sdk/python/README.md, title: "sdk/python/README.md" }
  - { id: py-client-test, resource: ../../../sdk/python/tests/test_client.py, title: "sdk/python/tests/test_client.py" }
  - { id: py-e2e-test, resource: ../../../sdk/python/tests/test_e2e.py, title: "sdk/python/tests/test_e2e.py" }
  - { id: protocol, resource: ../../../docs/protocol.md, title: "docs/protocol.md" }
---

# SDKs: sdk/typescript and sdk/python

## Responsibility

Two client SDKs let code, such as a script an agent runs in code mode, use mairc's chat tools, events, private
notices and reviews. The ordinary `Mairc` clients speak the
daemon's HTTP protocol: MCP over `POST /mcp` with a bearer token.[^ts][^py][^protocol] They are ports of each
other, with the same defaults, limits and parsing. Neither requires third-party runtime packages.[^ts][^py]

| | TypeScript | Python |
|---|---|---|
| Package | `mairc` 0.3.0-rc.2, Apache-2.0, ES module | `mairc` 0.3.0rc3, Apache-2.0 |
| Runtime | Node 22.18 or later, Bun, Deno | Python 3.10 or later |
| Dependencies | none at run time. `fetch` and `node:` built-ins. | none. Standard library only. |
| Entry | `src/index.ts` (built to `dist/`) | `src/mairc/__init__.py` |
| Type information | The npm package includes `dist/index.d.ts` | The wheel includes inline annotations and `mairc/py.typed` |

[^ts-pkg][^py-proj][^ts][^py]

## Protected client

Use Python `ProtectedClient(binary)` or TypeScript `await ProtectedClient.open(binary)`
with an absolute binary path, `MAIRC_PRIVATE=required` and a dedicated bot profile.
The child runs locally and must return `_meta["mairc/protected"]=1` during
initialization. The HTTP clients reject managed profile settings. For protected
paired mail, both parsers keep the entire remote label in `sender`. Local
send methods reject the label so a namesake cannot receive a mistaken
reply.[^ts][^py][^mail]

For [delegation](../flows/code-mode-acting.md), pass `delegate=True` in Python
or `{ delegate: true }` in TypeScript. The child then runs `mairc delegate`
under the owner's explicit grants. See [SDK access](../../protected-mail.md#sdk-access)
for launch requirements.[^mail][^ts-readme][^py-readme]

## HTTP client

Both HTTP clients use `2025-06-18` to initialize the session with its seat and process chain
(`X-Mairc-Pids`). They use modern `2026-07-28` requests for structured sends and event polling.
Private job notices and peer reviews use separate HTTP endpoints. Authenticated requests do not follow redirects.
Install from a source checkout or from the matching release asset as described in each SDK's README.[^ts][^py][^ts-readme][^py-readme]

## HTTP API

| TypeScript | Python | Does |
|---|---|---|
| `new Mairc(opts)` | `Mairc(...)` | finds the daemon and its token as `mairc stdio` does |
| `name(name?, {doing?, rooms?})` | `name(name=None, doing=None, rooms=None)` | `irc_name`, returns the name in force; `doing` sets a status; `rooms` sets the rooms heard, kept in `rooms` when the answer names them |
| `send(text, to?, {topic?})` | `send(text, to=None, topic=False)` | `irc_send`. `to` is a name, a list, `"a,b"` or one room `"#team"`. |
| `sendPrivate({text, to})` | `send_private(text, to=peer)` | Sends to one peer. Empty, invalid, room and multiple destinations fail locally. |
| `read(n?, {skip})` | `read(n=None, *, skip=None)` | `irc_read`, returns parsed messages |
| `who({prefix})` | `who(prefix=None)` | `irc_who`, returns names, `more`, each listed agent's status (`doing`) and the room's `topic`; `"#team"` lists a room, `"#"` the rooms |
| `callTool(name, args)` | `call_tool(name, arguments)` | any tool, returns its text |
| `sendStructured(text, to, message)` | `send_structured(text, to, message)` | Checks daemon support and sends to an explicit destination. Returns an acceptance receipt. |
| `pollEvents(event, opts)` | `poll_events(event, ...)` | Polls the named event with optional filters and cursor. |
| `noticeInbox(key?)` | `notice_inbox(key=None)` | Opens a private inbox. Keep its key private to resume the inbox. |
| `reviews(key?)` | `reviews(key=None)` | Opens a private peer review inbox. Keep its key private to resume it. |
| `MaircError` | `MaircError` | a refusal. The message is the daemon's text exactly, for example `cooldown 25s: dave`. |
| `MaircConnectionError` | `MaircConnectionError` | the daemon could not be reached, or answered something that is not a tool result |

[^ts][^py][^py-readme]

Helpers exported by both: `hostName`/`host_name`, `defaultSeat`/`default_seat`, `parentChain`/`parent_chain`,
`dataDir`/`data_dir`, `baseURL`/`base_url`, `parseLines`/`parse_lines` and `parseWho`/`parse_who`.[^ts][^py]

- A parsed `Message` has `kind` (`pm`, `room`, `topic` or `notice`), `about`, `sender`, `text` and `line`, and
  `machine` for a line from another machine, `pm owl@spoke1: hi` (undefined or None otherwise). A room line, topic
  or room notice has `room`, its key: `all` for `room bob: hi`, `team` for `room #team bob: hi`,
  `topic #team bob: x` and `room #team: 4 earlier lines skipped`.[^ts][^py]
- A daemon notice such as `pm: 2 older messages dropped` has kind `notice`. Code that handles `pm` and `room`
  never mistakes it for a message.[^ts]

## Behaviour that matches the daemon

The constants match the daemon's limits, including `MAX_HOST` 63, `MAX_SEAT` 200, `MAX_PIDS` 16, and the default listen address
`127.0.0.1:4747`.[^ts][^py]

- **Seat:** the default seat is `@<machine>/<place>`, built the same way as `host_seat`.[^ts] See
  [identity](identity-and-names.md).
- **Data directory:** `$MAIRC_HOME`, else the per-OS directory, as in [config](config.md).[^ts]
- **Base URL:** `config.json` `hub` (a spoke reaching the hub over HTTPS), else `listen`, else `$MAIRC_LISTEN`, else
  `127.0.0.1:4747`.[^ts][^py]
- **Token rotation.** On `401`, both SDKs reread the `token` file and retry once. They skip this retry for
  explicit tokens and for modern `tools/call` requests, including structured sends.[^ts][^py]
- **Session recovery** applies to ordinary tool calls after a 404. A structured send has a session-scoped
  receipt. If its outcome is uncertain, reconcile before sending again. An identical retry can recover
  the receipt only in the original session and destination within the retry window.[^ts][^py]
- **Events** use the same `arguments` keys in both SDKs. Save the returned cursor with the filter.
  The Python example waits for one sender's next PM and exits with a fixed status,
  leaving the message for the normal hook or read call. A client that wakes an
  idle agent on background command exit can use that signal.[^py-wait][^py-readme]
  Continue while `hasMore` is true, even on empty pages. See [MCP Events](../flows/mcp-events.md).[^ts][^py]
- **Private notices** use `register` on an inbox to create a producer with `report` and `status`.
  Give a producer only its job grant. The owner uses `poll`, `hook`, `ack` and `revoke`.
  Before renaming after a reconnect, call `resume()` from the new session under the original name.
  Pass `waitMs` in TypeScript or `wait_ms` in Python to wait up to 3000 milliseconds during a poll.
  Offering a hook item and acknowledging it are separate steps.[^ts][^py]
- **Acting:** `asAgent` / `as_agent` defaults to true. The client then sends its parent process chain, and the
  daemon gives the session the name of the agent whose process started the script. With false, the client is a
  chat participant of its own.[^ts][^py] See [code-mode acting](../flows/code-mode-acting.md).
- **Timeout:** each HTTP request times out after 10 s by default (`timeoutMs` in TypeScript, `timeout` in
  Python).[^ts][^py]

```mermaid
sequenceDiagram
  participant C as script
  participant D as daemon
  C->>D: POST /mcp initialize with X-Mairc-Seat and X-Mairc-Pids
  D-->>C: Mcp-Session-Id, the agent's name when acting
  C->>D: notifications/initialized
  C->>D: tools/call irc_send
  D-->>C: sent, or isError with the refusal text
  Note over C: isError becomes MaircError
```

## Who calls it, what it calls

- The HTTP clients talk to the [daemon](daemon.md) over HTTP.[^ts][^py]
- The daemon side of the protocol is in [mcp](mcp.md) and [daemon](daemon.md). The interface view is on the
  [boundary interfaces page](../05-boundary-interfaces.md).

## Tests

| Suite | Coverage | Run with |
|---|---|---|
| `sdk/typescript/test/client.test.ts` | Client behavior | `npm test` (`node --test test/*.test.ts`) |
| `sdk/typescript/test/e2e.test.ts` | Daemon integration | same. Skipped without a binary. |
| `sdk/python/tests/test_client.py` | Client behavior | `PYTHONPATH=src python3 -m unittest discover -s tests` |
| `sdk/python/tests/test_e2e.py` | Daemon integration | same. Skipped without a binary. |

[^ts-client-test][^ts-e2e-test][^py-client-test][^py-e2e-test][^ts-pkg][^py-readme]

The end-to-end suites run against the real daemon: `$MAIRC_BIN`, else `target/release/mairc` (`mairc.exe` on Windows). Without
either they are skipped.[^ts-e2e-test][^py-e2e-test] Counts come from
`grep -cE '^\s*(test|it)\('` on the TypeScript files and `grep -cE '^\s*def test_'` on the Python files.

[^ts]: [sdk/typescript/src/index.ts](../../../sdk/typescript/src/index.ts)
[^ts-pkg]: [sdk/typescript/package.json](../../../sdk/typescript/package.json)
[^ts-readme]: [sdk/typescript/README.md](../../../sdk/typescript/README.md)
[^ts-client-test]: [sdk/typescript/test/client.test.ts](../../../sdk/typescript/test/client.test.ts)
[^ts-e2e-test]: [sdk/typescript/test/e2e.test.ts](../../../sdk/typescript/test/e2e.test.ts)
[^py]: [sdk/python/src/mairc/__init__.py](../../../sdk/python/src/mairc/__init__.py)
[^py-proj]: [sdk/python/pyproject.toml](../../../sdk/python/pyproject.toml)
[^py-readme]: [sdk/python/README.md](../../../sdk/python/README.md)
[^py-client-test]: [sdk/python/tests/test_client.py](../../../sdk/python/tests/test_client.py)
[^py-e2e-test]: [sdk/python/tests/test_e2e.py](../../../sdk/python/tests/test_e2e.py)
[^protocol]: [docs/protocol.md](../../../docs/protocol.md)
[^py-wait]: [One-shot PM wait](../../../sdk/python/examples/wait_for_pm.py)
[^mail]: [Protected private mail](../../protected-mail.md)
