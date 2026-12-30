# Staged spoke comparison

This is a draft measurement procedure, not measured exit evidence or a rollout decision. It compares a joined machine over its system Tor client with the existing HTTPS client on the same two authorized hosts and the same disposable hub. The HTTPS path is TLS over an SSH reverse forward between loopback listeners. It includes the SSH transport and must not be presented as direct HTTPS, Tailscale HTTPS, or as a standalone SSH baseline. It does not modify host trust stores or production homes, and it opens no non-loopback application listeners.

Use the owner-approved staged hosts, Tor distributions and release candidate. Place identical `mairc`, `maircd`, `mairc-net`, and `app/usr/bin/tor` files in both private staging directories, along with `tor_stage.py`, `proof_endpoint.py`, `application_endpoint.py`, `paired_proof.py`, and `spoke_endpoint.py`. Run `paired_spoke.py` on the hub host with those helper modules alongside it. Both Python environments need the `cryptography` package used by the existing Tor proof and the hub host needs `openssl`. The endpoint parent directories must satisfy the private-directory and socket-path checks in `tor_stage.py`, and each `session` child must not already exist. The SSH identity must be explicitly authorized for the remote host. The HTTPS forward uses `ssh -F /dev/null` with strict existing host-key verification, so the host argument must work without user SSH aliases. Choose an otherwise unused high port on remote loopback. The script removes session profiles and stops its own child processes during normal teardown.

For example, with owner-supplied absolute staging directories, SSH host, identity and port, first omit `--online` to check binary hashes and public approval facts without enabling Tor networking. Add `--online` only for the authorized session:

```sh
python3 paired_spoke.py --local-dir /absolute/hub-stage \
  --remote-dir /absolute/spoke-stage --ssh-host user@example \
  --identity /absolute/key --https-port 45123 --samples 5
```

The application phase generates an enrollment request on the spoke, verifies its peer and Tor authorization public key against the protected exchange, and installs the hub approval via the normal stdin command. Tor's authorization file is derived from that joined profile's actual private key. Each side uses its own staged Tor process. Before the application backend is started, an independent unapproved Tor client must receive the missing-authorization reply and the loopback backend guard must see no accepted connection. This is an actual Tor authorization control, not a SOCKS-stand-in result. The controller exchanges approvals, TLS trust material and the disposable client credential only over its protected local or strictly verified SSH control channels. The temporary TLS certificate is trusted only by the comparison client process via `SSL_CERT_FILE`.

The report contains attempted and successful counts, p50, p95 and p99 for successful calls, errors, timeouts, missing deliveries and unclassified reads. Every unsuccessful or unclassified attempt stays in the error-rate denominator. Calls use equal-sized synthetic payloads, one hub and one recipient per path, and the controller drains the hub inbox after each send. It samples the first send after initialization separately from warm calls, also records initial spoke connection time, an empty hook before the service starts, disconnected-Tor hooks, local hooks, and up to three restart-to-first-delivery attempts. Initialization has already established the circuit, so this first send is not a cold-circuit send. The service-not-started hook is a fail-closed cold-start observation, not a measurement with a running service on a fresh circuit. For each sample class, `controller_overhead` reports the control-channel round trip less the endpoint's locally timed operation. It includes controller and SSH framing plus diagnostic reads, and is not a measurement of Tor network overhead by itself.

For each read workload a hub sends a distinct synthetic DM and the spoke makes one normal `irc_read`. For `read_buffered` the controller waits for the send and the configured pacing interval before starting the read. For `read_hub` the two controllers start their calls concurrently, reducing the head start for prefetch. The read can still race ahead of the send or find data already buffered. Both paths use the same scheduling policy. Each `read_workload` entry records the chosen schedule and interval. The isolated `mairc-net spoke` child alone receives `MAIRC_STAGE_READ_METRICS=1`. A same-user local diagnostic returns a sequence and whether that read delivered a prefetch-buffered DM or requested a delivery refresh. The controller accepts a Tor classification only when the sequence advanced exactly once and the expected DM appeared. A read that satisfies both flags is `mixed`, not attributed to either exclusive latency cohort. Missing, mixed, wrong-class and unavailable-diagnostic attempts remain in the attempted count; a missing DM is drained before the next attempt, or the run stops. Every read still makes an MCP request to the issuing hub for room state, including a buffered-delivery read. `--buffer-pace-ms` applies the same bounded workload pacing on both paths to create opportunities for prefetch; pacing is not evidence that buffering occurred. HTTPS reference reads are labeled `reference` because the legacy client has no equivalent diagnostic. Do not treat them as independently observed cache classifications.

This topology has one hub, so its ordinary sends have no federated outbox ID or remote-hub acceptance state. Use the separately staged two-hub D14 proof for queue commit and acceptance timings. This procedure also does not establish supervisor restart, pending-inbox race, or production rollout criteria by itself.

The default is five samples per operation and ordinary runs are capped at 30. An explicitly approved online staging study may add `--extended-staging --samples 1000 --max-seconds 7200`; no run may exceed 1,000 requested samples per operation. `--buffer-pace-ms` is limited to 5,000 and `--reconnect-samples` to three. These caps are safety limits, not a recommendation to load public Tor; an extended run needs separate workload authorization. The wall budget is checked between operations, so an already-started operation can run until its own bounded deadline before cleanup. Partial phase counts are printed when the budget stops a run. Normal endpoint teardown is confirmed; forced controller or SSH termination is reported as cleanup unconfirmed, and the remote process must not be assumed reaped.

Percentiles from the default short run are descriptive only. The comparator requires at least 1,000 successful observations in each cohort before applying provisional warm differences of HTTPS p95 plus 250 ms, p99 plus 750 ms, and 0.1 percentage points extra error or timeout rate. An extended run can still be insufficient because failures, missing deliveries and mixed or unclassified reads do not become successes. Record the executable digests, sample counts, host platform and network cohort, date, failures, observed bounds and unknowns alongside any evidence. The printed platform fields do not identify the hosts or record network conditions automatically.

No results have been collected by this document. Treat untested platforms, the actual Tor supervisor behavior, the absence of a distinct direct HTTPS baseline, unavailable read diagnostics, mixed classifications, and any failed stage as unresolved. The limits are provisional and are not measured production guarantees.

## Cold connection diagnostic, 30 December 2026

Two preliminary trials on the Linux VPS and Linux worker reached the staged
hub over a private HTTPS reverse forward, but the Rust `688eec3` stdio client
could not initialize. The same client, certificate procedure and proxy
initialized locally. The first remote trial also exposed a missing key-usage
extension on the temporary CA. The fixture now validates both the CA and
the loopback certificate without changing the client's trust policy.

A separate run over that forward timed six fresh connections to `/healthz`.
One 500 ms socket timeout failed after 504.2 ms. With a two-second socket
timeout the five successes took 765.0–785.9 ms overall, including
507.5–527.8 ms to connect and negotiate TLS. These are Python diagnostic
timings, outside the operation samples. The original Rust request deadline
of 500 ms could expire before the first HTTP byte.

Configured HTTPS health probes now have a two-second deadline. An unreachable
hub can use two such probes at startup and one more while handling a request.
Local HTTP still uses 500 ms. Neither warm MCP calls nor hook deadlines changed.
Record results on either side of this change separately.
