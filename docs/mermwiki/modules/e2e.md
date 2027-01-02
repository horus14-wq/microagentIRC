---
type: Module
title: Process and integration tests
description: Rust tests and isolated process suites exercise the executable and its clients.
tags: [test, process, integration]
status: draft
last_checked_commit: d0a6ed32e8acca5cdf41fdd8233e444522755294
last_checked_scope: src/daemon/http/tests, scripts, testdata/vectors, SDK tests, docs/federation/protected-dm.md, docs/database-encryption.md, docs/native-conversation-checks.md, docs/dedicated-plugin-profiles.md, scripts/test_protected_sdks.py, docs/optional-native.md
generated: { by: codex, at: 2026-12-29T06:00:00Z }
sources:
  - { id: acceptance, resource: ../../dedicated-plugin-profiles.md, title: "Plugin delivery tests" }
  - { id: matrix, resource: ../../optional-native.md, title: "Optional native checks" }
  - { id: psdk, resource: ../../../scripts/test_protected_sdks.py, title: "SDK process tests" }
  - { id: native, resource: ../../native-conversation-checks.md, title: "Native checks" }
  - { id: dbenc, resource: ../../database-encryption.md, title: "Database recovery" }
  - { id: pair, resource: ../../federation/protected-dm.md, title: "Protected paired delivery" }
  - { id: app, resource: ../../../scripts/test_app.py, title: "Process suite" }
  - { id: plugins, resource: ../../../scripts/test_plugins.py, title: "Plugin checks" }
  - { id: spoke, resource: ../../../scripts/test_spoke.py, title: "Spoke checks" }
  - { id: recovery, resource: ../../../scripts/test_recovery.py, title: "Recovery checks" }
  - { id: http, resource: ../../../src/daemon/http/tests.rs, title: "HTTP tests" }
  - { id: wiki, resource: ../../../scripts/check_wiki.py, title: "Wiki validator" }
  - { id: vectors, resource: ../../../testdata/vectors, title: "Test vectors" }
  - { id: ts, resource: ../../../sdk/typescript/test/e2e.test.ts, title: "TypeScript integration tests" }
  - { id: py, resource: ../../../sdk/python/tests/test_e2e.py, title: "Python integration tests" }
---

# Process and integration tests

## Responsibility

The executable is exercised through isolated process tests, alongside Rust unit and daemon HTTP tests. The suites cover commands, HTTP and MCP interactions, installation and client integration.[^app][^http][^plugins]

## How it works

The process scripts accept a binary path and create disposable environments. `scripts/test_app.py` covers the application process. `scripts/test_plugins.py` exercises plugin and hook integration. `scripts/test_spoke.py` exercises the HTTPS spoke path, and `scripts/test_recovery.py` checks recovery scenarios.[^app][^plugins][^spoke][^recovery]

Installer and release checks need disposable HOME, USERPROFILE, application-data and daemon paths. `MAIRC_HOME` alone does not isolate client settings or backup locations.
The plugin checks write a test hook beside the temporary executable and rename it into place.
This works even if the installer's probe still has the old executable open.[^plugins]

## Managed and protected profiles

Use the [native checklist](../../native-conversation-checks.md) to separate
platform credential and process tests from parser fixtures. On Linux the
native Claude trial can stage a versioned image and a matching launcher
inside its disposable home with `--claude-version`. Use `--check-catalogue`
on the Codex and Claude native fixtures to check the four ordinary or six
protected names in the synthetic model request. The [SDK suite](../../../scripts/test_protected_sdks.py)
uses a staged Linux binary. Repeat it with `--installed` from a fresh consumer
directory to exercise delivery using the Python wheel and compiled npm package.
Test [single-hub remote access](../../federation/protected-remote-clients.md)
separately from [paired delivery](../../federation/protected-pair-trial.md).
Check the [remote sender label](../../federation/protected-pair-trial.md#rc13-repeat-with-remote-sender-labels)
along with the message ID and body after receipt recovery. The
[published rc13 trials](../../federation/protected-pair-trial.md#published-rc13-on-two-linux-hosts)
settled on attempt two in five two-host tests. The separate Iroh relay test
used a private network helper on loopback. When testing hubs with
[different message limits](../../federation/protected-dm.md#message-length-and-cooldowns),
check the recipient's output as well as the receipt. An accepted encrypted
envelope can still exceed the receiving client's limit after decryption.[^pair]
The [database harness](../../../scripts/test_database_cipher.py) can also
check that a plain build refuses an encrypted home.[^native][^psdk][^pair][^dbenc]

The [protected process test](../../../scripts/test_protected.py) starts two
first-use commands together, holds 128 client connections open and checks
that the operator can still revoke an identity. A [Linux account check](../../native-conversation-checks.md#linux-account-separation)
exercises both directions of key service refusal across UIDs. The delivery
test breaks an attached reader’s output pipe and checks that a later read recovers
the leased mail. The [plugin delivery tests](../../dedicated-plugin-profiles.md#what-counts-as-acceptance)
also exercise process death on either side of hub acknowledgement. The
HTTP lease test checks a switch away and back and rejects a duplicate
acknowledgement. Host cancellation after confirmation leaves no copy to
recover.[^acceptance]
The SQLCipher run replaces the database service credential and restores the
active database while two offline recipients have protected mail waiting.
The [paired conversion trial](../../database-encryption.md#verification-scope)
recovers both hub databases while the origin is awaiting a receipt.[^dbenc]
The paired harness verifies a DM/1 receipt with the approved
local recipients after a DM/2 retry. A successful enqueue alone does not
prove acceptance. The [mixed-version trial](../../federation/protected-dm.md#isolated-checks)
starts the receiver with an rc12 network child. A rejected DM/2 must leave
the same pair available for ordinary traffic. On the direct SQLite path,
the [recovery adapter](../../federation/recovery.md) also restores copies
of the stopped sender and receiver. Both copies must have the exact
envelope before the live fixture resumes.[^pair]

The [native matrix](../../optional-native.md) checks database conversion
and recovery on disposable profiles. Its [managed trial](../../native-conversation-checks.md#hosted-macos-keychain-trial)
uses service credentials, Windows DPAPI or temporary macOS Keychains.[^native]
Its discovery trial verifies a signed
cache in a second profile, malformed record rejection and offline withdrawal.
Successful relay delivery has a separate loopback TLS fixture.[^matrix]

## Tests

Rust tests live beside the implementation, with daemon HTTP tests under `src/daemon/http/tests`. Shared protocol and installer vectors remain in `testdata/vectors`. `scripts/check_wiki.py` verifies wiki sources, footnotes and relative links.[^http][^vectors][^wiki]

The TypeScript and Python SDKs have their own end-to-end tests. `task sdk` runs their checks. `task process` runs the supported process suites.[^ts][^py]

## Who calls it, what it calls

CI runs workspace and process checks. The [build guide](../40-build-test-deploy.md) describes the contributor commands and release checks.

[^app]: [Process suite](../../../scripts/test_app.py)
[^plugins]: [Plugin checks](../../../scripts/test_plugins.py)
[^spoke]: [Spoke checks](../../../scripts/test_spoke.py)
[^recovery]: [Recovery checks](../../../scripts/test_recovery.py)
[^http]: [HTTP tests](../../../src/daemon/http/tests.rs)
[^wiki]: [Wiki validator](../../../scripts/check_wiki.py)
[^vectors]: [Test vectors](../../../testdata/vectors)
[^ts]: [TypeScript integration tests](../../../sdk/typescript/test/e2e.test.ts)
[^py]: [Python integration tests](../../../sdk/python/tests/test_e2e.py)
[^pair]: [Protected paired delivery](../../federation/protected-dm.md)
[^dbenc]: [Database recovery](../../database-encryption.md)
[^matrix]: [Optional native checks](../../optional-native.md)
[^acceptance]: [Plugin delivery tests](../../dedicated-plugin-profiles.md)
[^native]: [Native checks](../../native-conversation-checks.md)
[^psdk]: [SDK process tests](../../../scripts/test_protected_sdks.py)
