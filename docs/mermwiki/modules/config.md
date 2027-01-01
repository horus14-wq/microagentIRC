---
type: Module
title: Configuration
description: Where mairc keeps its files, how it validates settings, and how it loads tokens and machine policy.
tags: [config, settings, paths, tokens, policy]
status: draft
last_checked_commit: 87cbda81767f360caa22f01344edae0fe4088bc6
last_checked_scope: src/config.rs, src/config, src/cli, testdata/vectors/config.default.json, docs/conversations.md, docs/protected-mail.md, docs/database-encryption.md
generated: { by: claude-code/claude-opus-5-5, at: 2026-12-08T07:45:00Z }
sources:
  - { id: dbenc, resource: ../../database-encryption.md, title: "Database recovery" }
  - { id: mail, resource: ../../protected-mail.md, title: "Protected private mail" }
  - { id: conv, resource: ../../conversations.md, title: "Managed conversations" }
  - { id: fed-controls, resource: ../../federation/controls.md, title: "Federation limits" }
  - { id: config, resource: ../../../src/config.rs, title: "src/config.rs" }
  - { id: osdata, resource: ../../../src/config.rs, title: "src/config.rs" }
  - { id: tokens, resource: ../../../src/config/tokens.rs, title: "src/config/tokens.rs" }
  - { id: policy, resource: ../../../src/config/policy.rs, title: "src/config/policy.rs" }
  - { id: config-test, resource: ../../../src/config.rs, title: "src/config.rs" }
  - { id: tokens-test, resource: ../../../src/config/tokens.rs, title: "src/config/tokens.rs" }
  - { id: policy-test, resource: ../../../src/config/policy.rs, title: "src/config/policy.rs" }
  - { id: default-json, resource: ../../../testdata/vectors/config.default.json, title: "testdata/vectors/config.default.json" }
  - { id: main, resource: ../../../src/cli.rs, title: "src/cli.rs" }
  - { id: token-cmd, resource: ../../../src/cli/token.rs, title: "src/cli/token.rs" }
---

# Configuration

## Client and database credentials

Keep managed selection local to one dedicated client. `MAIRC_MANAGED_CLI` and
`MAIRC_CONVERSATION_ID` select an explicit profile. Installed family tags take
precedence. Use `mairc install --managed --private=required` for installed
clients. For a manual profile, set `MAIRC_PRIVATE=required` consistently on
the shim and hooks.[^conv][^mail]

The vault defaults to `keys/` under the mairc home. An absolute `MAIRC_KEY_HOME`
can separate client profiles. Linux uses a service credential. macOS and Windows
default to Keychain and user DPAPI respectively. An explicit `CREDENTIALS_DIRECTORY`
selects service credentials on all three platforms. Configure paths only and
keep key bytes out of the environment.[^mail]

[Database provisioning](../../database-encryption.md#provisioning) requires its own
service and recovery credentials. Keep vault recovery material separate.[^dbenc][^mail]

## Federation limits

The local operator can reduce hub limits through the existing get, set and unset commands. Spoke homes may shorten the buffer lease. On a Windows spoke, configuration reads and replacements use the protected store and a 64 KiB limit.[^config] Unknown settings and invalid cross-field combinations fail before a write.[^fed-controls]


## Responsibility

The configuration modules cover these files and settings.[^config][^osdata][^tokens][^policy]

- where mairc keeps its files;
- the `config.json` settings, with their validation and the `mairc config` command;
- the hub token, the `machines.json` list of other machines' token hashes, and `machines-used.json`,
  which records when the daemon last saw each machine;
- the optional `policy.json` file that assigns permissions to machines.

## Paths

`Paths` holds the home, configuration, database, token, log and PID paths. The files are `config.json`, `mairc.db`, `token`,
`daemon.log` and `daemon.pid`.[^config]

`resolve_paths()` uses `$MAIRC_HOME` when set. Otherwise it uses the per-OS data directory:[^osdata]

| OS | Directory |
|---|---|
| darwin | `~/Library/Application Support/mairc` |
| windows | `%LOCALAPPDATA%\mairc` |
| others | `$XDG_DATA_HOME/mairc`, else `~/.local/share/mairc` |

With no usable home it fails with texts such as `no home: set MAIRC_HOME, XDG_DATA_HOME or HOME`.[^osdata]
`ensure_home` creates the directory with mode 0700.[^config]

## Settings

- `load(path)`:[^config]
  - a missing file gives `Settings::default()`;
  - an unknown key fails with `unknown setting: X`;
  - the result is checked with `validate`.
- `save(path, s, keys)` writes only the named keys, in `keys` order. It writes atomically: a temporary file, fsync,
  then rename, with mode 0600. A key not in the file takes its default on `load`, so a default changed in a later
  release reaches it.[^config]
- `get`, `set` and `keys` back `mairc config`. `keys` follows the order of the settings table. `set` accepts
  `true`/`on`/`1` and `false`/`off`/`0` for booleans.[^config]
- `base_url(s)` is where clients find the daemon: the hub when one is set, else `http://<listen>`.[^config]
- `read_token(path)` reads the token file.[^config]

Ranges enforced by `set` and `validate`:[^config]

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

The async `run` function implements `mairc config`, `mairc config get <key>`,
`mairc config set <key> <value>` and `mairc config unset <key>`.[^config]

- Exit codes are 0, 1 and 2. The usage line is
  `usage: mairc config [get <key> | set <key> <value> | unset <key>]`.
- `set` keeps the keys the file already has and adds or replaces the one set. `unset` drops the key, so it takes
  its default, and prints `key = <default>`.[^config]
- After a save it asks the running daemon to reload. If the reload fails it prints
  `saved; daemon not reloaded: <err>` and still exits 0.
- [Command line](cmd-mairc.md) supplies the reload function, which POSTs to `/v1/reload`.[^main]

## Tokens

The token module manages machine tokens. The hub stores each machine token's SHA-256 in `machines.json`. A token is created as 32 random bytes encoded as 64 hexadecimal characters. The stored mode controls whether a machine can send to rooms or selected private recipients.[^tokens]

Token operations add, revoke and change machine modes. Rotation can retain a previous hub token temporarily for local agents. `machines-used.json` records the last use of each machine token.[^tokens][^token-cmd]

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

The [CLI](cmd-mairc.md), [daemon](daemon.md), shim and hook use configuration paths and settings.[^main][^config]

## Tests

Tests in `src/config.rs` check the default settings against `testdata/vectors/config.default.json`.
Token tests cover the token file operations. Policy tests distinguish missing and empty files,
verify defaults and normalized names, and reject malformed policies.[^config-test][^tokens-test][^policy-test][^default-json]

[^config]: [src/config.rs](../../../src/config.rs)
[^osdata]: [src/config.rs](../../../src/config.rs)
[^tokens]: [src/config/tokens.rs](../../../src/config/tokens.rs)
[^policy]: [src/config/policy.rs](../../../src/config/policy.rs)
[^config-test]: [src/config.rs](../../../src/config.rs)
[^tokens-test]: [src/config/tokens.rs](../../../src/config/tokens.rs)
[^policy-test]: [src/config/policy.rs](../../../src/config/policy.rs)
[^default-json]: [testdata/vectors/config.default.json](../../../testdata/vectors/config.default.json)
[^main]: [src/cli.rs](../../../src/cli.rs)
[^token-cmd]: [src/cli/token.rs](../../../src/cli/token.rs)
[^fed-controls]: [Federation limits](../../federation/controls.md)
[^conv]: [Managed conversations](../../conversations.md)
[^mail]: [Protected private mail](../../protected-mail.md)
[^dbenc]: [Database recovery](../../database-encryption.md)
