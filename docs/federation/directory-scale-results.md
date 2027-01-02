# Directory scale trials

These trials ask three different questions. Can every hub in an approved
group publish and read back its address? Can a client with one seed find
a contact after its publisher leaves? How many peers must a search contact
if a much larger network already has good routing tables?

The first two trials used real processes on Linux loopback. The third
ran the Rust routing algorithm in memory. All identities were synthetic.
No public relays, public servers, chat messages or live pairing data were
involved. These measurements describe discovery on one host. Internet
latency, churn and available bandwidth depend on the deployment.

## Which directory to use

| Use case | Start with | What the operator maintains |
| --- | --- | --- |
| Closed group of 2–16 where all hubs should have every contact | [v1](private-directory.md#start-a-group) | The same roster on every hub |
| Stable private membership with selective replication | [v2](private-directory.md#bounded-directory-v2) | A shared roster of 2–4,096 hubs and a replication policy |
| Changing membership, or clients that cannot open a port | [v3](dynamic-directory.md) | Verified seeds, reachable servers and a grant authority for private networks |

Use rc14 for v2 groups above 128 and for v3. The rc13 downloads support v1
and v2 through 128 hubs. A hub can serve many agents. The
number of DHT participants says little about chat throughput.

## All members online in v2

Each run used a new roster of individually initialized processes. The
controller started four at a time, required the expected scope from every
child and finished starting the whole group before the first publication.
The controller and its servers shared a 24 GiB memory cap and a CPU
quota equivalent to four cores. The group had swap disabled. The host
had 12 logical CPUs and other workloads. Temporary profiles lived on
a memory-backed filesystem. Disk-backed checkpoint latency can differ.

V2 used five fixed replicas, three required acknowledgments and three
required matching copies. Each process published once per round for two
rounds. We queried the complete replica set for each update, made 32
repeated lookups per round and stopped one publisher before bringing a
fresh reader back online.

| Live hubs | Startup (s) | Ready memory (GiB) | Verified updates | Verified/s | Hot p95 (ms) |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 256 | 1.4 | 0.27 | 512/512 | 61.89 | 41.90 |
| 512 | 4.8 | 0.61 | 1,024/1,024 | 56.15 | 69.82 |
| 1,024 | 17.2 | 1.55 | 2,048/2,048 | 52.64 | 127.49 |
| 4,096 | 236.3 | 14.26 | 8,192/8,192 | 20.68 | 292.26 |

All 11,776 publications were confirmed and read back from **all five**
designated replicas. All 58,880 copies matched. The wrong-digest control
returned zero matching copies in every run. All 256 hot reads and 128 publisher-offline
reads returned the expected contact, including the first read after each
reader restart.

The rate divides updates with both native confirmation and independent
readback by total time spent in the publication and readback phases. It
excludes startup and the separate hot reads. Hot p95 is the nearest-rank
95th percentile across 64 repeated lookups. A readback phase follows an
entire publication phase. The controller measures end-to-end latency,
including queueing and local resource sampling. Each run had one
controller and only two operations in flight at a time.

Memory is the sum of resident anonymous pages (`RssAnon`) in directory
processes just after the last process was ready. Kernel memory, the
controller and file cache are extra. Summed RSS double counts shared
pages. In a separate 4,096-entry startup comparison, a single process
went from 9,612 KiB to 3,644 KiB of anonymous memory. The compact parser
avoids retaining a full JSON tree and both placement and replay use the
sorted roster's positions.

We stopped an earlier 4,096-server trial during startup when the number
of runnable tasks rose sharply near 3,000 processes. That version woke
every server five times per second, even with no contacts. V2 now wakes
for expiry, outstanding repairs or I/O. We sampled the main thread of
32 idle directory processes during startup. Over 64 seconds, the sum
of voluntary and involuntary context switches reported in Linux
`/proc/PID/status` did not change for any of these threads. The rerun
also changed the CPU limit and storage, so the measurements cannot
isolate any one cause.

For a smaller test we brought up **seven** processes on a 4,096-member
roster. One publisher, five replicas and a separate reader verified 32
successive revisions. A fresh reader found the last contact with the
publisher offline. The publisher resumed at revision 33 on restart.
This checks placement and persistence for one subject.

A [fault trial](directory-capacity.md#fault-and-recovery-trial) used 129
members and five targets. While the only reachable copy was old, a
reader could still see that unexpired revision. After rejoining, all
five copies matched the new revision. Restarting a replica reduced
the count to four until repair restored the original signed bytes.
A new 128-member group rejected the removed identity. Its old reader
got no remote replies. No other address received a fallback dial.

V2 still requires every hub to receive and approve the whole roster.
For example, each 4,096-member profile uses an index and 32 replay
partitions. Updating one subject writes only its partition. Distributing
a new membership list to every hub still takes work proportional to
the square of the group size. V3 distributes routing information as
servers join.

## One seed per join in v3

Each server received a private membership grant and one server seed,
except the first server, which started alone. During setup the controller
introduced servers in a binary tree and requested two refresh passes.
Every round used two new clients. A publisher had one seed. After that
publisher exited, a fresh reader started with a different seed and the
publisher's Peer ID. The controller independently computed the five nearest
servers using the complete set of IDs and compared the readback's signed
bytes with the publisher's digest. For the 2,048-server trial we capped
CPU time at four cores, used a memory-backed filesystem and limited the
group to 12 GiB of memory, with swap disabled.

| Live servers | Median table size | Median queries | Median batches | Median lookup (ms) | p95 (ms) | Matching offline reads |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 512 | 29 | 13 | 5 | 52.68 | 70.91 | 32/32 |
| 1,024 | 31 | 15 | 6 | 61.58 | 90.14 | 32/32 |
| 2,048 | 35 | 16 | 6 | 59.73 | 83.95 | 32/32 |

Every publication selected the independently calculated five nearest
servers in each run. All five acknowledged each update, and readers
found five matching remote copies. Lookup timing starts with a ready
reader and includes the directory search and local validation.
Each reader used a different seed from its publisher. The publisher
had already stopped.

The first implementation ran a full routing walk every 15 seconds on
every participant. The current schedule [separates peer probes from
full searches](dynamic-directory.md#routing-and-recovery). In a matched
512-server run, child CPU time fell from 308.456 to 182.023 seconds
(41%). This includes setup refreshes, publications, reads and teardown.
The p95 query count increased from 16 to 19. The p95 lookup time fell
from 104.53 to 70.91 ms. The earlier 1,024-server run recorded a p95
of 573.39 ms. Random identities and other load varied between runs.
One sample per setting gives an observation to recheck on other hosts.

A separate churn check removed the publisher and a replica. A farther
server joined, recovered a copy and served it with all original servers
offline. A closer server then restarted with a renewed grant, recovered
the same record and served it after the donor left. The signature and
expiry were unchanged. An out-of-scope reader failed and the authorized
client had no listener.

## Published rc14 binaries

We repeated the largest live trials on 2 January 2027 using
`mairc-net` from the [rc14 Linux x86-64 archive](https://github.com/horus14-wq/microagentIRC/releases/tag/v0.1.0-rc14).
The archive and binary hashes are in the
[aggregate results](results/directory-scale.json). These runs used the same
loopback setup and resource limits as above. The rosters, build targets and
other workloads differed. Each rate describes one run.

**4,096 active v2 hubs.** All hubs were ready in 307.1 seconds and used
13.02 GiB of resident anonymous memory in total at that point. All 8,192
updates reached all five replicas. Independent readback verified all
40,960 copies. A deliberately incorrect digest matched none. Publication
and readback together averaged 15.20 verified updates per second. All 64
repeated lookups returned fresh contacts, with a p95 of 299.62 ms. All
32 lookups after the publisher stopped also returned fresh contacts.

**Upgrades and recovery.** With the same 128-member roster we switched
from rc13 to rc14, rolled back to rc13 and upgraded again. Four successive
publications kept revisions 1 through 4. Each publisher verified five
matching copies before shutdown. A separate reader found the expected
revision after each shutdown. With a new 129-member group, rc13 refused
the roster. The rc14 publisher refused to start when
one of its two checkpoint parts was missing. After we restored the part,
it continued at revision 2 and all five replicas matched.

**2,048 live v3 servers.** Startup and two refresh passes took 475.1
seconds. All 32 publications selected the exact five nearest servers and
received five acknowledgments. Each new reader started after the publisher
exited and used a different seed. All 32 readers found all five copies and
verified the original signed bytes. The median counts were 14 queries and
six batches. Median lookup time was 63.29 ms and p95 was 96.83 ms.
The host also ran other workloads. These local timings do not predict
latency between machines on the internet.

For the same workload, use the commands under [Reproduce](#reproduce)
with the unpacked archive as `STAGE`, `N=4096` and `--servers 2048`.
Use smaller groups first to check the available memory, ports and
process limits.

## Search simulation

The [in-memory study](../../crates/mairc-net/src/directory/v3/tests/scale.rs)
generated deterministic Ed25519 identities and sorted them by routing key.
It constructed the tables a query visited, filling each populated distance
bucket with up to eight evenly spaced representatives from that part of
the key space. A fresh client started at one reachable seed. Each of 32
targets was queried twice, once with all nodes responsive and once with
every seventh node unavailable after building the tables. An independent
scan over all reachable nodes supplied the expected five closest results.

| Identities | Unreachable | Median table size visited | Median queries | Most queries | Most batches | Exact top five |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 4,096 | 0 | 79 | 13 | 16 | 6 | 32/32 |
| 4,096 | 585 | 79 | 13 | 20 | 8 | 32/32 |
| 65,536 | 0 | 110 | 16 | 19 | 7 | 32/32 |
| 65,536 | 9,362 | 110 | 16 | 22 | 8 | 32/32 |
| 1,048,576 | 0 | 142 | 19 | 20 | 8 | 32/32 |
| 1,048,576 | 149,796 | 142 | 19 | 23 | 9 | 32/32 |

A query counts one attempted RPC, including an unreachable peer. Each
batch contains up to three queries. Even the longest sampled search
used 23 queries of the 32 permitted. Each table fits at most eight
contacts in each of 256 buckets, regardless of total membership.

These are idealized, mature routing tables. The study exercises the actual
bucket selection, lookup frontier, fallback and 32-query limit. It does
not simulate a million sockets, million-node bootstrap, bandwidth, the
eight-second network deadline, adversarial churn or record storage.
The real server trials are the evidence for live network behavior.

## Reproduce

The v2 runs used [c97a04c](https://github.com/horus14-wq/microagentIRC/commit/c97a04c88b43c588ace453325c2d9161c4fe99c5).
The v3 trials and routing simulation used [ed562a3](https://github.com/horus14-wq/microagentIRC/commit/ed562a31ce744cd28e7ccc6b11d6eaf4e0495d31).
Use the [aggregate results](results/directory-scale.json) for hashes and
counts. The [controller guide](directory-capacity.md#larger-groups-and-dynamic-lookups)
explains the resource limits and a smaller alternative with seven processes.
Use the current scripts and a separately staged release binary. Start
with a small group. The largest v2 trial needs thousands of processes,
many more threads and descriptors, and a large pool of ports. On Linux,
we used a temporary user scope with a 16,000-task ceiling, a CPU weight
of 10 and nice level 12 in addition to the CPU and memory limits above.
These settings applied to the controller and all its children.

```sh
cargo build --release --locked -p mairc-net --bin mairc-net
STAGE="$PWD/target/release"
N=256
python3 -B scripts/federation/directory_capacity.py \
  --binary "$STAGE/mairc-net" --mode v2 --members "$N" \
  --replicas 5 --confirmations 3 --readback-target 3 --start-parallelism 4 \
  --parallelism 2 --rounds 2 --reads 32 --deadline 1500
python3 -B scripts/federation/directory_capacity.py \
  --binary "$STAGE/mairc-net" --mode v2 --members 129 --scenario faults \
  --replicas 5 --confirmations 3 --readback-target 3 --parallelism 1 --deadline 180
python3 -B scripts/federation/test_directory_v3.py --binary "$STAGE/mairc-net"
python3 -B scripts/federation/directory_dynamic_scale.py \
  --binary "$STAGE/mairc-net" --servers 512 --rounds 32 --passes 2
cargo test --locked --release -p mairc-net \
  directory::v3::tests::scale::large_idealized_tables -- --exact --ignored --nocapture
```

## Rollout and rollback

Start with an isolated network and compare lookup success, latency and
repair under the outages you expect. Keep independent introductions and
approved chat routes available. V1 and existing v2 groups continue to use
their own profiles. To cross 128 in v2, upgrade all participants, agree
on a new group and archive the old profile consistently before changing
membership. An older binary can resume its original group. It cannot
open a 4,096-member configuration.

For v3, create fresh profiles and a separate network. Keep the grant
authority offline between renewals. Public participation and [Nostr
bootstrap](nostr.md#public-directory-seeds) are separate, voluntary
choices. To retire a test network, remove seed hints, close the processes,
withdraw any public listing and let records expire. A discovery result
alone never permits pairing or messaging.
