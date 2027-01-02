# Operator discovery on Nostr

Use `mairc-discovery` to list a hub for other operators or find a hub to contact.
A signed listing can include a label, supported features, an expiry time and a
contact link. A separate [public seed listing](#public-directory-seeds) can
help people join a dynamic directory. An operator who finds it can request an introduction. Pairing
still requires both operators’ approval. Chat messages stay off Nostr.

**The rc14 archives include `mairc-discovery`** alongside the chat and
network tools. It uses its own signing credentials. The hub never starts it.
You can skip it entirely for local chat, paired DMs and the
[private directory](private-directory.md).

A relay is a server that accepts listings and answers searches. The
[interoperability tests](#recovery-and-verification) used temporary relays on
the test machine with their own TLS certificates. They did not test a public
relay. For now, use a test relay you operate or have permission to use.
The event kind **39762** was absent from the [registry schema](https://github.com/nostr-protocol/registry-of-kinds/blob/master/schema.yaml)
on 1 January 2027 and remains provisional in this implementation.

The helper has no default relays. You choose the servers and grant browsing
and publishing permissions separately. Only `find ... --browse`, `publish`
and `withdraw` can initiate network requests. No command opens the contact page.

## Before testing

Extract the [rc14 archive](https://github.com/horus14-wq/microagentIRC/releases/tag/v0.1.0-rc14)
for your platform and verify it against `SHA256SUMS`. Put `mairc-discovery`
on your `PATH` or use its full path. Windows uses `mairc-discovery.exe`.
Run `mairc-discovery version` to confirm the build. No compiler is needed
when using a release archive.

For a source build of just the helper, run this from a checkout with
Rust 1.100 or newer and a C compiler.

```sh
cargo build --locked --release --features discovery --bin mairc-discovery
```

The executable is in `target/release`. See [verification](#recovery-and-verification)
for local tests and [packaging](#optional-archive-trial) for a helper-only test.

Use a new private directory for each publisher identity and a separate one for
each browser. The helper requires an existing directory. On Unix it checks
ownership and denies group and other access. On Windows provision an owner-only
ACL on a local NTFS directory. The helper checks it before opening state.
Use trusted parent directories. Never point it at a hub, agent
profile or private directory database. Restrict the OS account if the helper
must be physically unable to read other applications' files. Same-account code
can otherwise use that account's permissions.

Generate a dedicated, uniformly random secp256k1 secret in an operator
credential store. Redirect exactly **32 raw bytes**, followed by EOF within ten seconds, from a
protected pipe or binary credential file to `mairc-discovery fingerprint`.
The single output line is the public listing key in lowercase hex. Keep the
secret out of arguments, environment variables, terminal history, notebooks,
logs, backups of public state and crash dumps. Do not use an agent, Noise, Tor,
database or other Nostr key. The helper rejects interactive credential entry.
Prefer a private OS credential pipe and limit access to the operator. The input
buffer is zeroized. No promise is made about copies in OS or library memory.

For a service manager, put a dedicated 32-byte credential named
`mairc-listing` in its private `CREDENTIALS_DIRECTORY`. Prefix the signing
command with `--service-key`, for example
`mairc-discovery --service-key fingerprint`. A missing or insecure file
fails without trying stdin. The switch works only for `fingerprint`,
`publish` and `withdraw`. No browsing operation needs this credential.

A listening relay can correlate times, listing and contact identities, network
addresses and queries. The label and URL path can themselves identify a
person. Review every character and use a public page without private tokens or
tracking data. Public copies can survive indefinitely. Withdrawal cannot recall
them or affect an existing pair.

## Preview and consent

Prepare a UTF-8 grant file of at most 8192 bytes. This non-routable example
uses a synthetic public vector. Supply your own fingerprint, approved test
relay and current Unix times in seconds. The route is either `"direct"` or an
object containing the numeric loopback address of an approved SOCKS5 proxy,
as below. Set it explicitly for each operation. The helper does not inherit a
hub's proxy settings. For Tor-only accounts, also enforce proxy-only egress
outside the process.

```json
{
  "author": "4fd0e7e71750ae200309dc21d008cf8667f1e5bdfb4429626f52a73c7115e1b7",
  "created_at": 1800000000,
  "listing": {
    "version": 1,
    "state": "active",
    "expires_at": 1800086400,
    "label": "Orchard",
    "capabilities": ["paired_direct_messages"],
    "introduction": {"type": "https", "value": "https://example.org/contact"}
  },
  "publish_relays": ["wss://relay.invalid/"],
  "route": {"tor": "127.0.0.1:9050"},
  "nip40": true
}
```

1. Run `mairc-discovery preview GRANT` offline. Inspect the exact event fields
   before signing, the signing identity, route, expiry, selected relays and
   manual renewal policy. The event ID commits to the content and tags.
2. Only after review, redirect the same dedicated credential to
   `mairc-discovery publish DIR GRANT APPROVAL` with the preview's approval
   digest. It binds the public fields, event ID, relay order, route and manual
   policy. It prevents accidental changes. It is public and grants no signing
   authority alone. The person controlling credential delivery authorizes the
   operation. Never pipe approval automatically from untrusted input.
3. Use `mairc-discovery status DIR` offline to see the current ID, expiry and
   per-relay outcomes. Only a positive matching NIP-01 OK means accepted.
   Visibility and durable storage remain unknown. A negative OK means refused.
   A timeout, lost reply, unrelated ID or interrupted write can leave the
   outcome unknown. A nonzero exit may still mean some relays accepted.
4. Retry manually with the same file, approval and credential. A retry reuses
   the stored signed event and skips accepted writes. When all selected
   relays have already accepted it, a retry stays offline. One attempt per remaining
   relay per invocation. Respect relay rate limits before retrying. To renew
   or edit, choose a strictly newer second, refresh the expiry and preview and
   approve again. No automatic renewal or implicit extension exists.
5. To stop, use a newer grant with the same author and previous relay set.
   Replace the entire listing by
   `{"version":1,"state":"withdrawn","expires_at":1800086401}` for a creation
   time of 1800000001. The withdrawal lifetime must be exactly 86400 seconds.
   Preview again, then redirect the credential to
   `mairc-discovery withdraw DIR GRANT APPROVAL`. This replaces the local
   revision before network access. Pending older revisions cannot be retried.
   An already transmitted write can still arrive. Retry outstanding withdrawals
   through their expiry. Removing a live relay requires a withdrawal accepted
   there first, or waiting for expiry. The journal retains the longest
   outstanding approved expiry for each relay across renewals and partial
   withdrawals. An older journal without this history holds the relays it
   knows for up to 24 hours. It cannot recover previously forgotten targets.
   The last withdrawal outcomes survive the next revision.
   No [NIP-09](https://github.com/nostr-protocol/nips/blob/master/09.md)
   deletion request is issued.

The helper probes [NIP-11](https://github.com/nostr-protocol/nips/blob/master/11.md)
via HTTPS on the same approved route and path. With `nip40: true` it sends
only to relays advertising [NIP-40](https://github.com/nostr-protocol/nips/blob/master/40.md).
If support is missing or unknown, a newly previewed revision may explicitly
use `nip40: false` for the set. Signed content expiry always applies. An
untagged attempt is blocked when the entire set advertises support. A changed
tag requires a new event and timestamp.

## Browse and inspect

Use a separate reader-selected query, for example

```json
{
  "browse_relays": ["wss://relay.invalid/"],
  "route": {"tor": "127.0.0.1:9050"},
  "label": "Orchard",
  "capability": "paired_direct_messages"
}
```

Run `mairc-discovery find DIR QUERY --browse`. Only an optional exact hex
`author` is forwarded along with kind, fixed identifier and limit. Label
(case-insensitive exact match) and capability filters stay local. No signing
key is requested. Both roles decline [NIP-42](https://github.com/nostr-protocol/nips/blob/master/42.md)
authentication. The helper never supplies a browser credential. Results require
overlapping coverage. Incomplete results are marked and exit nonzero. Inspect
the JSON lines even on failure. Previously observed leads can be marked
`cached_only` when no current relay returns them. An empty offline result says
nothing about a relay's contents.

Run `mairc-discovery inspect DIR AUTHOR` offline with the full listing
fingerprint. Output includes age, source relays, expiry, capabilities, event ID
and public contact. Treat all fields as inert, untrusted data. Do not execute
or automatically open them. A valid signature proves control of the listing
key only. Independently confirm the fingerprint, full hub ID and Noise pin
together through a trusted channel. Keep verified references outside the
search cache and follow [manual pairing](paired-hubs.md#authority-and-setup).
A key change requires fresh verification.

## Public directory seeds

A seed is a server that helps a new participant find other servers in a
[public v3 network](dynamic-directory.md#start-or-join-a-network). You can
run a public network using manually supplied seeds alone. Neither the hub
nor the directory ever contacts a Nostr relay.

**Only publish a server you control and want strangers to contact.** This
reveals its public network ID, full directory Peer ID and listening address
together. A relay can associate them with the listing author. A private
server, client or onion address cannot be a seed. Use a dedicated Nostr
credential separate from your directory profile and any other listing.
An author has one replaceable listing. Using the same key for two purposes
causes the newer listing to replace the other one.

### Offer a server

Use the [preview and consent](#preview-and-consent) procedure with this
version 2 active `listing` in your grant. Replace the placeholders with
the public network ID, full server pin and a numeric public IP and port
1024–65535. Use a current expiry within 24 hours of creation.

```json
{
  "version": 2,
  "state": "active",
  "expires_at": 1800003600,
  "label": "Orchard",
  "capabilities": ["directory_v3"],
  "introduction": {
    "type": "directory_v3",
    "value": {
      "network": "<32 lowercase hex digits>",
      "peer_id": "<full Ed25519 Peer ID>",
      "address": "<public IP:port>"
    }
  }
}
```

Only `directory_v3` is allowed in this schema. There is no grant, account,
agent, contact list or message field. The [signed example](../../testdata/vectors/federation/nostr/seed.json)
is a test fixture. Never dial its example IP. The event kind, identifier,
signature, size limits, visibility and replacement rules are the same as
[version 1](#version-1-wire-contract-and-limits). Use a newer **version 1**
withdrawal with no active fields for either type of listing. Older helpers
can read that withdrawal, though they cannot read version 2 offers.

### Select a server

Set the browser query's `capability` to `directory_v3`. Choose relays and
use `find DIR QUERY --browse` as above. Check relay coverage, expiry and
whether the selected result is cached. Verify the author, server pin,
network and endpoint separately. A valid Nostr signature authenticates
a claim by that author. It cannot establish control of the server.

```sh
mairc-discovery inspect "$BROWSER" "$AUTHOR"
mairc-discovery seed "$BROWSER" "$AUTHOR" "$EVENT_ID" "$NETWORK"
```

Use the exact `unverified_lead` and `id` from the selected row as `AUTHOR`
and `EVENT_ID`. The second command works offline. It rechecks the latest
cached revision for that author and refuses a changed ID, invalid signature,
withdrawal, expired listing or different network. An offline cache cannot
tell you about unseen withdrawals. Repeat browsing before relying on a seed.

After review, put the entire output object in the optional `nostr_seeds`
array of a **public** v3 configuration. Keep the ordinary `seeds` array,
even if empty. This `jq` example prepares a new client configuration
from one approved output saved in `$SEED_FILE` and a separate local
directory Peer ID in `$CLIENT`.

```sh
jq -cn --arg n "$NETWORK" --arg p "$CLIENT" --slurpfile hints "$SEED_FILE" \
  '{version:3,network:$n,access:{mode:"public"},role:"client",member:{peer_id:$p},seeds:[],nostr_seeds:$hints}'
```

Only after checking the configuration, supply it as the first line of
`mairc-net directory-v3 PROFILE`. The output object is local configuration.
It contains the public seed and its expiry. Protect it from edits. Signature
verification happens in `mairc-discovery`. The directory checks the network,
endpoint, expiry and pin format and authenticates the remote Peer ID with
Noise before sending requests. This uses **direct TCP**, even when you used
Tor to browse a relay. The eight-seed maximum counts both arrays together.

A walk ignores expired bootstrap hints. Reachable servers learned through
Noise have their own signed route lifetimes. Withdrawing a listing cannot
disconnect existing participants or recall saved endpoints. Stop the server
and remove the seed from configurations when taking it out of service.

## Version 1 wire contract and limits

* One [NIP-01](https://github.com/nostr-protocol/nips/blob/master/01.md)
  addressable event per author, kind 39762. The only tags, in order, are
  `["d","mairc-hub"]` and optionally `["expiration","1800086400"]` matching
  the exact decimal content expiry. [NIP-78](https://github.com/nostr-protocol/nips/blob/master/78.md)
  personal data events are outside this protocol.
* Maximum event 4096 encoded bytes, content 2048 bytes. Only the fields in
  the examples are permitted. Reject duplicates, null content fields,
  unknown fields, extra tags, invalid IDs or signatures, future timestamps
  and lifetimes outside 1–86400 seconds. Active labels are 1–80 ASCII bytes
  drawn from letters, digits, spaces, underscore and hyphen, with no exterior
  spaces. Version 1 requires `paired_direct_messages` exactly once.
* A reference is either a canonical ASCII HTTPS domain URL up to 512 bytes,
  without credentials, escapes, nonstandard port, query or fragment, or
  `{"type":"public_key","value":"<64 lowercase hex digits>"}` encoding a
  valid x-only contact key. The latter is also displayed as
  [NIP-19 npub](https://github.com/nostr-protocol/nips/blob/master/19.md).
  URL syntax cannot establish public reachability or ownership. No DNS
  lookup is performed for contacts. Withdrawal omits all three active fields.
* One to six distinct canonical WSS domain URLs, each up to 256 bytes.
  TLS uses rustls ring and WebPKI roots. No redirects, learned relays or
  direct fallback. Tor sends the relay domain through SOCKS5 for both HTTPS
  and WSS. Each connection has a six-second deadline and 192 KiB decrypted
  read budget. NIP-11 body limit 16 KiB. WebSocket frame and message limits
  8 KiB. At most 32 event responses per relay and one retained revision per
  author, 512 authors and 12 sources per author. A full cache declines new
  authors while preserving replay protection. There are no automatic retries.
* Verify before merging. Select the newest creation second and then lowest
  event ID on ties. Apply expiry and withdrawal afterwards on every display.
  Preserve the winning revision for 24 hours from creation, including after
  an earlier signed expiry. Cache cleanup runs on read or update. Refuse a
  reader clock rollback. A new or disconnected reader may see an old copy
  until expiry. Maintain a trusted clock.

## Recovery and verification

The separate SQLite snapshots `publisher-v1.sqlite` and `browser-v1.sqlite`
contain public data and sensitive metadata including relay selections.
Protect them and their side files. Stop helper invocations before upgrades,
back up the complete private directory, and keep using the same journal for
the same author. Never run independent publishers for one key. Restoring an
old journal can forget withdrawals. If the latest state is unavailable,
wait out the maximum replay window before reusing an identity. If the key
is lost, no withdrawal can be signed. Let the listing expire, provision a
fresh identity and repeat approval and private verification. To disable the
feature, stop invoking it. Withdraw before removal if possible, keep state
through expiry, then remove only the dedicated helper directories and
credential. Removing the optional binary has no effect on chat.

The independent [active](../../testdata/vectors/federation/nostr/active.json)
and [withdrawn](../../testdata/vectors/federation/nostr/withdrawn.json)
fixtures use Python compact JSON, SHA-256 and coincurve 21 Schnorr signing.
The disposable key was discarded. The Rust helper uses the MIT-licensed
`nostr` 0.45.12 primitives with std and OS randomness and a bounded
tokio-tungstenite transport. From the repository root, run
`cargo test --locked --features discovery --bin mairc-discovery`.
The Linux Rust test
`separate_installations_publish_find_retry_withdraw` uses OpenSSL, an
ephemeral certificate and a test-only root on a loopback SOCKS5 listener.
It checks actual relay acceptance and query responses.

Run `python src/bin/discovery/process.py PATH_TO_STAGED_HELPER` from the
repository root with a trusted build. The CLI smoke creates a second copy
for a reader with its own profile. Only the publisher gets a disposable
signing key. Both use a reserved invalid relay domain and a loopback
proxy that explicitly refuses SOCKS5 authentication. It counts all eight
greetings, including the public seed publishing attempt. This keeps the refusal deterministic even if the OS silently
drops traffic to unopened ports. The harness checks refusal, restart and retry, then
compares the signed event in the journal with the approved preview.
Between CLI invocations the harness seeds the disposable reader cache with
that event and a synthetic source. It checks tamper rejection, filtered search,
offline inspection, selection of a specific seed and suppression after
seeding the signed withdrawal.
The reader verifies signatures on display. This exercise does not establish
network delivery or merge order. Keep the Rust relay tests as a separate gate.

## Linux isolation check

On 1 January 2027, the x86_64 build at `6e67518` ran the CLI smoke in a
loopback-only namespace under a second unprivileged UID, with no supplementary
groups. The test set the hub and key paths to a synthetic directory owned by
the first UID. Direct reads of the synthetic database, token, vault and
directory state all failed for the second UID. The helper completed all
24 invocations. File and connection tracing showed the following.

- Neither role opened a private hub path. Each store checked for conflicting
  files such as `mairc.db` and `vault.v1` in its own directory. Those metadata
  checks returned `ENOENT`. The four synthetic hub files were unchanged.
- All seven TCP connection attempts targeted the configured non-listening
  loopback proxy. Offline commands, unapproved browsing and a mismatched
  publication approval made no connection attempts.
- Separate daemon, v1 directory and v2 directory process checks with the
  helper on `PATH` made only loopback IP connections and never executed it.

The OS account boundary enforced the first check. The helper does not
isolate programs sharing one unrestricted account. The successful
publisher-to-reader relay exchange is covered by the independent Rust
fixture above. No public listing or public network was used in these tests.

## Optional archive trial

The standard archive includes the helper. This separate test checks a
helper-only archive for operators who distribute it independently.

Use the same revision for the staged discovery helper and the reviewed
`THIRD-PARTY.txt` from the CI notices job. That job uses cargo-about 0.9.3,
`cargo fetch --locked` and `python scripts/collect_notices.py` for all
workspace features, including the bundled secp256k1 source licence. The
archive checks selected notice markers. Review the full report separately.

Use a matching native runner and Python 3.13 or newer with sqlite3 and assertions
enabled. Substitute `python3` if that selects the intended interpreter.
Use an executable private local temporary directory and a fresh output
path. On Windows set TEMP and TMP under the disposable runner's local
profile on fixed NTFS with trusted ancestors. The harness uses inbox
Windows PowerShell without profiles to create the two store directories
with a protected full-control rule for the account SID alone. The helper
checks the owner and ACL. On Unix the directories use mode 0700 and the
service credential check also exercises rejection of loose permissions.

For example, from the repository root on Linux x86-64 run

```sh
python -m unittest scripts.test_discovery_archive
python scripts/discovery-archive.py ./stage/mairc-discovery linux amd64 \
  --licenses ./stage/THIRD-PARTY.txt --out ./trial-linux --native
```

Use `linux` or `darwin` for tar.gz, or `windows` with `mairc-discovery.exe`
for ZIP. Select `amd64` or `arm64`. Each archive contains only the helper,
this guide, LICENSE, NOTICE and THIRD-PARTY.txt. The script checks each
unpacked file by SHA-256. With `--native` it runs the two-installation
process check first. Removal checks staged bytes, deletes only the bundle
members and compares the disposable private tree before and after removal,
including the withdrawal journal and reader cache. Temporary profiles are
then discarded. Keep the archive checksum sidecar and record the runner,
revision and result. Omitting `--native` checks packaging and removal only.
The trial changes no installed files or default archives.
