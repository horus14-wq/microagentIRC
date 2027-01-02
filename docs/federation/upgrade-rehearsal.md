# Staged upgrade and rollback rehearsal

To upgrade an existing installation, follow the [hub upgrade instructions](../../README.md#upgrade-an-existing-hub).
This rehearsal is for release maintainers who want to test an upgrade and
rollback with disposable data. It requires a build record from Remote
Compilation Helper (RCH). Ordinary installation and upgrades do not need RCH.

Run the rehearsal on an isolated host you control with a candidate and a
known prior release archive. The helper creates a temporary root, starts
its own processes and uses loopback listeners. It never accepts an existing
profile path or authorizes a rollout.

Keep that root private and stop all writers before inspecting a profile.
The helper requires the extracted executables, profiles and restore
destinations to stay below this root. It rejects redirected paths before
starting the migration adapter or copying a profile. SQLite inspection
rejects symbolic links and files with more than one hard link, including
WAL, shared memory and journal files. On refusal, investigate the inputs
and repeat in a new temporary directory.

Build the candidate from a committed revision with the RCH options
`--base <SHA> --clean-overlay --no-overlay --source-content-receipt`.
Keep the original RCH stderr log containing both the clean-overlay and
source-content receipts. The source repository must still contain that
commit. The rehearsal compares the receipt base and tree to that commit,
then checks each file’s path, byte count, executable bit and SHA-256 against
the Git tree using `git cat-file --batch`.

The candidate archive must contain distinct regular `mairc`, `maircd` and
`mairc-net` files. The prior archive must contain one regular `mairc` file.
The rehearsal rejects symlinks, traversal, duplicate members and missing
binaries. The RCH receipt identifies the source files the build received.
Verify the archive and binary hashes separately against trusted release records.

Obtain the prior archive's SHA-256 from an independently verified release manifest or approved artifact record. Pass that expected digest even if the prior executable reports the expected version. The helper verifies a private copy of the compressed archive before extraction and reports the archive and executable digests in `prior`. The same procedure supports future releases with their own verified digests.

Run the rehearsal from the repository root.

```sh
python3 scripts/federation/rehearse.py \
  --candidate-archive /absolute/candidate.tar.gz \
  --prior-archive /absolute/prior.tar.gz \
  --prior-archive-sha256 VERIFIED_PRIOR_ARCHIVE_SHA256 \
  --source /absolute/source-repository \
  --sha CANDIDATE_COMMIT_SHA \
  --rch-stderr /absolute/original-rch-stderr.log
```

The prior binary first creates two independent profiles with named seats, same-named rooms and different topics, credentials, and unread private messages. The run stops the daemons, checks SQLite integrity on copies, exercises rejection of migration without a snapshot, creates and verifies full-profile snapshots, restores each snapshot to a separate temporary copy, and migrates twice with a stable network identity. It checks token and configuration bytes and permissions. A copied profile is also started with an invalid operator socket location to exercise startup refusal without affecting the working profile.

The candidate reopens those same migrated homes, checks local pending delivery and hook output, then pairs the hubs over the loopback SOCKS stand-in. It checks both delivery directions and separate room state, deliberately drops an acknowledgment after commit and checks replay after restarting the hubs. It enrolls a disposable spoke, rejects a mismatched approval, recovers a legacy seat using the exact old seat, checks the unavailable local socket without fallback, restarts the spoke, and reads the pending message. After a candidate-era write, the rehearsal requires the U1 adapter to reject restoration of the stale snapshot. It retains the current homes and starts the prior binary only on separate full-profile copies. After verifying the newer message remains available once and stopping the prior binary cleanly, it compares federation schema and rows, identity, migration marker and credentials with their pre-probe values and runs U1 verification again. Any failed check fails the rehearsal rather than claiming successful recovery. A successful disposable probe does not by itself authorize opening a real profile with an older engine.

Retain the full report with the candidate SHA, three candidate binary digests and the two prior digests. Record the host platform, the trusted archive provenance, and any failure or omitted test alongside it. This procedure uses synthetic message bodies and disposable credentials, which must not be included in public logs. Temporary state is removed on completion or failure; an operator handling real state must instead stop writers and preserve both the snapshot and current home until reconciliation. Never restore an old snapshot over accepted newer work.

The fixture does not prove system Tor authorization, service manager behavior, cross-platform operation, or an external rollout. The higher-level acceptance gate also needs the separately recorded performance and rollout evidence.

## Linux amd64 rehearsal on 30 December 2026

The rehearsal passed with the [published Go baseline](../porting-ledger-baseline.md)
and a local archive of staged RCH release executables at
`688eec3331bac1408f8ee9025d8eac9fc395faf9`. Both the downloaded
Go archive and the extracted executable matched the baseline SHA-256 values.
An earlier Rust comparison archive also advertised rc11, so checking only the
version string would have selected a different executable. The rehearsal used
the migration schema fix in `484f0c6` and the stored hook binding check in this
change. No native service or production profile participated.

| Staged file | SHA-256 |
| --- | --- |
| Prior Go archive | `b4eabd9eae39bb323b3389e5d341095cd41b9033fa2e3829b4ae4effa05aadd5` |
| Prior Go mairc | `3642e3412326a995e6da846fb256f8703e81f68763b85eecd669bae99d82af50` |
| mairc | `df43f2da434c457cff2fb88c7ce3f9da4722eaa1d4054cbb08f2084e10bdbf4c` |
| maircd | `30352329dff75a054ea0abe9c35a707c3f14691846cec41c2c1e7bbfe0d21a72` |
| mairc-net | `dc8631ff736cd10cbf0010fdb165ce0bdef7f0200180d8aa5e6862f069e3eb8d` |

The test verified pending work across upgrade, paired replay, delivery after
restart, supervisor-independent recovery, refusal to replace newer state with
a stale snapshot and readability of a post-upgrade write by the prior binary.
Repeat with the exact release candidate before rollout.

## Repeat with receipt-verified binaries

On 30 December 2026 the Linux amd64 rehearsal passed again at
`1f96b6a194fc93a7bec6e98ca4f34788fefd35ff`. The build used a clean RCH
checkout with no overlay. The source receipt matched all 410 input files.
The verifier checked the published Go archive against the digest above
before extraction and recorded the same prior executable digest. The local
archive was assembled from the staged binaries and tested after unpacking.

| Staged file | SHA-256 |
| --- | --- |
| Rust archive | `dd919b5eaf8421e64b19ab9e52a5151a152dccea53ad5ac138d32e97c81d44db` |
| mairc | `867166f3dbee3394020ea007752377ee04267c74d37c74f2c6ad2cfec7b88004` |
| maircd | `ea7eca6033dda1e8dc73011b644412d645a520eaa775dc56f5a8cb2577e83374` |
| mairc-net | `3e7004836360301ae3f5081520032d772e83487abcbe955688efb23288d0bce2` |

The receipt verifies build inputs. Neither that receipt nor these locally
recorded digests authenticate a separately downloaded release.

A further pass with these exact archives compared the legacy token and
configuration digests and modes, seat and CLI hook-session binding with
the original restored backup. It captured the first migration marker and
network identity and checked them through failed startup, candidate use
and rollback. The older engine read the retained pre-upgrade hook message
and the new post-upgrade write once each. It left the federation records
unchanged. The harness now requires all four named validation results and
refuses to run with Python assertions disabled.

## Repeat after spoke recovery changes

On 30 December 2026 the Linux amd64 rehearsal passed again with
`8e1f2de5ff27cbba3f5f893acaa5de8ea4d914e3`. The RCH receipt matched all
417 source inputs. The prior archive and executable had the same Go
digests as above. The rehearsal checked the unpacked candidate, including
the failure and recovery paths, in disposable profiles.

| Staged file | SHA-256 |
| --- | --- |
| Rust archive | `69e377b8b16c6beb97f35c92e560f3a0c76533306f1e00a532092a4e49d37130` |
| mairc | `2488599da8dbaed6719e8a55ac601798df11b21192d1c9838bac734f4d1e0f02` |
| maircd | `663016021bd9c183d4450053a30487cd9d29e402159d8e1c790475c44adde2ff` |
| mairc-net | `3297ef5a40ee003a7dec3e0a58ac3ee9cc3f5d2606659ddfa142ff8428f4dc3c` |

The [loopback canary](cutover.md) with the same binaries restored both
legacy seats and retained seven receipts. Its interruption test passed
separately. These checks leave the running installation unchanged.

## Rehearsal with path checks

On 30 December 2026 the Linux amd64 build of
`9dda93769cc6b5fb458df8f9b57cde1d5a0186a2` passed the full rehearsal using
the path checks added in `854293c`. The clean RCH receipt matched all
423 inputs. The prior archive and executable matched the published Go
digests above. Both hubs recovered their names, credentials, hooks and
pending mail. The invalid migration and service startup checks passed.
The rollback probe preserved the newer work and refused to restore the
stale snapshot over it.

| RCH build | SHA-256 |
| --- | --- |
| Staged archive | `f2f24549f7b141384424ed97b663afb1eb75762bc28d4218546f44bf40a57778` |
| mairc | `29360c60b541dd3e2728816a12d617c04e7f0d414ee355ef30743cfd0416afaf` |
| maircd | `373ae2f9edc37e5b662563aea7e4ae3a6ba6e6f45fb400035a6e9757c5eb210d` |
| mairc-net | `3297ef5a40ee003a7dec3e0a58ac3ee9cc3f5d2606659ddfa142ff8428f4dc3c` |

The [two process canaries](cutover.md#two-linux-builds-of-the-same-revision)
distinguish this build from the separately packaged Linux musl artifact.
Only the RCH build supplied the source receipt for this rehearsal.
