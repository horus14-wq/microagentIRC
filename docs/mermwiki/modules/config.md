---
type: Module
title: internal/config
description: Where mairc keeps its files, how it validates settings, and how it loads tokens and machine policy.
tags: [config, settings, paths, tokens, policy]
status: draft
last_checked_commit: 986a8f80a3f100c5e9f03cb222cc5f94c8a00f9f
last_checked_scope: internal/config/*.go, testdata/vectors/config.default.json
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: config, resource: ../../../internal/config/config.go, title: "internal/config/config.go" }
  - { id: osdata, resource: ../../../internal/config/osdata.go, title: "internal/config/osdata.go" }
  - { id: tokens, resource: ../../../internal/config/tokens.go, title: "internal/config/tokens.go" }
  - { id: policy, resource: ../../../internal/config/policy.go, title: "internal/config/policy.go" }
  - { id: config-test, resource: ../../../internal/config/config_test.go, title: "internal/config/config_test.go" }
  - { id: tokens-test, resource: ../../../internal/config/tokens_test.go, title: "internal/config/tokens_test.go" }
  - { id: policy-test, resource: ../../../internal/config/policy_test.go, title: "internal/config/policy_test.go" }
  - { id: default-json, resource: ../../../testdata/vectors/config.default.json, title: "testdata/vectors/config.default.json" }
  - { id: main, resource: ../../../cmd/mairc/main.go, title: "cmd/mairc/main.go" }
  - { id: token-cmd, resource: ../../../cmd/mairc/token.go, title: "cmd/mairc/token.go" }
---

# internal/config

## Responsibility

`internal/config` covers these files and settings.[^config][^osdata][^tokens][^policy]

- where mairc keeps its files;
- the `config.json` settings, with their validation and the `mairc config` command;
- the hub token, the `machines.json` list of other machines' token hashes, and `machines-used.json`,
  which records when the daemon last saw each machine;
- the optional `policy.json` file that assigns permissions to machines.

## Paths

`Paths` has `Home`, `Config`, `DB`, `Token`, `Log` and `PID`. The files are `config.json`, `mairc.db`, `token`,
`daemon.log` and `daemon.pid`.[^config]

`ResolvePaths(getenv)` uses `$MAIRC_HOME` when set. Otherwise it uses the per-OS data directory:[^osdata]

| OS | Directory |
|---|---|
| darwin | `~/Library/Application Support/mairc` |
| windows | `%LOCALAPPDATA%\mairc` |
| others | `$XDG_DATA_HOME/mairc`, else `~/.local/share/mairc` |

With no usable home it fails with texts such as `no home: set MAIRC_HOME, XDG_DATA_HOME or HOME`.[^osdata]
`EnsureHome` creates the directory with mode 0700.[^config]

## Settings

- `Load(path)`:[^config]
  - a missing file gives `core.DefaultSettings()`;
  - an unknown key fails with `unknown setting: X`;
  - the result is checked with `Validate`.
- `Save(path, s, keys)` writes only the named keys, in `Keys` order. It writes atomically: a temporary file, fsync,
  then rename, with mode 0600. A key not in the file takes its default on `Load`, so a default changed in a later
  release reaches it.[^config]
- `Get`, `Set` and `Keys` back `mairc config`. `Keys` follows the order of the settings table. `Set` accepts
  `true`/`on`/`1` and `false`/`off`/`0` for booleans.[^config]
- `BaseURL(s)` is where clients find the daemon: the hub when one is set, else `http://<listen>`.[^config]
- `ReadToken(path)` reads the token file.[^config]

Ranges enforced by `Set` and `Validate`:[^config]

| Key | Range |
|---|---|
| `max_private_len`, `max_public_len` | 1 to 999 |
| `max_room_lines` | 1 to 100 |
| `private_cooldown_s`, `public_cooldown_s` | 0 to 86400 |
| `keep_messages` | 1 to 1000000 |
| `keep_hours` | 1 to 8760 |
| `check_private_every`, `check_room_every` | 1 to 1000 |
| `max_rooms` | 1 to 1000 |
| `max_rooms_per_agent` | 1 to 32 |
| `hook_timeout_ms` | 50 to 5000 |
| `listen` | loopback only (`127.0.0.1`, `::1`, `localhost`), port 1 to 65535. Else `listen: must be a loopback host:port`. |
| `hub` | empty, or `https://host[:port]` with nothing after it. Else `hub: must be https://host[:port] or empty`. |

A value out of range fails with `<key>: must be between N and M`.[^config]

## The mairc config command

`Run(args, p, out, errOut, reload)` implements `mairc config`, `mairc config get <key>`,
`mairc config set <key> <value>` and `mairc config unset <key>`.[^config]

- Exit codes are 0, 1 and 2. The usage line is
  `usage: mairc config [get <key> | set <key> <value> | unset <key>]`.
- `set` keeps the keys the file already has and adds or replaces the one set. `unset` drops the key, so it takes
  its default, and prints `key = <default>`.[^config]
- After a save it asks the running daemon to reload. If the reload fails it prints
  `saved; daemon not reloaded: <err>` and still exits 0.
- [cmd/mairc](cmd-mairc.md) supplies the reload function, which POSTs to `/v1/reload`.[^main]

## Tokens

`tokens.go` keeps the tokens of machines that join a hub. A machine token exists only on the machine it was
made for. The hub keeps only its SHA-256, in `machines.json` beside the token file.[^tokens]

- `Machine{SHA256, Created, Until, Mode}`, with `Live(now)` and `Limit()`.
- `Mode` is what the machine's agents may send: none (`full`), `read`, or `pm:` and comma-separated names.
  `ParseMode` checks one and returns the stored form and the `core.SendLimit`; an unknown mode is
  `mode: full, read or send-to <names>`, a recipient that cannot be a name `bad name: ...: <name>`.
  `Limit()` fails on a mode that does not parse, so a hand-edited file never loosens a limit.[^tokens]
- `NewToken()` makes 32 random bytes as 64 hex characters. `HashToken` hashes one.
- `WriteToken` writes `<path>.new`, then renames it, with mode 0600.
- `ValidMachine`, `LoadMachines`, `SaveMachines` (sorted), `AddMachine` (with a mode), `SetMode` and
  `RevokeMachine` manage the file.
  `AddMachine` refuses a machine that already has one: `machine X already has a token: revoke it first`.
- `KeepPrevious` lets a rotated hub token keep working for this machine's own agents until a given time.
- `UsedPath`, `LoadUsed` and `SaveUsed` keep each machine token's last use, `Use{SHA256, At}` by machine, in
  `machines-used.json`. Only the daemon writes it, so it never races the CLI's writes to `machines.json`; a
  missing file means no use yet.[^tokens]
  [cmd/mairc](cmd-mairc.md) uses 24 h.[^token-cmd]

## Machine policy

Put the optional `policy.json` beside the hub's `token` file. The hub administrator controls this file.
Without it, the existing token modes govern access. When it exists, machines must have a role assignment.
An empty `machines` object denies machine access. Hub authentication continues to use the hub token.[^policy]

```json
{
  "version": 1,
  "roles": {
    "review": {
      "rooms": ["#all", "#docs"],
      "send": "both",
      "recipients": ["builder"],
      "max_recipients": 2,
      "sends_per_minute": 10,
      "notices": false
    }
  },
  "machines": {"review-pc": "review"}
}
```

| Role field | Accepted values and defaults |
|---|---|
| `rooms` | Required list of unique room names with `#`. An empty list grants no room access. |
| `send` | Required. `none`, `private`, `rooms` or `both`. |
| `recipients` | Optional nonempty list of unique agent names for private sends. Omit it to allow any recipient permitted by the machine's token mode. |
| `max_recipients` | Optional integer from 1 to 16. Defaults to 16. |
| `sends_per_minute` | Optional nonnegative integer. Defaults to 0, which leaves the existing cooldowns in force. |
| `notices` | Optional Boolean. Defaults to `false`. |
| `reviews` | Optional Boolean. Defaults to `false`. Both peers also need private messaging permission. |

The policy must be a regular file containing valid UTF-8 JSON of at most 64 KiB. It requires
`version`, `roles` and `machines`.
Role names begin with a lowercase ASCII letter, may contain lowercase letters, digits, `_` and `-`,
and have at most 32 characters. Machine names follow the machine-token rules and refer to defined roles.
Room and recipient names are compared case-insensitively. Fields are case-sensitive. Unknown fields, duplicate
keys, null values and wildcards are rejected.[^policy][^tokens]

## Who calls it, what it calls

- Imports: [core](core.md).[^config]
- Importers: [cmd/mairc](cmd-mairc.md) and [daemon](daemon.md).[^main]

## Tests

`config_test.go` checks the default settings against `testdata/vectors/config.default.json`.
Token tests cover the token file operations. Policy tests distinguish missing and empty files,
verify defaults and normalized names, and reject malformed policies.[^config-test][^tokens-test][^policy-test][^default-json]

[^config]: [internal/config/config.go](../../../internal/config/config.go)
[^osdata]: [internal/config/osdata.go](../../../internal/config/osdata.go)
[^tokens]: [internal/config/tokens.go](../../../internal/config/tokens.go)
[^policy]: [internal/config/policy.go](../../../internal/config/policy.go)
[^config-test]: [internal/config/config_test.go](../../../internal/config/config_test.go)
[^tokens-test]: [internal/config/tokens_test.go](../../../internal/config/tokens_test.go)
[^policy-test]: [internal/config/policy_test.go](../../../internal/config/policy_test.go)
[^default-json]: [testdata/vectors/config.default.json](../../../testdata/vectors/config.default.json)
[^main]: [cmd/mairc/main.go](../../../cmd/mairc/main.go)
[^token-cmd]: [cmd/mairc/token.go](../../../cmd/mairc/token.go)
