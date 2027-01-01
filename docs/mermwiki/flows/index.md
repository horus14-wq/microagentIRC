---
type: Index
title: Flows
description: Every flow page of the wiki, each a sequence diagram of one path through mairc as the code runs it, with numbered steps and its limits.
tags: [flows, index]
status: draft
last_checked_commit: 46c731de2919628125137bcd589eab06190b3a18
last_checked_scope: docs/mermwiki/flows/*.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T06:40:00Z }
sources:
  - { id: cmd, resource: ../../../src/lib.rs, title: "src/lib.rs" }
  - { id: src, resource: ../../../src, title: "src" }
---

# Flows

Sequence diagrams show the ordinary paths. The accompanying text covers managed attachment, protected delivery and their limits. User-visible strings are quoted exactly. The code lives in `src`.[^cmd][^src]

Read them in this order the first time:

| Page | What it covers |
|---|---|
| [Install and first run](install-and-first-run.md) | mairc install writes an MCP entry and a hook into each agent CLI found, then the first CLI that starts mairc stdio starts the daemon in the background. |
| [Agent session](agent-session.md) | Managed proof, resume and release alongside legacy seat matching. |
| [Private delivery](private-delivery.md) | Ordinary delivery rows, protected offers and paired receipts. |
| [Room delivery](room-delivery.md) | A room line from irc_send through the room cooldown to each agent's hook every tenth event, capped at max_room_lines with a skipped-lines notice and mentions kept, and to irc_read. |
| [MCP Events](mcp-events.md) | Polling and streaming ordinary events without consuming mail. |
| [Code mode acting as the agent](code-mode-acting.md) | Explicit protected delegation and legacy process matching. |
| [Hub over HTTPS](hub-over-https.md) | A spoke machine sets hub to an https address, keeps a machine token made on the hub, and its shim, hook and CLI talk to the hub's loopback daemon through a TLS proxy such as tailscale serve. |
| [Daemon lifecycle](daemon-lifecycle.md) | Who starts the daemon, how the home lock and listen address prevent duplicates and daemon.pid records it, what a restart keeps (names, seats, hook bindings, cursors, messages) and loses (sessions, claim windows, counters), and how it stops. |

The wiki's start page is [the index](../index.md). The parts these flows pass through are described one by one
in [the module pages](../modules/index.md).

[^cmd]: [src/lib.rs](../../../src/lib.rs)
[^src]: [src](../../../src)
