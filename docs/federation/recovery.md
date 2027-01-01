# Hub migration and recovery

Rehearse these steps on disposable profiles with staged binaries before changing an installed hub. Use the deployment and isolation settings in [multiple machines](../multi-machine.md). Keep the prior binaries available and use the [release rollback procedure](../rust-migration.md) to check version compatibility.

## Prerequisites and snapshot

Use this adapter only on a stopped hub with a plaintext SQLite database.
For a home with `mairc.db.cipher` or `mairc.db.switch`, use the
[database recovery procedure](../database-encryption.md). Never remove a
key record or switch marker to make a snapshot command proceed. Convert
a plaintext hub only after you have rehearsed federation migration. A
full profile snapshot taken before conversion still contains plaintext.

A plaintext database can carry [protected PMs](../protected-mail.md).
The snapshot verifier checks the complete installed schema for conversation
ownership, encrypted queues, workflow grants and paired DM/2, including
their triggers, indexes and referenced tables. Federation migration preserves
those objects and leaves absent client features for the daemon to initialize.
It never registers a conversation or approves a peer. Preserve client
credentials separately and stop any co-located key service with an active
socket inside the profile before taking the snapshot. Restoring a hub
does not recover a client's private key.

Run the profile command as the account that owns and runs the daemon. Stop the hub and any process that can write to the profile. Confirm the process has exited and its `daemon.pid` is absent. Keep the daemon stopped until the command finishes. Supply absolute, canonical, disjoint paths. The tool does not look up an installed profile or start a daemon.

The command checks for `daemon.pid` and holds a profile writer lock shared with current daemons. On Linux and macOS, the daemon takes this lock before opening its log or database. On Windows, the command uses `daemon.lock` when it exists. Older binaries and a Windows daemon starting a home without `daemon.lock` require the stopped-daemon check above. Restore and rollback coordinate publication at the new destination and refuse an existing destination.

Use a durable private location for the snapshot. The snapshot copies the full profile with original file permissions and all existing SQLite sidecars, including the WAL, shared-memory file and rollback journal. It validates the copied bytes against its manifest and checks SQLite integrity and foreign keys on a disposable copy. Keep the snapshot private because it contains credentials and chats. Separately preserve any service, Tor, client or operator configuration stored outside the named profile.

```sh
python3 scripts/federation/migrate.py backup --profile "$profile" --snapshot "$snapshot"
python3 scripts/federation/migrate.py verify-snapshot --snapshot "$snapshot"
```

## Offline migration

Use this script and its SQL assets from the staged candidate's source checkout. Use the staged `mairc-net` executable from the same candidate as `maircd`. The migration accepts the known current chat schema and its supported additive tables. If the profile has an older schema the command cannot verify, preserve it and rehearse the ordinary legacy upgrade on a separate copy before taking a fresh snapshot.

```sh
python3 scripts/federation/migrate.py migrate --profile "$profile" --snapshot "$snapshot" \
  --net-executable "$mairc_net" --display "$display"
python3 scripts/federation/migrate.py verify --profile "$profile" --snapshot "$snapshot" \
  --net-executable "$mairc_net"
```

The command uses the networking executable's offline `init` and `peer` operations and verifies the private identity under `federation-net/`. The first migration commits the base federation tables, the hub ID and network identity check together in SQLite. The inbox schema includes both the per-pair and aggregate hub rate limits. Verification also recognizes earlier prepared profiles missing additive tables. Retrying verification leaves those profiles unchanged. An enabled daemon applies missing additions on startup.

The completion marker is published after that commit. Keep the original snapshot and pass `"$profile/federation-net"` to the staged daemon's `--net-profile` flag. A platform without private identity support fails closed during migration.

If interrupted, keep the intent file, existing identity, database and snapshot. Run the same migration command again with the same display name and snapshot. It verifies and reuses a prepared identity and finishes the interrupted transaction or marker write. If the key is missing, invalid or has changed after being prepared, preserve the files and use snapshot recovery. The tool never rotates an existing key.

## Rollback and reconciliation

Prefer the compatible current profile. Start the previously verified binaries only after their version and compatibility checks have passed on a disposable copy. A successful offline compatibility check verifies the recognizable schema, SQLite integrity and any committed identity record.

```sh
python3 scripts/federation/migrate.py rollback --profile "$profile" --snapshot "$snapshot"
```

When a snapshot rollback is needed, choose a new destination for the restored profile. This operation verifies the original files and compares the current logical database and profile with the snapshot, allowing only the migration's own additions. It leaves the current profile and original snapshot available.

```sh
python3 scripts/federation/migrate.py rollback --profile "$profile" --snapshot "$snapshot" \
  --restore-to "$restored_profile"
```

If the command finds later writes, changed bindings, new federation state, or changed configuration or credentials, keep both states and reconcile them before selecting a rollback profile. The checked current home remains the preferred source for those writes. If the current profile is damaged, use `restore --snapshot "$snapshot" --restore-to "$restored_profile"` to materialize a verified recovery copy alongside it. Reconcile writable state on disposable copies and obtain the operator's approval before pointing a service at a recovery copy. Preserve the damaged or newer original and any SQLite sidecars for that reconciliation.

Run `python3 -m unittest scripts.federation.test_migrate` for interruption, SQLite sidecar, identity continuity, invalid backup and rollback checks. The fixtures use synthetic messages and credentials and exercise no services.
