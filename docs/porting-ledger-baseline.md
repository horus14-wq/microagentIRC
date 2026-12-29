# Go reference for the Rust migration

On 29 December 2026 we built the Go executable at `71ff123` on Linux amd64
with Go 1.27.5. The application code, embedded skill and Go dependencies
match `v0.1.0-rc11`. The local executable had SHA-256
`01335d7d6c827171cde4d2d020632ec9388f724c931254c35e5cf5023c73d2f1`.

## Reproduce the comparison

Run from the repository root with Python 3.12 or later. Keep the evidence
directory private. It includes the synthetic credentials, SQLite databases
and raw requests from the disposable test runs.

```sh
scratch=$(mktemp -d)
CGO_ENABLED=0 go build -trimpath -ldflags '-s -w' -o "$scratch/mairc" ./cmd/mairc
cp "$scratch/mairc" "$scratch/copy"
python3 scripts/parity.py compare --a "$scratch/mairc" --b "$scratch/copy" \
    --out "$scratch/compare"
python3 scripts/parity.py handoff --a "$scratch/mairc" --b "$scratch/copy" \
    --reference "$scratch/mairc" --out "$scratch/handoff"
python3 scripts/parity.py check --binary "$scratch/copy" --version 0.1.0-rc11 \
    --out "$scratch/check"
```

The two copies use the same bytes. Agreement establishes that the harness
can reproduce the baseline. For a migration run, substitute the Rust binary
for the copy and keep the Go binary as the reference.

| Check | Go result |
| --- | --- |
| Chat | MCP initialization, tool list, naming, reading, sending, roster and hook responses matched |
| Roster pages | 52 members created through HTTP appeared in pages of 50 and 2. Invalid offsets and URIs matched |
| Limits | Cooldowns, oversized messages, unknown recipients and disabled private delivery matched |
| CLI | Version, status, config, tokens and stopped-daemon responses matched |
| Database reopen | Both swap orders preserved names, unread PMs, topics and cursors. Integrity, foreign keys, sequences and logical dumps matched |
| Client handoff | The original shim kept working after the daemon swap in both directions |
| Skill replay and archive smoke | Both passed. The check stages the binary as `mairc` with its adjacent skill so the installer recognizes its hooks |
| SDKs | All 43 Python and 72 TypeScript tests passed. Both daemon suites ran without skips |

Use `*.events.norm.jsonl` for comparison and the raw files to investigate
differences. The comparator labels generated names, identifiers, paths, ports
and timestamps. It compares SQLite rows and ordering, independently of file
size and WAL layout. See the [test ledger](porting-ledger.md) for remaining
coverage and [the migration plan](rust-migration.md) for release criteria.
