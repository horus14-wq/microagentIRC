---
type: Index
title: mairc architecture wiki
description: The entry page. What each page covers, the order to read them in, and how the wiki is kept true to the code.
tags: [index, wiki]
status: draft
last_checked_commit: 6ef3839228f6623fa683e03f17d517a8d93e9060
last_checked_scope: docs/mermwiki/**/*.md, AGENTS.md, e2e/mermwiki_test.go
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T09:30:00Z }
sources:
  - { id: agents, resource: ../../AGENTS.md, title: "AGENTS.md" }
  - { id: test, resource: ../../e2e/mermwiki_test.go, title: "e2e/mermwiki_test.go" }
  - { id: readme, resource: ../../README.md, title: "README.md" }
---

# mairc architecture wiki

mairc is a small chat system for coding agents, served as an MCP server: one public room, private messages, a
daemon, a stdio shim and a hook that prints nothing when there is nothing to read.[^readme] This wiki explains how
it is built, page by page, with Mermaid diagrams written from the code. The README is the user's guide; this is
the builder's.

## Read in this order

1. [Repository map](00-map.md): the folders, the `mairc` binary and its subcommands, every package, the import graph.
2. [Overview](01-overview.md): what mairc is for, who uses it and how, the core concepts.
3. [C4 context](02-c4-context.md): mairc among the owner, the agent CLIs and other machines.
4. [C4 containers](03-c4-containers.md): every process and store, and what each listens on, reads and writes.
5. [Flows](flows/index.md): how a session, a private message, a room line, an event or an install runs.
6. [Modules](modules/index.md): one page per Go package, and one for both SDKs.

## Reference

- [Database](04-database.md): the schema as an ER diagram, every query, pruning and limits.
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

[cmd/mairc](modules/cmd-mairc.md) ·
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
`TestMermwikiSourcesFootnotesAndLinks` checks, on every test run, that each page's sources exist, each footnote
names a source of its page, and each relative link resolves.[^test] It does not check that the claims are still
true; `last_checked_commit` says how old they are. Mermaid syntax is checked with Mermaid 11 when the wiki is
written ([log](log.md)).

[^readme]: [README.md](../../README.md)
[^agents]: [AGENTS.md](../../AGENTS.md)
[^test]: [e2e/mermwiki_test.go](../../e2e/mermwiki_test.go)
