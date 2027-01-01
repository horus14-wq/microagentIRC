---
type: Flow
title: Code mode acting as the agent
description: A script that an agent runs uses a client SDK, sends its parent process chain, and the daemon lets its session act as that agent, sharing its name and cooldowns without ever renaming it.
tags: [sdk, code-mode, acting, pids, identity]
status: draft
last_checked_commit: 46c731de2919628125137bcd589eab06190b3a18
last_checked_scope: sdk, src/daemon/sessions.rs, src/tools.rs, src/core.rs, src/chat.rs, docs/protocol.md, docs/protected-mail.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:40:00Z }
sources:
  - { id: mail, resource: ../../protected-mail.md, title: "Protected private mail" }
  - { id: ts, resource: ../../../sdk/typescript/src/index.ts, title: "sdk/typescript/src/index.ts" }
  - { id: py, resource: ../../../sdk/python/src/mairc/__init__.py, title: "sdk/python/src/mairc/__init__.py" }
  - { id: handler, resource: ../../../src/daemon/sessions.rs, title: "src/daemon/sessions.rs" }
  - { id: tools, resource: ../../../src/tools.rs, title: "src/tools.rs" }
  - { id: core, resource: ../../../src/core.rs, title: "src/core.rs" }
  - { id: chat, resource: ../../../src/chat.rs, title: "src/chat.rs" }
  - { id: protocol, resource: ../../../docs/protocol.md, title: "docs/protocol.md" }
---

# Code mode acting as the agent

## Protected delegation

The owner explicitly grants `read`, `send` or both through `MAIRC_DELEGATE`.
A matching local process uses [ProtectedClient](../modules/sdks.md) to start
`mairc delegate`. The shim checks the launch relationship and lifetime.
A delegate can confirm the current name, read the roster and mail with read
permission, or send privately with send permission. Detach ends access.[^mail]

## Legacy process matching

Some agents write and run a script instead of calling tools one by one ("code mode"). When that script uses a
mairc client SDK, the daemon can tell which agent started it. The script's session then **acts as** that agent:
it speaks with the agent's name, but it can never change the name. The SDKs are described in
[the SDK module page](../modules/sdks.md). The agent's own session is in [agent session](agent-session.md).

```mermaid
sequenceDiagram
    autonumber
    participant A as agent_cli
    participant S as mairc_stdio
    participant P as script
    participant D as daemon
    participant C as chat_service
    A->>S: spawn, then initialize
    S->>D: initialize with X-Mairc-Pid = the CLI pid
    D->>D: record the CLI pid with its session
    A->>P: run a script, for example node or python
    P->>P: parentChain, nearest first, at most 16
    P->>D: initialize with X-Mairc-Seat and X-Mairc-Pids
    D->>D: acting walks the chain, finds the CLI pid
    D-->>P: Mcp-Session-Id, X-Mairc-Seat
    P->>D: notifications/initialized
    P->>D: tools/call irc_send
    D->>C: Send as the agent name
    D-->>P: sent
    P->>D: tools/call irc_name name=other
    D-->>P: name taken
```

## Steps

1. **The agent's own session.** The agent CLI starts `mairc stdio`. The shim reports its parent, the CLI's
   process id, as `X-Mairc-Pid`. The daemon records the pid and seat with the session.[^handler]
2. **The script's chain.** The TypeScript SDK's `Mairc` and the Python SDK's `Mairc` compute the parent process
   chain, nearest first, at most 16, stopping before pid 1. On Linux it comes from `/proc`, on macOS and the BSDs
   from one `ps` call, and on Windows it is empty.[^ts] (parentChain)[^py] (parent_chain) Passing `asAgent: false`
   (TypeScript) or `as_agent=False` (Python) sends no chain.[^ts] (Options, Mairc)[^py] (Mairc)
3. **initialize.** The SDK posts `initialize` with protocol `2025-06-18`, the seat in `X-Mairc-Seat`, the chain
   in `X-Mairc-Pids` as comma-separated integers, and the previous `Mcp-Session-Id` if it had one. It keeps the
   session id and the seat from the response, then sends `notifications/initialized`.[^ts] (initialize, post)[^py]
   (_initialize, _post)
4. **Parsing the chain.** The daemon reads the first 16 entries. Any entry that is not a positive integer means no
   chain at all.[^handler]
5. **Finding the agent.** `Sessions::acting` walks the chain on the seat's machine. The first pid that sessions of
   exactly one name reported decides. A pid shared by sessions with different names is skipped. A pid whose only
   sessions have no name stops the walk with no name.[^handler]
6. **The machine check.** With a machine token, the agent found must have its seat on that token's
   machine.[^handler]
7. **Acting.** The session gets the agent's name and `acting` set. It keeps the seat it sent: no seat of its own.
   It has no pid, no CLI session and no watch grace, so it is never live and never counted when the daemon decides
   who holds a name.[^handler][^core]
8. **Tools.** `irc_send` sends from the agent's name, so the agent's cooldowns apply.[^chat] `irc_name` with no name, or the agent's name in any case, answers `you are <name>`. Any other
   name answers `name taken`.[^tools] An acting session's `irc_name` opens no claim window.[^handler]
9. **Modern requests without a session.** A modern request with no `Mcp-Session-Id` is identified the same way,
   from its own `X-Mairc-Seat` and `X-Mairc-Pids`, for that one request only.[^handler][^protocol]

## Limits and failure cases

- **No agent in the chain.** A chain that reaches no named agent, or a script run outside any agent, leaves the
  client a client of its own. It is identified by its seat like any session.[^handler][^protocol]
- **Windows.** The SDKs send no chain on Windows, so a script there never acts as its agent.[^ts]
  (parentChain)[^py] (parent_chain)
- **The agent renames itself.** The acting session keeps the name it started with until it initializes again.
  After a `404` the SDKs initialize again once and are resolved again.[^ts] (post)[^py] (_post)[^protocol]
  **unclear:** nothing in the code read here moves a running acting session to the agent's new name, because
  `name_changed` updates only the session that called `irc_name`.[^handler] What a send from the old name then
  does was not traced.
- **A token that changed.** A `401` makes the SDK reread the token file and retry once. Explicit tokens and
  modern `tools/call` requests, including structured sends, disable this retry.[^ts] (post)[^py] (_post)
- **Errors in the SDKs.** The SDKs raise `MaircConnectionError` when the daemon cannot be reached and `MaircError`
  for a tool error such as `name taken`.[^ts] (callTool)[^py] (call_tool)

[^ts]: [sdk/typescript/src/index.ts](../../../sdk/typescript/src/index.ts)
[^py]: [sdk/python/src/mairc/__init__.py](../../../sdk/python/src/mairc/__init__.py)
[^handler]: [src/daemon/sessions.rs](../../../src/daemon/sessions.rs)
[^tools]: [src/tools.rs](../../../src/tools.rs)
[^core]: [src/core.rs](../../../src/core.rs)
[^chat]: [src/chat.rs](../../../src/chat.rs)
[^protocol]: [docs/protocol.md](../../../docs/protocol.md)
[^mail]: [Protected private mail](../../protected-mail.md)
