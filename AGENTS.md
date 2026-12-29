# AGENTS.md — microagentIRC

Rules for agents working in this repository. Short on purpose.

## What this is

`mairc`: a tiny chat system for coding agents, served as an MCP server. One public room, private messages, a
daemon, a stdio shim and a hook that prints nothing when there is nothing to read. Design: `plan.md`.
Work items: beads in `.beads/` (prefix `mairc`). **Each bead is self-contained: you do not need plan.md to do one.**

## Hard rules

1. **No scope creep.** Build what the bead says. `plan.md` §1 lists what is out of scope; do not add it.
2. **`internal/core/core.go` is the contract.** Build against its types and interfaces and against fakes, not
   against another package's concrete types. Change it only if your bead says so, together with `plan.md`, and
   say so in the commit message.
3. **Rust migration** ([plan](docs/rust-migration.md)). Keep the Go reference working until the
   cutover gates pass. Go uses only `modernc.org/sqlite` outside the standard library. Rust uses
   reviewed, locked dependencies in Cargo.toml. Keep wire formats and public text identical.
   Use module docs, document public Rust items and keep platform-specific calls isolated.
   No generated protocol, global mutable state or startup side effects.
4. **User-visible strings are exact.** Tool names, descriptions, result lines and error texts are given verbatim
   in the beads. Tests assert them byte for byte.
5. **Stay in your package.** A bead names the files it owns. Touch other packages only where the bead says.
6. Never delete another agent's work, never force-push, never rewrite history. Branch `main` only.
7. **Comments.** Every package or module has a doc comment (Go `// Package x` or `// Command mairc`; TypeScript a
   `/** ... @packageDocumentation */` block atop the entry file; Python a module docstring). Every exported or
   public item has one too: Go starting with its name, TSDoc on each export and public member (constructors
   included), Python docstrings on names without a leading `_`. The first sentence is a one-line summary of about
   fifteen words. Then say what the signature cannot: preconditions, side effects, ownership, concurrency, units,
   limits and how it fails (Go: the sentinel errors; TypeScript: "Throws `MaircError` when ..."; Python: a
   `Raises:` section). Never restate the name or type. Comments in bodies explain why, not what: no history,
   design journals or rule tables. Cite a bead id or `plan.md §n` only while it still points at what the comment
   says; `TODO` only as `TODO(mairc-xxx):` naming an open bead. Plain English; never name other private projects.
   Checked by golangci-lint (revive `exported`, `package-comments`) and ruff (`D1`); TypeScript is checked by hand.
8. **The wiki.** A bead that changes the subject of a page in `docs/mermwiki/` updates that page and its
   `last_checked_commit` (`TestMermwikiSourcesFootnotesAndLinks` checks its sources, footnotes and links).

## Toolchain

Use Go 1.27.5 or newer. With `GOTOOLCHAIN=auto`, `go.mod` selects the minimum version.
Build with `CGO_ENABLED=0`.
Use Rust edition 2024 with the checked-in lockfile. On the shared VPS use
`scripts/rch-mairc` for compilation and tests. Only `scripts/clippy-mairc` uses local Clippy slots.
Never point a candidate at the live hub. Run installer checks through `scripts/verify-release.py`
or `scripts/parity.py check` with disposable HOME, USERPROFILE, application data and daemon paths.
`MAIRC_HOME` alone leaves real client settings and backup paths in scope.

## Before every push

```sh
gofumpt -l . && go vet ./... && golangci-lint run && go test -race -count=1 ./...
```

All four clean. Rust changes also require rustfmt, workspace Clippy on all targets with
warnings denied, library tests and a focused regression check. Run mixed-binary checks
in disposable homes. Tests are table-driven, use a fake clock and a temporary database, and never sleep.

## Beads

```sh
br ready                      # what can be started now
br show <id>                  # the full bead
br update <id> --claim --actor "<model> (<your name>)"
br close <id> --reason "<commit> + the test names that prove it"
```

Run `br` from the repository root. Commit `.beads/issues.jsonl` with your work. One bead per commit where you
can; name the bead id in the commit message. Pull with rebase before you push; push when the bead is done.
