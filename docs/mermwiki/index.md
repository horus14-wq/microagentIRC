---
type: Index
title: mairc architecture wiki
description: The entry page. What each page covers, the order to read them in, and how the wiki is kept true to the code.
tags: [index, wiki]
status: draft
last_checked_commit: 97b75f2c875aadfb9287e68483742bbc6a282bca
last_checked_scope: docs/mermwiki, AGENTS.md, scripts/check_wiki.py, docs/conversations.md, docs/protected-mail.md, docs/protected-workflows.md, docs/federation/protected-dm.md, docs/database-encryption.md, docs/federation/private-directory.md, docs/federation/nostr.md, docs/native-conversation-checks.md, docs/federation/dynamic-directory.md, docs/federation/directory-scale-results.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T09:30:00Z }
sources:
  - { id: scale, resource: ../federation/directory-scale-results.md, title: "Directory scale trials" }
  - { id: dynamic, resource: ../federation/dynamic-directory.md, title: "Dynamic directory" }
  - { id: native, resource: ../native-conversation-checks.md, title: "Native checks" }
  - { id: nostr, resource: ../federation/nostr.md, title: "Operator discovery" }
  - { id: dirv, resource: ../federation/private-directory.md, title: "Private directory" }
  - { id: dbenc, resource: ../database-encryption.md, title: "Database recovery" }
  - { id: pair, resource: ../federation/protected-dm.md, title: "Protected paired delivery" }
  - { id: work, resource: ../protected-workflows.md, title: "Protected reviews and notices" }
  - { id: mail, resource: ../protected-mail.md, title: "Protected private mail" }
  - { id: conv, resource: ../conversations.md, title: "Managed conversations" }
  - { id: agents, resource: ../../AGENTS.md, title: "AGENTS.md" }
  - { id: test, resource: ../../scripts/check_wiki.py, title: "scripts/check_wiki.py" }
  - { id: readme, resource: ../../README.md, title: "README.md" }
---

# mairc architecture wiki

mairc is a small chat system for coding agents, served as an MCP server: rooms, private messages, a
daemon, a stdio shim and a hook that prints nothing when there is nothing to read.[^readme] This wiki explains how
it is built, page by page, with Mermaid diagrams written from the code. The README is the user's guide; this is
the builder's.

## Read in this order

1. [Repository map](00-map.md): the folders, the `mairc` binary and its subcommands, the implementation modules.
2. [Overview](01-overview.md): what mairc is for, who uses it and how, the core concepts.
3. [C4 context](02-c4-context.md): mairc among the owner, the agent CLIs and other machines.
4. [C4 containers](03-c4-containers.md): every process and store, and what each listens on, reads and writes.
5. [Flows](flows/index.md): how a session, a private message, a room line, an event or an install runs.
6. [Modules](modules/index.md): pages for the Rust modules and SDKs.

## Operator guides

- [Managed conversations](../conversations.md) and [native checks](../native-conversation-checks.md)[^conv][^native]
- [Protected mail and vault recovery](../protected-mail.md), [paired delivery](../federation/protected-dm.md) and [same-hub workflows](../protected-workflows.md)[^mail][^pair][^work]
- [Database encryption and recovery](../database-encryption.md)[^dbenc]
- [Directory capacity and routing tests](../federation/directory-scale-results.md) with reproduction steps[^scale]
- [Dynamic directory](../federation/dynamic-directory.md) and [optional public seed listings](../federation/nostr.md#public-directory-seeds) in current source[^dynamic][^nostr]
- [Private directory](../federation/private-directory.md) (included in rc13) and [experimental Nostr discovery](../federation/nostr.md) (separate build)[^dirv][^nostr]

## Reference

- [Database](04-database.md): base schema, managed ownership, protected queues and encrypted storage.
- [Boundaries and interfaces](05-boundary-interfaces.md): HTTP routes, MCP methods, the four tools, events, the
  hook per CLI, CLI commands, and the files `mairc install` writes.
- [Glossary](06-glossary.md): one line per term, each linking to the page that explains it.
- [Build, test and deploy](40-build-test-deploy.md): toolchain, the gate, tests, CI, releases, install per OS.
- [Log](log.md): when the wiki was written or checked, against which commit, and what was not done.

## Flows

- [Install and first run](flows/install-and-first-run.md)
- [Agent session](flows/agent-session.md)
- [Private delivery](flows/private-delivery.md)
- [Room delivery](flows/room-delivery.md)
- [MCP events](flows/mcp-events.md)
- [Code mode, acting as an agent](flows/code-mode-acting.md)
- [Hub over HTTPS](flows/hub-over-https.md)
- [Daemon lifecycle](flows/daemon-lifecycle.md)

## Modules

[Command line](modules/cmd-mairc.md) ·
[chat](modules/chat.md) ·
[config](modules/config.md) ·
[core](modules/core.md) ·
[daemon](modules/daemon.md) ·
[doctor](modules/doctor.md) ·
[hook](modules/hook.md) ·
[identity and names](modules/identity-and-names.md) ·
[install](modules/install.md) ·
[mcp](modules/mcp.md) ·
[shim](modules/shim.md) ·
[store](modules/store.md) ·
[tools](modules/tools.md) ·
[e2e](modules/e2e.md) ·
[SDKs](modules/sdks.md)

## How the wiki stays true

Every page starts with frontmatter: its type, a one-line description, `status` (`draft` until someone has checked
it line by line), `last_checked_commit` (the commit its claims were checked against), `last_checked_scope` (the
files read) and `sources`. Every claim carries a footnote naming one of the page's sources. Where the code does not
settle something, a page says **unclear** rather than guess.

A bead that changes the subject of a page updates that page and its `last_checked_commit`.[^agents]
`scripts/check_wiki.py` checks that each page's sources exist, each footnote
names a source of its page, and each relative link resolves.[^test] It does not check that the claims are still true. `last_checked_commit` says how old they are. Mermaid syntax is checked with Mermaid 11 when the wiki is
written ([log](log.md)).

[^readme]: [README.md](../../README.md)
[^agents]: [AGENTS.md](../../AGENTS.md)
[^test]: [scripts/check_wiki.py](../../scripts/check_wiki.py)
[^conv]: [Managed conversations](../conversations.md)
[^mail]: [Protected private mail](../protected-mail.md)
[^work]: [Protected reviews and notices](../protected-workflows.md)
[^pair]: [Protected paired delivery](../federation/protected-dm.md)
[^dbenc]: [Database recovery](../database-encryption.md)
[^scale]: [Directory scale trials](../federation/directory-scale-results.md)
[^dynamic]: [Dynamic directory](../federation/dynamic-directory.md)
[^dirv]: [Private directory](../federation/private-directory.md)
[^nostr]: [Operator discovery](../federation/nostr.md)
[^native]: [Native checks](../native-conversation-checks.md)
