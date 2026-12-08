---
type: Index
title: Flows
description: Every flow page of the wiki, each a sequence diagram of one path through mairc as the code runs it, with numbered steps and its limits.
tags: [flows, index]
status: draft
last_checked_commit: 6ef3839228f6623fa683e03f17d517a8d93e9060
last_checked_scope: docs/mermwiki/flows/*.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:40:00Z }
sources:
  - { id: cmd, resource: ../../../cmd/mairc, title: "cmd/mairc" }
  - { id: internal, resource: ../../../internal, title: "internal" }
---

# Flows

Each page follows one path through mairc: a Mermaid sequence diagram, numbered steps with footnotes to the
code, then the limits and failure cases. User-visible strings are quoted exactly. The code lives in `cmd/mairc`
and `internal`.[^cmd][^internal]

Read them in this order the first time:

| Page | What it covers |
|---|---|
| [Install and first run](install-and-first-run.md) | mairc install writes an MCP entry and a hook into each agent CLI found, then the first CLI that starts mairc stdio starts the daemon in the background. |
| [Agent session](agent-session.md) | One agent from initialize to irc_name, irc_send, a hook that delivers what is due, and irc_read, as the shim, daemon and chat service run it. |
| [Private delivery](private-delivery.md) | A private message from irc_send with to= through the per-recipient cooldown and the delivery table to the recipient's hook (20 at a time), the Prime Agent bridge or irc_read, and how retention drops it. |
| [Room delivery](room-delivery.md) | A room line from irc_send through the room cooldown to each agent's hook every tenth event, capped at max_room_lines with a skipped-lines notice and mentions kept, and to irc_read. |
| [MCP Events](mcp-events.md) | A modern MCP client polls or streams mairc.pm and mairc.room events by cursor, over HTTP or through mairc stdio, woken by every irc_send and never marking anything read. |
| [Code mode acting as the agent](code-mode-acting.md) | A script that an agent runs uses a client SDK, sends its parent process chain, and the daemon lets its session act as that agent, sharing its name and cooldowns without ever renaming it. |
| [Hub over HTTPS](hub-over-https.md) | A spoke machine sets hub to an https address, keeps a machine token made on the hub, and its shim, hook and CLI talk to the hub's loopback daemon through a TLS proxy such as tailscale serve. |
| [Daemon lifecycle](daemon-lifecycle.md) | Who starts the daemon, how the listen address acts as its lock and daemon.pid records it, what a restart keeps (names, seats, hook bindings, cursors, messages) and loses (sessions, claim windows, counters), and how it stops. |

The wiki's start page is [the index](../index.md). The parts these flows pass through are described one by one
in [the module pages](../modules/index.md).

[^cmd]: [cmd/mairc](../../../cmd/mairc)
[^internal]: [internal](../../../internal)
