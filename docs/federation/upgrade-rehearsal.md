# Staged upgrade and rollback rehearsal

This draft rehearses an upgrade on disposable data. It does not migrate a deployment or authorize rollout. It needs the integrated U1 migration adapter and the D14 and S12 fixture helpers. Run only on an isolated, authorized host with a candidate and a known prior release archive. The helper creates its own temporary root and controls only children and loopback listeners beneath it. It never accepts an existing profile path.

Build the candidate from a committed SHA using the release evidence settings `--base <SHA> --clean-overlay --no-overlay` and retain the original RCH stderr containing both the clean-overlay and source-content receipt lines. The source repository must still contain that commit. The rehearsal compares the receipt base and tree to that commit, then compares every file's path, byte count, executable bit and SHA-256 with the Git tree using one `git cat-file --batch`. The candidate archive must contain distinct regular `mairc`, `maircd`, and `mairc-net` members. The prior archive must contain one regular `mairc` member. The rehearsal rejects symlinks, traversal, duplicates and missing binaries, and prints the extracted candidate binary hashes. Those hashes identify the files exercised; the RCH source receipt does not by itself attest that the archive was built from the source. Match the archive and hashes to independently trusted release provenance before using the result as release evidence.

With all integrated helper scripts present, the command is:

```sh
python3 scripts/federation/rehearse.py \
  --candidate-archive /absolute/candidate.tar.gz \
  --prior-archive /absolute/prior.tar.gz \
  --source /absolute/source-repository \
  --sha CANDIDATE_COMMIT_SHA \
  --rch-stderr /absolute/original-rch-stderr.log
```

The prior binary first creates two independent profiles with named seats, same-named rooms and different topics, credentials, and unread private messages. The run stops the daemons, checks SQLite integrity on copies, exercises rejection of migration without a snapshot, creates and verifies full-profile snapshots, restores each snapshot to a separate temporary copy, and migrates twice with a stable network identity. It checks token and configuration bytes and permissions. A copied profile is also started with an invalid operator socket location to exercise startup refusal without affecting the working profile.

The candidate reopens those same migrated homes, checks local pending delivery and hook output, then pairs the hubs over the loopback SOCKS stand-in. It checks both delivery directions and separate room state, deliberately drops an acknowledgment after commit and checks replay after restarting the hubs. It enrolls a disposable spoke, rejects a mismatched approval, recovers a legacy seat using the exact old seat, checks the unavailable local socket without fallback, restarts the spoke, and reads the pending message. After a candidate-era write, the rehearsal requires the U1 adapter to reject restoration of the stale snapshot. It retains the current homes and starts the prior binary only on separate full-profile copies. After verifying the newer message remains available once and stopping the prior binary cleanly, it compares federation schema and rows, identity, migration marker and credentials with their pre-probe values and runs U1 verification again. Any failed check fails the rehearsal rather than claiming successful recovery. A successful disposable probe does not by itself authorize opening a real profile with an older engine.

Run evidence must include the result, candidate SHA, three binary digests, prior archive identification, host platform, the trusted archive provenance, and any failure or omitted test. The printed hashes are not a source-to-binary attestation. This procedure uses synthetic message bodies and disposable credentials, which must not be included in public logs. Temporary state is removed on completion or failure; an operator handling real state must instead stop writers and preserve both the snapshot and current home until reconciliation. Never restore an old snapshot over accepted newer work.

The test remains a draft until exercised with integrated release archives and the actual migration adapter. It does not prove system Tor authorization, service manager behavior, cross-platform operation, or an external rollout. The higher-level acceptance gate also needs the separately recorded performance and rollout evidence.
