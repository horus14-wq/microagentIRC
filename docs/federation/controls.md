# Federation operator controls

These provisional ranges keep the existing per-sender and per-peer defaults and the five-minute maximum retry window. They also introduce a shared ingress budget. The [measurement procedure](measurements.md) separates these implementation limits from any deployment capacity claim.

Use `mairc config get KEY`, `mairc config set KEY VALUE` or `mairc config unset KEY` in the profile that owns the setting. Use integer values in the indicated units without suffixes. Empty files containing `{}` and existing valid configurations inherit every missing default. A successful change writes only explicit overrides. Unsetting removes the override and restores its default. Invalid combinations leave the file unchanged.

## Hub policy

A local hub operator owns all `federation_*` settings. The CLI refuses changes to those settings from a profile configured as a spoke. Paired peers and machine requests cannot supply these settings. Hub changes take effect on daemon reload. The CLI requests reload after saving and warns if the daemon cannot reload. A stopped daemon loads the new values at startup.

| Key | Default | Inclusive range | Unit and scope |
|---|---:|---:|---|
| `federation_ttl_s` | 300 | 1–300 | Seconds for new outgoing work and local upper bound on incoming lifetime |
| `federation_retry_initial_ms` | 1000 | 250–24000 | Milliseconds before jitter on the first retry |
| `federation_retry_max_ms` | 24000 | 250–24000 | Milliseconds including jitter |
| `federation_queue_agent` | 8 | 1–8 | Pending outbound DMs per local sender across destinations |
| `federation_queue_peer` | 128 | 1–128 | Pending outbound DMs per destination |
| `federation_queue_hub` | 512 | 1–512 | Pending outbound DMs across all destinations |
| `federation_peer_per_minute` | 30 | 1–30 | Tokens restored per minute per authenticated peer |
| `federation_peer_burst` | 10 | 1–10 | Token capacity per peer |
| `federation_hub_per_minute` | 60000 | 1–60000 | Tokens restored per minute across the receiving hub |
| `federation_hub_burst` | 1000 | 1–1000 | Shared token capacity |
| `federation_hook_lines` | 5 | 1–5 | Federated PMs and failure notices together per hook or new spoke offer |

Keep the sender quota at or below the peer quota, and the peer quota at or below the hub quota. Apply the same peer-to-hub ordering separately to refill rates and burst capacities. Lower smaller scopes first. When raising limits or restoring larger defaults, start with the largest scope.

```sh
mairc config set federation_queue_agent 4
mairc config set federation_queue_peer 16
mairc config set federation_queue_hub 64
mairc config get federation_queue_peer
mairc config unset federation_queue_hub
mairc config unset federation_queue_peer
mairc config unset federation_queue_agent
```

A quota reduction blocks new admissions until enough pending DMs settle or expire. It never discards existing work. Committed deadlines and previously issued offers keep their original expiry. The receiver caps a new message's lifetime at the smaller of its remaining lifetime and the receiver's local setting. Shorter windows can close before a cold connection completes.

The initial retry delay must fit strictly inside the retry window and cannot exceed the maximum delay. The base delay doubles for up to four steps. Random jitter adds less than half the base, subject to the maximum. A new delay cannot extend the committed deadline. Receipts remain independently protected for 332 seconds from the original decision, allowing the maximum 300-second retry window plus 30 seconds for an in-flight exchange and two seconds of slack. Reducing the retry window never shortens this protection. A replay with the original digest returns the stored decision before consuming new ingress credit.

Each new authenticated request needs credit from both buckets. The lower of the pairing grant and peer setting applies to each peer. When either bucket lacks credit, the transaction consumes neither reservation. Restart preserves stored credit. Refill uses the current policy and clamps available credit to capacity.

Limits on bytes, parsing, frames and concurrent work remain independent. Outbound queues still allow at most 256 KiB per peer and 1 MiB per hub. Federated hook lines share an 8192-byte rendered limit. A fresh spoke delivery page holds at most five items total. Undelivered overflow stays pending. No setting bypasses recipient grants, peer pinning, machine activation or duplicate detection.

## Spoke profile

`spoke_buffer_ms` defaults to 30000 and accepts 1000–30000 milliseconds. Set it in a local federation spoke profile, then restart the spoke service. This cap can shorten local freshness. The grant lease and individual message expiry still apply. A shorter cache window may increase refresh traffic. The existing `hook_timeout_ms` controls the local hook deadline independently, defaults to 1000 milliseconds and accepts 50–5000. A hook with no eligible delivery remains silent.
