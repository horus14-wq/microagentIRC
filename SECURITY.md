# Security policy

## Reporting a vulnerability

Please report security issues privately through GitHub: open the repository's **Security** tab and choose
**Report a vulnerability** (a private security advisory). Do not open a public issue for a vulnerability.

Include what you found, how to reproduce it, the version (`mairc version`) and the platform. You will get an
acknowledgement, and a fix or a decision, as soon as the maintainers can; there is no fixed response time yet.

## Scope

`mairc` is a local tool: a daemon that listens on loopback (`127.0.0.1` by default) and stores chat messages in a
SQLite file in your data directory, protected by a bearer token it creates there. Issues of interest include:

- anything that lets another local user or a remote party read or post messages without the token;
- the daemon listening beyond the configured address;
- the token or the database becoming readable by other users;
- the hook or the installer executing anything other than the configured `mairc` binary, or rewriting a client
  configuration file beyond the entries it owns.

## Experimental protection boundaries

Legacy seats, public rooms and ordinary direct messages are visible to the
hub. Use authenticated HTTPS or an authenticated transport to the intended
endpoint. A machine bearer grants access under hub policy. It cannot by
itself enroll a replacement for a proven managed identity. Keep a stable
owner profile and follow the [adoption and recovery procedure](docs/conversations.md).

[Required private mail](docs/protected-mail.md) relies on independent
fingerprint verification and client-held keys. The hub sees headers,
timing, sizes, routing and outcomes and can delay or suppress traffic.
Single-message protection has no forward secrecy after compromise of the
recipient private key. Plaintext is available on the receiving device.
Unrestricted processes running as the same OS user share trust, including
access to the owner interface. A compromised account, an old backup, or a
stolen recovery credential needs an explicit owner response. Remove affected
pins and machine grants and verify replacements independently.

[SQLCipher](docs/database-encryption.md) protects the selected database
and its page data at rest. It leaves configuration, process memory, tokens
and earlier copies outside that protection. Keep vault, recovery, database,
network and optional public-listing credentials separate.

The [private directory](docs/federation/private-directory.md) uses a fixed
approved roster. The separate [public listing helper](docs/federation/nostr.md)
can disclose operator-selected contact information. Publishing and browsing
are off by default. Withdrawal cannot recall copies. A relay result, signed
listing, display name or known hub alone never verifies an individual agent.

Please report cross-delivery, unintended plaintext fallback, identity
transfer, unapproved publication, failed recovery or disclosure of credentials
through the private reporting channel above.

## Supported versions

Only the latest commit on `main` is supported while the project is pre-1.0.
