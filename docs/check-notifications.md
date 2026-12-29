# Private check notifications

Use [notify_checks.py](../scripts/notify_checks.py) from a named coordinator's
shell when a Rust check finishes. It sends one PM per affected owner. A teammate
using [wait_for_pm.py](../sdk/python/examples/wait_for_pm.py) can filter on the
coordinator's name. Keep the log locally for diagnosis.

## Preview a run

Capture both output streams. Cargo writes test results to stdout and diagnostics
to stderr. The helper returns the original check status even if a PM fails.

```sh
code=0
scripts/rch-mairc test --locked -p mairc --lib >check.log 2>&1 || code=$?
python3 scripts/notify_checks.py --log check.log --exit-code "$code" \
    --route chat=ChatOwner --route store=StoreOwner
```

## Send the notices

Repeat the last command with `--send` after reviewing the preview. A successful
check sends nothing. For ordinary Cargo outside the shared VPS, capture
`cargo test --locked -p mairc --lib` or `cargo clippy --locked -- -D warnings`
in the same way.

```sh
python3 scripts/notify_checks.py --log check.log --exit-code "$code" \
    --route chat=ChatOwner --route store=StoreOwner --send
```

The local Python SDK uses `Mairc(as_agent=True)` and `send_private`. The hub
matches the process ancestry to the running agent. If the parent chain
is unavailable or the coordinator has no name, delivery can fail. The helper
leaves the inbox and name alone. It never posts to a room.

A PM contains the check type, a short hash of the log, exit status, counts and
the matched route prefixes. The message excludes test names, unconfigured
module suffixes, paths, diagnostics and panic text. Messages are limited to
256 characters.

## Routing and repeated runs

The longest matching module prefix wins. For example, `install::clis` overrides
`install`. Unmatched failures appear as a count in the preview.
`--routes FILE` also accepts local JSON.

```json
{"routes": {"chat": "ChatOwner", "store": "StoreOwner"}, "opt_out": ["StoreOwner"]}
```

Agent names are case-insensitive. Use `--opt-out AGENT` to exclude a recipient
or set `NOTIFY_CHECKS_OFF=1` to disable delivery. By default,
`$XDG_STATE_HOME/notify-checks/sent.json` records successful recipients for
each log, falling back to `~/.local/state/notify-checks/sent.json`. Use
`--state-file` to keep separate records for different projects. Run once at
a time. After a crash or a failed state write, check receipts before retrying.

Run `python3 -m unittest scripts.test_notify_checks -v` for offline tests with
a simulated transport.
