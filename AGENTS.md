# AGENTS.md — microagentIRC

Rules for agents working in this repository. Short on purpose.

## What this is

`mairc`: a tiny chat system for coding agents, served as an MCP server. One public room, private messages, a
daemon, a stdio shim and a hook that prints nothing when there is nothing to read. Design: `plan.md`.
Work items: beads in `.beads/` (prefix `mairc`). **Each bead is self-contained: you do not need plan.md to do one.**

## Hard rules

1. **No scope creep.** Build what the bead says. `plan.md` §1 lists what is out of scope; do not add it.
2. **The contract lives in `src/core.rs`, [the protocol](docs/protocol.md) and `testdata/vectors/`.**
   Change it only when the bead requires that change. Update `plan.md`, the protocol and affected
   vectors together and describe the contract change in the commit message.
3. **Rust.** Use reviewed dependencies in `Cargo.toml` and commit `Cargo.lock`. Keep bundled SQLite
   compatible with existing installations. Review changes to the direct dependency list in
   `scripts/check-dependencies.py`, licenses and platform imports. Keep OS calls isolated and
   avoid generated protocols, global mutable state and startup side effects.
4. **User-visible strings are exact.** Tool names, descriptions, result lines and error texts are given verbatim
   in the beads. Tests assert them byte for byte.
5. **Stay in your package.** A bead names the files it owns. Touch other packages only where the bead says.
6. Never delete another agent's work, never force-push, never rewrite history. Branch `main` only.
7. **Comments.** Add module docs and document public items. Use Rust `//!` and `///`, TSDoc on each export
   and public member including constructors, and Python docstrings on public names. Write a short one-line
   summary, then explain preconditions, side effects, ownership, concurrency, units, limits and failure modes
   as needed. Keep a `@packageDocumentation` block on the TypeScript entry file. Use Ruff D1 for Python.
   Explain decisions in body comments. Keep references current and use `TODO(mairc-xxx):` only for open beads.
   Use plain English and keep unrelated private projects out of comments.
8. **The wiki.** A bead that changes the subject of a page in `docs/mermwiki/` updates that page and its
   `last_checked_commit`. Run `python3 scripts/check_wiki.py` to check sources, footnotes and links.

## Toolchain

Use Rust edition 2024, Rust 1.100 or newer, a C compiler for bundled SQLite and the checked-in lockfile.
On the shared VPS use
`scripts/rch-mairc` for compilation and tests. Only `scripts/clippy-mairc` uses local Clippy slots.
Never point a candidate at the live hub. Run installer checks through `scripts/verify-release.py`
or `scripts/parity.py check` with disposable HOME, USERPROFILE, application data and daemon paths.
`MAIRC_HOME` alone leaves real client settings and backup paths in scope.

## Before every push

```sh
cargo fmt --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo test --locked --lib daemon::http::tests::private_delivery_and_hook_binding_survive_restart -- --exact
python3 scripts/check-dependencies.py
python3 scripts/check_wiki.py
python3 scripts/parity.py ledger --verify
python3 -m unittest scripts.test_notify_checks
```

Use the VPS wrappers above on the shared host. Run one remote Cargo command at a time. For release
evidence use a clean Git SHA with `--base HEAD --clean-overlay --no-overlay --` before the Cargo arguments.
Run process and SDK checks on a staged release binary. Keep mixed-binary checks in disposable homes.
Use table-driven tests, fake clocks, barriers and temporary databases. Never sleep to synchronize tests.
See [the migration record](docs/rust-migration.md) for the last Go baseline and rollback procedure.

## Beads

```sh
br ready                      # what can be started now
br show <id>                  # the full bead
br update <id> --claim --actor "<model> (<your name>)"
br close <id> --reason "<commit> + the test names that prove it"
```

Run `br` from the repository root. Commit `.beads/issues.jsonl` with your work. One bead per commit where you
can; name the bead id in the commit message. Pull with rebase before you push; push when the bead is done.
