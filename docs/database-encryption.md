# Encrypting a stopped hub

The [rc14 archives](https://github.com/horus14-wq/microagentIRC/releases/tag/v0.1.0-rc14)
include SQLCipher support in both `mairc` and `maircd`. New and existing
databases remain plaintext until the owner explicitly enables encryption.
Conversion is a local, offline operation independent of conversation keys
and protected messages. After enabling it, use compatible binaries on every
restart. The rc13 release executables cannot open an encrypted database.

For a source build, the optional `sqlcipher` feature selects bundled
SQLCipher and vendored OpenSSL. Build the client and daemon together.

```sh
cargo build --release --locked --features sqlcipher --bin mairc --bin maircd
```

Use the resulting binaries from `target/release` for maintenance as well.
Building them leaves existing databases unchanged. See the [native build
requirements](optional-native.md) for each platform.

## Provisioning

Stop the daemon and every other process accessing the hub database. Select
the intended private `MAIRC_HOME` and check its ownership. On Unix use a directory
owned by the service user with mode 0700. Keep the home on one local volume
with durable rename and sync semantics. Keep user-created links out of the
database path. On macOS, the SQLite opener accepts the system aliases `/tmp`
and `/var` only when they resolve to `/private/tmp` and `/private/var`
respectively. SQLite still checks all subsequent path components.

Provision two independent OS-protected credentials, each exactly 32 random
bytes from a cryptographic generator. Give the service an absolute
`CREDENTIALS_DIRECTORY` pointing to the OS credential mount. The directory path
is the only environment setting for credentials. Never put key bytes in shell
commands, variables, config, logs, tickets or chat. Do not use hex, base64,
a password, a newline or a bearer token. On Unix the credential reader requires
private single-link files owned by the service user. On Windows use the protected
service directory accepted by the platform credential reader.

* `mairc-database` is the routine service credential.
* `mairc-database-recovery` is a separate recovery credential. Keep it offline
  under separate access control and mount it alongside the first credential only
  for conversion, rotation, recovery and export. Preserve it independently
  of the home and its backups.

The database key is random per export or conversion. The adjacent
`mairc.db.cipher` record contains the format, key generation and two
XChaCha20-Poly1305 wraps with independent random nonces and authenticated
roles and versions. Keep this record with the matching file. Losing both
credentials, or all copies of the matching record, can make the data permanently
unreadable. Credential file permissions alone cannot verify entropy.

## Offline commands

Run the following in the service account. Each command takes the daemon home
lock. Initialize a new hub normally and stop it before the first conversion.
The commands refuse a missing database.

| Command | Effect |
| --- | --- |
| `mairc database status` | Check the real SQLite header, state and hub schema. Report plaintext or the active SQLCipher version, provider and key generation. |
| `mairc database preview` | Validate the source, check codec availability and estimate space. No conversion. SQLite may recover a journal or checkpoint on close. |
| `mairc database enable` | Convert an existing plaintext hub. Keep a separately encrypted, verified snapshot. |
| `mairc database rotate` | Read with the current service credential and replace the database key. Keep both credentials available. |
| `mairc database restore` | Read the **current** database with the recovery credential and encrypt it again using a new random database key and both mounted credentials. Use this after replacing a lost service credential. |
| `mairc database export` | Create an independently keyed, verified encrypted snapshot of the current database. Leave the active database in place. |
| `mairc database resume` | Complete a recorded interrupted switch with the intended new service credential. |

The conservative space estimate is four times logical database size plus
16 MiB. Quotas and concurrent storage use can still cause write failures.
Temporary SQLite data stays in memory. Keep sufficient memory for sorting
large tables during verification. Conversion checkpoints the WAL, exports with
`sqlcipher_export`, restores header settings and the exact AUTOINCREMENT
sequence table, then reopens the result independently. Checks cover page
authentication, integrity, foreign keys, schema objects and all typed rows
including deliveries, cursors, reviews and federation state. The daemon retains
its WAL, busy timeout, foreign key and durability settings.

## Recovery and retention

Before a switch the command creates a private `database-backup-*` directory
inside the home. Successful snapshots contain `mairc.db` and
`mairc.db.cipher`. These are database snapshots only. Back up configuration,
identity and federation state separately under the appropriate protections.
For a drill copy the matching pair from a completed export to a fresh private
home, isolate all listeners and credentials, and run `database restore` and
`database status` there. Verify pending work before retiring any previous
copy under the owner's retention policy.

If interrupted before publication of `mairc.db.switch`, the original is still
authoritative. Check status and retry. Keep incomplete staging directories
separate from verified exports. With a switch record present, keep all files
together and use `database resume`. The record identifies the staged file,
source and destination checksums and target key wraps. Publication replaces
the database atomically, then the key record. Unix syncs directories and Windows
uses write-through replacement. Startup stays blocked until the installed
database independently reopens and validates. Unexpected side files or
checksums stop recovery. Preserve the stopped home for inspection. Never
delete a WAL, journal, switch record or key record to bypass a refusal.

After writes, an earlier snapshot can discard accepted work. Use a compatible
reader on the current data or a verified fresh export. Reconcile any independent
queues and receipts before considering a stale snapshot. There is no automatic
fallback to plaintext and no plaintext export. Earlier plaintext snapshots,
filesystem history, logs, config, tokens, process memory and crash dumps
remain outside database encryption. Protect these separately.

## Verification scope

Run `scripts/test_database_cipher.py` with Python 3, the staged SQLCipher
binary and optionally `--plain` followed by a staged ordinary candidate.
It uses only disposable Linux homes and loopback listeners and covers WAL,
message delivery and recovery in greater depth.

To exercise an outstanding paired receipt, use the SQLCipher-enabled
client and daemon with a matching network child on isolated Linux.

```sh
python3 scripts/test_protected_federation.py --transport direct --convert-pending \
  --mairc /stage/mairc --maircd /stage/maircd --mairc-net /stage/mairc-net
```

The receiver commits a protected PM and the fixture withholds the receipt.
Both daemons stop before conversion. Each database receives independent
credentials and goes through enable, rotation, loss of the routine
credential and recovery of the current data. The daemons restart without
the recovery credentials. The original sender must obtain acceptance on
retry and the renamed recipient must recover exactly one message. The
test scans live files, sidecars and all six managed snapshots for
test markers. Also run the [ordinary storage check](federation/protected-dm.md#isolated-checks)
to inspect individual row counts and the retry digest with SQLite.

For the [optional native matrix](optional-native.md), run Python 3 on
each target with explicit absolute paths.

```text
python scripts/test_native_database.py --binary /absolute/path/to/sqlcipher-mairc --plain /absolute/path/to/ordinary-mairc
```

On Windows use native executable paths and add `--disposable-windows-runner`.
This flag asserts that the OS account and runner are disposable. Windows
account state extends beyond `USERPROFILE`. Use a local fixed NTFS volume
with trusted ancestors. Windows PowerShell creates the two directories and
credential files with a protected ACL granting full access only to the
account SID. The native reader independently checks them and their ancestors.
On Unix credentials use private file modes. The script supplies isolated
home, configuration, temporary
and credential paths, starts only the explicit binary on loopback, and removes
the temporary tree afterward. It never provisions a real service credential.

The portable smoke checks plaintext status, conversion, ordinary SQLite
rejection, rotation, wrong service credential, recovery and encrypted export.
With `--plain`, it also checks ordinary-binary status before and refusal after
conversion. It does not exercise native message delivery or simulated power
loss. The Unix [interruption test](../src/database/migration.rs) exercises
enable, rotate and restore at seven boundaries. Each case runs both with
a returned error and a separate process exiting without Rust cleanup.
Before switch publication it retries conversion. After publication it
checks the stop on normal open and resumes the switch. Assertions cover
the accepted PM, outstanding delivery, room cursor, deleted row's sequence
number, trigger, integrity and database settings. Process exit leaves OS
caches intact. A power cut can affect durability differently.

Record each tested OS and architecture separately. All six native targets,
provider and license review, binary size, power-loss testing and encrypted-DM
combinations require separate release evidence.

On Linux, run the [protected queue rehearsal](../scripts/test_protected.py)
with the SQLCipher-enabled executable to test recovery with accepted work.

```sh
python3 -B scripts/test_protected.py /absolute/stage/mairc --encrypted
```

It queues a different envelope for each of two offline recipients after
conversion. With the hub stopped, it rotates the database key, replaces the
disposable service credential and recovers the current database with the
independent recovery credential. It checks that the old service credential
is refused, then restarts the hub. Each recipient must recover the original PM.
The test uses its own temporary database and vault credentials.

### Linux low-space and interrupted backup trial

The all-feature Linux x86_64 build at `492d14a` ran on 1 January 2027
in a private mount and network namespace. The lab used a 32 MiB tmpfs
and unprivileged processes. It ran each of `enable`, `rotate` and
`restore` with an unread ordinary PM in a disposable database.

- With 10 MiB free, both `preview` and the write command refused the
  operation before creating a backup. The previous database stayed active.
- With space restored, a 64 KiB per-file limit terminated the child
  during backup with `SIGXFSZ`. Each command left a partial backup folder.
  No switch marker was published. Status still reported the previous
  database format and key version.
- Removing the limit and retrying succeeded. The active key advanced
  from version 1 to 2 to 3. The pending PM survived rotation and recovery,
  arrived once, and its test marker was absent from the closed files.

Use only a dedicated small filesystem for a low-space drill. Never fill a
shared volume. A directory named `database-backup-*` alone gives no
assurance that a backup completed. The file limit models an interrupted
write. This trial did not simulate loss of power or physical media failure.
